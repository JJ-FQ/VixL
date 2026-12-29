//! VixL: the effects people stack on titles and shots (glows, shadows, gradients, grain, colour
//! splits, keys, warps), written once for the CPU and the GPU.
//!
//! These used to run on the CPU only, so one glow on a clip took the whole clip off the graphics card, and
//! a glow on an adjustment layer the whole frame. Each is now a [`Look`]: something made from every
//! pixel (`pre`: the highlights of a glow), blurred by any number of [`Blur`]s and added up, then put
//! together with the picture by a function of one pixel (`post`). Effects that need no blur are only a
//! `post`. The per-pixel functions are [`Shade`]s: [`Shade::px`] is the CPU's, and
//! [`Shade::pack`] lays the same numbers out for its twin in `filmcraft_gpu`'s `look.wgsl`.
//!
//! [`eval`] reads an effect's parameters at a time into operations, as `FxOp::eval` does for the other
//! standard effects.

use filmcraft_color::{linear_to_srgb, luma709, srgb_to_linear};
use filmcraft_geom::{Rect, Vec2};
use filmcraft_project::EffectInstance;
use rayon::prelude::*;

use crate::effects::{FxCtx, b, choice, color, dec, enc, f, point};
use crate::gpufx::FxOp;
use crate::image::Image;
use crate::soft_blur::{Blur, MIN_SIGMA};
use crate::vfx::{add_light, blend_simple, bv, chv, cv, fv, lerp3, lin, luma, pv, smoothstep};

/// `pre` of every pixel, blurred (the weighted sum of `blurs`), put together with the picture by
/// `post`.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub pre: Shade,
    /// Each with its weight. None: `post` gets nothing but the picture.
    pub blurs: Vec<(Blur, f32)>,
    pub post: Shade,
}

/// What a pixel becomes: a function of the picture around it and, after a blur, of the blurred light at
/// the same place.
#[derive(Clone, Debug, PartialEq)]
pub enum Shade {
    /// The pixel as it is.
    Keep,
    /// The blurred picture in place of it.
    Blurred,
    /// The bright parts of the picture (`crate::vfx::highlights`), their saturation and colour changed.
    Highlights {
        threshold: f32,
        soft: f32,
        sat: f32,
        tint: Option<[f32; 3]>,
    },
    /// `gain` × the picture's alpha, moved by (`dx`, `dy`), in all four channels.
    Alpha {
        dx: f32,
        dy: f32,
        gain: f32,
    },
    /// Where the picture has edges (Sobel, on display luma), in all four channels.
    Edges {
        threshold: f32,
    },
    /// The blurred light added to the pixel (or screened, or on its own).
    AddLight {
        gain: [f32; 3],
        sat: f32,
        tint: Option<[f32; 3]>,
        screen: bool,
        only: bool,
    },
    /// Alpha Glow: colour behind the picture where its blurred alpha reaches.
    AlphaGlow {
        bright: f32,
        start: [f32; 3],
        end: [f32; 3],
        use_end: bool,
        fade: bool,
    },
    /// Drop Shadow: the blurred alpha in one colour behind the picture (or on its own).
    Under {
        color: [f32; 3],
        only: bool,
    },
    /// What the blur took off a colour added back `amount` times, where it is at least `threshold`.
    Unsharp {
        amount: f32,
        threshold: f32,
    },
    /// The channels of `mask` (bit 0 red … bit 3 alpha) from the blurred picture.
    Channels {
        mask: u32,
    },
    /// Edge Glow: its line, widened by a blur.
    EdgeCore,
    /// Edge Glow: the light of its line (the picture) and of the halo around it (the blur).
    EdgeLight {
        color: [f32; 3],
        gain: f32,
    },
    FourColor {
        points: [[f32; 2]; 4],
        colors: [[f32; 3]; 4],
        exponent: f32,
        opacity: f32,
    },
    /// A linear or radial fade between two display colours from `start` along `v`.
    Ramp {
        start: [f32; 2],
        v: [f32; 2],
        colors: [[f32; 3]; 2],
        radial: bool,
        opacity: f32,
    },
    /// Gradient: Ramp's four-shape successor, over the whole frame.
    Gradient {
        start: [f32; 2],
        v: [f32; 2],
        colors: [[f32; 4]; 2],
        shape: u32,
        scatter: f32,
        gamma: f32,
        blend: f32,
    },
    /// Red and blue read from either side of the pixel: `offset` away, or away from `center` in
    /// proportion to the distance.
    RgbSplit {
        offset: [f32; 2],
        radial: Option<[f32; 3]>,
        blend: f32,
    },
    /// Random noise on display colour, another field for every `frame`.
    Noise {
        amount: f32,
        grain: f32,
        colored: bool,
        clip: bool,
        frame: u64,
    },
    /// A colour in place of the picture's, within its alpha.
    Flat {
        color: [f32; 3],
        blend: f32,
    },
    Circle {
        center: [f32; 2],
        radius: f32,
        color: [f32; 3],
        opacity: f32,
    },
    Grid {
        origin: [f32; 2],
        size: f32,
        border: f32,
        color: [f32; 3],
        opacity: f32,
    },
    LumaKey {
        threshold: f32,
        cutoff: f32,
        invert: bool,
    },
    ColorKey {
        key: [f32; 3],
        tolerance: f32,
        softness: f32,
    },
    Bevel {
        thickness: f32,
        light: [f32; 2],
        intensity: f32,
    },
    Emboss {
        d: [f32; 2],
        contrast: f32,
        blend: f32,
    },
    FindEdges {
        invert: bool,
        blend: f32,
    },
    Replicate {
        count: u32,
    },
    /// Blocks of `block` pixels, `count` across and down.
    Mosaic {
        block: [f32; 2],
        count: [u32; 2],
        softness: f32,
    },
    /// Alpha cut by a straight edge (`crate::vfx::stylize::wipe_alpha`): `d` · position − `lo`, over
    /// `extent`.
    Wipe {
        d: [f32; 2],
        lo: f32,
        extent: f32,
        completion: f32,
        feather: f32,
    },
    /// Alpha cut to a rounded rectangle (left, top, right, bottom), with a border inside it and a colour
    /// behind.
    RoundRect {
        rect: [f32; 4],
        radius: f32,
        feather: f32,
        border: f32,
        border_color: [f32; 3],
        fill: Option<[f32; 3]>,
    },
    Magnify {
        center: [f32; 2],
        zoom: f32,
        size: f32,
        feather: f32,
        opacity: f32,
        square: bool,
        mode: u32,
    },
    Twirl {
        center: [f32; 2],
        angle: f32,
        radius: f32,
    },
    Wave {
        along: [f32; 2],
        height: f32,
        width: f32,
        phase: f32,
    },
    Lens {
        center: [f32; 2],
        curvature: f32,
        norm: f32,
    },
    Spherize {
        center: [f32; 2],
        radius: f32,
    },
    Project(Project),
    /// The blurred (or otherwise changed) picture over the pixel at `amount`: every channel mixed.
    Mix {
        amount: f32,
    },
}

/// A projective warp: where each pixel is read from.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// Row-major, from pixels relative to `center` to source pixels.
    pub h: [f32; 9],
    pub center: [f32; 2],
    /// How far past the picture is still read (its outermost pixels fade out over half a pixel).
    pub slack: [f32; 2],
    /// Only where the third row is positive (what lies in front of the camera).
    pub front: bool,
}

impl Project {
    /// What `r` of the picture covers of the result. None when a part of it lies behind the eye, or as
    /// good as in its plane.
    pub(crate) fn covers(&self, r: &Rect) -> Option<Rect> {
        let (cx, cy) = (self.center[0] as f64, self.center[1] as f64);
        let back = crate::vfx::distort::h_inverse(&self.h.map(f64::from))?;
        let seen = self.bounds(&back, r)?;
        Some(Rect::new(seen.x + cx, seen.y + cy, seen.w, seen.h))
    }

    /// The part of the picture that `r` of the result shows. None as for [`covers`](Self::covers).
    pub(crate) fn reads(&self, r: &Rect) -> Option<Rect> {
        let (cx, cy) = (self.center[0] as f64, self.center[1] as f64);
        self.bounds(&self.h.map(f64::from), &Rect::new(r.x - cx, r.y - cy, r.w, r.h))
    }

    /// The box around what `m` makes of `r`'s corners.
    fn bounds(&self, m: &[f64; 9], r: &Rect) -> Option<Rect> {
        let [a, b, c, d] = [(r.x, r.y), (r.right(), r.y), (r.right(), r.bottom()), (r.x, r.bottom())].map(|(x, y)| {
            let w = m[6] * x + m[7] * y + m[8];
            ((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w, w)
        });
        let all = [a, b, c, d];
        let side = if self.front || a.2 > 0.0 { 1.0 } else { -1.0 };
        // (this far out it is as good as the horizon)
        if !all.iter().all(|(x, y, w)| w * side > 1e-9 && x.abs() < 1e6 && y.abs() < 1e6) {
            return None;
        }
        let (mut lo, mut hi) = ((a.0, a.1), (a.0, a.1));
        for (x, y, _) in all {
            (lo, hi) = ((lo.0.min(x), lo.1.min(y)), (hi.0.max(x), hi.1.max(y)));
        }
        Some(Rect::new(lo.0, lo.1, hi.0 - lo.0, hi.1 - lo.1))
    }
}

/// A [`Shade`]'s numbers as the shader reads them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Packed {
    pub code: u32,
    pub i: [u32; 4],
    pub p: [f32; 24],
}

/// Added to a pixel's position before it is divided into blocks, so that a division that rounds a
/// little differently (a GPU's) finds the same block.
const NUDGE: f32 = 0.01;

/// The hash constant frame numbers are multiplied by (`crate::effects::hash3`).
const FRAME_HASH: u64 = 0x1656_67B1_9E37_79F9;

fn pack(code: u32, i: &[u32], p: &[&[f32]]) -> Packed {
    let mut o = Packed { code, i: [0; 4], p: [0.0; 24] };
    for (d, s) in o.i.iter_mut().zip(i) {
        *d = *s;
    }
    for (d, s) in o.p.iter_mut().zip(p.iter().flat_map(|v| v.iter())) {
        *d = *s;
    }
    o
}

/// Colour `c` at coverage `a` over the premultiplied pixel `p`.
fn cover(p: [f32; 4], c: [f32; 3], a: f32) -> [f32; 4] {
    if a <= 0.0 {
        return p;
    }
    let k = 1.0 - a;
    [c[0] * a + p[0] * k, c[1] * a + p[1] * k, c[2] * a + p[2] * k, a + p[3] * k]
}

/// `src` over `dst`, both premultiplied.
fn over(src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    let k = 1.0 - src[3];
    [0, 1, 2, 3].map(|c| src[c] + dst[c] * k)
}

/// Sobel gradient magnitude of `l` around a pixel.
fn sobel(l: impl Fn(isize, isize) -> f32) -> f32 {
    let gx = l(1, -1) + 2.0 * l(1, 0) + l(1, 1) - l(-1, -1) - 2.0 * l(-1, 0) - l(-1, 1);
    let gy = l(-1, 1) + 2.0 * l(0, 1) + l(1, 1) - l(-1, -1) - 2.0 * l(0, -1) - l(1, -1);
    (gx * gx + gy * gy).sqrt()
}

/// The light a glow adds: the blurred light with its saturation changed, or its brightness in one colour.
fn glow(q: [f32; 4], sat: f32, tint: Option<[f32; 3]>) -> [f32; 3] {
    let c = [q[0], q[1], q[2]];
    let l = luma(c);
    match tint {
        Some(t) => t.map(|v| v * l),
        None if (sat - 1.0).abs() < 1e-4 => c,
        None => c.map(|v| (l + (v - l) * sat).max(0.0)),
    }
}

impl Shade {
    /// Move what a gradient is laid out from by (`dx`, `dy`) pixels: for a picture whose corner lies
    /// elsewhere on the frame. (Nothing else is moved.)
    pub(crate) fn shift(&mut self, dx: f32, dy: f32) {
        let by = |p: &mut [f32; 2]| *p = [p[0] + dx, p[1] + dy];
        match self {
            Shade::FourColor { points, .. } => points.iter_mut().for_each(by),
            Shade::Ramp { start, .. } => by(start),
            Shade::Project(p) => {
                by(&mut p.center);
                for k in 0..3 {
                    p.h[k] += dx * p.h[k + 6];
                    p.h[k + 3] += dy * p.h[k + 6];
                }
            }
            _ => {}
        }
    }

    /// The CPU reference: the pixel (`x`, `y`) of the result, from the picture `src` and the blurred
    /// light `q` there.
    pub fn px(&self, src: &Image, q: [f32; 4], x: usize, y: usize) -> [f32; 4] {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let o = src.get(x, y);
        match self {
            Shade::Keep => o,
            Shade::Blurred => q,
            Shade::Highlights { threshold, soft, sat, tint } => {
                if o[3] <= 1e-6 {
                    return [0.0; 4];
                }
                let k = smoothstep(*threshold, threshold + soft.max(1e-3), luma(enc(Image::unpremul(o))));
                let h = o.map(|v| v * k);
                let c = glow(h, *sat, *tint);
                [c[0], c[1], c[2], h[3]]
            }
            Shade::Alpha { dx, dy, gain } => {
                let a = if *dx == 0.0 && *dy == 0.0 { o[3] } else { src.sample_bilinear(px - dx, py - dy)[3] };
                [a * gain; 4]
            }
            Shade::Edges { threshold } => {
                let l = |dx: isize, dy: isize| {
                    let p = src.get_clamped(x as isize + dx, y as isize + dy);
                    linear_to_srgb(luma([p[0], p[1], p[2]]).clamp(0.0, 1.0)) * p[3].min(1.0)
                };
                [smoothstep(*threshold, threshold + 0.1, sobel(l) / 4.0); 4]
            }
            Shade::AddLight { gain, sat, tint, screen, only } => {
                let g = glow(q, *sat, *tint);
                let add = [g[0] * gain[0], g[1] * gain[1], g[2] * gain[2]];
                let mut p = if *only { [0.0; 4] } else { o };
                if *screen {
                    let a = add.map(|v| v.min(1.0));
                    for k in 0..3 {
                        p[k] = p[k] + a[k] - p[k].min(1.0) * a[k];
                    }
                    p[3] += (1.0 - p[3]) * a[0].max(a[1]).max(a[2]);
                } else {
                    add_light(&mut p, add);
                }
                p
            }
            Shade::AlphaGlow { bright, start, end, use_end, fade } => {
                let v = (q[3] * 2.0).min(1.0);
                let k = if *fade {
                    v * bright
                } else if v > 0.02 {
                    *bright
                } else {
                    0.0
                };
                if k <= 0.0 || o[3] >= 1.0 {
                    return o;
                }
                let c = if *use_end { lerp3(*end, *start, v) } else { *start };
                over(o, [c[0] * k, c[1] * k, c[2] * k, k])
            }
            Shade::Under { color: c, only } => {
                let shadow = [c[0] * q[3], c[1] * q[3], c[2] * q[3], q[3]];
                if *only || o[3] <= 0.0 { shadow } else { over(o, shadow) }
            }
            Shade::Unsharp { amount, threshold } => {
                let mut p = o;
                for k in 0..3 {
                    let d = o[k] - q[k];
                    if d.abs() >= threshold * o[3] {
                        p[k] = (o[k] + d * amount).max(0.0);
                    }
                }
                p
            }
            Shade::Channels { mask } => [0, 1, 2, 3].map(|k| if mask >> k & 1 == 1 { q[k] } else { o[k] }),
            Shade::EdgeCore => [(q[0] * 3.0).min(1.0); 4],
            Shade::EdgeLight { color: c, gain } => {
                let v = (o[0] * 0.6 + q[0] * 1.6) * gain;
                [c[0] * v, c[1] * v, c[2] * v, v.min(1.0)]
            }
            Shade::Mix { amount } => mix(o, q, *amount),
            _ => self.coloured(src, x, y).or_else(|| self.keyed(src, x, y)).unwrap_or_else(|| self.warped(src, x, y)),
        }
    }

    /// The gradients, grain and lines drawn on the picture. None for any other shade.
    fn coloured(&self, src: &Image, x: usize, y: usize) -> Option<[f32; 4]> {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let o = src.get(x, y);
        Some(match self {
            Shade::FourColor { points, colors, exponent, opacity } => {
                if o[3] <= 0.0 {
                    return Some(o);
                }
                let (mut acc, mut sum) = ([0.0f32; 3], 0.0);
                for (at, c) in points.iter().zip(colors) {
                    let d = ((px - at[0]) * (px - at[0]) + (py - at[1]) * (py - at[1])).sqrt().max(1.0);
                    let w = 1.0 / d.powf(*exponent);
                    for k in 0..3 {
                        acc[k] += c[k] * w;
                    }
                    sum += w;
                }
                within(o, dec(acc.map(|v| v / sum)), *opacity)
            }
            Shade::Ramp { start, v, colors, radial, opacity } => {
                if o[3] <= 0.0 {
                    return Some(o);
                }
                let (dx, dy, l2) = (px - start[0], py - start[1], (v[0] * v[0] + v[1] * v[1]).max(1e-9));
                let t = if *radial { ((dx * dx + dy * dy) / l2).sqrt() } else { (dx * v[0] + dy * v[1]) / l2 };
                within(o, dec(lerp3(colors[0], colors[1], t.clamp(0.0, 1.0))), *opacity)
            }
            Shade::Gradient { start, v, colors: [a, b], shape, scatter, gamma, blend } => {
                let (dx, dy, l2) = (px - start[0], py - start[1], (v[0] * v[0] + v[1] * v[1]).max(1e-6));
                let along = (dx * v[0] + dy * v[1]) / l2;
                let across = (-dx * v[1] + dy * v[0]) / l2;
                let mut t = match shape {
                    1 => ((dx * dx + dy * dy) / l2).sqrt(),
                    2 => along.abs(),
                    3 => along.abs() + across.abs(),
                    _ => along,
                };
                if *scatter > 0.0 {
                    t += (crate::vfx::hash01(x as i64, y as i64, 0, 13) - 0.5) * scatter * 0.1;
                }
                let t = t.clamp(0.0, 1.0).powf(*gamma);
                let c = dec(lerp3([a[0], a[1], a[2]], [b[0], b[1], b[2]], t));
                let al = a[3] + (b[3] - a[3]) * t;
                mix([c[0] * al, c[1] * al, c[2] * al, al], o, *blend)
            }
            Shade::RgbSplit { offset, radial, blend } => {
                let [ox, oy] = radial.map_or(*offset, |c| [(px - c[0]) * c[2], (py - c[1]) * c[2]]);
                let (r, b) = (src.sample_bilinear(px - ox, py - oy), src.sample_bilinear(px + ox, py + oy));
                mix([r[0], o[1], b[2], r[3].max(o[3]).max(b[3])], o, *blend)
            }
            Shade::Noise { amount, grain, colored, clip, frame } => {
                if o[3] <= 0.0 {
                    return Some(o);
                }
                let cell = |v: usize| ((v as f32 + NUDGE) / grain) as usize;
                let (gx, gy) = (cell(x), cell(y));
                let n = |z: u64| crate::effects::hash3(gx, gy, frame.wrapping_add(z)) - 0.5;
                let n0 = n(0);
                let ns = if *colored { [n0, n(7777), n(99_991)] } else { [n0; 3] };
                let c = enc(Image::unpremul(o));
                let v = [0, 1, 2].map(|k| c[k] + ns[k] * amount);
                let v = dec(if *clip { v.map(|v| v.clamp(0.0, 1.0)) } else { v });
                [v[0] * o[3], v[1] * o[3], v[2] * o[3], o[3]]
            }
            Shade::Flat { color: c, blend } => {
                if o[3] <= 0.0 {
                    return Some(o);
                }
                let u = Image::unpremul(o);
                let v = [0, 1, 2].map(|k| (c[k] + (u[k] - c[k]) * blend) * o[3]);
                [v[0], v[1], v[2], o[3]]
            }
            Shade::Circle { center, radius, color: c, opacity } => {
                let (dx, dy) = (px - center[0], py - center[1]);
                cover(o, *c, (radius - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0) * opacity)
            }
            Shade::Grid { origin, size, border, color: c, opacity } => {
                let line = |v: f32| {
                    let r = v - size * (v / size).floor();
                    r.min(size - r)
                };
                let d = line(x as f32 - origin[0]).min(line(y as f32 - origin[1]));
                cover(o, *c, (border * 0.5 - d + 0.5).clamp(0.0, 1.0) * opacity)
            }
            _ => return None,
        })
    }

    /// The shades that look at a pixel's own colour, or its edges. None for any other one.
    fn keyed(&self, src: &Image, x: usize, y: usize) -> Option<[f32; 4]> {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let o = src.get(x, y);
        Some(match self {
            Shade::LumaKey { threshold, cutoff, invert } => {
                if o[3] <= 0.0 {
                    return Some(o);
                }
                let u = [o[0] / o[3], o[1] / o[3], o[2] / o[3]];
                let l = linear_to_srgb(luma709(u[0], u[1], u[2]).max(0.0));
                let l = if *invert { 1.0 - l } else { l };
                let a = if l <= *cutoff {
                    0.0
                } else if l >= threshold.max(cutoff + 1e-3) {
                    1.0
                } else {
                    (l - cutoff) / (threshold - cutoff).max(1e-3)
                };
                o.map(|v| v * a)
            }
            Shade::ColorKey { key, tolerance, softness } => {
                if o[3] <= 0.0 {
                    return Some(o);
                }
                let c = enc([o[0] / o[3], o[1] / o[3], o[2] / o[3]]);
                let m = filmcraft_color::Matrix::Bt709;
                let (a, k) = (filmcraft_color::rgb_to_ycbcr(c[0], c[1], c[2], m), filmcraft_color::rgb_to_ycbcr(key[0], key[1], key[2], m));
                let d = ((a[1] - k[1]) * (a[1] - k[1]) + (a[2] - k[2]) * (a[2] - k[2])).sqrt() + (a[0] - k[0]).abs() * 0.15;
                let al = o[3] * ((d - tolerance) / softness).clamp(0.0, 1.0);
                let l = dec(c);
                [l[0] * al, l[1] * al, l[2] * al, al]
            }
            Shade::Bevel { thickness: t, light, intensity } => {
                let a = |dx: f32, dy: f32| src.sample_bilinear_clamped(px + dx, py + dy)[3];
                let (gx, gy) = (a(*t, 0.0) - a(-t, 0.0), a(0.0, *t) - a(0.0, -t));
                let s = -(gx * light[0] + gy * light[1]) * intensity * o[3];
                let c = |v: f32| (v + s).max(0.0).min(o[3]);
                [c(o[0]), c(o[1]), c(o[2]), o[3]]
            }
            Shade::Emboss { d, contrast, blend } => {
                let l = |k: f32| {
                    let p = src.sample_bilinear_clamped(px + d[0] * k, py + d[1] * k);
                    luma709(p[0], p[1], p[2])
                };
                let v = srgb_to_linear((0.5 + (l(1.0) - l(-1.0)) * contrast * 2.0).clamp(0.0, 1.0)) * o[3];
                [v + (o[0] - v) * blend, v + (o[1] - v) * blend, v + (o[2] - v) * blend, o[3]]
            }
            Shade::FindEdges { invert, blend } => {
                let m = sobel(|dx, dy| {
                    let p = src.get_clamped(x as isize + dx, y as isize + dy);
                    luma709(p[0], p[1], p[2])
                })
                .min(1.0);
                let v = if *invert { m } else { 1.0 - m } * o[3];
                [v + (o[0] - v) * blend, v + (o[1] - v) * blend, v + (o[2] - v) * blend, o[3]]
            }
            _ => return None,
        })
    }

    /// The shades that move, cut or enlarge the picture. (Any other one leaves it alone.)
    fn warped(&self, src: &Image, x: usize, y: usize) -> [f32; 4] {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let o = src.get(x, y);
        match self {
            Shade::Replicate { count } => {
                let n = *count as usize;
                src.sample_bilinear_clamped(((x * n) % src.w) as f32 + 0.5 + (n as f32 - 1.0) * 0.5 / n as f32, ((y * n) % src.h) as f32 + 0.5)
            }
            Shade::Mosaic { block: [bw, bh], count: [nx, ny], softness } => {
                let tile =
                    |i: usize, j: usize| src.sample_bilinear_clamped((i.min(*nx as usize - 1) as f32 + 0.5) * bw, (j.min(*ny as usize - 1) as f32 + 0.5) * bh);
                let (i, j) = (((x as f32 + NUDGE) / bw) as usize, ((y as f32 + NUDGE) / bh) as usize);
                let sharp = tile(i, j);
                if *softness <= 0.0 {
                    return sharp;
                }
                // the blocks' colours, interpolated between their centres
                let (u, v) = ((px / bw - 0.5).clamp(0.0, *nx as f32 - 1.0), (py / bh - 0.5).clamp(0.0, *ny as f32 - 1.0));
                let (i, j) = (u as usize, v as usize);
                let (tx, ty) = (u - i as f32, v - j as f32);
                let smooth = mix(mix(tile(i, j), tile(i + 1, j), tx), mix(tile(i, j + 1), tile(i + 1, j + 1), tx), ty);
                mix(sharp, smooth, *softness)
            }
            Shade::Wipe { d, lo, extent, completion, feather } => {
                let a = crate::vfx::stylize::wipe_alpha((px * d[0] + py * d[1] - lo) / extent, *completion, *feather);
                o.map(|v| v * a)
            }
            Shade::RoundRect { rect: r, radius, feather, border, border_color: c, fill } => {
                let d = crate::vfx::distort::round_rect_sdf(px, py, r[0], r[1], r[2], r[3], *radius);
                let mut p = o;
                if *border > 0.0 {
                    p = cover(p, *c, (0.5 - d).clamp(0.0, 1.0) - (0.5 - d - border).clamp(0.0, 1.0));
                }
                let a = if *feather > 0.0 { (-d / feather).clamp(0.0, 1.0) } else { (0.5 - d).clamp(0.0, 1.0) };
                p = p.map(|v| v * a);
                match fill {
                    Some(c) => over(p, [c[0], c[1], c[2], 1.0]),
                    None => p,
                }
            }
            Shade::Magnify { center: c, zoom, size, feather, opacity, square, mode } => {
                let (dx, dy) = (px - c[0], py - c[1]);
                let d = if *square { dx.abs().max(dy.abs()) } else { (dx * dx + dy * dy).sqrt() };
                let k = if *feather > 0.0 { ((size - d) / feather).clamp(0.0, 1.0) } else { (size - d + 0.5).clamp(0.0, 1.0) } * opacity;
                if k <= 0.0 {
                    return o;
                }
                let s = src.sample_bilinear(c[0] + dx / zoom, c[1] + dy / zoom);
                let m = blend_simple(*mode, Image::unpremul(o), Image::unpremul(s));
                mix(o, [m[0] * s[3], m[1] * s[3], m[2] * s[3], s[3]], k)
            }
            Shade::Twirl { center: c, angle, radius } => {
                let (dx, dy) = (px - c[0], py - c[1]);
                let d = (dx * dx + dy * dy).sqrt();
                if d >= *radius {
                    return o;
                }
                let k = 1.0 - d / radius;
                let (s, co) = (angle * k * k).sin_cos();
                src.sample_bilinear(c[0] + dx * co - dy * s, c[1] + dx * s + dy * co)
            }
            Shade::Wave { along: [ux, uy], height, width, phase } => {
                let turns = (px * ux + py * uy) / width - phase;
                let off = height * ((turns - turns.floor()) * std::f32::consts::TAU).sin();
                src.sample_bilinear(px - uy * off, py + ux * off)
            }
            Shade::Lens { center: c, curvature, norm } => {
                let (dx, dy) = ((px - c[0]) / norm, (py - c[1]) / norm);
                let s = 1.0 - curvature * (dx * dx + dy * dy);
                src.sample_bilinear(c[0] + (px - c[0]) * s, c[1] + (py - c[1]) * s)
            }
            Shade::Spherize { center: c, radius } => {
                let (dx, dy) = (px - c[0], py - c[1]);
                let n = (dx * dx + dy * dy).sqrt() / radius;
                if n >= 1.0 {
                    return o;
                }
                let k = 1.0 - 0.5 * (1.0 - n * n).sqrt();
                src.sample_bilinear(c[0] + dx * k, c[1] + dy * k)
            }
            Shade::Project(m) => {
                let (dx, dy, h) = (px - m.center[0], py - m.center[1], &m.h);
                let w = h[6] * dx + h[7] * dy + h[8];
                if w.abs() < 1e-9 || (m.front && w < 0.0) {
                    return [0.0; 4];
                }
                let (u, v) = ((h[0] * dx + h[1] * dy + h[2]) / w, (h[3] * dx + h[4] * dy + h[5]) / w);
                let inside = u >= -m.slack[0] && v >= -m.slack[1] && u <= src.w as f32 + m.slack[0] && v <= src.h as f32 + m.slack[1];
                if inside { src.sample_bilinear(u, v) } else { [0.0; 4] }
            }
            _ => o,
        }
    }

    /// The numbers of `look.wgsl`'s twin of [`px`](Self::px).
    pub fn pack(&self) -> Packed {
        let on = |b: bool| b as u32;
        match self {
            Shade::Keep => pack(1, &[], &[]),
            Shade::Blurred => pack(2, &[], &[]),
            Shade::Highlights { threshold, soft, sat, tint } => {
                pack(3, &[on(tint.is_some())], &[&[*threshold, threshold + soft.max(1e-3), *sat, 0.0], &tint.unwrap_or_default()])
            }
            Shade::Alpha { dx, dy, gain } => pack(4, &[on(*dx != 0.0 || *dy != 0.0)], &[&[*dx, *dy, *gain]]),
            Shade::Edges { threshold } => pack(5, &[], &[&[*threshold]]),
            Shade::AddLight { gain, sat, tint, screen, only } => {
                pack(6, &[on(tint.is_some()), on(*screen), on(*only)], &[gain, &[*sat], &tint.unwrap_or_default()])
            }
            Shade::AlphaGlow { bright, start, end, use_end, fade } => pack(7, &[on(*use_end), on(*fade)], &[start, &[*bright], end]),
            Shade::Under { color, only } => pack(8, &[on(*only)], &[color]),
            Shade::Unsharp { amount, threshold } => pack(9, &[], &[&[*amount, *threshold]]),
            Shade::Channels { mask } => pack(10, &[*mask], &[]),
            Shade::EdgeCore => pack(11, &[], &[]),
            Shade::EdgeLight { color, gain } => pack(12, &[], &[color, &[*gain]]),
            Shade::Mix { amount } => pack(13, &[], &[&[*amount]]),
            Shade::FourColor { points, colors, exponent, opacity } => pack(
                20,
                &[],
                &[&points[0], &points[1], &points[2], &points[3], &colors[0], &[*exponent], &colors[1], &[*opacity], &colors[2], &[0.0], &colors[3]],
            ),
            Shade::Ramp { start, v, colors, radial, opacity } => pack(21, &[on(*radial)], &[start, v, &colors[0], &[*opacity], &colors[1]]),
            Shade::Gradient { start, v, colors, shape, scatter, gamma, blend } => {
                pack(22, &[*shape], &[start, v, &colors[0], &colors[1], &[*scatter, *gamma, *blend]])
            }
            Shade::RgbSplit { offset, radial, blend } => pack(23, &[on(radial.is_some())], &[offset, &[*blend, 0.0], &radial.unwrap_or_default()]),
            Shade::Noise { amount, grain, colored, clip, frame } => {
                let z = frame.wrapping_mul(FRAME_HASH);
                pack(24, &[z as u32, (z >> 32) as u32, on(*colored), on(*clip)], &[&[*amount, *grain]])
            }
            Shade::Flat { color, blend } => pack(25, &[], &[color, &[*blend]]),
            Shade::Circle { center, radius, color, opacity } => pack(26, &[], &[color, &[*opacity], center, &[*radius]]),
            Shade::Grid { origin, size, border, color, opacity } => pack(27, &[], &[color, &[*opacity], origin, &[*size, *border]]),
            Shade::LumaKey { threshold, cutoff, invert } => pack(28, &[on(*invert)], &[&[*threshold, *cutoff]]),
            Shade::ColorKey { key, tolerance, softness } => {
                let k = filmcraft_color::rgb_to_ycbcr(key[0], key[1], key[2], filmcraft_color::Matrix::Bt709);
                pack(29, &[], &[&k, &[0.0, *tolerance, *softness]])
            }
            Shade::Bevel { thickness, light, intensity } => pack(30, &[], &[&[*thickness], light, &[*intensity]]),
            Shade::Emboss { d, contrast, blend } => pack(31, &[], &[d, &[*contrast, *blend]]),
            Shade::FindEdges { invert, blend } => pack(32, &[on(*invert)], &[&[*blend]]),
            Shade::Replicate { count } => pack(33, &[*count], &[&[(*count as f32 - 1.0) * 0.5 / *count as f32]]),
            Shade::Mosaic { block, count, softness } => pack(34, count, &[block, &[*softness]]),
            Shade::Wipe { d, lo, extent, completion, feather } => pack(35, &[], &[d, &[*lo, *extent, *completion, *feather]]),
            Shade::RoundRect { rect, radius, feather, border, border_color, fill } => {
                pack(36, &[on(fill.is_some())], &[rect, &[*radius, *feather, *border, 0.0], border_color, &[0.0], &fill.unwrap_or_default()])
            }
            Shade::Magnify { center, zoom, size, feather, opacity, square, mode } => {
                pack(37, &[on(*square), *mode], &[center, &[*zoom, *size, *feather, *opacity]])
            }
            Shade::Twirl { center, angle, radius } => pack(38, &[], &[center, &[*angle, *radius]]),
            Shade::Wave { along, height, width, phase } => pack(39, &[], &[along, &[*height, *width, *phase]]),
            Shade::Lens { center, curvature, norm } => pack(40, &[], &[center, &[*curvature, *norm]]),
            Shade::Spherize { center, radius } => pack(41, &[], &[center, &[*radius]]),
            Shade::Project(m) => pack(42, &[on(m.front)], &[&m.h, &[0.0; 3], &m.center, &m.slack]),
        }
    }

    /// Every number finite: what a NaN or an infinity does is left to the CPU.
    pub fn gpu_ok(&self) -> bool {
        self.pack().p.iter().all(|v| v.is_finite())
    }
}

/// Between two premultiplied pixels.
#[inline]
fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * t)
}

/// The colour `c` in place of the pixel's own, at `opacity`, within its alpha
/// (`crate::effects::fill_over`).
#[inline]
fn within(p: [f32; 4], c: [f32; 3], opacity: f32) -> [f32; 4] {
    let o = [0, 1, 2].map(|k| c[k] * p[3] * opacity + p[k] * (1.0 - opacity));
    [o[0], o[1], o[2], p[3]]
}

impl Look {
    /// `post` alone.
    pub fn shade(post: Shade) -> Look {
        Look { pre: Shade::Keep, blurs: Vec::new(), post }
    }

    pub fn gpu_ok(&self) -> bool {
        self.pre.gpu_ok() && self.post.gpu_ok() && self.blurs.iter().all(|(b, w)| w.is_finite() && b.x.s.is_finite() && b.y.s.is_finite())
    }

    /// The CPU reference.
    pub fn apply(&self, img: &mut Image) {
        let (w, h) = (img.w, img.h);
        if w == 0 || h == 0 || self.post == Shade::Keep {
            return;
        }
        let src = std::mem::replace(img, Image::new(0, 0));
        // (one at a time: a wide glow of a large frame holds a few pictures as it is)
        let light = self.blurs.iter().fold(None, |sum: Option<Image>, (b, weight)| {
            let part = b.of(&src, |s, x, y| self.pre.px(s, [0.0; 4], x, y));
            Some(match sum {
                None if *weight == 1.0 => part,
                None => Image { px: part.px.into_par_iter().map(|v| v * weight).collect(), ..part },
                Some(mut sum) => {
                    sum.px.par_iter_mut().zip(&part.px).for_each(|(a, v)| *a += v * weight);
                    sum
                }
            })
        });
        *img = put_together(&self.post, &src, light.as_ref());
    }
}

/// `post` of every pixel of `src` and `light` (none: nothing).
pub(crate) fn put_together(post: &Shade, src: &Image, light: Option<&Image>) -> Image {
    let mut out = Image::new(src.w, src.h);
    let w = src.w.max(1);
    out.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for (x, o) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *o = post.px(src, light.map_or([0.0; 4], |l| l.get(x, y)), x, y);
        }
    });
    out
}

// ------------------------------------------------------------------ the effects

/// Effects [`eval`] understands.
pub const EFFECTS: &[&str] = &[
    "alpha_glow",
    "basic_3d",
    "bevel_alpha",
    "camera_shake",
    "channel_blur",
    "circle",
    "color_key",
    "corner_pin",
    "drop_shadow",
    "echo_glow",
    "edge_glow",
    "emboss",
    "find_edges",
    "four_color_gradient",
    "gradient",
    "grid",
    "grow",
    "lens_distortion",
    "linear_wipe_legacy",
    "luma_key",
    "magnify",
    "magnify_legacy",
    "mosaic",
    "mosaic_legacy",
    "move",
    "noise",
    "noise_legacy",
    "ramp",
    "replicate",
    "rgb_split",
    "rotate_3d",
    "rounded_crop",
    "shrink",
    "spacer",
    "spherize",
    "spin",
    "strobe",
    "twirl",
    "twirl_legacy",
    "vr_blur",
    "vr_glow",
    "wave_warp",
    "wiggle",
    "wonder_glow",
];

const NOTHING: FxOp = FxOp::Chain(Vec::new());

fn shade(s: Shade) -> FxOp {
    FxOp::Look(Look::shade(s))
}

fn xy(v: Vec2) -> [f32; 2] {
    [v.x as f32, v.y as f32]
}

fn rgb(c: [f32; 4]) -> [f32; 3] {
    [c[0], c[1], c[2]]
}

/// `e` at `cx.t` on a `w`×`h` picture. None for effects that are not here, and for what an effect here
/// leaves to its older CPU code (a VR frame of two eyes, a picture shrunk to half its size or less).
pub(crate) fn eval(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Option<FxOp> {
    let img = Image { w, h, px: Vec::new() };
    let k = cx.px_scale;
    let (fw, fh) = (w as f32, h as f32);
    let clear = |sigma: f32| Blur::new(w, h, sigma, sigma, false);
    Some(match e.effect.as_str() {
        "vr_blur" | "vr_glow" if chv(e, "frame_layout") != 0 => return None,
        "vr_blur" | "vr_glow" => vr(e, cx, w, h)?,
        "wonder_glow" => {
            let r = fv(e, "radius", cx) * k * 0.5;
            let sat = fv(e, "saturation", cx) / 100.0;
            FxOp::Look(Look {
                pre: Shade::Highlights {
                    threshold: fv(e, "threshold", cx) / 100.0,
                    soft: 0.15,
                    sat,
                    tint: bv(e, "use_color").then(|| lin(cv(e, "color", cx)).map(|c| c * 1.5)),
                },
                blurs: vec![(clear(r * 0.25), 0.45), (clear(r), 0.35), (clear(r * 3.0), 0.2)],
                post: Shade::AddLight { gain: [fv(e, "intensity", cx) / 100.0 * 1.5; 3], sat: 1.0, tint: None, screen: chv(e, "mode") == 1, only: false },
            })
        }
        "echo_glow" => {
            let n = fv(e, "echoes", cx).clamp(1.0, 12.0) as i32;
            let (r, spread) = (fv(e, "radius", cx) * k * 0.5, fv(e, "spread", cx).max(1.0));
            let decay = 1.0 - fv(e, "decay", cx) / 100.0;
            let blurs: Vec<(Blur, f32)> = (0..n).map(|i| (clear(r * spread.powi(i)), decay.powi(i))).collect();
            let gain = fv(e, "intensity", cx) / 100.0 / blurs.iter().map(|b| b.1).sum::<f32>().max(1e-6) * 2.0;
            FxOp::Look(Look {
                pre: Shade::Highlights { threshold: fv(e, "threshold", cx) / 100.0, soft: 0.1, sat: 1.0, tint: None },
                blurs,
                post: Shade::AddLight { gain: [gain; 3], sat: 1.0, tint: Some(lin(cv(e, "color", cx)).map(|c| c * 1.5)), screen: false, only: false },
            })
        }
        "edge_glow" => {
            // the edges, widened into a line; its light and that of a halo around it; on the picture
            let width = fv(e, "width", cx) * k;
            let edges = Shade::Edges { threshold: fv(e, "threshold", cx) / 100.0 };
            let line = if width > 1.0 { Look { pre: edges, blurs: vec![(clear(width * 0.5), 1.0)], post: Shade::EdgeCore } } else { Look::shade(edges) };
            let light = Look {
                pre: Shade::Keep,
                blurs: vec![(clear(fv(e, "radius", cx) * k * 0.5), 1.0)],
                post: Shade::EdgeLight { color: lin(cv(e, "color", cx)), gain: fv(e, "intensity", cx) / 100.0 },
            };
            FxOp::Over(Box::new(Over {
                ops: vec![FxOp::Look(line), FxOp::Look(light)],
                post: Shade::AddLight { gain: [1.0; 3], sat: 1.0, tint: None, screen: false, only: bv(e, "only") },
            }))
        }
        "alpha_glow" => {
            let r = fv(e, "glow", cx) * k * 0.5;
            if r <= MIN_SIGMA {
                return Some(NOTHING);
            }
            FxOp::Look(Look {
                pre: Shade::Alpha { dx: 0.0, dy: 0.0, gain: 1.0 },
                blurs: vec![(clear(r), 1.0)],
                post: Shade::AlphaGlow {
                    bright: fv(e, "brightness", cx) / 255.0,
                    start: lin(cv(e, "start_color", cx)),
                    end: lin(cv(e, "end_color", cx)),
                    use_end: bv(e, "use_end"),
                    fade: bv(e, "fade_out"),
                },
            })
        }
        "drop_shadow" => {
            let dir = (f(e, "direction", cx) as f64).to_radians();
            let dist = f(e, "distance", cx) as f64 * k as f64;
            FxOp::Look(Look {
                pre: Shade::Alpha { dx: (dir.sin() * dist) as f32, dy: (-dir.cos() * dist) as f32, gain: f(e, "opacity", cx) / 100.0 },
                blurs: vec![(clear(f(e, "softness", cx) * k * 0.5), 1.0)],
                post: Shade::Under { color: dec(rgb(color(e, "color", cx))), only: b(e, "only") },
            })
        }
        "channel_blur" => {
            let dims = chv(e, "dimensions");
            let mut sigmas: Vec<(f32, u32)> = Vec::new();
            for (ch, id) in ["red", "green", "blue", "alpha"].iter().enumerate() {
                let s = fv(e, id, cx) * k * 0.5;
                match sigmas.iter_mut().find(|(t, _)| *t == s) {
                    Some((_, mask)) => *mask |= 1 << ch,
                    None => sigmas.push((s, 1 << ch)),
                }
            }
            let blur = |s: f32| Blur::new(w, h, if dims == 2 { 0.0 } else { s }, if dims == 1 { 0.0 } else { s }, bv(e, "repeat_edge"));
            let looks = sigmas.into_iter().map(|(s, mask)| (blur(s), mask)).filter(|(b, _)| !b.is_none());
            FxOp::Chain(looks.map(|(b, mask)| FxOp::Look(Look { pre: Shade::Keep, blurs: vec![(b, 1.0)], post: Shade::Channels { mask } })).collect())
        }
        "four_color_gradient" => {
            // a point left at its NaN default sits a quarter in from its corner of the frame
            let at = |id: &str, fx: f32, fy: f32| {
                let v = e.param(id).map(|p| p.vec2_at(cx.t)).unwrap_or(Vec2::new(f64::NAN, f64::NAN));
                let px = |v: f64, frac: f32, size: f32| if v.is_finite() { v as f32 * k } else { frac * size };
                [px(v.x, fx, fw), px(v.y, fy, fh)]
            };
            shade(Shade::FourColor {
                points: [at("p1", 0.25, 0.25), at("p2", 0.75, 0.25), at("p3", 0.25, 0.75), at("p4", 0.75, 0.75)],
                colors: ["c1", "c2", "c3", "c4"].map(|id| rgb(color(e, id, cx))),
                exponent: 1.0 + f(e, "blend", cx) / 100.0,
                opacity: f(e, "opacity", cx) / 100.0,
            })
        }
        "ramp" => {
            let (s, en) = (point(e, "start", cx, &img), point(e, "end", cx, &img));
            shade(Shade::Ramp {
                start: xy(s),
                v: xy(en - s),
                colors: [rgb(color(e, "start_color", cx)), rgb(color(e, "end_color", cx))],
                radial: choice(e, "shape") == 1,
                opacity: 1.0 - f(e, "blend", cx) / 100.0,
            })
        }
        "gradient" => {
            let (s, en) = (pv(e, "start", cx, &img), pv(e, "end", cx, &img));
            let mid = (fv(e, "midpoint", cx) / 100.0).clamp(0.01, 0.99);
            shade(Shade::Gradient {
                start: xy(s),
                v: xy(en - s),
                colors: [cv(e, "start_color", cx), cv(e, "end_color", cx)],
                shape: chv(e, "shape"),
                scatter: fv(e, "scatter", cx) / 100.0,
                gamma: (0.5f32).ln() / mid.ln(),
                blend: fv(e, "blend", cx) / 100.0,
            })
        }
        "rgb_split" => {
            let amt = fv(e, "amount", cx) * k;
            if amt.abs() < 1e-3 {
                return Some(NOTHING);
            }
            let (ang, c) = (fv(e, "angle", cx).to_radians(), pv(e, "center", cx, &img));
            let half_diagonal = ((w as f64).hypot(h as f64) / 2.0) as f32;
            shade(Shade::RgbSplit {
                offset: [ang.cos() * amt, ang.sin() * amt],
                radial: (chv(e, "mode") == 1).then_some([c.x as f32, c.y as f32, amt / half_diagonal]),
                blend: fv(e, "blend", cx) / 100.0,
            })
        }
        "noise" | "noise_legacy" => {
            let amount = fv(e, "amount", cx) / 100.0;
            if amount <= 0.0 {
                return Some(NOTHING);
            }
            shade(Shade::Noise {
                amount,
                grain: (fv(e, "grain_size", cx).max(1.0) * k).max(1.0),
                colored: bv(e, "color"),
                clip: bv(e, "clip"),
                frame: crate::effects::noise_frame_seed(cx),
            })
        }
        "strobe" => {
            let period = f(e, "period", cx).max(0.001) as f64;
            if (cx.seconds % period) >= f(e, "duration", cx) as f64 {
                return Some(NOTHING);
            }
            shade(Shade::Flat { color: dec(rgb(color(e, "color", cx))), blend: f(e, "blend", cx) / 100.0 })
        }
        "circle" => shade(Shade::Circle {
            center: xy(point(e, "center", cx, &img)),
            radius: f(e, "radius", cx) * k,
            color: dec(rgb(color(e, "color", cx))),
            opacity: f(e, "opacity", cx) / 100.0,
        }),
        "grid" => shade(Shade::Grid {
            origin: [fw / 2.0, fh / 2.0],
            size: (f(e, "size", cx) * k).max(1.0),
            border: f(e, "border", cx) * k,
            color: dec(rgb(color(e, "color", cx))),
            opacity: f(e, "opacity", cx) / 100.0,
        }),
        "luma_key" => shade(Shade::LumaKey { threshold: f(e, "threshold", cx) / 100.0, cutoff: f(e, "cutoff", cx) / 100.0, invert: b(e, "invert") }),
        "color_key" => shade(Shade::ColorKey {
            key: rgb(color(e, "color", cx)),
            tolerance: f(e, "tolerance", cx) / 255.0 * 0.6 + 0.01,
            softness: f(e, "feather", cx) / 50.0 * 0.2 + 0.01,
        }),
        "bevel_alpha" => {
            let ang = (f(e, "angle", cx) as f64).to_radians();
            shade(Shade::Bevel { thickness: f(e, "thickness", cx) * k, light: [ang.cos() as f32, -ang.sin() as f32], intensity: f(e, "intensity", cx) / 100.0 })
        }
        "emboss" => {
            let dir = (f(e, "direction", cx) as f64).to_radians();
            let relief = f(e, "relief", cx) * k.max(0.25);
            shade(Shade::Emboss {
                d: [dir.cos() as f32 * relief, -dir.sin() as f32 * relief],
                contrast: f(e, "contrast", cx) / 100.0,
                blend: f(e, "blend", cx) / 100.0,
            })
        }
        "find_edges" => shade(Shade::FindEdges { invert: b(e, "invert"), blend: f(e, "blend", cx) / 100.0 }),
        "replicate" => shade(Shade::Replicate { count: f(e, "count", cx).clamp(1.0, 16.0) as u32 }),
        "mosaic" | "mosaic_legacy" => {
            let block = |id: &str, len: f32| (len / fv(e, id, cx).max(1.0).floor()).max(1.0);
            let (bw, bh) = (block("horizontal", fw), block("vertical", fh));
            shade(Shade::Mosaic {
                block: [bw, bh],
                count: [((fw / bw).ceil() as u32).max(1), ((fh / bh).ceil() as u32).max(1)],
                softness: (fv(e, "softness", cx) / 100.0).clamp(0.0, 1.0),
            })
        }
        "linear_wipe_legacy" => {
            let completion = fv(e, "completion", cx) / 100.0;
            if completion <= 0.0 {
                return Some(NOTHING);
            }
            let ang = fv(e, "angle", cx).to_radians();
            let d = [ang.sin(), -ang.cos()];
            // extent of the frame along the wipe direction
            let corners = [(0.0, 0.0), (fw, 0.0), (0.0, fh), (fw, fh)].map(|(x, y)| x * d[0] + y * d[1]);
            let (lo, hi) = (corners.iter().copied().fold(f32::INFINITY, f32::min), corners.iter().copied().fold(f32::NEG_INFINITY, f32::max));
            let extent = (hi - lo).max(1.0);
            shade(Shade::Wipe { d, lo, extent, completion, feather: fv(e, "feather", cx) * k / extent })
        }
        "rounded_crop" => {
            let side = |id: &str, len: f32| fv(e, id, cx) / 100.0 * len;
            let (l, t, r, bt) = (side("left", fw), side("top", fh), fw - side("right", fw), fh - side("bottom", fh));
            shade(Shade::RoundRect {
                rect: [l, t, r, bt],
                radius: (fv(e, "radius", cx) * k).min(((r - l).min(bt - t) / 2.0).max(0.0)),
                feather: fv(e, "feather", cx) * k,
                border: fv(e, "border", cx) * k,
                border_color: lin(cv(e, "border_color", cx)),
                fill: None,
            })
        }
        "magnify" | "magnify_legacy" => shade(Shade::Magnify {
            center: xy(pv(e, "center", cx, &img)),
            zoom: (fv(e, "magnification", cx) / 100.0).max(0.01),
            size: fv(e, "size", cx) * k,
            feather: fv(e, "feather", cx) * k,
            opacity: fv(e, "opacity", cx) / 100.0,
            square: chv(e, "shape") == 1,
            mode: chv(e, "mode"),
        }),
        "twirl" | "twirl_legacy" => shade(Shade::Twirl {
            center: xy(point(e, "center", cx, &img)),
            angle: f(e, "angle", cx).to_radians(),
            radius: f(e, "radius", cx) / 100.0 * fw.min(fh),
        }),
        "wave_warp" => {
            let dir = (f(e, "direction", cx) as f64).to_radians();
            shade(Shade::Wave {
                along: [dir.sin() as f32, -dir.cos() as f32],
                height: f(e, "height", cx) * k,
                width: (f(e, "width", cx) * k).max(1.0),
                phase: (cx.seconds * f(e, "speed", cx) as f64).rem_euclid(1.0) as f32,
            })
        }
        "lens_distortion" => shade(Shade::Lens {
            center: [fw / 2.0 * (1.0 + f(e, "h_decentering", cx) / 100.0), fh / 2.0 * (1.0 + f(e, "v_decentering", cx) / 100.0)],
            curvature: f(e, "curvature", cx) / 100.0,
            norm: (fw / 2.0).hypot(fh / 2.0),
        }),
        "spherize" => {
            let radius = fv(e, "radius", cx) * k;
            if radius < 0.5 {
                return Some(NOTHING);
            }
            shade(Shade::Spherize { center: xy(pv(e, "center", cx, &img)), radius })
        }
        "corner_pin" | "basic_3d" | "rotate_3d" => crate::vfx::distort::projection(e, cx, w, h).map_or(NOTHING, |p| shade(Shade::Project(p))),
        _ => return crate::vfx::distort::placement(e, cx, w, h),
    })
}

/// VR Blur and VR Glow on one eye's `w`×`h` picture. None for other effects.
pub(crate) fn vr(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Option<FxOp> {
    let blur = |id: &str| Blur::sphere(w, h, fv(e, id, cx) * cx.px_scale * 0.5);
    Some(FxOp::Look(match e.effect.as_str() {
        "vr_blur" => {
            let b = blur("blurriness");
            if b.is_none() {
                return Some(NOTHING);
            }
            Look { pre: Shade::Keep, blurs: vec![(b, 1.0)], post: Shade::Blurred }
        }
        "vr_glow" => Look {
            pre: Shade::Highlights { threshold: fv(e, "threshold", cx) / 100.0, soft: 0.1, sat: 1.0, tint: None },
            blurs: vec![(blur("radius"), 1.0)],
            post: Shade::AddLight {
                gain: [fv(e, "brightness", cx); 3],
                sat: fv(e, "saturation", cx),
                tint: bv(e, "use_tint").then(|| lin(cv(e, "tint", cx))),
                screen: false,
                only: false,
            },
        },
        _ => return None,
    }))
}

/// Operations run on a copy of the picture, put together with it by `post` (the result in the place of a
/// blur).
#[derive(Clone, Debug, PartialEq)]
pub struct Over {
    pub ops: Vec<FxOp>,
    pub post: Shade,
}

impl Over {
    pub fn gpu_ok(&self) -> bool {
        self.post.gpu_ok() && self.ops.iter().all(FxOp::gpu_ok)
    }

    /// The CPU reference.
    pub fn apply(&self, img: &mut Image) {
        let mut top = img.clone();
        for op in &self.ops {
            op.apply(&mut top);
        }
        if (top.w, top.h) == (img.w, img.h) {
            *img = put_together(&self.post, img, Some(&top));
        }
    }
}
