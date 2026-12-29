//! VixL: linear f32 pictures converted to half floats for upload, those that come back frame after
//! frame only once.
//!
//! A title whose effects stand still is one picture for as long as it is on screen
//! (`filmcraft_render`'s `still_layers`), but its texels were converted again for every frame shown:
//! 59 MB to 29 MB each time for one that fills a 1440p frame. The second time a picture is asked
//! for, its conversion is kept until the picture itself is gone.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use rayon::prelude::*;

/// Values per parallel chunk when converting.
const CHUNK: usize = 1 << 15;
/// Most bytes of converted pictures kept.
const MAX_BYTES: usize = 256 << 20;
/// Most pictures remembered as seen.
const MAX_SEEN: usize = 256;

/// `v` as IEEE halves (round to nearest even), without branches so that it vectorises: the same as
/// [`crate::f32_to_f16`] but for subnormal halves (below 6.1e-5), which that one rounds half up.
#[inline(always)]
fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let abs = bits & 0x7fff_ffff;
    // normal halves: rebias the exponent, round to even at the 13 bits dropped
    let normal = abs.wrapping_sub(112 << 23).wrapping_add(0xfff + ((abs >> 13) & 1)) >> 13;
    // subnormal halves: adding 0.5 lines the mantissa up with theirs and rounds it
    let small = (f32::from_bits(abs) + 0.5).to_bits().wrapping_sub(0x3f00_0000);
    let finite = if abs < 113 << 23 { small } else { normal };
    // from 65520 up they round to infinity
    let big = if abs > 0x7f80_0000 { 0x7e00 } else { 0x7c00 };
    let h = if abs >= 0x477f_f000 { big } else { finite };
    (((bits >> 16) & 0x8000) | h) as u16
}

/// Little-endian half floats of `v`.
pub(crate) fn f32_to_f16_bytes(v: &[f32]) -> Vec<u8> {
    let mut out = vec![0u8; v.len() * 2];
    out.par_chunks_mut(CHUNK * 2).zip(v.par_chunks(CHUNK)).for_each(|(o, s)| {
        for (o, x) in o.as_chunks_mut::<2>().0.iter_mut().zip(s) {
            *o = half(*x).to_le_bytes();
        }
    });
    out
}

struct Seen {
    picture: Weak<Vec<f32>>,
    texels: Option<Arc<Vec<u8>>>,
    used: u64,
}

#[derive(Default)]
struct Kept {
    seen: HashMap<usize, Seen>,
    clock: u64,
}

impl Kept {
    fn bytes(&self) -> usize {
        self.seen.values().filter_map(|s| s.texels.as_ref()).map(|t| t.len()).sum()
    }

    /// Forget pictures that are gone, then the least recently used until the rest fits.
    fn trim(&mut self) {
        self.seen.retain(|_, s| s.picture.strong_count() > 0);
        while self.seen.len() > MAX_SEEN || self.bytes() > MAX_BYTES {
            let Some(oldest) = self.seen.iter().min_by_key(|(_, s)| s.used).map(|(k, _)| *k) else { break };
            self.seen.remove(&oldest);
        }
    }
}

fn kept() -> &'static Mutex<Kept> {
    static K: OnceLock<Mutex<Kept>> = OnceLock::new();
    K.get_or_init(Mutex::default)
}

/// Half floats of the picture `px`: those kept from an earlier call when it is the same picture.
pub(crate) fn picture(px: &Arc<Vec<f32>>) -> Arc<Vec<u8>> {
    let key = Arc::as_ptr(px) as usize;
    let again = {
        let mut k = kept().lock().unwrap_or_else(PoisonError::into_inner);
        k.clock += 1;
        let now = k.clock;
        // (a freed picture's address can be another's now)
        match k.seen.get_mut(&key).filter(|s| std::ptr::eq(s.picture.as_ptr(), Arc::as_ptr(px)) && s.picture.strong_count() > 0) {
            Some(s) => {
                s.used = now;
                if let Some(t) = &s.texels {
                    return t.clone();
                }
                true
            }
            None => {
                k.seen.insert(key, Seen { picture: Arc::downgrade(px), texels: None, used: now });
                k.trim();
                false
            }
        }
    };
    let texels = Arc::new(f32_to_f16_bytes(px));
    if again && texels.len() <= MAX_BYTES / 2 {
        let mut k = kept().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = k.seen.get_mut(&key).filter(|s| std::ptr::eq(s.picture.as_ptr(), Arc::as_ptr(px))) {
            s.texels = Some(texels.clone());
        }
        k.trim();
    }
    texels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_match_the_exact_conversion() {
        let same = |v: f32| {
            let (a, b) = (half(v), crate::f32_to_f16(v));
            let subnormal = v.abs() < 6.103_515_6e-5;
            assert!(a == b || (subnormal && a.abs_diff(b) <= 1) || (v.is_nan() && a & 0x7fff > 0x7c00), "{v}: {a:#x} {b:#x}");
        };
        for h in 0..=u16::MAX {
            let v = crate::f16_to_f32(h);
            if !v.is_nan() {
                assert_eq!(half(v), h, "{v}");
                same(f32::from_bits(v.to_bits().wrapping_add(0x1000)));
                same(f32::from_bits(v.to_bits().wrapping_add(0x1001)));
                same(f32::from_bits(v.to_bits().wrapping_sub(1)));
            }
        }
        for v in [0.0, -0.0, 65504.0, 65519.9, 65520.0, 1e9, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::MIN_POSITIVE, 1e-40] {
            same(v);
        }
    }

    /// A picture that is asked for again is converted a second time at most, and forgotten with it.
    #[test]
    fn a_picture_that_comes_back_is_converted_once() {
        let px = Arc::new((0..4096).map(|i| i as f32 / 4096.0).collect::<Vec<f32>>());
        let (first, second, third) = (picture(&px), picture(&px), picture(&px));
        assert_eq!(first, second);
        assert!(Arc::ptr_eq(&second, &third), "the second conversion is kept");
        let key = Arc::as_ptr(&px) as usize;
        let known = || kept().lock().unwrap().seen.contains_key(&key);
        assert!(known());
        drop(px);
        // another picture coming in lets go of those that are gone
        let other = Arc::new(vec![0.5f32; 4]);
        picture(&other);
        assert!(Arc::as_ptr(&other) as usize == key || !known());
    }
}
