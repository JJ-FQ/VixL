//! VixL: the Gaussian blur behind Gaussian Blur, the glows and the shadows, made so that a wide one
//! costs less than a narrow one, on the CPU and on a graphics card.
//!
//! It replaced six box passes over every pixel of the picture. A blur of sigma 20 pixels leaves
//! nothing finer than a few pixels to see, so it runs on a smaller picture:
//!
//! 1. *Down*: the mean of each block of `n`×`n` pixels, a cell ([`Axis::n`], a power of two, 1 for a
//!    sigma below 5 pixels). What is to be blurred can be made from the source on the way (`pre`: the
//!    highlights of a glow, the alpha of a shadow), which saves a pass over the picture.
//! 2. *Line*: one pass per axis over the cells with a quadratic B-spline kernel, the shape three box
//!    passes tend to, of a width that varies smoothly (so a keyframed radius grows smoothly).
//! 3. *Up*: cubic B-spline interpolation of the cells at each pixel.
//!
//! The variances of the three add up to sigma². Against three box passes the result differs by under
//! one percent of full scale where those are good, as much as they differ from a true Gaussian.
//!
//! Past the frame's edge the picture is transparent, repeats its last pixel or wraps around
//! ([`Edge`]). `crate::gpufx` hands the same [`Blur`] to the GPU (`filmcraft_gpu`'s `look.wgsl`), which
//! runs the same three steps.

use rayon::prelude::*;

use crate::image::Image;

/// Sigma below which a blur leaves the picture as it is.
pub const MIN_SIGMA: f32 = 0.3;
/// Fewest cells a sigma spans.
const CELLS_PER_SIGMA: f32 = 2.5;
/// Largest cell.
pub const MAX_CELL: u32 = 64;
/// Cells kept on each side past the frame when cells are larger than a pixel: what the interpolation
/// of the frame's outermost pixels reaches.
pub const PAD: u32 = 2;

/// What lies past the frame's edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// Nothing: transparent.
    Clear,
    /// The outermost pixel, again and again.
    Repeat,
    /// The other side of the picture (a full turn).
    Wrap,
}

/// The blur along one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Axis {
    /// Pixels per cell.
    pub n: u32,
    /// Sigma of the line pass, in cells (0: none).
    pub s: f32,
}

/// Sigma in cells of the line pass that makes a blur of `sigma` pixels with `n` pixels per cell: what
/// the block mean and the interpolation blur is taken off.
fn cell_sigma(sigma: f64, n: u32) -> f32 {
    if n <= 1 {
        return sigma as f32;
    }
    let n = n as f64;
    ((sigma * sigma - (n * n - 1.0) / 12.0) / (n * n) - 1.0 / 3.0).max(0.0).sqrt() as f32
}

/// Cells a line pass of sigma `s` reaches to each side.
#[inline]
pub(crate) fn reach(s: f32) -> usize {
    ((3.0 * s).ceil() as usize).saturating_sub(1)
}

/// Weight of a cell `k` cells away in a line pass of sigma `s` (not normalised).
#[inline]
fn weight(k: usize, s: f32) -> f32 {
    let t = k as f32 / (2.0 * s);
    if t < 0.5 {
        0.75 - t * t
    } else if t < 1.5 {
        0.5 * (1.5 - t) * (1.5 - t)
    } else {
        0.0
    }
}

/// Weights of the cells -1, 0, 1 and 2 away from the one at the fraction `f` before a pixel.
#[inline]
fn spline(f: f32) -> [f32; 4] {
    let g = 1.0 - f;
    [g * g * g / 6.0, (3.0 * f * f * f - 6.0 * f * f + 4.0) / 6.0, (-3.0 * f * f * f + 3.0 * f * f + 3.0 * f + 1.0) / 6.0, f * f * f / 6.0]
}

impl Axis {
    pub const NONE: Axis = Axis { n: 1, s: 0.0 };

    fn new(sigma: f32, len: usize, wrap: bool) -> Axis {
        if !(sigma.is_finite() && sigma > MIN_SIGMA) {
            return Axis::NONE;
        }
        // past twice the picture every sigma gives the same flat result
        let sigma = sigma.min(len.max(8) as f32 * 2.0);
        let mut n = 1;
        while n < MAX_CELL && sigma / (2 * n) as f32 >= CELLS_PER_SIGMA && (!wrap || len.is_multiple_of(2 * n as usize)) {
            n *= 2;
        }
        Axis { n, s: cell_sigma(sigma as f64, n) }
    }

    /// Cells kept past each end.
    pub fn pad(&self) -> u32 {
        if self.n > 1 { PAD } else { 0 }
    }

    /// Cells over `len` pixels, those past the ends included.
    pub fn cells(&self, len: u32) -> u32 {
        if self.n > 1 { len.div_ceil(self.n) + 2 * PAD } else { len }
    }
}

/// A blur of a picture of one size.
#[derive(Clone, Debug, PartialEq)]
pub struct Blur {
    pub x: Axis,
    pub y: Axis,
    pub edge_x: Edge,
    pub edge_y: Edge,
    /// The sigma along x of each row of cells (those past the ends included) when they differ (a
    /// sphere unrolled); empty: [`Axis::s`] for all.
    pub rows: Vec<f32>,
}

impl Blur {
    /// A blur of `sigma_x` and `sigma_y` pixels for a `w`×`h` picture ([`MIN_SIGMA`] and below, or not a
    /// finite number: that axis is left alone).
    pub fn new(w: usize, h: usize, sigma_x: f32, sigma_y: f32, repeat: bool) -> Blur {
        let edge = if repeat { Edge::Repeat } else { Edge::Clear };
        Blur { x: Axis::new(sigma_x, w, false), y: Axis::new(sigma_y, h, false), edge_x: edge, edge_y: edge, rows: Vec::new() }
    }

    /// A blur of a sphere unrolled into a `w`×`h` equirectangular picture, of `sigma` pixels at its
    /// equator: seamless across ±180°, and wider along a row the shorter its circle of latitude.
    pub fn sphere(w: usize, h: usize, sigma: f32) -> Blur {
        // (never wider than a quarter turn)
        let quarter = w as f64 / 4.0;
        let along = |s: f64| if s.is_finite() { s.min(quarter) } else { s };
        let mut b = Blur {
            x: Axis::new(along(sigma as f64) as f32, w, true),
            y: Axis::new(sigma, h, false),
            edge_x: Edge::Wrap,
            edge_y: Edge::Repeat,
            rows: Vec::new(),
        };
        if b.x.s > 0.0 && h > 0 {
            let (n, pad) = (b.y.n as f64, b.y.pad() as f64);
            b.rows = (0..b.y.cells(h as u32))
                .map(|c| {
                    let y = ((c as f64 - pad + 0.5) * n).clamp(0.5, h as f64 - 0.5);
                    let lat = (0.5 - y / h as f64) * std::f64::consts::PI;
                    cell_sigma(along(sigma as f64 / lat.cos().max(1e-3)), b.x.n)
                })
                .collect();
        }
        b
    }

    pub fn is_none(&self) -> bool {
        self.x.s <= 0.0 && self.y.s <= 0.0
    }

    /// `img` blurred, on the CPU.
    pub fn apply(&self, img: &mut Image) {
        if !self.is_none() {
            *img = self.of(img, |i, x, y| i.get(x, y));
        }
    }

    /// What `pre` makes of each pixel of `src`, blurred: an image the size of `src`.
    pub fn of(&self, src: &Image, pre: impl Fn(&Image, usize, usize) -> [f32; 4] + Sync) -> Image {
        if src.w == 0 || src.h == 0 {
            return Image::new(src.w, src.h);
        }
        let mut cells = self.down(src, pre);
        if self.x.s > 0.0 {
            cells = self.line_x(&cells);
        }
        if self.y.s > 0.0 {
            cells = self.line_y(&cells);
        }
        self.up(cells, src.w, src.h)
    }

    /// The cells: the mean of `pre` over each block.
    fn down(&self, src: &Image, pre: impl Fn(&Image, usize, usize) -> [f32; 4] + Sync) -> Image {
        let (w, h) = (src.w, src.h);
        let (nx, ny) = (self.x.n as usize, self.y.n as usize);
        let (px, py) = (self.x.pad() as usize, self.y.pad() as usize);
        let mut out = Image::new(self.x.cells(w as u32) as usize, self.y.cells(h as u32) as usize);
        let inv = 1.0 / (nx * ny) as f32;
        let cw = out.w;
        out.px.par_chunks_mut(cw * 4).enumerate().for_each(|(cy, row)| {
            for sy in 0..ny {
                let Some(y) = place((cy * ny + sy) as isize - (py * ny) as isize, h, self.edge_y) else { continue };
                for (cx, o) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let first = (cx * nx) as isize - (px * nx) as isize;
                    let mut sum = [0f32; 4];
                    for x in (first..first + nx as isize).filter_map(|x| place(x, w, self.edge_x)) {
                        let p = pre(src, x, y);
                        for k in 0..4 {
                            sum[k] += p[k];
                        }
                    }
                    for k in 0..4 {
                        o[k] += sum[k];
                    }
                }
            }
            if inv < 1.0 {
                row.iter_mut().for_each(|v| *v *= inv);
            }
        });
        out
    }

    /// Where the cell `i` of `len` is read from (none: transparent). Cells past the ends hold what lies
    /// past the picture's, so repeating the outermost goes on with it.
    fn cell(i: isize, len: usize, axis: &Axis, edge: Edge) -> Option<usize> {
        let pad = axis.pad() as isize;
        match edge {
            Edge::Clear => (i >= 0 && i < len as isize).then_some(i as usize),
            Edge::Repeat => Some(i.clamp(0, len as isize - 1) as usize),
            Edge::Wrap => Some(((i - pad).rem_euclid((len as isize - 2 * pad).max(1)) + pad) as usize),
        }
    }

    fn line_x(&self, src: &Image) -> Image {
        let mut out = Image::new(src.w, src.h);
        let w = src.w;
        out.px.par_chunks_mut(w * 4).zip(src.px.par_chunks(w * 4)).enumerate().for_each(|(y, (o, s))| {
            let sigma = self.rows.get(y).copied().unwrap_or(self.x.s);
            let r = reach(sigma) as isize;
            let weights: Vec<f32> = (-r..=r).map(|k| weight(k.unsigned_abs(), sigma)).collect();
            let inv = 1.0 / weights.iter().sum::<f32>();
            // the row with what the ends reach on either side of it
            let line: Vec<[f32; 4]> = (-r..w as isize + r)
                .map(|i| match Self::cell(i, w, &self.x, self.edge_x) {
                    Some(j) => [s[j * 4], s[j * 4 + 1], s[j * 4 + 2], s[j * 4 + 3]],
                    None => [0.0; 4],
                })
                .collect();
            for (o, cells) in o.as_chunks_mut::<4>().0.iter_mut().zip(line.windows(weights.len())) {
                let mut acc = [0f32; 4];
                for (c, k) in cells.iter().zip(&weights) {
                    for i in 0..4 {
                        acc[i] += c[i] * k;
                    }
                }
                *o = acc.map(|v| v * inv);
            }
        });
        out
    }

    fn line_y(&self, src: &Image) -> Image {
        let mut out = Image::new(src.w, src.h);
        let (w, h) = (src.w, src.h);
        let r = reach(self.y.s) as isize;
        let weights: Vec<f32> = (-r..=r).map(|k| weight(k.unsigned_abs(), self.y.s)).collect();
        let inv = 1.0 / weights.iter().sum::<f32>();
        out.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, o)| {
            for (k, wt) in (-r..=r).zip(&weights) {
                let Some(j) = Self::cell(y as isize + k, h, &self.y, self.edge_y) else { continue };
                let wt = wt * inv;
                for (o, s) in o.iter_mut().zip(&src.px[j * w * 4..(j + 1) * w * 4]) {
                    *o += s * wt;
                }
            }
        });
        out
    }

    /// The cells interpolated at each pixel of a `w`×`h` picture.
    fn up(&self, cells: Image, w: usize, h: usize) -> Image {
        if self.x.n <= 1 && self.y.n <= 1 {
            return cells;
        }
        // (first cell, weights) of each pixel along an axis
        let taps = |axis: &Axis, len: usize| -> Vec<(usize, [f32; 4])> {
            (0..len)
                .map(|i| {
                    let c = (i as f32 + 0.5) / axis.n as f32 - 0.5 + PAD as f32;
                    let j = c.floor();
                    ((j as usize).saturating_sub(1), spline(c - j))
                })
                .collect()
        };
        let (cw, ch) = (cells.w, cells.h);
        let (tx, ty) = ((self.x.n > 1).then(|| taps(&self.x, w)), (self.y.n > 1).then(|| taps(&self.y, h)));
        let mut out = Image::new(w, h);
        out.px.par_chunks_mut(w * 4).enumerate().for_each_init(
            || vec![0f32; cw * 4],
            |line, (y, o)| {
                match ty.as_ref().and_then(|t| t.get(y)) {
                    Some((j, wt)) => {
                        line.fill(0.0);
                        for (k, wt) in wt.iter().enumerate() {
                            let j = (j + k).min(ch - 1);
                            for (l, s) in line.iter_mut().zip(&cells.px[j * cw * 4..(j + 1) * cw * 4]) {
                                *l += s * wt;
                            }
                        }
                    }
                    None => line.copy_from_slice(&cells.px[y * cw * 4..(y + 1) * cw * 4]),
                }
                match &tx {
                    Some(tx) => {
                        let line = line.as_chunks::<4>().0;
                        for (o, (j, wt)) in o.as_chunks_mut::<4>().0.iter_mut().zip(tx) {
                            for (k, wt) in wt.iter().enumerate() {
                                let c = line[(j + k).min(cw - 1)];
                                for i in 0..4 {
                                    o[i] += c[i] * wt;
                                }
                            }
                        }
                    }
                    None => o.copy_from_slice(line),
                }
            },
        );
        out
    }
}

/// Where the pixel `i` of `len` is read from (none: transparent).
#[inline]
fn place(i: isize, len: usize, edge: Edge) -> Option<usize> {
    if i >= 0 && (i as usize) < len {
        return Some(i as usize);
    }
    match edge {
        Edge::Clear => None,
        Edge::Repeat => Some(i.clamp(0, len as isize - 1) as usize),
        Edge::Wrap => Some(i.rem_euclid(len as isize) as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lone bright pixel in the middle of a `w`×`h` picture.
    fn dot(w: usize, h: usize) -> Image {
        let mut img = Image::new(w, h);
        let i = (h / 2 * w + w / 2) * 4;
        img.px[i..i + 4].fill(1.0);
        img
    }

    /// Sum, and sigma along x and y, of a blurred dot.
    fn spread(img: &Image) -> (f64, f64, f64) {
        let (mut sum, mut mx, mut my, mut xx, mut yy) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for y in 0..img.h {
            for x in 0..img.w {
                let v = img.get(x, y)[1] as f64;
                (sum, mx, my) = (sum + v, mx + v * x as f64, my + v * y as f64);
                (xx, yy) = (xx + v * (x * x) as f64, yy + v * (y * y) as f64);
            }
        }
        let var = |m2: f64, m: f64| (m2 / sum - (m / sum).powi(2)).max(0.0).sqrt();
        (sum, var(xx, mx), var(yy, my))
    }

    #[test]
    fn a_dot_keeps_its_light_and_spreads_by_sigma() {
        for (sx, sy) in [(1.0, 1.0), (2.5, 0.0), (4.9, 5.1), (7.0, 12.0), (20.0, 33.0)] {
            let mut img = dot(401, 399);
            Blur::new(401, 399, sx, sy, false).apply(&mut img);
            let (sum, x, y) = spread(&img);
            assert!((sum - 1.0).abs() < 1e-3, "{sx} {sy}: {sum}");
            assert!((x - sx as f64).abs() < 0.02 * sx as f64 + 1e-6, "{sx}: {x}");
            assert!((y - sy as f64).abs() < 0.02 * sy as f64 + 1e-6, "{sy}: {y}");
        }
    }

    /// Against the blur it stands for, computed in full: a hard edge, wide and narrow.
    #[test]
    fn it_is_close_to_a_true_gaussian() {
        for sigma in [1.5f32, 3.0, 6.0, 11.0, 24.0, 45.0] {
            let (w, h) = (331, 9);
            let step = |x: isize| if (120..210).contains(&x) { 1.0f64 } else { 0.0 };
            let mut img = Image::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let v = step(x as isize) as f32;
                    img.px[(y * w + x) * 4..(y * w + x) * 4 + 4].fill(v);
                }
            }
            Blur::new(w, h, sigma, 0.0, false).apply(&mut img);
            let s = sigma as f64;
            for x in 0..w as isize {
                let (mut sum, mut norm) = (0.0, 0.0);
                for k in -(6.0 * s) as isize..=(6.0 * s) as isize {
                    let g = (-0.5 * (k as f64 / s).powi(2)).exp();
                    (sum, norm) = (sum + g * step(x + k), norm + g);
                }
                let (is, want) = (img.get(x as usize, 4)[0] as f64, sum / norm);
                assert!((is - want).abs() < 0.016, "sigma {sigma} at {x}: {is} {want}");
            }
        }
    }

    #[test]
    fn edges_clear_repeat_and_wrap() {
        for sigma in [3.0, 9.0, 40.0] {
            // a flat picture stays flat where its edge repeats, and fades to half at a clear one
            let flat = Image::filled(256, 128, [0.5; 4]);
            let mut r = flat.clone();
            Blur::new(256, 128, sigma, sigma, true).apply(&mut r);
            assert!(r.px.iter().all(|v| (v - 0.5).abs() < 1e-4), "{sigma}");
            let mut c = flat.clone();
            Blur::new(256, 128, sigma.min(9.0), 0.0, false).apply(&mut c);
            assert!((c.get(0, 60)[0] + c.get(255, 60)[0] - 0.5).abs() < 0.08, "{sigma}: {}", c.get(0, 60)[0]);
            let mut s = flat;
            Blur::sphere(256, 128, sigma).apply(&mut s);
            assert!(s.px.iter().all(|v| (v - 0.5).abs() < 1e-4), "{sigma}");
        }
        // light at the left edge comes out at the right one
        let mut img = Image::new(256, 128);
        for y in 0..128 {
            img.px[y * 256 * 4..y * 256 * 4 + 4].fill(1.0);
        }
        let b = Blur::sphere(256, 128, 6.0);
        assert!(b.x.n > 1);
        b.apply(&mut img);
        // (a cell covers pixels 0 and 1, so its light sits half a pixel to the right)
        let (right, left) = (img.get(1, 64)[0], img.get(255, 64)[0]);
        assert!((right - left).abs() < 5e-3 && left > 0.05, "{right} {left}");
        // and spreads further near the pole
        assert!(img.get(40, 4)[0] > 10.0 * img.get(40, 64)[0]);
    }

    /// A growing radius grows the blur steadily, also where the cells change size.
    #[test]
    fn a_moving_radius_does_not_jump() {
        let mut last = f64::NAN;
        for i in 0..120 {
            let sigma = 2.0 + i as f32 * 0.1;
            let mut img = Image::new(201, 5);
            for y in 0..5 {
                for x in 80..120 {
                    img.px[(y * 201 + x) * 4..(y * 201 + x) * 4 + 4].fill(1.0);
                }
            }
            Blur::new(201, 5, sigma, 0.0, false).apply(&mut img);
            let v = img.get(76, 2)[0] as f64;
            assert!(last.is_nan() || (v - last).abs() < 0.012, "sigma {sigma}: {last} {v}");
            last = v;
        }
    }

    #[test]
    fn hostile_sigmas_are_bounded() {
        for s in [f32::NAN, f32::INFINITY, -5.0, 0.0, 1e30, 1e-9] {
            let mut img = Image::filled(5, 3, [0.25; 4]);
            Blur::new(5, 3, s, s, true).apply(&mut img);
            assert!(img.px.iter().all(|v| (v - 0.25).abs() < 1e-4), "{s}");
            Blur::sphere(5, 3, s).apply(&mut img);
            assert!(img.px.iter().all(|v| (v - 0.25).abs() < 1e-4), "{s}");
        }
        Blur::new(0, 0, 5.0, 5.0, true).apply(&mut Image::new(0, 0));
    }
}
