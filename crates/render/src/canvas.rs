//! VixL: the canvas a clip's effects run on, and where it lies on the clip's picture.
//!
//! Effects run on an image of the clip's own picture. Transform, and the other effects that move, turn
//! or scale the picture (Wiggle, Camera Shake, Move, Spin, Grow, Shrink), can put it past its own
//! edges, and what lies there still shows wherever the sequence's frame does. So it is not cut at the
//! picture's edge:
//!
//! - Those at the end of the effects are not run at all: they fold into the clip's placement next to
//!   Motion ([`Fold`]), sharp and with no extra pass.
//! - Any other one (effects follow it, or its own shutter blurs the movement) makes the canvas the
//!   part of the picture's plane that it covers and the output shows ([`steps`]).
//! - Corner Pin, Basic 3D and 3D Rotate get a canvas that holds the picture and what they make of it.
//!
//! And a title is composed on the part of its frame that its text covers, as long as every effect works
//! there as on the whole frame ([`Area::part`]): a glow around a line of text does not read and write
//! a frame full of nothing.
//!
//! The same steps run on the CPU ([`run`]) and as GPU ops ([`ops`]), so both give one picture.

use filmcraft_geom::{Affine, Rect};
use filmcraft_project::{EffectInstance, MaskMode, TrackItem, graphic_stack};

use crate::effects::{FxCtx, b, choice, f, on};
use crate::gpufx::FxOp;
use crate::image::Image;
use crate::look::Project;

/// Longest side of a canvas (working pixels): what every GPU takes as a texture.
const MAX_SIDE: i64 = 8192;
/// Most pixels of a canvas a Transform makes: about four 1440p frames. What a larger one would show
/// is a picture enlarged many times by Transform and shrunk again by Motion.
const MAX_PIXELS: f64 = 16_777_216.0;
/// The size of a canvas a Transform makes is a multiple of this, so that a moving picture keeps its
/// working textures from frame to frame.
const SIZE_STEP: i64 = 64;
/// The farthest an effect is taken to reach (working pixels), as for a drop shadow's room.
const MAX_REACH: f64 = 2048.0;

/// A rectangle of the plane a clip's picture lies on, in working pixels: the picture's top left is
/// (0, 0), and the canvas may start before it and end past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Area {
    pub x: i64,
    pub y: i64,
    pub w: usize,
    pub h: usize,
}

impl Area {
    /// The picture's own frame.
    pub fn picture((w, h): (usize, usize)) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    pub fn rect(self) -> Rect {
        Rect::new(self.x as f64, self.y as f64, self.w as f64, self.h as f64)
    }

    /// Whether all of `r` lies in the area.
    pub fn holds(self, r: &Rect) -> bool {
        // (a hundredth of a pixel shows nothing)
        let s = self.rect();
        r.x >= s.x - 0.01 && r.y >= s.y - 0.01 && r.right() <= s.right() + 0.01 && r.bottom() <= s.bottom() + 0.01
    }

    /// The part of the area (the picture, or that with room around it) that `r` lies on: its edges on
    /// multiples of [`SIZE_STEP`], so that blurs, which work on blocks of pixels, give the same there,
    /// and a moving title keeps its size for a while.
    pub fn part(self, r: &Rect) -> Self {
        let step = SIZE_STEP as f64;
        let side = |lo: f64, hi: f64, at: i64, len: usize| {
            let (first, last) = (at as f64, at as f64 + len as f64);
            let from = ((lo / step).floor() * step).clamp(first, last) as i64;
            let to = ((hi / step).ceil() * step).clamp(first, last) as i64;
            // (never empty)
            if to > from { (from, (to - from) as usize) } else { (at, len.min(SIZE_STEP as usize)) }
        };
        let ((x, w), (y, h)) = (side(r.x, r.right(), self.x, self.w), side(r.y, r.bottom(), self.y, self.h));
        Self { x, y, w, h }
    }

    /// The area with `by` pixels more on every side.
    fn grown(self, by: usize) -> Self {
        let n = by as i64;
        Self { x: self.x - n, y: self.y - n, w: self.w.saturating_add(by * 2), h: self.h.saturating_add(by * 2) }
    }

    /// The area from `x0`, `y0` to `x1`, `y1` with `room` around it. None when it is too large.
    pub fn spanning([x0, y0, x1, y1]: [i64; 4], room: f64) -> Option<Self> {
        let room = room.clamp(0.0, MAX_REACH).ceil() as i64;
        let side = |lo: i64, hi: i64| hi.checked_sub(lo)?.checked_add(2 * room).filter(|n| (1..=MAX_SIDE).contains(n));
        Some(Self { x: x0 - room, y: y0 - room, w: side(x0, x1)? as usize, h: side(y0, y1)? as usize })
    }

    /// Maps the canvas's own pixels onto the picture's plane.
    pub fn to_plane(self) -> Affine {
        Affine::translate(self.x as f64, self.y as f64)
    }

    /// The other way round.
    fn plane_to_pixels(self) -> Affine {
        Affine::translate(-(self.x as f64), -(self.y as f64))
    }

    /// The whole pixels around `r` and one more on each side (an antialiased edge), its size
    /// rounded up to [`SIZE_STEP`] and kept within [`MAX_SIDE`] and [`MAX_PIXELS`] about its centre.
    fn around(r: &Rect) -> Self {
        let shrink = (MAX_PIXELS / (r.w * r.h).max(1.0)).sqrt().min(1.0);
        let side = |at: f64, len: f64| {
            let keep = (len * shrink).min(MAX_SIDE as f64 - 2.0);
            let from = at + (len - keep) / 2.0;
            let (lo, hi) = (from.floor() as i64 - 1, (from + keep).ceil() as i64 + 1);
            (lo, ((hi - lo + SIZE_STEP - 1) / SIZE_STEP * SIZE_STEP).clamp(1, MAX_SIDE) as usize)
        };
        let ((x, w), (y, h)) = (side(r.x, r.w), side(r.y, r.h));
        Self { x, y, w, h }
    }
}

/// How an effect treats a canvas that is not the clip's own picture.
enum Kind {
    /// Transform, Wiggle...: places the picture (its map and opacity at each time sample).
    Place(Vec<(Affine, f32)>),
    /// Corner Pin, Basic 3D, 3D Rotate: the picture seen in perspective.
    Project(Project),
    /// Works on any canvas: each pixel from its own colour, or from neighbours up to this many
    /// working pixels away.
    Keeps(f64),
    /// Crop: cuts at lines measured on the picture's frame.
    Crop,
    /// Colours each pixel by where on the picture's frame it lies ([`laid_out`]).
    Laid,
    /// Laid out by the size of the image it is given (a gradient, a vignette, a lens warp): it is
    /// given the picture's own frame.
    Picture,
}

fn masked(e: &EffectInstance) -> bool {
    e.masks.iter().any(|m| m.mode != MaskMode::None)
}

fn finite(m: &Affine) -> bool {
    [m.a, m.b, m.c, m.d, m.e, m.f].iter().all(|v| v.is_finite() && v.abs() < 1e7)
}

/// The placements of an unmasked effect that only moves, turns or scales a `size` picture. None for any
/// other effect (a masked one only works inside its mask, on the picture).
fn placements(e: &EffectInstance, cx: &FxCtx, size: (usize, usize)) -> Option<Vec<(Affine, f32)>> {
    if masked(e) {
        return None;
    }
    let samples = crate::vfx::distort::moves(e, cx, size.0, size.1)?;
    samples.iter().all(|(m, op)| finite(m) && op.is_finite()).then_some(samples)
}

fn kind(e: &EffectInstance, cx: &FxCtx, size: (usize, usize)) -> Kind {
    if let Some(p) = placements(e, cx, size) {
        return Kind::Place(p);
    }
    if projects(e) && !masked(e) {
        // (one that changes nothing changes nothing on any canvas)
        return crate::vfx::distort::projection(e, cx, size.0, size.1).map_or(Kind::Keeps(0.0), Kind::Project);
    }
    if crops_sides(e, cx) {
        return Kind::Crop;
    }
    if laid_out(e) {
        return Kind::Laid;
    }
    match reach(e, cx) {
        Some(r) => Kind::Keeps(if r.is_finite() { r.clamp(0.0, MAX_REACH) } else { 0.0 }),
        None => Kind::Picture,
    }
}

/// Whether `e` is a Crop that cuts sides of the picture, or does nothing: not one that zooms into
/// what it keeps, or only softens the picture's four edges.
fn crops_sides(e: &EffectInstance, cx: &FxCtx) -> bool {
    e.effect == "crop" && !b(e, "zoom") && (f(e, "feather", cx) <= 0.0 || ["left", "top", "right", "bottom"].iter().any(|s| f(e, s, cx) != 0.0))
}

/// Whether `e` colours each pixel that is there by where on the picture's frame it lies: on a part of
/// the picture it gives that part of the result ([`op_at`]).
pub(crate) fn laid_out(e: &EffectInstance) -> bool {
    matches!(e.effect.as_str(), "four_color_gradient" | "ramp")
}

/// Whether `e` shows the picture in perspective ([`Kind::Project`]).
fn projects(e: &EffectInstance) -> bool {
    matches!(e.effect.as_str(), "corner_pin" | "basic_3d" | "rotate_3d")
}

/// Whether `e` can put a still picture past its own frame.
pub(crate) fn carries(e: &EffectInstance) -> bool {
    e.effect == "transform" || projects(e)
}

/// How far (working pixels) an effect that works on any canvas carries a pixel's colour, None for
/// one placed by the size of the picture.
pub(crate) fn reach(e: &EffectInstance, cx: &FxCtx) -> Option<f64> {
    let px = |id: &str| (f(e, id, cx) * cx.px_scale).abs() as f64;
    // past four times its sigma a blur leaves nothing to see; amounts are twice their sigma
    let soft = |id: &str| px(id) * 2.0 + 2.0;
    Some(match e.effect.as_str() {
        "brightness_contrast"
        | "tint"
        | "black_white"
        | "color_pass"
        | "gamma_correction"
        | "levels"
        | "proc_amp"
        | "posterize"
        | "color_balance"
        | "three_way_color"
        | "change_to_color"
        | "extract"
        | "channel_mix"
        | "asc_cdl"
        | "video_limiter"
        | "leave_color"
        | "color_replace"
        | "cineon_converter"
        | "strobe"
        | "noise"
        | "noise_legacy"
        | "color_key"
        | "luma_key"
        | "ultra_key" => 0.0,
        // (turning transparency into colour would fill the canvas instead of the picture)
        "invert" if choice(e, "channel") != 4 => 0.0,
        "alpha_adjust" if !b(e, "invert") && !b(e, "ignore") && !b(e, "mask_only") => 0.0,
        "lumetri" if !on(e, "vignette_on") || f(e, "vignette_amount", cx).abs() <= 1e-4 => 4.0,
        "gaussian_blur" | "gaussian_blur_legacy" => soft("blurriness"),
        "camera_blur" => px("percent") * 1.2 + 2.0,
        "directional_blur" | "directional_blur_legacy" => px("length") * 2.0 + 2.0,
        "bokeh_blur" => px("amount") * 1.5 + 2.0,
        "channel_blur" => soft("red").max(soft("green")).max(soft("blue")).max(soft("alpha")),
        "reduce_interlace_flicker" => px("softness") * 3.0 + 2.0,
        "sharpen" | "find_edges" => 4.0,
        "unsharp_mask" => px("radius") * 4.0 + 2.0,
        "emboss" => px("relief") + 2.0,
        "bevel_alpha" => px("thickness") + 2.0,
        "median" => px("radius") + 2.0,
        "stroke" => px("width") + 2.0,
        "long_shadow" => px("length") + 4.0,
        "drop_shadow" => px("distance") + soft("softness"),
        "alpha_glow" => soft("glow"),
        "edge_glow" => soft("width") + soft("radius"),
        "wonder_glow" => px("radius") * 6.0 + 2.0,
        "echo_glow" => soft("radius") * (f(e, "spread", cx).max(1.0) as f64).powf(f(e, "echoes", cx).clamp(1.0, 12.0) as f64 - 1.0),
        "glint" => px("length") * 1.1 + 2.0,
        "rgb_split" if choice(e, "mode") == 0 => px("amount") + 2.0,
        _ => return None,
    })
}

/// The effects at the end of a clip's that only place it, folded into where the clip is placed: nothing
/// runs after them, so placing their picture once more is the same as placing it there at once.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fold {
    /// Between the clip's picture and Motion, in full-resolution source pixels.
    pub place: Affine,
    pub opacity: f32,
    /// The effects folded in (indices into the clip's).
    pub effects: Vec<usize>,
}

impl Fold {
    pub const NONE: Self = Self { place: Affine::IDENTITY, opacity: 1.0, effects: Vec::new() };

    /// How much the fold shrinks the picture at most along either axis (1 = not at all).
    pub fn shrink(&self) -> f64 {
        let m = &self.place;
        m.a.hypot(m.b).min(m.c.hypot(m.d))
    }
}

/// The standard effects over the whole of `item`'s picture, in the order they run (indices into
/// `item.effects`): all of a media clip's, and those of a graphic above its every layer and group.
pub(crate) fn over_picture(item: &TrackItem, graphic: bool) -> Vec<usize> {
    let fx = &item.effects;
    let standard = |i: usize| fx.get(i).is_some_and(|e| e.def().is_some_and(|d| !d.intrinsic) && !graphic_stack::is_graphic_part(e));
    if !graphic {
        return (0..fx.len()).filter(|i| standard(*i)).collect();
    }
    let top = graphic_stack::children(fx, &graphic_stack::parents(fx), None);
    let above = top.iter().rposition(|i| !standard(*i)).map_or(0, |k| k + 1);
    top.get(above..).map_or_else(Vec::new, <[usize]>::to_vec)
}

/// The [`Fold`] of `item`, whose effects over its whole picture are `over` ([`over_picture`]).
/// `cx` measures in full-resolution source pixels (`px_scale` 1) of a `src`-sized picture. A
/// placement that blurs its movement is not one placement, and opacity masks lie on the picture as
/// the effects leave it, so neither folds.
pub(crate) fn fold(item: &TrackItem, over: &[usize], cx: &FxCtx, src: (u32, u32)) -> Fold {
    let mut out = Fold::NONE;
    if item.has_opacity_masks() {
        return out;
    }
    for i in over.iter().rev() {
        let Some(e) = item.effects.get(*i).filter(|e| e.enabled) else { continue };
        let samples = placements(e, cx, (src.0 as usize, src.1 as usize));
        let Some([(m, opacity)]) = samples.as_deref() else { break };
        out.place = out.place.then_apply(m);
        out.opacity *= opacity.clamp(0.0, 1.0);
        out.effects.push(*i);
    }
    out
}

/// One step of a clip's effects.
pub(crate) enum Step<'a> {
    /// The canvas becomes this area: what it had outside it goes, and the rest of it is transparent.
    Canvas(Area),
    /// The picture placed on a canvas of this area: the mean of its time samples.
    Place(Vec<(Affine, f32)>, Area),
    Effect(&'a EffectInstance),
}

/// What a clip's effects run on.
#[derive(Clone, Copy)]
pub(crate) struct Work<'c, 'p> {
    pub cx: &'c FxCtx<'p>,
    /// Size of the clip's picture (working pixels).
    pub size: (usize, usize),
    /// The canvas the effects start on.
    pub start: Area,
    /// Where on it something is painted.
    pub content: Rect,
    /// The part of the picture's plane the output shows ([`shown`]).
    pub shows: Rect,
}

/// The part of the picture's plane a `w`×`h` output shows when `m` places it. The picture's own
/// frame when `m` flattens it.
pub(crate) fn shown(m: &Affine, (w, h): (usize, usize), size: (usize, usize)) -> Rect {
    match m.inverse().filter(finite) {
        Some(inv) => inv.bounds(&Rect::new(0.0, 0.0, w as f64, h as f64)),
        None => Area::picture(size).rect(),
    }
}

fn inflated(r: &Rect, by: f64) -> Rect {
    Rect::new(r.x - by, r.y - by, r.w + 2.0 * by, r.h + 2.0 * by)
}

/// Where the placements `samples` put `r`, together.
fn placed(samples: &[(Affine, f32)], r: &Rect) -> Option<Rect> {
    samples.iter().map(|(m, _)| m.bounds(r)).reduce(|a, b| a.union(&b))
}

/// What of the plane is still seen after each of `kinds`: the output's view taken back through the
/// effects that follow.
fn needs(kinds: &[Kind], work: &Work) -> Vec<Rect> {
    let picture = Area::picture(work.size).rect();
    let mut need = work.shows;
    let mut out: Vec<Rect> = kinds
        .iter()
        .rev()
        .map(|k| {
            let after = need;
            need = match k {
                Kind::Place(samples) => {
                    let back: Vec<(Affine, f32)> = samples.iter().filter_map(|(m, op)| Some((m.inverse().filter(finite)?, *op))).collect();
                    placed(&back, &after).unwrap_or(picture)
                }
                Kind::Project(p) => p.reads(&after).unwrap_or(picture),
                Kind::Keeps(r) => inflated(&after, *r),
                Kind::Crop | Kind::Laid => after,
                Kind::Picture => picture,
            };
            after
        })
        .collect();
    out.reverse();
    out
}

/// How far the effects of `kinds` carry the picture on the canvas they share.
fn spread(kinds: &[Kind]) -> f64 {
    kinds
        .iter()
        .map_while(|k| match k {
            Kind::Keeps(r) => Some(*r),
            Kind::Crop | Kind::Laid => Some(0.0),
            Kind::Place(_) | Kind::Project(_) | Kind::Picture => None,
        })
        .sum()
}

/// The steps of the enabled effects of `chain` on `work`, and the area of the canvas after them.
///
/// The canvas stays the picture's own frame while nothing past it can be seen. A Transform makes it
/// what it covers, as far as the output shows it, Corner Pin that and the picture it reads, and a drop
/// shadow gives it room to fall outside the picture; an effect laid out by the picture's size gets the picture's frame back. A canvas that
/// is a part of the picture grows by as much as the effects reach.
pub(crate) fn steps<'a>(chain: impl Iterator<Item = &'a EffectInstance>, work: &Work) -> (Vec<Step<'a>>, Area) {
    let chain: Vec<&EffectInstance> = chain.filter(|e| e.enabled).collect();
    let mut kinds: Vec<Kind> = chain.iter().map(|e| kind(e, work.cx, work.size)).collect();
    let needs = needs(&kinds, work);
    let spreads: Vec<f64> = (0..kinds.len()).map(|i| spread(kinds.get(i + 1..).unwrap_or_default())).collect();
    let picture = Area::picture(work.size);
    let mut area = work.start;
    // the canvas is a Transform's (or a title reaching past its frame): a crop leaves the sides it
    // does not cut open, and there is room for a shadow already
    let mut open = !picture.holds(&area.rect());
    // where on the plane the picture is
    let mut content = work.content.intersect(&area.rect()).unwrap_or_default();
    let mut out = Vec::with_capacity(chain.len());
    for (((e, k), need), spread) in chain.iter().zip(kinds.drain(..)).zip(&needs).zip(&spreads) {
        match k {
            Kind::Place(samples) => {
                if matches!(samples.as_slice(), [(m, op)] if m.is_identity() && *op >= 1.0) {
                    continue;
                }
                content = placed(&samples, &content).unwrap_or(content);
                let seen = inflated(&content, *spread).intersect(need);
                area = match seen {
                    Some(r) if !picture.holds(&r) => Area::around(&r),
                    Some(r) => picture.part(&r),
                    // out of sight: one transparent pixel goes on
                    None => Area { x: 0, y: 0, w: 1, h: 1 },
                };
                content = content.intersect(&area.rect()).unwrap_or_default();
                open = true;
                out.push(Step::Place(samples, area));
            }
            Kind::Project(p) => {
                // (all that is seen, where a part of the picture is behind the eye)
                let covers = p.covers(&content).unwrap_or(*need);
                let seen = inflated(&covers, *spread).intersect(need);
                let both = seen.map_or(content, |seen| seen.union(&content));
                if !area.holds(&both) {
                    area = Area::around(&both);
                    out.push(Step::Canvas(area));
                }
                content = covers.intersect(&area.rect()).unwrap_or_default();
                open = true;
                out.push(Step::Effect(e));
            }
            Kind::Keeps(r) => {
                content = inflated(&content, r);
                if !open && area != picture && picture.holds(&area.rect()) {
                    let part = picture.part(&inflated(&content, *spread));
                    if !area.holds(&part.rect()) {
                        area = part;
                        out.push(Step::Canvas(area));
                    }
                }
                let room = crate::effects::shadow_room(e, work.cx, work.size);
                if !open && room > 0 {
                    let roomy = picture.grown(room);
                    let seen = content.intersect(need).filter(|seen| !area.holds(seen) && !area.holds(&roomy.rect()));
                    if let Some(seen) = seen {
                        area = if area == picture { roomy } else { roomy.part(&seen.union(&area.rect())) };
                        out.push(Step::Canvas(area));
                    }
                }
                content = content.intersect(&area.rect()).unwrap_or_default();
                out.push(Step::Effect(e));
            }
            Kind::Crop | Kind::Laid | Kind::Picture => {
                let stays = match k {
                    // (a soft crop also softens the sides it does not cut: the picture's edges)
                    Kind::Crop if picture.holds(&area.rect()) => f(e, "feather", work.cx) <= 0.0,
                    Kind::Crop => open,
                    Kind::Laid => picture.holds(&area.rect()),
                    _ => false,
                };
                if area != picture && !stays {
                    area = picture;
                    content = content.intersect(&area.rect()).unwrap_or_default();
                    out.push(Step::Canvas(area));
                }
                open &= matches!(k, Kind::Crop);
                out.push(Step::Effect(e));
            }
        }
    }
    (out, area)
}

/// Run `steps` on `img`, the canvas `work` starts on. None when the render was cancelled.
pub(crate) fn run(steps: &[Step], mut img: Image, work: &Work) -> Option<Image> {
    let mut area = work.start;
    for s in steps {
        if filmcraft_media::cancel::cancelled() {
            return None;
        }
        match s {
            Step::Canvas(to) => {
                img = img.window(to.x - area.x, to.y - area.y, to.w, to.h);
                area = *to;
            }
            Step::Place(samples, to) => {
                FxOp::place(&between(samples, area, *to), (img.w, img.h), (to.w, to.h)).apply(&mut img);
                area = *to;
            }
            Step::Effect(e) => crate::mask::masked(&mut img, e, work.cx, (area.x, area.y), |img| apply(img, e, work.cx, work.size, area)),
        }
    }
    Some(img)
}

/// `steps` as GPU ops, the same as [`run`] does them. None when one of them is left to the CPU.
pub(crate) fn ops(steps: &[Step], work: &Work) -> Option<Vec<FxOp>> {
    let mut area = work.start;
    let mut out = Vec::with_capacity(steps.len());
    for s in steps {
        let (op, to) = match s {
            Step::Canvas(to) => (Some(FxOp::place(&between(&[(Affine::IDENTITY, 1.0)], area, *to), (area.w, area.h), (to.w, to.h))), *to),
            Step::Place(samples, to) => (Some(FxOp::place(&between(samples, area, *to), (area.w, area.h), (to.w, to.h))), *to),
            Step::Effect(e) => {
                let op = op_at(e, work.cx, work.size, area).or_else(|| FxOp::eval(e, work.cx, area.w, area.h));
                let cover = crate::mask::effect_cover(e, work.cx, (area.x, area.y), (area.w, area.h));
                (op.map(|op| op.within(cover)), area)
            }
        };
        out.push(op.filter(FxOp::gpu_ok)?);
        area = to;
    }
    Some(out)
}

/// `samples`, maps of the picture's plane, as maps from the pixels of canvas `from` to those of
/// canvas `to`.
fn between(samples: &[(Affine, f32)], from: Area, to: Area) -> Vec<(Affine, f32)> {
    samples.iter().map(|(m, op)| (to.plane_to_pixels().then_apply(m).then_apply(&from.to_plane()), *op)).collect()
}

/// `e` applied to `img`, the canvas `area` of a `size` picture.
pub(crate) fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx, size: (usize, usize), area: Area) {
    match op_at(e, cx, size, area) {
        Some(op) => op.apply(img),
        None => crate::effects::apply(img, e, cx),
    }
}

/// An effect placed on the picture's frame, on a canvas that is not the frame: a gradient has its
/// colours, and Corner Pin its corners, where the picture has them; a crop cuts where it would on the picture, and a side it does
/// not crop is not cut at the picture's edge either. None on the frame itself, and for any other effect.
fn op_at(e: &EffectInstance, cx: &FxCtx, size: (usize, usize), area: Area) -> Option<FxOp> {
    if area == Area::picture(size) {
        return None;
    }
    let (dx, dy) = (area.x as f32, area.y as f32);
    if laid_out(e) || projects(e) {
        let mut op = FxOp::eval(e, cx, size.0, size.1);
        if let Some(FxOp::Look(look)) = &mut op {
            look.post.shift(-dx, -dy);
        }
        return op;
    }
    if !crops_sides(e, cx) {
        return None;
    }
    let Some(FxOp::Crop { x0, x1, y0, y1, feather }) = FxOp::eval(e, cx, size.0, size.1) else { return None };
    let far = (MAX_SIDE * 4) as f32;
    let cuts = |id: &str| f(e, id, cx) != 0.0;
    Some(FxOp::Crop {
        x0: if cuts("left") { x0 - dx } else { -far },
        x1: if cuts("right") { x1 - dx } else { far },
        y0: if cuts("top") { y0 - dy } else { -far },
        y1: if cuts("bottom") { y1 - dy } else { far },
        feather,
    })
}
