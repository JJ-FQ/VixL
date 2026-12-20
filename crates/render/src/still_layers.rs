//! VixL: the layers of graphic clips (titles, captions) with standard effects that look the same
//! on every frame, kept between frames.
//!
//! A title with Transform and a 4-Color Gradient was composed and its effects applied on the CPU
//! for every frame it is on screen, at the size of the sequence's canvas, although none of it
//! changes. A clip qualifies only when nothing about it moves: no keyframes or animated masks on
//! any of its effects or layers, no roll or crawl, and only effects whose picture depends on their
//! parameters alone (not on the time, the timecode or other layers). The key covers the whole clip
//! as stored, the output size and the sequence's colour settings, so any edit makes a new entry.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock, PoisonError};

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
];

/// Most bytes of images kept (f32 RGBA).
const MAX_BYTES: usize = 256 << 20;

struct Entry {
    used: u64,
    image: Image,
    x: usize,
    y: usize,
    opacity: f32,
    blend: Blend,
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
    Some(Layer::Region { image: e.image.clone(), x: e.x, y: e.y, opacity: e.opacity, blend: e.blend })
}

/// Keep the layer `image` at (`x`, `y`) under `key`, letting the least recently used go past
/// [`MAX_BYTES`].
pub(crate) fn put(key: u64, image: &Image, (x, y): (usize, usize), opacity: f32, blend: Blend) {
    let bytes = image.px.len() * std::mem::size_of::<f32>();
    if bytes > MAX_BYTES / 4 {
        return;
    }
    let mut c = cache().lock().unwrap_or_else(PoisonError::into_inner);
    c.clock += 1;
    let used = c.clock;
    if let Some(old) = c.entries.insert(key, Entry { used, image: image.clone(), x, y, opacity, blend }) {
        c.bytes -= old.image.px.len() * std::mem::size_of::<f32>();
    }
    c.bytes += bytes;
    while c.bytes > MAX_BYTES {
        let Some(oldest) = c.entries.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| *k) else { break };
        if let Some(e) = c.entries.remove(&oldest) {
            c.bytes -= e.image.px.len() * std::mem::size_of::<f32>();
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
