//! Keyframed parameters.
//!
//! A parameter is a static value or a list of keyframes (ticks of the clip's media). Interpolation per
//! keyframe governs the segment leaving it: Linear, Hold, Bezier (with influence/speed handles),
//! Auto Bezier, Continuous Bezier, Ease In/Out (Bezier presets) — Premiere's temporal set.

use filmcraft_geom::Vec2;
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ParamValue {
    Float(f64),
    /// A point. A coordinate may be NaN: point parameters use NaN for "auto" (the frame or source
    /// centre) until [`crate::resolve_auto_points`] fills it in. JSON has no NaN and writes it as
    /// `null`, so `null` reads back as NaN here, and only here: a `null` coordinate anywhere else
    /// in a project (a mask vertex, a layer rectangle) is still a damaged file.
    Vec2(#[serde(deserialize_with = "point_or_auto")] Vec2),
    Color([f32; 4]),
    Bool(bool),
    Choice(u32),
    Text(String),
    /// Curve control points (x, y) in 0..1, sorted by x (Color Grading curves).
    Curve(Vec<[f32; 2]>),
    /// A mask path (Bézier vertices in clip pixels); interpolates vertex-wise.
    Path(crate::mask::MaskPath),
}

/// Read a point parameter's value, taking a `null` coordinate as NaN ("auto").
fn point_or_auto<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec2, D::Error> {
    fn nan_if_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        Ok(Option::<f64>::deserialize(d)?.unwrap_or(f64::NAN))
    }
    #[derive(Deserialize)]
    struct Point {
        #[serde(deserialize_with = "nan_if_null")]
        x: f64,
        #[serde(deserialize_with = "nan_if_null")]
        y: f64,
    }
    let p = Point::deserialize(d)?;
    Ok(Vec2::new(p.x, p.y))
}

impl ParamValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            ParamValue::Float(v) => Some(*v),
            ParamValue::Choice(c) => Some(*c as f64),
            ParamValue::Bool(b) => Some(*b as u8 as f64),
            _ => None,
        }
    }
    pub fn as_vec2(&self) -> Option<Vec2> {
        match self {
            ParamValue::Vec2(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_color(&self) -> Option<[f32; 4]> {
        match self {
            ParamValue::Color(c) => Some(*c),
            _ => None,
        }
    }
    pub fn as_curve(&self) -> Option<&[[f32; 2]]> {
        match self {
            ParamValue::Curve(c) => Some(c),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ParamValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
    /// Whether values of this kind can be interpolated (others hold).
    pub fn interpolates(&self) -> bool {
        matches!(self, ParamValue::Float(_) | ParamValue::Vec2(_) | ParamValue::Color(_) | ParamValue::Path(_))
    }
    pub fn as_path(&self) -> Option<&crate::mask::MaskPath> {
        match self {
            ParamValue::Path(p) => Some(p),
            _ => None,
        }
    }
    fn components(&self) -> Vec<f64> {
        match self {
            ParamValue::Float(v) => vec![*v],
            ParamValue::Vec2(v) => vec![v.x, v.y],
            ParamValue::Color(c) => c.iter().map(|&x| x as f64).collect(),
            ParamValue::Path(p) => p.components(),
            _ => vec![],
        }
    }
    fn from_components(template: &ParamValue, c: &[f64]) -> ParamValue {
        match template {
            ParamValue::Float(_) => ParamValue::Float(c[0]),
            ParamValue::Vec2(_) => ParamValue::Vec2(Vec2::new(c[0], c[1])),
            ParamValue::Color(_) => ParamValue::Color([c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32]),
            ParamValue::Path(p) => ParamValue::Path(p.with_components(c)),
            other => other.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interpolation {
    #[default]
    Linear,
    Hold,
    Bezier,
    AutoBezier,
    ContinuousBezier,
    EaseIn,
    EaseOut,
}

impl Interpolation {
    pub const ALL: [Interpolation; 7] = [
        Interpolation::Linear,
        Interpolation::Bezier,
        Interpolation::AutoBezier,
        Interpolation::ContinuousBezier,
        Interpolation::Hold,
        Interpolation::EaseIn,
        Interpolation::EaseOut,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Interpolation::Linear => "Linear",
            Interpolation::Hold => "Hold",
            Interpolation::Bezier => "Bezier",
            Interpolation::AutoBezier => "Auto Bezier",
            Interpolation::ContinuousBezier => "Continuous Bezier",
            Interpolation::EaseIn => "Ease In",
            Interpolation::EaseOut => "Ease Out",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    /// Time in the clip's media (its first frame shows `source_in`), so a trim leaves it in place.
    pub time: Tick,
    pub value: ParamValue,
    /// Interpolation of the segment leaving this keyframe.
    pub interp: Interpolation,
    /// Temporal ease: influence (0..1) of the outgoing/incoming handles.
    #[serde(default = "default_influence")]
    pub out_influence: f64,
    #[serde(default = "default_influence")]
    pub in_influence: f64,
    /// VixL: how far the outgoing handle rises, as a fraction of the change to the next keyframe
    /// (0 = flat, the ease; above 0 leaves fast; below 0 first moves away). With `out_influence`
    /// it is the first control point of the segment's curve, as in CSS `cubic-bezier(x1, y1, …)`.
    /// None: the interpolation's own handle. Set by the keyframe curve presets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_rise: Option<f64>,
    /// VixL: how far the incoming handle sits below this keyframe's value, as a fraction of the
    /// change from the previous one (0 = flat; below 0 overshoots and settles back). The second
    /// control point is `(1 - in_influence, 1 - in_rise)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_rise: Option<f64>,
}

fn default_influence() -> f64 {
    1.0 / 3.0
}

/// How far a curve preset's handles may rise or sink (a fraction of the change): far enough for a
/// strong overshoot, bounded so a hostile file cannot make values run away.
pub const MAX_RISE: f64 = 4.0;

impl Keyframe {
    pub fn new(time: Tick, value: ParamValue) -> Self {
        Self {
            time,
            value,
            interp: Interpolation::Linear,
            out_influence: default_influence(),
            in_influence: default_influence(),
            out_rise: None,
            in_rise: None,
        }
    }
    /// Back to the interpolation's own handles (choosing an interpolation does this).
    pub fn clear_rise(&mut self) {
        self.out_rise = None;
        self.in_rise = None;
    }
}

/// A (possibly animated) parameter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub value: ParamValue,
    /// Sorted by time. Empty = static.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyframes: Vec<Keyframe>,
    /// VixL: keyframes the clip's start and end anchors have no hold on ([`crate::anchors`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loose: Option<Box<crate::anchors::LooseKeys>>,
}

impl Param {
    pub fn new(value: ParamValue) -> Self {
        Self { value, keyframes: Vec::new(), loose: None }
    }
    pub fn is_animated(&self) -> bool {
        !self.keyframes.is_empty()
    }
    /// Apply `f` to the static value and every keyframe value.
    pub fn map_values(&mut self, f: impl Fn(ParamValue) -> ParamValue) {
        self.value = f(std::mem::replace(&mut self.value, ParamValue::Float(0.0)));
        for k in &mut self.keyframes {
            k.value = f(std::mem::replace(&mut k.value, ParamValue::Float(0.0)));
        }
    }

    /// Set a value at `t`: updates the static value, or adds/replaces a keyframe when animated.
    pub fn set_at(&mut self, t: Tick, value: ParamValue) {
        if self.keyframes.is_empty() {
            self.value = value;
            return;
        }
        match self.keyframes.binary_search_by_key(&t, |k| k.time) {
            Ok(i) => self.keyframes[i].value = value,
            Err(i) => {
                let interp = i.checked_sub(1).and_then(|j| self.keyframes.get(j)).map(|k| k.interp).unwrap_or_default();
                let mut k = Keyframe::new(t, value);
                k.interp = interp;
                self.keyframes.insert(i, k);
            }
        }
    }

    /// Toggle animation (the stopwatch): on → one keyframe at `t` with the current value; off → keep value at `t`.
    pub fn toggle_animation(&mut self, t: Tick) {
        if self.keyframes.is_empty() {
            self.keyframes.push(Keyframe::new(t, self.value.clone()));
        } else {
            self.value = self.value_at(t);
            self.keyframes.clear();
        }
    }

    pub fn add_keyframe(&mut self, t: Tick) {
        let v = self.value_at(t);
        if self.keyframes.is_empty() {
            self.value = v.clone();
        }
        self.set_at_force(t, v);
    }

    /// Add or replace a keyframe at `t` (the parameter becomes animated).
    pub fn put_keyframe(&mut self, t: Tick, value: ParamValue) {
        self.set_at_force(t, value);
    }

    fn set_at_force(&mut self, t: Tick, value: ParamValue) {
        match self.keyframes.binary_search_by_key(&t, |k| k.time) {
            Ok(i) => self.keyframes[i].value = value,
            Err(i) => self.keyframes.insert(i, Keyframe::new(t, value)),
        }
    }

    pub fn remove_keyframe_at(&mut self, t: Tick) -> bool {
        if let Ok(i) = self.keyframes.binary_search_by_key(&t, |k| k.time) {
            let removed = self.keyframes.remove(i);
            if self.keyframes.is_empty() {
                self.value = removed.value;
            }
            true
        } else {
            false
        }
    }

    /// Evaluate at media time `t` ([`TrackItem::effect_time_at`](crate::TrackItem::effect_time_at)).
    pub fn value_at(&self, t: Tick) -> ParamValue {
        let k = &self.keyframes;
        if k.is_empty() {
            return self.value.clone();
        }
        if t <= k[0].time {
            return k[0].value.clone();
        }
        let last = &k[k.len() - 1];
        if t >= last.time {
            return last.value.clone();
        }
        let i = match k.binary_search_by_key(&t, |kf| kf.time) {
            Ok(i) => return k[i].value.clone(),
            Err(i) => i - 1,
        };
        let (a, b) = (&k[i], &k[i + 1]);
        if a.interp == Interpolation::Hold || !a.value.interpolates() {
            return a.value.clone();
        }
        let span = (b.time - a.time).0 as f64;
        let u = (t - a.time).0 as f64 / span;
        let e = ease(a, b, u);
        let ca = a.value.components();
        let cb = b.value.components();
        if ca.len() != cb.len() {
            // e.g. mask paths with different vertex counts: hold
            return a.value.clone();
        }
        let c: Vec<f64> = ca.iter().zip(&cb).map(|(x, y)| x + (y - x) * e).collect();
        ParamValue::from_components(&a.value, &c)
    }

    pub fn f64_at(&self, t: Tick) -> f64 {
        self.value_at(t).as_f64().unwrap_or(0.0)
    }

    /// Borrowing text evaluation for read-only observers (the Program monitor's IME producer).
    ///
    /// Text parameters never interpolate, so the result is the applicable static or keyframed
    /// `ParamValue::Text`; an interpolating non-text value yields `None`. Unlike
    /// [`Self::value_at`] this does not clone the document-sized string.
    pub fn text_ref_at(&self, t: Tick) -> Option<&str> {
        fn text(v: &ParamValue) -> Option<&str> {
            match v {
                ParamValue::Text(s) => Some(s.as_str()),
                _ => None,
            }
        }
        let k = &self.keyframes;
        if k.is_empty() {
            return text(&self.value);
        }
        if t <= k[0].time {
            return text(&k[0].value);
        }
        let last = &k[k.len() - 1];
        if t >= last.time {
            return text(&last.value);
        }
        let i = match k.binary_search_by_key(&t, |kf| kf.time) {
            Ok(i) => return text(&k[i].value),
            Err(i) => i - 1,
        };
        // Hold semantics match `value_at`: non-interpolating values (including text) stay until
        // the next keyframe; an interpolating segment never evaluates to text.
        if k[i].interp == Interpolation::Hold || !k[i].value.interpolates() { text(&k[i].value) } else { None }
    }

    /// Allocation-free [`Param::f64_at`] for scalar parameters (Float / Choice / Bool), for
    /// per-sample evaluation in the audio mixer. Non-scalar values evaluate to 0.
    pub fn scalar_at(&self, t: Tick) -> f64 {
        let k = &self.keyframes;
        let s = |v: &ParamValue| v.as_f64().unwrap_or(0.0);
        if k.is_empty() {
            return s(&self.value);
        }
        if t <= k[0].time {
            return s(&k[0].value);
        }
        let last = &k[k.len() - 1];
        if t >= last.time {
            return s(&last.value);
        }
        let i = match k.binary_search_by_key(&t, |kf| kf.time) {
            Ok(i) => return s(&k[i].value),
            Err(i) => i - 1,
        };
        let (a, b) = (&k[i], &k[i + 1]);
        let (va, vb) = (s(&a.value), s(&b.value));
        if a.interp == Interpolation::Hold || !matches!(a.value, ParamValue::Float(_)) {
            return va;
        }
        let u = (t - a.time).0 as f64 / (b.time - a.time).0 as f64;
        va + (vb - va) * ease(a, b, u)
    }

    pub fn vec2_at(&self, t: Tick) -> Vec2 {
        self.value_at(t).as_vec2().unwrap_or_default()
    }

    /// Previous/next keyframe times for navigation.
    pub fn prev_keyframe(&self, t: Tick) -> Option<Tick> {
        self.keyframes.iter().rev().map(|k| k.time).find(|&k| k < t)
    }
    pub fn next_keyframe(&self, t: Tick) -> Option<Tick> {
        self.keyframes.iter().map(|k| k.time).find(|&k| k > t)
    }
}

/// The control points `[x1, y1, x2, y2]` of the curve from `a` to `b` in normalized (time, value)
/// space, or None when the segment is linear.
fn control_points(a: &Keyframe, b: &Keyframe) -> Option<[f64; 4]> {
    let rise = |r: Option<f64>| r.filter(|r| r.is_finite()).map(|r| r.clamp(-MAX_RISE, MAX_RISE));
    let (out_rise, in_rise) = (rise(a.out_rise), rise(b.in_rise));
    let out_ease =
        out_rise.is_some() || matches!(a.interp, Interpolation::Bezier | Interpolation::AutoBezier | Interpolation::ContinuousBezier | Interpolation::EaseOut);
    let in_ease = in_rise.is_some()
        || matches!(b.interp, Interpolation::Bezier | Interpolation::AutoBezier | Interpolation::ContinuousBezier | Interpolation::EaseIn)
        || matches!(a.interp, Interpolation::Bezier | Interpolation::ContinuousBezier);
    if !out_ease && !in_ease {
        return None;
    }
    // flat handles = ease (velocity 0), unless a curve preset raised them
    let x1 = if out_ease { a.out_influence.clamp(0.01, 1.0) } else { 1.0 / 3.0 };
    let y1 = if out_ease { out_rise.unwrap_or(0.0) } else { 1.0 / 3.0 };
    let x2 = if in_ease { 1.0 - b.in_influence.clamp(0.01, 1.0) } else { 2.0 / 3.0 };
    let y2 = if in_ease { 1.0 - in_rise.unwrap_or(0.0) } else { 2.0 / 3.0 };
    Some([x1, y1, x2, y2])
}

/// Temporal easing for u∈[0,1] between two keyframes (1D cubic Bezier in time/value space).
pub fn ease(a: &Keyframe, b: &Keyframe, u: f64) -> f64 {
    match control_points(a, b) {
        Some([x1, y1, x2, y2]) => cubic_bezier_y_for_x(x1, y1, x2, y2, u),
        None => u,
    }
}

/// VixL: the shape of the segment from `a` to `b` as `cubic-bezier(x1, y1, x2, y2)` in normalized
/// time and value (a straight line is `[1/3, 1/3, 2/3, 2/3]`), or None when it holds `a`'s value.
pub fn segment_curve(a: &Keyframe, b: &Keyframe) -> Option<[f64; 4]> {
    if a.interp == Interpolation::Hold {
        return None;
    }
    Some(control_points(a, b).unwrap_or([1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0]))
}

/// VixL: give the segment from `a` to `b` the curve `[x1, y1, x2, y2]` (None: hold `a`'s value),
/// keeping both keyframes' times and values. Influences are kept in 0.01..1 and rises in
/// ±[`MAX_RISE`]; a non-finite point is refused.
pub fn set_segment_curve(a: &mut Keyframe, b: &mut Keyframe, curve: Option<[f64; 4]>) -> bool {
    let Some([x1, y1, x2, y2]) = curve else {
        a.interp = Interpolation::Hold;
        a.out_rise = None;
        return true;
    };
    if ![x1, y1, x2, y2].iter().all(|v| v.is_finite()) {
        return false;
    }
    if a.interp == Interpolation::Hold {
        a.interp = Interpolation::Linear;
    }
    a.out_influence = x1.clamp(0.01, 1.0);
    a.out_rise = Some(y1.clamp(-MAX_RISE, MAX_RISE));
    b.in_influence = (1.0 - x2).clamp(0.01, 1.0);
    b.in_rise = Some((1.0 - y2).clamp(-MAX_RISE, MAX_RISE));
    true
}

/// Solve a CSS-style cubic-bezier(x1,y1,x2,y2) for y at x (Newton + bisection).
pub fn cubic_bezier_y_for_x(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    let bx = |s: f64| 3.0 * (1.0 - s) * (1.0 - s) * s * x1 + 3.0 * (1.0 - s) * s * s * x2 + s * s * s;
    let by = |s: f64| 3.0 * (1.0 - s) * (1.0 - s) * s * y1 + 3.0 * (1.0 - s) * s * s * y2 + s * s * s;
    let dbx = |s: f64| 3.0 * (1.0 - s) * (1.0 - s) * x1 + 6.0 * (1.0 - s) * s * (x2 - x1) + 3.0 * s * s * (1.0 - x2);
    let mut s = x;
    for _ in 0..8 {
        let d = dbx(s);
        if d.abs() < 1e-9 {
            break;
        }
        let ns = s - (bx(s) - x) / d;
        if !(0.0..=1.0).contains(&ns) {
            break;
        }
        s = ns;
    }
    if (bx(s) - x).abs() > 1e-7 {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..60 {
            s = (lo + hi) / 2.0;
            if bx(s) < x { lo = s } else { hi = s }
        }
    }
    by(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VixL: a segment given a curve evaluates on that curve (overshooting where the curve does),
    /// reads it back, and an interpolation chosen afterwards replaces it.
    #[test]
    fn a_segment_curve_shapes_the_values_between_two_keyframes() {
        let mut p = Param::new(ParamValue::Float(0.0));
        p.toggle_animation(Tick(0));
        p.set_at(Tick(1000), ParamValue::Float(100.0));
        let linear = p.f64_at(Tick(200));
        let (a, b) = p.keyframes.split_at_mut(1);
        // fast out of the first keyframe, overshooting the second before settling on it
        let curve = [0.3, 1.6, 0.6, 1.0];
        assert!(set_segment_curve(&mut a[0], &mut b[0], Some(curve)));
        assert!(p.f64_at(Tick(200)) > linear + 20.0, "it leaves faster than a straight line");
        assert!((0..1000).step_by(10).any(|t| p.f64_at(Tick(t)) > 100.5), "it overshoots");
        assert!((p.f64_at(Tick(1000)) - 100.0).abs() < 1e-9 && p.f64_at(Tick(0)).abs() < 1e-9, "the keyframes keep their values");
        let back = segment_curve(&p.keyframes[0], &p.keyframes[1]).unwrap();
        assert!(back.iter().zip(curve).all(|(x, y)| (x - y).abs() < 1e-9), "{back:?}");
        p.keyframes[0].clear_rise();
        p.keyframes[1].clear_rise();
        assert!((p.f64_at(Tick(200)) - linear).abs() < 1e-9, "cleared, the segment is linear again");
        let (a, b) = p.keyframes.split_at_mut(1);
        assert!(!set_segment_curve(&mut a[0], &mut b[0], Some([f64::NAN, 0.0, 1.0, 1.0])));
        assert!(set_segment_curve(&mut a[0], &mut b[0], None));
        assert_eq!(p.f64_at(Tick(999)), 0.0, "a hold segment keeps the first value");
    }

    #[test]
    fn linear_and_hold() {
        let mut p = Param::new(ParamValue::Float(0.0));
        p.toggle_animation(Tick(0));
        p.set_at(Tick(100), ParamValue::Float(10.0));
        assert_eq!(p.f64_at(Tick(50)), 5.0);
        assert_eq!(p.f64_at(Tick(-5)), 0.0);
        assert_eq!(p.f64_at(Tick(500)), 10.0);
        p.keyframes[0].interp = Interpolation::Hold;
        assert_eq!(p.f64_at(Tick(99)), 0.0);
    }

    #[test]
    fn set_at_before_first_keyframe_uses_default_interp() {
        let mut p = Param::new(ParamValue::Float(0.0));
        p.toggle_animation(Tick(100));
        p.keyframes[0].interp = Interpolation::Hold;
        p.set_at(Tick(0), ParamValue::Float(5.0));
        assert_eq!(p.keyframes[0].interp, Interpolation::Linear);
        assert_eq!(p.keyframes[1].interp, Interpolation::Hold);
        p.set_at(Tick(200), ParamValue::Float(7.0));
        assert_eq!(p.keyframes[2].interp, Interpolation::Hold);
    }

    #[test]
    fn bezier_eases() {
        let mut p = Param::new(ParamValue::Vec2(Vec2::new(0.0, 0.0)));
        p.toggle_animation(Tick(0));
        p.set_at(Tick(1000), ParamValue::Vec2(Vec2::new(100.0, 50.0)));
        p.keyframes[0].interp = Interpolation::Bezier;
        p.keyframes[1].interp = Interpolation::Bezier;
        let early = p.vec2_at(Tick(100)).x;
        let mid = p.vec2_at(Tick(500)).x;
        assert!(early < 10.0, "ease-in start should be slow: {early}");
        assert!((mid - 50.0).abs() < 1.0, "symmetric ease midpoint: {mid}");
        // monotonic
        let mut last = -1.0;
        for i in 0..=100 {
            let v = p.vec2_at(Tick(i * 10)).x;
            assert!(v >= last - 1e-9);
            last = v;
        }
    }

    #[test]
    fn text_ref_at_borrows_without_cloning_and_holds_non_interpolating_values() {
        let p = Param::new(ParamValue::Text("abc".into()));
        assert_eq!(p.text_ref_at(Tick(0)), Some("abc"));
        let f = Param::new(ParamValue::Float(1.0));
        assert_eq!(f.text_ref_at(Tick(0)), None);
        let mut p = Param::new(ParamValue::Text("a".into()));
        p.toggle_animation(Tick(0));
        p.set_at(Tick(100), ParamValue::Text("b".into()));
        assert_eq!(p.text_ref_at(Tick(50)), Some("a"), "text does not interpolate");
        assert_eq!(p.text_ref_at(Tick(100)), Some("b"));
    }

    #[test]
    fn toggle_off_keeps_value() {
        let mut p = Param::new(ParamValue::Float(1.0));
        p.toggle_animation(Tick(0));
        p.set_at(Tick(10), ParamValue::Float(3.0));
        p.toggle_animation(Tick(5));
        assert!(!p.is_animated());
        assert_eq!(p.value, ParamValue::Float(2.0));
    }
}
