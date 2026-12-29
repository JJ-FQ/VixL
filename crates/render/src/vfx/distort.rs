//! Distort and Transform effects (geometry).

use filmcraft_project::EffectInstance;
use rayon::prelude::*;

use crate::gpufx::FxOp;
use crate::look::{Look, Project, Shade};

use super::{Affine, FxCtx, Image, Tick, Vec2, affine_warp, bv, chv, clip_progress, cv, ease, fbm, fv, lin, noise1, offv, place, pv, smoothstep};
use crate::effects::warp;

/// 3×3 projective matrix, row-major, mapping (x, y, 1).
pub(crate) type H3 = [f64; 9];

/// Heckbert's square-to-quad: maps the unit square's (0,0),(1,0),(1,1),(0,1) to `q`'s points.
pub(crate) fn square_to_quad(q: [Vec2; 4]) -> H3 {
    let [p0, p1, p2, p3] = q;
    let sx = p0.x - p1.x + p2.x - p3.x;
    let sy = p0.y - p1.y + p2.y - p3.y;
    if sx.abs() < 1e-12 && sy.abs() < 1e-12 {
        return [p1.x - p0.x, p2.x - p1.x, p0.x, p1.y - p0.y, p2.y - p1.y, p0.y, 0.0, 0.0, 1.0];
    }
    let (dx1, dx2, dy1, dy2) = (p1.x - p2.x, p3.x - p2.x, p1.y - p2.y, p3.y - p2.y);
    let det = dx1 * dy2 - dx2 * dy1;
    let g = (sx * dy2 - dx2 * sy) / det;
    let h = (dx1 * sy - sx * dy1) / det;
    [p1.x - p0.x + g * p1.x, p3.x - p0.x + h * p3.x, p0.x, p1.y - p0.y + g * p1.y, p3.y - p0.y + h * p3.y, p0.y, g, h, 1.0]
}

pub(crate) fn h_inverse(m: &H3) -> Option<H3> {
    let [a, b, c, d, e, f, g, h, i] = *m;
    let co =
        [e * i - f * h, -(d * i - f * g), d * h - e * g, -(b * i - c * h), a * i - c * g, -(a * h - b * g), b * f - c * e, -(a * f - c * d), a * e - b * d];
    let det = a * co[0] + b * co[1] + c * co[2];
    if det.abs() < 1e-18 {
        return None;
    }
    Some([co[0] / det, co[3] / det, co[6] / det, co[1] / det, co[4] / det, co[7] / det, co[2] / det, co[5] / det, co[8] / det])
}

#[cfg(test)]
pub(crate) fn h_apply(m: &H3, x: f64, y: f64) -> Option<(f64, f64)> {
    let w = m[6] * x + m[7] * y + m[8];
    if w.abs() < 1e-12 {
        return None;
    }
    Some(((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w))
}

/// VixL: Corner Pin, Basic 3D and 3D Rotate on a `w`×`h` picture as one projective map. None where they
/// change nothing.
pub(crate) fn projection(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Option<Project> {
    let img = Image { w, h, px: Vec::new() };
    let (fw, fh) = (w as f64, h as f64);
    let center = (fw / 2.0, fh / 2.0);
    let (m, slack, front) = match e.effect.as_str() {
        // the layer's corners moved to four points
        "corner_pin" => {
            let q = [pv(e, "upper_left", cx, &img), pv(e, "upper_right", cx, &img), pv(e, "lower_right", cx, &img), pv(e, "lower_left", cx, &img)];
            let ident = [Vec2::new(0.0, 0.0), Vec2::new(fw, 0.0), Vec2::new(fw, fh), Vec2::new(0.0, fh)];
            if q.iter().zip(&ident).all(|(a, b)| (*a - *b).length() < 1e-6) {
                return None;
            }
            let i = h_inverse(&square_to_quad(q))?;
            let around = |r: usize| i[r] * center.0 + i[r + 1] * center.1 + i[r + 2];
            let m = [i[0] * fw, i[1] * fw, around(0) * fw, i[3] * fh, i[4] * fh, around(3) * fh, i[6], i[7], around(6)];
            (m, [fw * 1e-3, fh * 1e-3], false)
        }
        // turned about its vertical axis, then its horizontal one, at a distance
        "basic_3d" => {
            let (ss, cs) = (fv(e, "swivel", cx) as f64).to_radians().sin_cos();
            let (st, ct) = (fv(e, "tilt", cx) as f64).to_radians().sin_cos();
            let focal = fw.max(fh) * 1.2;
            // authored in full-resolution pixels; the focal length follows the working image (#1920)
            let far = focal + fv(e, "distance", cx) as f64 * cx.px_scale as f64 * 10.0;
            (plane([cs, 0.0, -ss], [ss * st, ct, cs * st], [ss * ct, -st, cs * ct], focal, far, center), [2.0; 2], true)
        }
        // turned about its centre (X, then Y, then Z) with perspective
        _ => {
            let turn = |id: &str| (fv(e, id, cx) as f64).to_radians();
            let (ax, ay, az) = (turn("rot_x"), turn("rot_y"), turn("rot_z"));
            let z = fv(e, "z", cx) as f64 * cx.px_scale as f64;
            if ax.abs() < 1e-9 && ay.abs() < 1e-9 && az.abs() < 1e-9 && z.abs() < 1e-9 {
                return None;
            }
            let persp = fv(e, "perspective", cx).clamp(0.0, 100.0) as f64;
            let focal = if persp <= 0.0 { 1e7 } else { fw.max(fh) * (0.6 + (100.0 - persp) / 100.0 * 4.0) };
            let ((sx, cxr), (sy, cy), (sz, cz)) = (ax.sin_cos(), ay.sin_cos(), az.sin_cos());
            // the columns of R = Rz · Ry · Rx (screen y down; positive Z is clockwise like Rotation)
            let u = [cz * cy, sz * cy, -sy];
            let v = [cz * sy * sx - sz * cxr, sz * sy * sx + cz * cxr, cy * sx];
            let n = [cz * sy * cxr + sz * sx, sz * sy * cxr - cz * sx, cy * cxr];
            if bv(e, "hide_back") && n[2] < 0.0 {
                return Some(Project { h: [0.0; 9], center: [0.0; 2], slack: [0.0; 2], front: true });
            }
            (plane(u, v, n, focal, focal + z, center), [2.0; 2], true)
        }
    };
    // (any multiple of the map is the same one: keep its divisor near 1)
    let size = (m[6].abs() * center.0 + m[7].abs() * center.1 + m[8].abs()).max(1e-300);
    Some(Project { h: m.map(|v| (v / size) as f32), center: [center.0 as f32, center.1 as f32], slack: slack.map(|v| v as f32), front })
}

/// The map of a picture lying in the plane through (0, 0, `far`) with the axes `u`, `v` and the normal
/// `n`, as seen from the origin at `focal` pixels: from pixels relative to `center` to source pixels,
/// its divisor positive in front of the eye.
fn plane(u: [f64; 3], v: [f64; 3], n: [f64; 3], focal: f64, far: f64, center: (f64, f64)) -> H3 {
    // a ray d = (x, y, focal) meets the plane at d · t, t = n·c / n·d, c = (0, 0, far)
    let nc = n[2] * far;
    let s = if nc < 0.0 { -1.0 } else { 1.0 };
    let den = [n[0], n[1], n[2] * focal].map(|k| k * s);
    let row = |a: [f64; 3], mid: f64| {
        let d = [a[0], a[1], a[2] * focal];
        [0, 1, 2].map(|i| s * nc * d[i] + (mid - a[2] * far) * den[i])
    };
    let (a, b) = (row(u, center.0), row(v, center.1));
    [a[0], a[1], a[2], b[0], b[1], b[2], den[0], den[1], den[2]]
}

/// VixL: where the effects that only move, turn or scale the whole picture (Transform, Move, Spin,
/// Wiggle, Grow, Shrink, Camera Shake) put a `w`×`h` one, and at what opacity: at each of the moments
/// that their motion blur mixes, or once. None for other effects.
pub(crate) fn moves(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Option<Vec<(Affine, f32)>> {
    let img = Image { w, h, px: Vec::new() };
    let mid = Vec2::new(w as f64 / 2.0, h as f64 / 2.0);
    let maps = match e.effect.as_str() {
        "transform" => return Some(transform_samples(e, cx, w, h)),
        "grow" | "shrink" => {
            let p = ease(chv(e, "easing"), clip_progress(cx));
            let (a, b) = (fv(e, "from", cx) as f64, fv(e, "to", cx) as f64);
            vec![place(pv(e, "center", cx, &img), Vec2::ZERO, ((a + (b - a) * p) / 100.0).max(1e-4), 0.0)]
        }
        "spin" => {
            let p = ease(chv(e, "easing"), clip_progress(cx));
            vec![place(pv(e, "center", cx, &img), Vec2::ZERO, (fv(e, "scale", cx) as f64 / 100.0).max(1e-4), fv(e, "amount", cx) as f64 * p)]
        }
        "wiggle" => {
            let t = cx.seconds * fv(e, "frequency", cx) as f64;
            let seed = fv(e, "seed", cx).max(0.0) as u64;
            let amt = (fv(e, "amount", cx) * cx.px_scale) as f64;
            let dims = chv(e, "dimensions");
            let ox = if dims == 2 { 0.0 } else { noise1(t, 0, seed) as f64 * amt * 1.6 };
            let oy = if dims == 1 { 0.0 } else { noise1(t, 1, seed) as f64 * amt * 1.6 };
            let rot = noise1(t, 2, seed) as f64 * fv(e, "rotation", cx) as f64 * 1.6;
            let sc = 1.0 + noise1(t, 3, seed) as f64 * fv(e, "scale", cx) as f64 / 100.0 * 1.6;
            vec![place(mid, Vec2::new(ox, oy), sc.max(1e-3), rot)]
        }
        // the layer slides from Offset From to Offset To across the clip
        "move" => {
            let (p, kind) = (clip_progress(cx), chv(e, "easing"));
            let (a, b) = (offv(e, "from", cx), offv(e, "to", cx));
            let blur = fv(e, "motion_blur", cx) as f64 / 100.0;
            let span = if cx.clip_seconds > 1e-9 { 1.0 / (cx.frame_rate * cx.clip_seconds).max(1.0) } else { 0.0 };
            let at = |k: f64| place(mid, a + (b - a) * ease(kind, p + k * blur * span), 1.0, 0.0);
            motion(blur > 0.0 && span > 0.0, at)
        }
        // layered smooth noise on position, rotation and zoom
        "camera_shake" => {
            let freq = fv(e, "frequency", cx) as f64;
            let seed = fv(e, "seed", cx).max(0.0) as u64;
            let amt = (fv(e, "amount", cx) * cx.px_scale) as f64;
            let rot = fv(e, "rotation", cx) as f64;
            let zoom = fv(e, "zoom", cx) as f64 / 100.0;
            let octaves = fv(e, "complexity", cx).clamp(1.0, 6.0) as usize;
            let blur = fv(e, "motion_blur", cx) as f64 / 100.0;
            let fps = cx.frame_rate.max(1.0);
            let shake = |t: f64, ch: u64| -> f64 {
                let (mut s, mut a, mut f, mut norm) = (0.0, 1.0, 1.0, 0.0);
                for o in 0..octaves {
                    s += noise1(t * freq * f, ch * 10 + o as u64, seed) as f64 * a;
                    norm += a;
                    a *= 0.5;
                    f *= 2.0;
                }
                s / norm * 1.6
            };
            let at = |k: f64| {
                let t = cx.seconds + k * blur / fps;
                // zoom in a little with the shake so edges stay covered
                let s = 1.0 + zoom * (0.5 + 0.5 * shake(t, 3));
                place(mid, Vec2::new(shake(t, 0) * amt, shake(t, 1) * amt), s, shake(t, 2) * rot)
            };
            motion(blur > 0.0, at)
        }
        _ => return None,
    };
    Some(maps.into_iter().map(|m| (m, 1.0)).collect())
}

/// VixL: the effects that only place the whole picture ([`moves`], and Spacer) on a `w`×`h` canvas, as
/// one operation. None for other effects.
pub(crate) fn placement(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Option<FxOp> {
    if let Some(samples) = moves(e, cx, w, h) {
        let still = samples.iter().all(|(m, op)| m.is_identity() && *op >= 1.0);
        return Some(if still { FxOp::Chain(Vec::new()) } else { FxOp::place(&samples, (w, h), (w, h)) });
    }
    match e.effect.as_str() {
        // the layer inside margins (scaled to fit), with rounded corners and an optional background fill
        "spacer" => {
            let k = cx.px_scale as f64;
            let l = fv(e, "left", cx) as f64 * k;
            let side = |id: &str| if bv(e, "uniform") { l } else { fv(e, id, cx) as f64 * k };
            let (t, r, b) = (side("top"), side("right"), side("bottom"));
            let (fw, fh) = (w as f64, h as f64);
            let (bw, bh) = ((fw - l - r).max(1.0), (fh - t - b).max(1.0));
            let s = (bw / fw).min(bh / fh);
            let (dw, dh) = (fw * s, fh * s);
            let (x0, y0) = (l + (bw - dw) / 2.0, t + (bh - dh) / 2.0);
            let m = Affine::translate(x0, y0).then_apply(&Affine::scale(s, s));
            let mut ops = vec![FxOp::place(&[(m, 1.0)], (w, h), (w, h))];
            let radius = (fv(e, "radius", cx) as f64 * k).min(dw.min(dh) / 2.0) as f32;
            let fill = bv(e, "fill").then(|| lin(cv(e, "color", cx)));
            if radius > 0.0 || fill.is_some() {
                // (no rounded corners: nothing is cut)
                let rect = if radius > 0.0 { [x0, y0, x0 + dw, y0 + dh].map(|v| v as f32) } else { [-1e6, -1e6, 1e6, 1e6] };
                let round = Shade::RoundRect { rect, radius: radius.max(0.0), feather: 0.0, border: 0.0, border_color: [0.0; 3], fill };
                ops.push(FxOp::Look(Look::shade(round)));
            }
            Some(FxOp::Chain(ops))
        }
        _ => None,
    }
}

/// The map at each of five moments across the shutter (or at its middle alone).
fn motion(blurred: bool, at: impl Fn(f64) -> Affine) -> Vec<Affine> {
    if blurred { (0..5).map(|i| at(i as f64 / 4.0 - 0.5)).collect() } else { vec![at(0.0)] }
}

/// Turbulent Displace: fractal-noise displacement (turbulent, bulge, twist, directional), with
/// evolution, cycling and edge pinning.
pub fn turbulent_displace(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let kind = chv(e, "displacement");
    let amount = fv(e, "amount", cx) * cx.px_scale;
    if amount.abs() < 1e-4 {
        return;
    }
    let size = (fv(e, "size", cx) * cx.px_scale).max(0.5);
    let off = pv(e, "offset", cx, img);
    let (ox, oy) = (((off.x - img.w as f64 / 2.0) / size as f64) as f32, ((off.y - img.h as f64 / 2.0) / size as f64) as f32);
    let mut cplx = fv(e, "complexity", cx).clamp(1.0, 10.0);
    if (3..=5).contains(&kind) {
        cplx = (cplx * 0.5).max(1.0);
    }
    let seed = fv(e, "seed", cx).max(0.0) as u64;
    let evo = fv(e, "evolution", cx) / 360.0;
    let (ex, ey, ez) = if bv(e, "cycle") {
        let revs = fv(e, "cycle_revs", cx).max(1.0);
        let th = (evo.rem_euclid(revs) / revs) * std::f32::consts::TAU;
        (th.cos() * 0.8, th.sin() * 0.8, 0.0)
    } else {
        (0.0, 0.0, evo)
    };
    let pin = chv(e, "pinning");
    let (w, h) = (img.w as f32, img.h as f32);
    let n = |x: f32, y: f32, ch: f32| fbm(x + ex + ch * 31.7, y + ey, ez + ch * 3.1, cplx, seed);
    warp(img, |x, y| {
        let (u, v) = (x as f32 / size + ox, y as f32 / size + oy);
        let (dx, dy) = match kind {
            0 | 3 => (n(u, v, 0.0), n(u, v, 1.0)),
            1 | 4 | 2 | 5 => {
                let eps = 0.05;
                let gx = (n(u + eps, v, 0.0) - n(u - eps, v, 0.0)) / (2.0 * eps);
                let gy = (n(u, v + eps, 0.0) - n(u, v - eps, 0.0)) / (2.0 * eps);
                if kind == 1 || kind == 4 { (gx * 0.3, gy * 0.3) } else { (-gy * 0.3, gx * 0.3) }
            }
            6 => (0.0, n(u, v, 0.0)),
            7 => (n(u, v, 0.0), 0.0),
            _ => {
                let q = n(u, v, 0.0);
                (q, q)
            }
        };
        let (px, py) = (x as f32, y as f32);
        let edge = |d: f32, len: f32| smoothstep(1.0, (len * 0.1).max(2.0), d);
        let (kx, ky) = match pin {
            1 => {
                let k = edge(px.min(w - px), w).min(edge(py.min(h - py), h));
                (k, k)
            }
            2 => {
                let k = edge(px.min(w - px), w);
                (k, k)
            }
            3 => {
                let k = edge(py.min(h - py), h);
                (k, k)
            }
            _ => (1.0, 1.0),
        };
        (x - (dx * amount * kx) as f64, y - (dy * amount * ky) as f64)
    });
}

/// VixL: Transform's placement of a `w`×`h` picture (the map and its Opacity) at each time sample
/// of its motion blur: seven spread over its own shutter angle (one sequence frame at 360°), or
/// one without it. One too when nothing it animates changes within the shutter: the seven would
/// be the same picture, so a still Transform costs one placement (and stays on the GPU).
pub(crate) fn transform_samples(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Vec<(Affine, f32)> {
    let fps = cx.frame_rate.max(1.0);
    let angle = fv(e, "shutter_angle", cx);
    let n = if bv(e, "shutter_override") && angle > 0.5 { 7 } else { 1 };
    let span = (angle as f64 / 360.0) / fps;
    let probe = Image { w, h, px: Vec::new() };
    let at = |k: f64| {
        let cx2 = FxCtx { t: cx.t + Tick::from_seconds_f64(k * span), seconds: cx.seconds + k * span, ..*cx };
        let anchor = crate::effects::point(e, "anchor", &cx2, &probe);
        let pos = crate::effects::point(e, "position", &cx2, &probe);
        let sh = crate::effects::f(e, "scale_height", &cx2) as f64 / 100.0;
        let sw = if crate::effects::b(e, "uniform_scale") { sh } else { crate::effects::f(e, "scale_width", &cx2) as f64 / 100.0 };
        let rot = crate::effects::f(e, "rotation", &cx2) as f64;
        let skew = (crate::effects::f(e, "skew", &cx2) as f64).to_radians().tan();
        let skew_axis = crate::effects::f(e, "skew_axis", &cx2) as f64;
        let op = crate::effects::f(e, "opacity", &cx2) / 100.0;
        let sk =
            Affine::rotate_deg(skew_axis).then_apply(&Affine { a: 1.0, b: 0.0, c: skew, d: 1.0, e: 0.0, f: 0.0 }).then_apply(&Affine::rotate_deg(-skew_axis));
        let m = Affine::translate(pos.x, pos.y)
            .then_apply(&Affine::rotate_deg(rot))
            .then_apply(&sk)
            .then_apply(&Affine::scale(sw, sh))
            .then_apply(&Affine::translate(-anchor.x, -anchor.y));
        (m, op)
    };
    if n == 1 {
        return vec![at(0.0)];
    }
    let v: Vec<(Affine, f32)> = (0..n).map(|i| at(i as f64 / (n - 1) as f64 - 0.5)).collect();
    if v.iter().all(|s| *s == v[0]) {
        return vec![v[n / 2]];
    }
    v
}

/// Signed distance from (px, py) to a rounded rectangle (negative inside).
#[inline]
pub(crate) fn round_rect_sdf(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
    let (qx, qy) = ((px - cx).abs() - hx, (py - cy).abs() - hy);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    outside + qx.max(qy).min(0.0) - r
}

/// Clone: the layer repeated in a grid of tiles (optionally mirrored alternately).
pub fn clone_fx(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let cols = fv(e, "columns", cx).clamp(1.0, 16.0) as usize;
    let rows = fv(e, "rows", cx).clamp(1.0, 16.0) as usize;
    if cols == 1 && rows == 1 {
        return;
    }
    let gap = (fv(e, "gap", cx) * cx.px_scale) as f64;
    let mirror = bv(e, "mirror");
    let (w, h) = (img.w as f64, img.h as f64);
    let tw = ((w - gap * (cols - 1) as f64) / cols as f64).max(1.0);
    let th = ((h - gap * (rows - 1) as f64) / rows as f64).max(1.0);
    let s = (tw / w).min(th / h);
    let src = img.clone();
    let wi = img.w;
    img.px.par_chunks_mut(wi * 4).enumerate().for_each(|(y, row)| {
        for x in 0..wi {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            let (ci, ri) = ((px / (tw + gap)).floor() as usize, (py / (th + gap)).floor() as usize);
            let (ci, ri) = (ci.min(cols - 1), ri.min(rows - 1));
            let (ox, oy) = (ci as f64 * (tw + gap) + (tw - w * s) / 2.0, ri as f64 * (th + gap) + (th - h * s) / 2.0);
            let mut u = (px - ox) / s;
            let v = (py - oy) / s;
            if mirror && (ci + ri) % 2 == 1 {
                u = w - u;
            }
            let p = if u < 0.0 || v < 0.0 || u > w || v > h { [0.0; 4] } else { src.sample_bilinear(u as f32, v as f32) };
            row[x * 4..x * 4 + 4].copy_from_slice(&p);
        }
    });
}

/// Auto Align: moves the layer's visible content (alpha bounding box) to the chosen frame edge
/// or centre.
pub fn auto_align(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let (hz, vt) = (chv(e, "horizontal"), chv(e, "vertical"));
    if hz == 0 && vt == 0 {
        return;
    }
    let w = img.w;
    let bounds = img
        .px
        .par_chunks(w * 4)
        .enumerate()
        .filter_map(|(y, row)| {
            let xs: Vec<usize> = (0..w).filter(|&x| row[x * 4 + 3] > 0.01).collect();
            Some((xs.first().copied()?, xs.last().copied()?, y))
        })
        .fold(|| (usize::MAX, 0usize, usize::MAX, 0usize), |a, (x0, x1, y)| (a.0.min(x0), a.1.max(x1), a.2.min(y), a.3.max(y)))
        .reduce(|| (usize::MAX, 0usize, usize::MAX, 0usize), |a, b| (a.0.min(b.0), a.1.max(b.1), a.2.min(b.2), a.3.max(b.3)));
    if bounds.0 == usize::MAX {
        return;
    }
    let (x0, x1, y0, y1) = (bounds.0 as f64, bounds.1 as f64 + 1.0, bounds.2 as f64, bounds.3 as f64 + 1.0);
    let (mx, my) = ((fv(e, "margin_x", cx) * cx.px_scale) as f64, (fv(e, "margin_y", cx) * cx.px_scale) as f64);
    let (fw, fh) = (img.w as f64, img.h as f64);
    let dx = match hz {
        1 => mx - x0,
        2 => (fw - (x1 - x0)) / 2.0 - x0,
        3 => fw - mx - x1,
        _ => 0.0,
    };
    let dy = match vt {
        1 => my - y0,
        2 => (fh - (y1 - y0)) / 2.0 - y0,
        3 => fh - my - y1,
        _ => 0.0,
    };
    affine_warp(img, &Affine::translate(dx.round(), dy.round()));
}
