//! VixL: start and end anchors, which hold a clip's keyframes to its ends.
//!
//! Keyframes sit on media time, so trimming a clip's head cuts off an animation at its start and
//! lengthening its tail leaves one at its end behind. With anchors, the keyframes in the first
//! [`TimeAnchors::start`] of the clip keep their distance from its start, and those in the last
//! [`TimeAnchors::end`] keep theirs from its end, whatever is done to the clip: trimmed, slipped,
//! split, its speed changed. The keyframes between them stay on their picture, or, on a graphic
//! (which has none), stretch with the clip.
//!
//! The keyframes themselves move, as part of the edit that changed the clip
//! ([`TrackItem::settle_anchors`]), so everything that reads them needs no idea of anchors.
//! `placed` is the stretch of media they were last laid out for; an edit that leaves the clip
//! showing another one makes them move. Moving there and back leaves every keyframe where it was: one
//! the clip has got too short for is put aside in its parameter ([`LooseKeys`]) and comes back.

use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};

use super::{GraphicMeta, Keyframe, Param, TrackItem, graphic};

/// Start and end anchors of a clip ([`TrackItem::anchors`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeAnchors {
    /// How much of the clip's start holds its keyframes to the start (sequence time; 0 = off).
    pub start: Tick,
    /// How much of the clip's end holds its keyframes to the end.
    pub end: Tick,
    /// What the clip showed when its keyframes were last laid out.
    pub placed: Placement,
}

/// The stretch of media a clip shows, and how fast it goes through it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    pub source_in: Tick,
    /// The clip's length in the sequence.
    pub duration: Tick,
    pub speed: f64,
    pub reverse: bool,
}

/// Keyframes of one parameter that no anchor holds although they are within an anchor's reach:
/// the clip was trimmed up to where they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LooseKeys {
    /// Put aside, because the anchored keyframes are now where they were. Back when there is room.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parked: Vec<Keyframe>,
    /// The times of keyframes still in place (their parameter has no anchored ones).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub free: Vec<Tick>,
}

impl LooseKeys {
    fn is_empty(&self) -> bool {
        self.parked.is_empty() && self.free.is_empty()
    }
}

impl Placement {
    pub fn of(it: &TrackItem) -> Self {
        Self { source_in: it.source_in, duration: it.duration, speed: it.speed, reverse: it.reverse }
    }
    /// Media time per sequence time, usable whatever the project file says.
    fn rate(&self) -> f64 {
        let s = self.speed.abs();
        if s.is_finite() && s > 1e-6 { s } else { 1.0 }
    }
    fn media_len(&self) -> i64 {
        scaled(self.duration.0, self.rate())
    }
    /// How long after the clip's start it shows media time `m`.
    fn offset(&self, m: Tick) -> i64 {
        let media = if self.reverse {
            self.source_in.0.saturating_add(self.media_len()).saturating_sub(1).saturating_sub(m.0)
        } else {
            m.0.saturating_sub(self.source_in.0)
        };
        scaled(media, 1.0 / self.rate())
    }
    /// The media time it shows `u` after its start.
    fn media(&self, u: i64) -> Tick {
        let media = scaled(u, self.rate());
        Tick(if self.reverse {
            self.source_in.0.saturating_add(self.media_len()).saturating_sub(1).saturating_sub(media)
        } else {
            self.source_in.0.saturating_add(media)
        })
    }
    /// Ticks by which [`Placement::offset`] can miss a round offset (a slowed clip has more
    /// sequence ticks than media ticks).
    fn slack(&self) -> i64 {
        if self.rate() == 1.0 { 0 } else { (1.0 / self.rate()).ceil() as i64 + 1 }
    }
}

fn scaled(v: i64, by: f64) -> i64 {
    if by == 1.0 { v } else { (v as f64 * by).round() as i64 }
}

/// `v` of `from`, as the same share of `to`.
fn share(v: i64, from: i64, to: i64) -> i64 {
    if from == to {
        return v;
    }
    if from <= 0 {
        return v.min(to);
    }
    (i128::from(v) * i128::from(to) / i128::from(from)) as i64
}

/// How far apart the two anchors stay at least in a clip `duration` long, so that a keyframe on the
/// edge of one is never on the other's as well. Far less than a frame: a millisecond at most.
fn gap(duration: i64) -> i64 {
    duration.min(filmcraft_time::TICKS_PER_SECOND) / 1000
}

/// The two anchors' reach in a clip `duration` long: in proportion when they do not fit.
fn regions(start: Tick, end: Tick, duration: Tick) -> (Tick, Tick) {
    let (s, e, d) = (start.0.max(0), end.0.max(0), duration.0.max(0));
    let (both, room) = (s.saturating_add(e), d - gap(d));
    if both <= room || (e == 0 && s <= d) || (s == 0 && e <= d) {
        return (Tick(s), Tick(e));
    }
    if e == 0 || s == 0 {
        return (Tick(s.min(d)), Tick(e.min(d)));
    }
    let s = share(s, both, room);
    (Tick(s), Tick(room - s))
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Start,
    Between,
    End,
}

/// The keyframes of a clip laid out for one placement, moved to another.
struct Move {
    from: Placement,
    to: Placement,
    start: Tick,
    end: Tick,
    /// What is between the anchors stretches with the clip instead of staying on its media.
    stretch: bool,
}

impl Move {
    fn side(&self, at: &Placement, m: Tick) -> Side {
        let (s, e) = regions(self.start, self.end, at.duration);
        let (u, slack) = (at.offset(m), at.slack());
        if self.start.0 > 0 && u <= s.0.saturating_add(slack) {
            Side::Start
        } else if self.end.0 > 0 && u >= (at.duration.0 - e.0).saturating_sub(slack) {
            Side::End
        } else {
            Side::Between
        }
    }

    fn time(&self, k: Tick, side: Side) -> Tick {
        let (a, b) = (&self.from, &self.to);
        let ((s0, e0), (s1, e1)) = (regions(self.start, self.end, a.duration), regions(self.start, self.end, b.duration));
        let u = a.offset(k);
        match side {
            // (a keyframe outside the clip shapes the curve that enters it: it keeps its distance)
            Side::Start => b.media(if u < 0 { u } else { share(u, s0.0, s1.0) }),
            Side::End => {
                let w = a.duration.0.saturating_sub(u);
                b.media(b.duration.0.saturating_sub(if w < 0 { w } else { share(w, e0.0, e1.0) }))
            }
            Side::Between if !self.stretch => k,
            Side::Between => {
                let (lo0, hi0) = (s0.0, a.duration.0 - e0.0);
                let (lo1, hi1) = (s1.0, b.duration.0 - e1.0);
                b.media(if u < lo0 {
                    u
                } else if u > hi0 {
                    hi1.saturating_add(u - hi0)
                } else {
                    lo1.saturating_add(share(u - lo0, hi0 - lo0, hi1 - lo1))
                })
            }
        }
    }

    fn apply(&self, p: &mut Param) {
        if p.keyframes.is_empty() {
            // animation was turned off: nothing comes back
            p.loose = None;
            return;
        }
        let loose = p.loose.take().map(|b| *b).unwrap_or_default();
        let side = |k: &Keyframe| if loose.free.contains(&k.time) { Side::Between } else { self.side(&self.from, k.time) };
        let anchored = p.keyframes.iter().any(|k| side(k) != Side::Between);
        let mut kept = LooseKeys::default();
        let mut keys = Vec::with_capacity(p.keyframes.len());
        for mut k in std::mem::take(&mut p.keyframes) {
            let of = side(&k);
            k.time = self.time(k.time, of);
            if of == Side::Between && !self.stretch && self.side(&self.to, k.time) != Side::Between {
                if anchored {
                    kept.parked.push(k);
                    continue;
                }
                kept.free.push(k.time);
            }
            keys.push(k);
        }
        for k in loose.parked {
            let room = self.side(&self.to, k.time) == Side::Between;
            if (room || !anchored) && !keys.iter().any(|x| x.time == k.time) {
                if !room {
                    kept.free.push(k.time);
                }
                keys.push(k);
            } else {
                kept.parked.push(k);
            }
        }
        keys.sort_by_key(|k| k.time);
        // squeezed into a very short clip, two can land on one tick
        for i in 1..keys.len() {
            if keys[i].time <= keys[i - 1].time {
                keys[i].time = Tick(keys[i - 1].time.0.saturating_add(1));
            }
        }
        p.keyframes = keys;
        p.loose = (!kept.is_empty()).then(|| Box::new(kept));
    }
}

impl TrackItem {
    /// The clip's start and end anchors, if it has any. A graphic from an older project (or a source
    /// graphic, whose layers other clips share) keeps those of its layers in its own settings.
    pub fn time_anchors(&self) -> Option<(Tick, Tick)> {
        if let Some(a) = &self.anchors {
            return Some((a.start, a.end));
        }
        let g = self.graphic.as_deref().filter(|g| g.has_responsive_time())?;
        let r = 1.0 / Placement::of(self).rate();
        Some((Tick(scaled(g.intro.0, r)), Tick(scaled(g.outro.0, r))))
    }

    /// [`TrackItem::time_anchors`] as far as they reach in the clip at its length now: shorter, in
    /// proportion, when both do not fit; zero for none.
    pub fn anchor_reach(&self) -> (Tick, Tick) {
        self.time_anchors().map_or((Tick::ZERO, Tick::ZERO), |(s, e)| regions(s, e, self.duration))
    }

    /// Hold the keyframes in the first `start` and the last `end` of the clip to its ends (both 0:
    /// none). `shared_layers`: the graphic's layers are shared with other clips, so their keyframes
    /// stay as they are and are read through the graphic's own settings.
    pub fn set_anchors(&mut self, start: Tick, end: Tick, shared_layers: bool) {
        let d = self.duration.0.max(0);
        let start = Tick(start.0.clamp(0, d));
        let end = Tick(end.0.clamp(0, if start == Tick::ZERO { d } else { (d - gap(d) - start.0).max(0) }));
        if shared_layers {
            self.set_layer_anchors(start, end);
        } else {
            self.adopt_layer_anchors();
        }
        let old = self.anchors.map_or((Tick::ZERO, Tick::ZERO), |a| (a.start, a.end));
        if start == Tick::ZERO && end == Tick::ZERO {
            self.anchors = None;
            self.for_each_param(true, |p| p.loose = None);
            return;
        }
        let at = Placement::of(self);
        // what an anchor now covers is anchored, whatever brought it there
        let was = Move { from: at, to: at, start: old.0, end: old.1, stretch: false };
        let now = Move { from: at, to: at, start, end, stretch: false };
        let layers = !shared_layers;
        self.for_each_param(layers, |p| {
            if let Some(l) = &mut p.loose {
                l.free.retain(|t| match was.side(&at, *t) {
                    Side::Start => start == old.0,
                    Side::End => end == old.1,
                    Side::Between => false,
                });
            }
            now.apply(p);
        });
        self.anchors = Some(TimeAnchors { start, end, placed: at });
    }

    /// After an edit: when the clip shows another stretch of its media than its keyframes were laid
    /// out for, move them ([`TimeAnchors`]). `stretch`: the clip has no picture of its own (a
    /// graphic), so what is between the anchors stretches with it. Returns whether it did.
    pub fn settle_anchors(&mut self, stretch: bool) -> bool {
        let Some(a) = self.anchors else { return false };
        let to = Placement::of(self);
        if a.placed == to {
            return false;
        }
        let layers = !self.graphic.as_deref().is_some_and(GraphicMeta::has_responsive_time);
        let m = Move { from: a.placed, to, start: a.start, end: a.end, stretch };
        self.for_each_param(layers, |p| m.apply(p));
        self.anchors = Some(TimeAnchors { placed: to, ..a });
        true
    }

    /// Give the graphic's own settings the anchors, for its layers: what a source graphic shares.
    pub fn share_layer_anchors(&mut self) {
        if let Some((s, e)) = self.time_anchors() {
            self.set_layer_anchors(s, e);
        }
    }

    fn set_layer_anchors(&mut self, start: Tick, end: Tick) {
        let at = Placement::of(self);
        let mut g = self.graphic.as_deref().cloned().unwrap_or_default();
        if !g.has_responsive_time() {
            g.design_in = at.source_in;
            g.design_duration = Tick(at.media_len());
        }
        (g.intro, g.outro) = (Tick(scaled(start.0, at.rate())), Tick(scaled(end.0, at.rate())));
        if g.intro == Tick::ZERO && g.outro == Tick::ZERO {
            (g.design_in, g.design_duration) = (Tick::ZERO, Tick::ZERO);
        }
        self.graphic = (!g.is_empty()).then(|| Box::new(g));
    }

    /// Take over the anchors a graphic keeps in its own settings: its layers' keyframes move to
    /// where those settings show them now.
    pub fn adopt_layer_anchors(&mut self) {
        let Some(g) = self.graphic.as_deref().filter(|g| g.has_responsive_time()).cloned() else { return };
        let at = Placement::of(self);
        let from = Placement { source_in: g.design_in, duration: g.design_duration, speed: 1.0, reverse: false };
        let to = Placement { source_in: at.source_in, duration: Tick(at.media_len()), speed: 1.0, reverse: false };
        let m = Move { from, to, start: g.intro, end: g.outro, stretch: true };
        for e in self.effects.iter_mut().filter(|e| graphic::is_layer(e)) {
            e.params.values_mut().for_each(|p| m.apply(p));
        }
        let r = 1.0 / at.rate();
        self.anchors.get_or_insert(TimeAnchors { start: Tick(scaled(g.intro.0, r)), end: Tick(scaled(g.outro.0, r)), placed: at });
        let g = GraphicMeta { intro: Tick::ZERO, outro: Tick::ZERO, design_in: Tick::ZERO, design_duration: Tick::ZERO, ..g };
        self.graphic = (!g.is_empty()).then(|| Box::new(g));
    }

    /// Whatever the clip showed at media time `t` is at `t - delta` from now on (its media starts
    /// later): its in point, frame hold and keyframes follow.
    pub fn shift_media_time(&mut self, delta: Tick) {
        self.source_in -= delta;
        if let Some(h) = &mut self.frame_hold {
            *h -= delta;
        }
        if let Some(a) = &mut self.anchors {
            a.placed.source_in -= delta;
        }
        for p in self.effects.iter_mut().flat_map(|e| e.params.values_mut().chain(e.masks.iter_mut().flat_map(|m| m.params_mut()))) {
            p.keyframes.iter_mut().for_each(|k| k.time -= delta);
            if let Some(l) = &mut p.loose {
                l.parked.iter_mut().for_each(|k| k.time -= delta);
                l.free.iter_mut().for_each(|t| *t -= delta);
            }
        }
    }

    /// Every parameter whose keyframes follow the clip, its masks' too: not Time Remapping, which
    /// is about the media itself; `layers`: a graphic's layers as well.
    fn for_each_param(&mut self, layers: bool, mut f: impl FnMut(&mut Param)) {
        for e in self.effects.iter_mut().filter(|e| e.effect != "time_remap" && (layers || !graphic::is_layer(e))) {
            e.params.values_mut().for_each(&mut f);
            e.masks.iter_mut().flat_map(|m| m.params_mut()).for_each(&mut f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Interpolation, ParamValue};

    const SEC: i64 = filmcraft_time::TICKS_PER_SECOND;

    fn secs(s: f64) -> Tick {
        Tick::from_seconds_f64(s)
    }

    /// A 10 s clip showing its media from 20 s, whose Scale has keyframes at these clip seconds.
    fn clip(keys: &[f64]) -> TrackItem {
        let mut p = crate::Project::new("anchors");
        let g = p.add_item("Graphic", crate::Label::Rose, crate::ItemKind::Graphic { width: 192, height: 108, rate: filmcraft_time::FrameRate::FPS_60 }, None);
        let range = filmcraft_time::TimeRange::new(secs(20.0), secs(10.0));
        let mut it = p.make_track_item(g, crate::TrackKind::Video, secs(5.0), range, filmcraft_time::FrameRate::FPS_60).unwrap();
        let scale = it.effect_mut("motion").unwrap().params.get_mut("scale").unwrap();
        scale.keyframes = keys.iter().enumerate().map(|(i, k)| Keyframe::new(secs(20.0 + k), ParamValue::Float(100.0 + i as f64))).collect();
        it
    }
    fn scale(it: &TrackItem) -> &Param {
        it.effect("motion").unwrap().param("scale").unwrap()
    }
    /// The keyframes as (seconds after the clip's start, value).
    fn keys(it: &TrackItem) -> Vec<(f64, f64)> {
        let at = Placement::of(it);
        let r = |s: f64| (s * 1000.0).round() / 1000.0;
        scale(it).keyframes.iter().map(|k| (r(at.offset(k.time) as f64 / SEC as f64), k.value.as_f64().unwrap())).collect()
    }
    fn trim_head(it: &mut TrackItem, s: f64) {
        it.start += secs(s);
        it.source_in += secs(s * it.speed);
        it.duration -= secs(s);
    }

    #[test]
    fn keyframes_under_an_anchor_follow_the_clips_ends() {
        let mut it = clip(&[0.0, 1.0, 5.0, 9.0, 10.0]);
        it.set_anchors(secs(1.0), secs(1.0), false);
        assert_eq!(keys(&it), keys(&clip(&[0.0, 1.0, 5.0, 9.0, 10.0])), "setting them moves nothing");
        trim_head(&mut it, 2.0);
        assert!(it.settle_anchors(false));
        assert_eq!(keys(&it), [(0.0, 100.0), (1.0, 101.0), (3.0, 102.0), (7.0, 103.0), (8.0, 104.0)], "the middle one stays on its picture");
        it.duration += secs(4.0);
        it.settle_anchors(false);
        assert_eq!(keys(&it), [(0.0, 100.0), (1.0, 101.0), (3.0, 102.0), (11.0, 103.0), (12.0, 104.0)]);
        assert!(!it.settle_anchors(false), "nothing left to do");
    }

    #[test]
    fn one_anchor_leaves_the_other_end_alone() {
        let mut it = clip(&[0.0, 1.0, 9.0, 10.0]);
        it.set_anchors(secs(1.0), Tick::ZERO, false);
        trim_head(&mut it, 2.0);
        it.settle_anchors(false);
        assert_eq!(keys(&it), [(0.0, 100.0), (1.0, 101.0), (7.0, 102.0), (8.0, 103.0)], "those at the end stay on their picture");
    }

    /// A trim that takes the picture a keyframe belongs to away puts it aside, and one that brings
    /// it back brings the keyframe back, exactly.
    #[test]
    fn trimming_there_and_back_restores_every_keyframe() {
        for (start, end) in [(1.0, 1.0), (1.0, 0.0), (0.0, 1.0), (4.0, 4.0)] {
            for at in [&[0.0, 0.5, 5.0, 9.5, 10.0][..], &[5.0, 6.0], &[0.0, 4.9], &[8.9]] {
                let mut it = clip(at);
                it.set_anchors(secs(start), secs(end), false);
                let before = it.clone();
                for (head, len) in [(3.0, 4.0), (4.8, 5.2), (0.0, 0.1), (9.0, 1.0), (6.0, 12.0)] {
                    it.source_in = before.source_in + secs(head);
                    it.duration = secs(len);
                    it.settle_anchors(false);
                    let times: Vec<_> = scale(&it).keyframes.iter().map(|k| k.time).collect();
                    assert!(!times.is_empty() && times.windows(2).all(|w| w[0] < w[1]), "in order: {times:?}");
                }
                (it.source_in, it.duration) = (before.source_in, before.duration);
                it.settle_anchors(false);
                assert_eq!(keys(&it), keys(&before), "{start} {end} {at:?}");
                assert!(scale(&it).loose.is_none());
            }
        }
    }

    /// With no keyframe of its own under the anchor, a parameter keeps the value its picture has.
    #[test]
    fn a_keyframe_a_trim_reaches_is_not_anchored_by_it() {
        let mut it = clip(&[5.0]);
        it.set_anchors(secs(1.0), Tick::ZERO, false);
        trim_head(&mut it, 4.8);
        it.settle_anchors(false);
        assert_eq!(keys(&it), [(0.2, 100.0)]);
        trim_head(&mut it, 3.0);
        it.settle_anchors(false);
        assert_eq!(keys(&it), [(-2.8, 100.0)], "it did not come along");
        it.set_anchors(secs(2.0), Tick::ZERO, false);
        it.source_in -= secs(3.0);
        it.duration += secs(3.0);
        it.settle_anchors(false);
        assert_eq!(keys(&it), [(-2.8, 100.0)], "until the anchor is set over it");
    }

    #[test]
    fn both_ends_hold_through_speed_and_reverse() {
        for (speed, reverse) in [(2.0, false), (0.3, false), (1.0, true), (0.37, true)] {
            let mut it = clip(&[0.0, 0.5, 9.5, 10.0]);
            it.set_anchors(secs(0.5), secs(0.5), false);
            (it.speed, it.reverse, it.duration) = (speed, reverse, secs(10.0 / speed));
            it.settle_anchors(false);
            let mut got = keys(&it);
            got.sort_by(|a, b| a.0.total_cmp(&b.0));
            let d = (10_000.0 / speed).round() / 1000.0;
            let r = |s: f64| (s * 1000.0).round() / 1000.0;
            assert_eq!(got, [(0.0, 100.0), (0.5, 101.0), (r(d - 0.5), 102.0), (d, 103.0)], "{speed} {reverse}");
        }
    }

    #[test]
    fn a_graphics_middle_stretches_with_it() {
        let mut it = clip(&[0.0, 1.0, 5.0, 9.0, 10.0]);
        it.set_anchors(secs(1.0), secs(1.0), false);
        it.duration = secs(18.0);
        it.settle_anchors(true);
        assert_eq!(keys(&it), [(0.0, 100.0), (1.0, 101.0), (9.0, 102.0), (17.0, 103.0), (18.0, 104.0)]);
    }

    #[test]
    fn turning_the_anchors_or_the_animation_off_forgets_what_was_put_aside() {
        let mut it = clip(&[0.0, 5.0]);
        it.set_anchors(secs(1.0), Tick::ZERO, false);
        trim_head(&mut it, 6.0);
        it.settle_anchors(false);
        assert_eq!((keys(&it), scale(&it).loose.is_some()), (vec![(0.0, 100.0)], true));
        let mut off = it.clone();
        off.effect_mut("motion").unwrap().params.get_mut("scale").unwrap().keyframes.clear();
        trim_head(&mut off, -6.0);
        off.settle_anchors(false);
        assert!(!scale(&off).is_animated() && scale(&off).loose.is_none());
        it.set_anchors(Tick::ZERO, Tick::ZERO, false);
        assert!(it.anchors.is_none() && scale(&it).loose.is_none());
    }

    /// Settings of an older project's graphic move into the clip without the picture changing.
    #[test]
    fn a_graphics_own_intro_and_outro_become_anchors() {
        let mut it = clip(&[]);
        let mut layer = graphic::new_text_layer("Title", filmcraft_geom::Vec2::new(10.0, 10.0), 20.0);
        layer.params.get_mut("opacity").unwrap().keyframes = [(20.0, 0.0), (21.0, 100.0), (24.0, 100.0), (25.0, 0.0)]
            .map(|(t, v)| Keyframe { interp: Interpolation::Linear, ..Keyframe::new(secs(t), ParamValue::Float(v)) })
            .into();
        it.effects.push(layer);
        it.graphic =
            Some(Box::new(GraphicMeta { intro: secs(1.0), outro: secs(1.0), design_in: secs(20.0), design_duration: secs(5.0), ..Default::default() }));
        assert_eq!(it.time_anchors(), Some((secs(1.0), secs(1.0))));
        let old = it.clone();
        it.set_anchors(secs(1.0), secs(1.0), false);
        assert!(it.graphic.is_none() && it.anchors.is_some());
        let shown = |it: &TrackItem, m: Tick| it.effects.last().unwrap().f64_at("opacity", m);
        for i in 0..=100 {
            let u = secs(i as f64 / 10.0);
            let was = shown(&old, crate::graphic_design::remap_time(old.graphic.as_deref().unwrap(), u, old.duration));
            assert!((was - shown(&it, it.source_in + u)).abs() < 1e-6, "at {i}/10 s");
        }
    }
}
