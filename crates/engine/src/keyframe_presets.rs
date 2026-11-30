//! VixL: keyframe curve presets (the Keyframe Interpolation panel).
//!
//! A preset is the shape of the motion between N keyframes: for each of its N − 1 segments, the
//! curve the value follows from one keyframe to the next, as `cubic-bezier(x1, y1, x2, y2)` in
//! normalized time and value (`None`: the segment holds). Applying a preset keeps the keyframes'
//! times and values and gives the segments between them the preset's curves
//! ([`filmcraft_project::keyframe::set_segment_curve`]), so the same preset works on Scale,
//! Position or Opacity, going up or down. A rise above 1 or below 0 overshoots or pulls back first.
//!
//! - **Which keyframes.** The listed keyframes are grouped by parameter; on each parameter they must
//!   be neighbours (no unlisted keyframe between them). A preset of N keyframes applies where each
//!   parameter has exactly N listed; a two-keyframe preset (one curve) also applies to every
//!   segment of a longer run.
//! - **Mirror** turns a curve around in time (`[1 - x2, 1 - y2, 1 - x1, 1 - y1]`, segments in
//!   reverse order): the counterpart of each preset, a fast start becoming a fast finish.
//! - **Library.** The built-in presets are authored here; the user's own (made from selected
//!   keyframes with `keyframePresets.save`) persist in `<data dir>/keyframe-presets.json`:
//!   `{"format": "vixl.keyframe-presets", "version": 1, "presets": [CurvePreset…]}`.
//!
//! Commands: `keyframePresets.list`, `keyframePresets.apply` (undoable), `keyframePresets.save`,
//! `keyframePresets.delete`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use filmcraft_project::ClipId;
use filmcraft_project::keyframe::{segment_curve, set_segment_curve};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad, has_seq, str_p};
use crate::keyframe_move::{Key, Lane, MAX_KEYS, param_mut};
use crate::{EngineError, Result, Session};

pub const FILE_FORMAT: &str = "vixl.keyframe-presets";
const LIBRARY_FILE: &str = "keyframe-presets.json";
/// The longest preset name.
pub const MAX_NAME: usize = 80;
/// The most keyframes a saved preset spans.
pub const MAX_PRESET_KEYS: usize = 64;

/// A curve preset: one curve per segment between its keyframes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurvePreset {
    pub name: String,
    /// `[x1, y1, x2, y2]` per segment, front to back; None holds the segment's first value.
    pub segments: Vec<Option<[f64; 4]>>,
    /// Built-in (authored here, not saved, cannot be deleted).
    #[serde(skip)]
    pub builtin: bool,
}

impl CurvePreset {
    /// How many keyframes it spans.
    pub fn keys(&self) -> usize {
        self.segments.len() + 1
    }

    /// The preset turned around in time: its counterpart.
    pub fn mirrored(&self) -> Self {
        let segments = self.segments.iter().rev().map(|s| s.map(mirror)).collect();
        Self { name: self.name.clone(), segments, builtin: self.builtin }
    }

    fn json(&self) -> Value {
        json!({"name": self.name, "keys": self.keys(), "segments": self.segments, "builtin": self.builtin})
    }

    fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && self.name.chars().count() <= MAX_NAME
            && !self.segments.is_empty()
            && self.keys() <= MAX_PRESET_KEYS
            && self.segments.iter().flatten().all(|c| c.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&c[0]) && (0.0..=1.0).contains(&c[2]))
    }
}

fn mirror([x1, y1, x2, y2]: [f64; 4]) -> [f64; 4] {
    [1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1]
}

/// The built-in presets, each one curve between two keyframes.
pub fn builtin_presets() -> Vec<CurvePreset> {
    const CURVES: [(&str, [f64; 4]); 25] = [
        ("Snap Zoom", [0.16, 1.0, 0.3, 1.0]),
        ("Crash Zoom", [0.7, 0.0, 0.84, 0.0]),
        ("Flash Zoom", [0.05, 0.9, 0.1, 1.0]),
        ("Push Through", [0.45, 0.15, 0.9, 0.35]),
        ("Beat Slam", [0.85, 0.0, 0.15, 1.0]),
        ("Bass Pop", [0.34, 1.56, 0.64, 1.0]),
        ("Kickback", [0.5, -0.5, 0.25, 1.0]),
        ("Recoil", [0.6, -0.35, 0.4, 1.0]),
        ("Whip Brake", [0.15, 0.85, 0.35, 1.1]),
        ("Whip Launch", [0.65, -0.1, 0.85, 0.15]),
        ("Sling Shot", [0.6, -0.6, 0.15, 1.0]),
        ("Switch Rush", [0.5, 0.15, 0.25, 0.9]),
        ("Title Pop", [0.1, 0.95, 0.3, 1.05]),
        ("Soft Reveal", [0.39, 0.575, 0.565, 1.0]),
        ("Rubber Rise", [0.6, -0.3, 0.4, 1.3]),
        ("Magnet Snap", [0.65, 0.0, 0.35, 1.0]),
        ("Velvet Drift", [0.37, 0.0, 0.63, 1.0]),
        ("Lens Glide", [0.25, 0.46, 0.45, 0.94]),
        ("Heavy Lift", [0.55, 0.055, 0.675, 0.19]),
        ("Long Landing", [0.2, 0.7, 0.4, 1.0]),
        ("Speed Ramp", [0.45, 0.25, 0.55, 0.75]),
        ("Slow-Mo Ramp", [0.1, 0.6, 0.9, 0.4]),
        ("Freeze Ramp", [0.0, 0.85, 1.0, 0.15]),
        ("Delayed Glide", [0.9, 0.0, 0.3, 1.0]),
        ("Quick Exit", [0.5, 0.1, 0.9, 0.7]),
    ];
    CURVES.iter().map(|(name, c)| CurvePreset { name: (*name).into(), segments: vec![Some(*c)], builtin: true }).collect()
}

#[derive(Serialize, Deserialize)]
struct PresetFile {
    format: String,
    version: u32,
    presets: Vec<CurvePreset>,
}

/// The user's presets and where they persist.
#[derive(Default)]
pub struct CurveLibrary {
    pub user: Vec<CurvePreset>,
    dir: Option<PathBuf>,
    /// The file could not be read nor set aside: never overwrite it.
    load_failed: bool,
}

impl CurveLibrary {
    /// Persist the user's presets in `data_dir` and load them. An unreadable file is set aside as
    /// `keyframe-presets.json.unreadable`, not overwritten.
    pub fn set_dir(&mut self, data_dir: &Path) {
        self.dir = Some(data_dir.to_path_buf());
        let path = data_dir.join(LIBRARY_FILE);
        let Ok(bytes) = std::fs::read(&path) else { return };
        match serde_json::from_slice::<PresetFile>(&bytes) {
            Ok(f) if f.format == FILE_FORMAT && f.version <= 1 => self.user = f.presets.into_iter().filter(CurvePreset::valid).collect(),
            _ => {
                log::warn!("{}: not a keyframe preset file this version reads", path.display());
                let backup = path.with_extension("json.unreadable");
                if std::fs::rename(&path, &backup).is_err() {
                    self.load_failed = true;
                }
            }
        }
    }

    /// Built-in presets, then the user's.
    pub fn all(&self) -> Vec<CurvePreset> {
        let mut v = builtin_presets();
        v.extend(self.user.iter().cloned());
        v
    }

    pub fn find(&self, name: &str) -> Option<CurvePreset> {
        self.all().into_iter().find(|p| p.name == name)
    }

    fn persist(&self) -> std::result::Result<(), String> {
        if self.load_failed {
            return Err("the keyframe preset file could not be read, so it is left as it is".into());
        }
        let Some(d) = &self.dir else { return Ok(()) };
        let _ = std::fs::create_dir_all(d);
        let f = PresetFile { format: FILE_FORMAT.into(), version: 1, presets: self.user.clone() };
        let bytes = serde_json::to_vec_pretty(&f).map_err(|e| e.to_string())?;
        filmcraft_format::atomic_write(&d.join(LIBRARY_FILE), &bytes).map_err(|e| e.to_string())
    }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "keyframePresets.list",
            label: "List Keyframe Presets",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: list,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "keyframePresets.apply",
            label: "Apply Keyframe Preset",
            menu: &[],
            shortcut: None,
            params: r#"{"preset":name,"keyframes":[{"clip":id,"effect":index,"param":str,"mask":n?,"time":mediaTicks}],"mirror":bool?}"#,
            enabled: has_seq,
            run: apply,
            journal: true,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "keyframePresets.save",
            label: "Create Keyframe Preset",
            menu: &[],
            shortcut: None,
            params: r#"{"name":str,"keyframes":[{"clip":id,"effect":index,"param":str,"mask":n?,"time":mediaTicks}]}"#,
            enabled: has_seq,
            run: save,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "keyframePresets.delete",
            label: "Delete Keyframe Preset",
            menu: &[],
            shortcut: None,
            params: r#"{"name":str}"#,
            enabled: always,
            run: delete,
            journal: false,
            named: NamedKeys::NONE,
        },
    ]
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!({"presets": s.keyframe_presets.all().iter().map(CurvePreset::json).collect::<Vec<_>>()}))
}

/// The listed keyframes grouped by parameter, each group as the indices of its keyframes in the
/// parameter (ascending, neighbours).
fn runs(s: &Session, p: &Value, cmd: &str) -> Result<BTreeMap<Lane, Vec<usize>>> {
    let raw = p.get("keyframes").and_then(Value::as_array).ok_or_else(|| bad(cmd, "need `keyframes`"))?;
    if raw.is_empty() || raw.len() > MAX_KEYS {
        return Err(bad(cmd, "select keyframes first"));
    }
    let keys: Vec<Key> = serde_json::from_value(Value::Array(raw.clone())).map_err(|_| bad(cmd, "invalid keyframe reference"))?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let mut unique = HashSet::new();
    let mut lanes: BTreeMap<Lane, Vec<usize>> = BTreeMap::new();
    for key in &keys {
        if key.param.len() > 256 || !unique.insert(key.clone()) {
            return Err(bad(cmd, "duplicate or invalid keyframe reference"));
        }
        let (_, it) = q.find_item(ClipId(key.clip)).ok_or_else(|| bad(cmd, "clip does not exist"))?;
        let effect = it.effects.get(key.effect).ok_or_else(|| bad(cmd, "effect does not exist"))?;
        let param = match key.mask {
            Some(mask) => effect.masks.get(mask).and_then(|m| m.param(&key.param)),
            None => effect.params.get(&key.param),
        }
        .ok_or_else(|| bad(cmd, "parameter does not exist"))?;
        let i = param.keyframes.iter().position(|k| k.time == key.time).ok_or_else(|| bad(cmd, "keyframe does not exist"))?;
        lanes.entry((key.clip, key.effect, key.mask, key.param.clone())).or_default().push(i);
    }
    for (lane, idx) in lanes.iter_mut() {
        idx.sort_unstable();
        if idx.windows(2).any(|w| w[1] != w[0] + 1) {
            return Err(bad(cmd, format!("the selected keyframes of {} have other keyframes between them: select neighbouring keyframes", lane.3)));
        }
    }
    Ok(lanes)
}

fn apply(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "keyframePresets.apply";
    let name = str_p(p, "preset").ok_or_else(|| bad(CMD, "need `preset`"))?;
    let mut preset = s.keyframe_presets.find(name).ok_or_else(|| bad(CMD, format!("no keyframe preset `{name}`")))?;
    if p.get("mirror").and_then(Value::as_bool) == Some(true) {
        preset = preset.mirrored();
    }
    let lanes = runs(s, p, CMD)?;
    let n = preset.keys();
    // every segment's curve, decided before anything changes
    let mut plan: Vec<(Lane, usize, Option<[f64; 4]>)> = Vec::new();
    for (lane, idx) in &lanes {
        let first = idx[0];
        if n == 2 && idx.len() >= 2 {
            plan.extend((0..idx.len() - 1).map(|j| (lane.clone(), first + j, preset.segments[0])));
        } else if idx.len() == n {
            plan.extend(preset.segments.iter().enumerate().map(|(j, c)| (lane.clone(), first + j, *c)));
        } else {
            return Err(bad(
                CMD,
                format!(
                    "{} is a curve for {n} keyframes: select {n} neighbouring keyframes of each property ({} of {} are selected)",
                    preset.name,
                    idx.len(),
                    lane.3
                ),
            ));
        }
    }
    let segments = plan.len();
    s.edit_sequence(&format!("Apply {}", preset.name), |q, _, _| {
        for (lane, i, curve) in &plan {
            let param = param_mut(q, lane, CMD)?;
            let (a, b) = param.keyframes.split_at_mut(i + 1);
            let (Some(a), Some(b)) = (a.last_mut(), b.first_mut()) else { return Err(bad(CMD, "keyframe does not exist")) };
            if !set_segment_curve(a, b, *curve) {
                return Err(bad(CMD, "the preset's curve is not a number"));
            }
        }
        Ok(())
    })?;
    Ok(json!({"preset": preset.name, "segments": segments}))
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "keyframePresets.save";
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(CMD, "need a `name`"))?.to_string();
    if name.chars().count() > MAX_NAME {
        return Err(bad(CMD, format!("a preset name has at most {MAX_NAME} characters")));
    }
    if builtin_presets().iter().any(|b| b.name.eq_ignore_ascii_case(&name)) {
        return Err(bad(CMD, format!("`{name}` is a built-in preset: choose another name")));
    }
    let lanes = runs(s, p, CMD)?;
    let [(lane, idx)] = lanes.iter().collect::<Vec<_>>()[..] else {
        return Err(bad(CMD, "select the keyframes of one property to make a preset of"));
    };
    if idx.len() < 2 || idx.len() > MAX_PRESET_KEYS {
        return Err(bad(CMD, format!("a preset spans 2 to {MAX_PRESET_KEYS} keyframes")));
    }
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = q.find_item(ClipId(lane.0)).ok_or_else(|| bad(CMD, "clip does not exist"))?;
    let effect = it.effects.get(lane.1).ok_or_else(|| bad(CMD, "effect does not exist"))?;
    let param = match lane.2 {
        Some(mask) => effect.masks.get(mask).and_then(|m| m.param(&lane.3)),
        None => effect.params.get(&lane.3),
    }
    .ok_or_else(|| bad(CMD, "parameter does not exist"))?;
    let keys = &param.keyframes[idx[0]..=idx[idx.len() - 1]];
    let segments: Vec<Option<[f64; 4]>> = keys.windows(2).map(|w| segment_curve(&w[0], &w[1])).collect();
    let preset = CurvePreset { name: name.clone(), segments, builtin: false };
    let lib = &mut s.keyframe_presets;
    match lib.user.iter_mut().find(|u| u.name == name) {
        Some(old) => *old = preset.clone(),
        None => lib.user.push(preset.clone()),
    }
    lib.persist().map_err(EngineError::Other)?;
    Ok(preset.json())
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "keyframePresets.delete";
    let name = str_p(p, "name").ok_or_else(|| bad(CMD, "need `name`"))?;
    let lib = &mut s.keyframe_presets;
    let before = lib.user.len();
    lib.user.retain(|u| u.name != name);
    if lib.user.len() == before {
        return Err(bad(CMD, format!("no preset of yours is called `{name}` (built-in presets stay)")));
    }
    lib.persist().map_err(EngineError::Other)?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::Param;
    use filmcraft_time::Tick;

    /// Scale keyframes at 0.5 s, 1 s and 1.5 s on the demo's first clip, and their references.
    fn fixture() -> (Session, Vec<Value>) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        let mut keys = Vec::new();
        for (seconds, scale) in [(0.5, 100.0), (1.0, 150.0), (1.5, 80.0)] {
            s.execute("playhead.set", json!({"seconds": seconds})).unwrap();
            s.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "scale", "value": scale, "keyframe": true})).unwrap();
            let it = s.active_sequence().unwrap().find_item(clip).unwrap().1;
            let effect = it.effects.iter().position(|e| e.effect == "motion").unwrap();
            keys.push(json!({"clip": clip.0, "effect": effect, "param": "scale", "time": it.source_time_at(s.playhead()).0}));
        }
        (s, keys)
    }

    fn scale(s: &Session, key: &Value) -> Param {
        let it = s.active_sequence().unwrap().find_item(ClipId(key["clip"].as_u64().unwrap())).unwrap().1;
        it.effects[key["effect"].as_u64().unwrap() as usize].params["scale"].clone()
    }

    /// A two-keyframe preset shapes the segment between the selected keyframes (and every segment
    /// of a longer run), keeps their values, is one undo step, and its mirror is its counterpart.
    #[test]
    fn a_preset_shapes_the_segments_between_the_selected_keyframes() {
        let (mut s, keys) = fixture();
        let before = scale(&s, &keys[0]);
        let (t0, t1) = (before.keyframes[0].time, before.keyframes[1].time);
        let early = t0 + Tick((t1 - t0).0 / 5);
        let undo = s.history.undo.len();
        s.execute("keyframePresets.apply", json!({"preset": "Snap Zoom", "keyframes": [keys[0], keys[1]]})).unwrap();
        let snap = scale(&s, &keys[0]);
        assert!(snap.f64_at(early) > before.f64_at(early) + 10.0, "a snap leaves the first keyframe fast");
        assert_eq!(
            snap.keyframes.iter().map(|k| (k.time, k.value.clone())).collect::<Vec<_>>(),
            before.keyframes.iter().map(|k| (k.time, k.value.clone())).collect::<Vec<_>>()
        );
        assert_eq!(snap.keyframes[1].out_rise, None, "the segment after the selection is left alone");
        assert_eq!(s.history.undo.len(), undo + 1);
        s.execute("keyframePresets.apply", json!({"preset": "Snap Zoom", "keyframes": [keys[0], keys[1]], "mirror": true})).unwrap();
        assert!(scale(&s, &keys[0]).f64_at(early) < before.f64_at(early), "mirrored, it leaves slowly");
        s.undo();
        s.undo();
        assert_eq!(scale(&s, &keys[0]), before);
        // three keyframes: both segments
        let r = s.execute("keyframePresets.apply", json!({"preset": "Velvet Drift", "keyframes": keys})).unwrap();
        assert_eq!(r["segments"], 2);
    }

    /// A preset made from selected keyframes reproduces their curves on other keyframes, applies
    /// only where the same number is selected, and persists in the data directory.
    #[test]
    fn a_preset_made_from_keyframes_applies_to_the_same_number_and_persists() {
        let (mut s, keys) = fixture();
        let dir = std::env::temp_dir().join(format!("vixl-kf-presets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        s.keyframe_presets.set_dir(&dir);
        s.execute("keyframePresets.apply", json!({"preset": "Bass Pop", "keyframes": [keys[0], keys[1]]})).unwrap();
        s.execute("keyframePresets.apply", json!({"preset": "Crash Zoom", "keyframes": [keys[1], keys[2]]})).unwrap();
        let made = scale(&s, &keys[0]);
        let saved = s.execute("keyframePresets.save", json!({"name": "Pop then Crash", "keyframes": keys})).unwrap();
        assert_eq!(saved["keys"], 3);
        assert!(s.execute("keyframePresets.save", json!({"name": "Snap Zoom", "keyframes": keys})).is_err(), "a built-in name stays the built-in");
        // back to straight lines, then the saved preset again
        s.execute("effects.setInterpolation", json!({"keyframes": keys, "interpolation": "linear"})).unwrap();
        assert_ne!(scale(&s, &keys[0]), made);
        assert!(
            s.execute("keyframePresets.apply", json!({"preset": "Pop then Crash", "keyframes": [keys[0], keys[1]]})).is_err(),
            "a three-keyframe preset needs three"
        );
        s.execute("keyframePresets.apply", json!({"preset": "Pop then Crash", "keyframes": keys})).unwrap();
        let again = scale(&s, &keys[0]);
        for t in (0..20).map(|i| made.keyframes[0].time + Tick((made.keyframes[2].time - made.keyframes[0].time).0 * i / 20)) {
            assert!((again.f64_at(t) - made.f64_at(t)).abs() < 1e-6, "same curve at {t:?}");
        }
        // a new session finds it in the data directory, and deleting it removes it there too
        let mut other = Session::default();
        other.keyframe_presets.set_dir(&dir);
        assert!(other.keyframe_presets.find("Pop then Crash").is_some_and(|p| p.keys() == 3));
        other.execute("keyframePresets.delete", json!({"name": "Pop then Crash"})).unwrap();
        assert!(other.execute("keyframePresets.delete", json!({"name": "Snap Zoom"})).is_err());
        let mut third = Session::default();
        third.keyframe_presets.set_dir(&dir);
        assert!(third.keyframe_presets.find("Pop then Crash").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Keyframes with an unselected one between them are refused, and nothing changes.
    #[test]
    fn keyframes_that_are_not_neighbours_are_refused() {
        let (mut s, keys) = fixture();
        let before = s.project.clone();
        assert!(s.execute("keyframePresets.apply", json!({"preset": "Snap Zoom", "keyframes": [keys[0], keys[2]]})).is_err());
        assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    }
}
