//! VixL: small copies of a cache's decoded frames, kept while a picture follows the pointer
//! ([`filmcraft_media::cancel::with_moving`]: a clip's edge being dragged).
//!
//! Such a picture is asked for at a new place on every refresh, as often backward as forward. The
//! cache's own frames hold about a second of 1440p60, so going back through a longer GOP decoded
//! it from its keyframe again and again, and a request for a frame it did hold waited behind the
//! decoding of another. A quarter or a sixteenth of the pixels holds whole GOPs, under a lock of
//! its own that no decoding holds: while a GOP decodes, the picture shows the nearest frame there
//! is ([`Small::nearest`]) instead of standing still.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{Arc, Pool, VideoFrame};

/// Most bytes of small frames one cache keeps: more than four seconds of 1440p60 at half size.
const BUDGET: usize = 384 << 20;

/// Frames are not made smaller than this many lines: a small one costs little as it is, and
/// halving it would show.
const MIN_LINES: u32 = 360;

#[derive(Default)]
struct Kept {
    /// How many times smaller than the decoded ones the frames are, in each direction.
    shrink: usize,
    /// By presentation pts, as decoded (the display rotation still to apply).
    frames: BTreeMap<i64, Arc<VideoFrame>>,
    bytes: usize,
    /// The frame last asked for: those farthest from it go first.
    pin: Option<i64>,
}

pub(super) struct Small {
    kept: Mutex<Kept>,
    budget: usize,
}

impl Default for Small {
    fn default() -> Self {
        Self::with_budget(BUDGET)
    }
}

impl Small {
    fn with_budget(budget: usize) -> Self {
        Self { kept: Mutex::default(), budget }
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The frame at `pts` if it is kept and no smaller than `shrink` allows. `here`: the pointer is
    /// at this frame, so those around it are kept.
    pub fn get(&self, pts: i64, shrink: usize, here: bool) -> Option<Arc<VideoFrame>> {
        let mut k = self.kept();
        if here {
            k.pin = Some(pts);
        }
        if k.shrink > shrink {
            return None;
        }
        k.frames.get(&pts).cloned()
    }

    /// The frame kept nearest to `pts` within `range`, no smaller than `shrink` allows, and its pts.
    pub fn nearest(&self, pts: i64, range: RangeInclusive<i64>, shrink: usize) -> Option<(i64, Arc<VideoFrame>)> {
        let k = self.kept();
        if k.shrink > shrink || !range.contains(&pts) {
            return None;
        }
        let before = k.frames.range(*range.start()..=pts).next_back();
        let after = k.frames.range(pts..=*range.end()).next();
        [before, after].into_iter().flatten().min_by_key(|(at, _)| at.abs_diff(pts)).map(|(at, f)| (*at, f.clone()))
    }

    /// Keep a copy of `f` (the decoded frame at `pts`) `shrink` times smaller, counted against
    /// `pool`. Frames kept smaller than that before go.
    pub fn keep(&self, pts: i64, f: &VideoFrame, shrink: usize, pool: &Pool) {
        {
            let mut k = self.kept();
            if k.shrink > shrink {
                k.clear(pool);
            }
            if k.frames.is_empty() {
                k.shrink = shrink;
            }
            if k.frames.contains_key(&pts) {
                return;
            }
        }
        // off the lock; a large frame there is no smaller copy of (RGBA) is left to the cache itself
        let mut by = shrink;
        while by > 1 && f.width.min(f.height) as usize / by < MIN_LINES as usize {
            by /= 2;
        }
        let small = if by > 1 { f.box_decimated(by) } else { (f.width.min(f.height) < 2 * MIN_LINES).then(|| f.clone()) };
        let Some(small) = small else { return };
        let mut k = self.kept();
        if k.shrink != shrink {
            return;
        }
        let bytes = small.byte_size();
        let old = k.frames.insert(pts, Arc::new(small)).map_or(0, |o| o.byte_size());
        k.bytes = k.bytes.saturating_add(bytes).saturating_sub(old);
        pool.bytes.fetch_add(bytes, Ordering::Relaxed);
        pool.bytes.fetch_sub(old, Ordering::Relaxed);
        while k.bytes > self.budget && k.frames.len() > 1 {
            let (Some((&first, _)), Some((&last, _))) = (k.frames.first_key_value(), k.frames.last_key_value()) else { break };
            let pin = k.pin.unwrap_or(pts);
            let far = if pin.abs_diff(first) > pin.abs_diff(last) { first } else { last };
            let gone = k.frames.remove(&far).map_or(0, |o| o.byte_size());
            k.bytes = k.bytes.saturating_sub(gone);
            pool.bytes.fetch_sub(gone, Ordering::Relaxed);
        }
    }

    /// Give every frame up.
    pub fn clear(&self, pool: &Pool) {
        self.kept().clear(pool);
    }
}

impl Kept {
    fn clear(&mut self, pool: &Pool) {
        pool.bytes.fetch_sub(self.bytes, Ordering::Relaxed);
        *self = Self { pin: self.pin, ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_frame::{Chroma, PixelData};
    use std::time::Duration;

    fn pool() -> Pool {
        Pool::new(1, Duration::ZERO, usize::MAX)
    }

    fn yuv(w: u32, h: u32) -> VideoFrame {
        let plane = |w: u32, h: u32| Arc::new(vec![90u8; (w * h) as usize]);
        let data = PixelData::Yuv8 { planes: [plane(w, h), plane(w / 2, h / 2), plane(w / 2, h / 2)], chroma: Chroma::C420, alpha: None };
        VideoFrame { width: w, height: h, data, ..VideoFrame::rgba8(1, 1, vec![0; 4]) }
    }

    #[test]
    fn large_frames_are_kept_reduced_and_small_ones_whole() {
        let (pool, small) = (pool(), Small::default());
        small.keep(1, &yuv(1920, 1080), 2, &pool);
        small.keep(2, &yuv(640, 480), 2, &pool);
        let size = |pts| small.get(pts, 2, true).map(|f| (f.width, f.height));
        assert_eq!(size(1), Some((960, 540)));
        assert_eq!(size(2), Some((640, 480)));
        assert!(small.get(1, 1, true).is_none(), "a picture shown larger takes none of these");
        // one shown larger starts over with its own
        small.keep(3, &yuv(1920, 1080), 1, &pool);
        assert!(small.get(1, 2, true).is_none());
        small.clear(&pool);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn frames_far_from_the_pointer_go_first() {
        let one = yuv(320, 240);
        let (pool, small) = (pool(), Small::with_budget(one.byte_size() * 5));
        assert!(small.get(10, 2, true).is_none());
        for pts in 0..=20 {
            small.keep(pts, &one, 2, &pool);
        }
        let kept: Vec<i64> = small.kept().frames.keys().copied().collect();
        assert_eq!(kept, [8, 9, 10, 11, 12]);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), one.byte_size() * 5);
        assert_eq!(small.nearest(30, 0..=40, 2).map(|(at, _)| at), Some(12));
        assert_eq!(small.nearest(2, 0..=40, 2).map(|(at, _)| at), Some(8));
        assert!(small.nearest(30, 20..=40, 2).is_none(), "none within reach");
    }
}
