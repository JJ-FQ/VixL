//! VixL: the layers of graphic clips (titles, captions) with standard effects that look the same
//! on every frame, kept between frames.
//!
//! A title with Transform and a 4-Color Gradient was composed and its effects applied on the CPU
//! for every frame it is on screen, at the size of the sequence's canvas, although none of it
//! changes. A clip qualifies only when nothing about it moves: no keyframes or animated masks on
//! any of its effects or layers, no roll or crawl, and only effects whose picture depends on their
//! parameters alone (not on the time, the timecode or other layers). The key covers the whole clip
//! as stored, the output size and the sequence's colour settings, so any edit makes a new entry.
//!
//! A title that moves only by the effects on top of it (a pop-in or drifting Transform over its
//! text, glow and shadow) keeps the picture under them ([`moving_tail`], [`base_key`]): those
//! effects alone run on each frame, on the GPU where it runs them (`plan::graphic_on_gpu`).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use filmcraft_frame::VideoFrame;
use filmcraft_project::{Sequence, TrackItem};

use crate::{Blend, Image, Layer, RenderOptions};

/// Standard effects whose output is a function of their parameters and the picture only.
/// Effects that read the time (noise, strobe, wave warp, wiggle...), the timecode or clip name, a
/// LUT file, or another layer are not here.
const PURE_EFFECTS: &[&str] = &[
    "brightness_contrast",
    "proc_amp",
    "tint",
    "black_white",
    "color_balance",
    "three_way_color",
    "leave_color",
    "change_to_color",
    "color_pass",
    "gamma_correction",
    "levels",
    "invert",
    "posterize",
    "gaussian_blur",
    "camera_blur",
    "bokeh_blur",
    "sharpen",
    "unsharp_mask",
    "crop",
    "edge_feather",
    "transform",
    "horizontal_flip",
    "vertical_flip",
    "mirror",
    "offset",
    "asc_cdl",
    "channel_mix",
    "color_replace",
    "alpha_adjust",
    "vignette",
    "video_limiter",
    "four_color_gradient",
    "ramp",
    "drop_shadow",
    "bevel_alpha",
    "emboss",
    "find_edges",
    "mosaic",
    "replicate",
    "twirl",
    "lens_distortion",
    "basic_3d",
    "median",
    "circle",
    "grid",
    "color_key",
    "luma_key",
    "vr_blur",
    "vr_sharpen",
    "vr_denoise",
    "vr_glow",
    "vr_chromatic_aberrations",
];

/// Most bytes of images kept (f32 RGBA).
const MAX_BYTES: usize = 256 << 20;

/// What is kept: a placed layer, or the composed picture under a clip's moving effects.
enum Pic {
    Layer { image: Image, x: usize, y: usize, opacity: f32, blend: Blend },
    Base(Arc<VideoFrame>),
}

impl Pic {
    fn bytes(&self) -> usize {
        let floats = match self {
            Pic::Layer { image, .. } => image.px.len(),
            Pic::Base(f) => f.width as usize * f.height as usize * 4,
        };
        floats * std::mem::size_of::<f32>()
    }
}

struct Entry {
    used: u64,
    pic: Pic,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, Entry>,
    bytes: usize,
    clock: u64,
}

fn cache() -> &'static Mutex<Cache> {
    static C: OnceLock<Mutex<Cache>> = OnceLock::new();
    C.get_or_init(Mutex::default)
}

/// Whether `item` shows the same picture on every frame (see the module docs).
pub(crate) fn is_still(item: &TrackItem) -> bool {
    let rolls = item.graphic.as_deref().is_some_and(|m| m.roll.mode != filmcraft_project::RollMode::Off);
    !rolls
        && item.effects.iter().filter(|e| e.enabled).all(|e| {
            !e.is_animated()
                && (e.def().is_some_and(|d| d.intrinsic) || filmcraft_project::graphic_stack::is_graphic_part(e) || PURE_EFFECTS.contains(&e.effect.as_str()))
        })
}

/// VixL: a graphic clip whose standard effects on top of its whole stack change over time (a
/// pop-in Transform over a title with a glow and a shadow) while everything under them looks the
/// same on every frame: the indices (into `item.effects`) of those top effects, from the first one
/// that changes, in the order they run. What is under them is composed once ([`base_key`]) and
/// only they run on each frame. None when the clip is still throughout, or when something under
/// them changes too.
pub(crate) fn moving_tail(item: &TrackItem) -> Option<Vec<usize>> {
    use filmcraft_project::graphic_stack;
    if item.graphic.as_deref().is_some_and(|m| m.roll.mode != filmcraft_project::RollMode::Off) {
        return None;
    }
    let fx = &item.effects;
    let parents = graphic_stack::parents(fx);
    let top = graphic_stack::children(fx, &parents, None);
    let standard = |i: usize| fx.get(i).is_some_and(|e| e.def().is_some_and(|d| !d.intrinsic) && !graphic_stack::is_graphic_part(e));
    // the effects on top of every layer and group
    let above = top.iter().rposition(|i| !standard(*i)).map_or(0, |k| k + 1);
    let changes = |e: &filmcraft_project::EffectInstance| e.enabled && (e.is_animated() || !PURE_EFFECTS.contains(&e.effect.as_str()));
    let first = above + top.get(above..)?.iter().position(|i| changes(&fx[*i]))?;
    let tail: Vec<usize> = top.get(first..)?.to_vec();
    // everything else looks the same on every frame (Motion and Opacity only place the picture)
    let still = fx.iter().enumerate().filter(|(i, e)| e.enabled && !tail.contains(i)).all(|(_, e)| {
        e.def().is_some_and(|d| d.intrinsic) || (!e.is_animated() && (graphic_stack::is_graphic_part(e) || PURE_EFFECTS.contains(&e.effect.as_str())))
    });
    still.then_some(tail)
}

/// VixL: the key of the composed picture under `item`'s moving top effects `tail`
/// ([`moving_tail`]), composed `size` pixels large with effect sizes at `px_scale` (and masks at
/// `mask_scale`): it covers every layer, group and effect under them as stored, not Motion,
/// Opacity or the top effects themselves.
pub(crate) fn base_key(
    item: &TrackItem,
    tail: &[usize],
    seq: &Sequence,
    opts: RenderOptions,
    src_size: (u32, u32),
    size: (usize, usize),
    (px_scale, mask_scale): (f32, f32),
) -> Option<u64> {
    let mut h = DefaultHasher::new();
    "base".hash(&mut h);
    for (i, e) in item.effects.iter().enumerate() {
        if tail.contains(&i) || e.def().is_some_and(|d| d.intrinsic) {
            continue;
        }
        write!(HashText(&mut h), "{i}:{e:?}|").ok()?;
    }
    write!(HashText(&mut h), "{:?}|{:?}|{:?}|{:?}", item.item, item.graphic, seq.settings.color, (seq.settings.width, seq.settings.height)).ok()?;
    (opts.scale.to_bits(), opts.effects, opts.working_output, src_size, size, px_scale.to_bits(), mask_scale.to_bits(), tail).hash(&mut h);
    Some(h.finish())
}

/// Feeds formatted text to a hasher without building the string.
struct HashText<'a>(&'a mut DefaultHasher);

impl std::fmt::Write for HashText<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        s.hash(self.0);
        Ok(())
    }
}

/// The key of `item`'s layer in `seq` at `opts`, when it is still.
pub(crate) fn key(item: &TrackItem, seq: &Sequence, opts: RenderOptions, src_size: (u32, u32)) -> Option<u64> {
    if !is_still(item) {
        return None;
    }
    let mut h = DefaultHasher::new();
    write!(HashText(&mut h), "{item:?}|{:?}|{:?}", seq.settings.color, (seq.settings.width, seq.settings.height)).ok()?;
    (opts.scale.to_bits(), opts.effects, opts.working_output, src_size).hash(&mut h);
    Some(h.finish())
}

/// The layer kept under `key`.
pub(crate) fn get(key: u64) -> Option<Layer> {
    let mut c = cache().lock().unwrap_or_else(PoisonError::into_inner);
    c.clock += 1;
    let now = c.clock;
    let e = c.entries.get_mut(&key)?;
    e.used = now;
    match &e.pic {
        Pic::Layer { image, x, y, opacity, blend } => Some(Layer::Region { image: image.clone(), x: *x, y: *y, opacity: *opacity, blend: *blend }),
        Pic::Base(_) => None,
    }
}

/// Keep the layer `image` at (`x`, `y`) under `key`, letting the least recently used go past
/// [`MAX_BYTES`].
pub(crate) fn put(key: u64, image: &Image, (x, y): (usize, usize), opacity: f32, blend: Blend) {
    keep(key, Pic::Layer { image: image.clone(), x, y, opacity, blend });
}

/// The picture kept under `key` (see [`put_base`]): the same frame each time, so the GPU uploads
/// it once.
pub(crate) fn get_base(key: u64) -> Option<Arc<VideoFrame>> {
    let mut c = cache().lock().unwrap_or_else(PoisonError::into_inner);
    c.clock += 1;
    let now = c.clock;
    let e = c.entries.get_mut(&key)?;
    e.used = now;
    match &e.pic {
        Pic::Base(f) => Some(f.clone()),
        Pic::Layer { .. } => None,
    }
}

/// Keep the composed picture `frame` under `key` (a picture under moving effects).
pub(crate) fn put_base(key: u64, frame: &Arc<VideoFrame>) {
    keep(key, Pic::Base(frame.clone()));
}

fn keep(key: u64, pic: Pic) {
    let bytes = pic.bytes();
    if bytes > MAX_BYTES / 4 {
        return;
    }
    let mut c = cache().lock().unwrap_or_else(PoisonError::into_inner);
    c.clock += 1;
    let used = c.clock;
    if let Some(old) = c.entries.insert(key, Entry { used, pic }) {
        c.bytes -= old.pic.bytes();
    }
    c.bytes += bytes;
    while c.bytes > MAX_BYTES {
        let Some(oldest) = c.entries.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| *k) else { break };
        if let Some(e) = c.entries.remove(&oldest) {
            c.bytes -= e.pic.bytes();
        }
    }
}

/// The part of `image` whose alpha is not zero, and its top-left corner; a transparent image
/// gives an empty one.
pub(crate) fn crop_to_alpha(image: Image) -> (Image, usize, usize) {
    let (w, h) = (image.w, image.h);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (y, row) in image.px.chunks_exact((w * 4).max(1)).enumerate().take(h) {
        let mut seen = false;
        for (x, p) in row.chunks_exact(4).enumerate() {
            if p[3] != 0.0 {
                x0 = x0.min(x);
                x1 = x1.max(x + 1);
                seen = true;
            }
        }
        if seen {
            y0 = y0.min(y);
            y1 = y1.max(y + 1);
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return (Image::new(0, 0), 0, 0);
    }
    if (x0, y0, x1, y1) == (0, 0, w, h) {
        return (image, 0, 0);
    }
    let (cw, ch) = (x1 - x0, y1 - y0);
    let mut out = Image::new(cw, ch);
    for (ry, dst) in out.px.chunks_exact_mut(cw * 4).enumerate() {
        let from = ((y0 + ry) * w + x0) * 4;
        if let Some(src) = image.px.get(from..from + cw * 4) {
            dst.copy_from_slice(src);
        }
    }
    (out, x0, y0)
}
