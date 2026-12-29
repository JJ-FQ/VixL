//! VixL: keyframes selected in Effect Controls, copied and pasted: later in the same clip, or
//! onto another element with the same kind of parameter.
//!
//! - `effects.copyKeyframes {"keyframes":[{"clip","effect","param","mask"?,"time"}]}`: copies
//!   keyframes (as `effects.moveKeyframes` names them) with their values, interpolation and
//!   spacing, and selects the effect (and the graphic's layer) they are of. Replies `{"copied"}`.
//! - `effects.pasteKeyframes {"clips":[id]?, "effect":index?, "time":ticks?}`: pastes them onto
//!   clips (by default the selected ones) as one undo step. Replies `{"keyframes":[…], "outside",
//!   "left"}`: the pasted keyframes, how many of them lie outside their clip, and how many
//!   parameters were copied that the clips have no place for.
//!
//! **When.** The first copied keyframe lands on the playhead (or on `time`) and the others keep
//! their distance from it in the sequence, whatever the clips' speeds. On a clip the playhead is
//! not over, they land as far from its start as they were from the start of theirs. A keyframe
//! already at a pasted one's time is replaced; the others stay.
//!
//! **Where.** On the same parameter of the same kind of effect: the effect chosen since the
//! keyframes were copied (`effect`, one selected in Effect Controls, or a layer selected in the
//! graphic), else the one they were copied from, else, on another clip, its counterpart there. A
//! chosen effect of another kind takes them too when it has the same characteristic: a text
//! layer's Position goes onto a shape's, or onto Motion's. With `effect` (and one clip) they go
//! onto that effect or nowhere.
//!
//! Paste (`edit.paste`) pastes keyframes when keyframes were copied last.

use std::collections::BTreeMap;

use filmcraft_project::graphic::{is_layer, is_layer_id, layer_indices};
use filmcraft_project::{ClipId, EffectInstance, Keyframe, Param, ParamDef, ParamKind, ParamValue, TrackItem, TrackKind};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, clips_p, sequence_time_p};
use crate::keyframe_move::{Key, Lane, MAX_KEYS, param_mut};
use crate::{EffectSel, EngineError, Result, Session};

/// Keyframes copied with `effects.copyKeyframes`.
#[derive(Clone, Debug)]
pub struct CopiedKeyframes {
    lanes: Vec<CopiedLane>,
    /// What was selected once they were copied: a selection made since says where they go.
    then: Selected,
}

/// The effects and the graphic layers selected.
#[derive(Clone, Debug, PartialEq)]
struct Selected {
    effects: Vec<EffectSel>,
    layers: Option<(ClipId, Vec<usize>)>,
}

/// The copied keyframes of one parameter.
#[derive(Clone, Debug)]
struct CopiedLane {
    kind: TrackKind,
    /// The effect they were copied from.
    from: EffectSel,
    /// Its layer uid (0: not a graphic's layer, or one without).
    uid: u64,
    mask: Option<usize>,
    param: String,
    /// How long after its clip's start the first copied keyframe was.
    lead: Tick,
    /// Each keyframe, and how long after the first copied one it was in the sequence.
    keys: Vec<(Tick, Keyframe)>,
}

fn layer_uid(e: &EffectInstance) -> u64 {
    e.layer.as_ref().map_or(0, |l| l.uid)
}

fn rate_of(it: &TrackItem) -> f64 {
    let s = it.speed.abs();
    if s.is_finite() && s > 1e-6 { s } else { 1.0 }
}

/// When the clip shows media time `m`.
fn shown_at(it: &TrackItem, m: Tick) -> Tick {
    let offset = if it.reverse { it.source_out() - m - Tick(1) } else { m - it.source_in };
    it.start + Tick((offset.0 as f64 / rate_of(it)).round() as i64)
}

/// The media time the clip shows at `t`; None too far away to be a time.
fn media_at(it: &TrackItem, t: i64) -> Option<Tick> {
    let within = |v: f64| v.abs() < Tick::MAX.0 as f64 / 4.0;
    let rel = t as f64 - it.start.0 as f64;
    (within(t as f64) && within(rel) && within(rel * rate_of(it))).then(|| it.moving_source_time_at(Tick(t)))
}

/// `t`, on the frame it is next to: times that went through a clip's speed miss it by some ticks.
fn on_frame(rate: FrameRate, t: Tick) -> Tick {
    let f = rate.snap_nearest(t);
    if (f - t).0.abs() <= near(rate) { f } else { t }
}

/// Ticks apart that two keyframes are at the same time.
fn near(rate: FrameRate) -> i64 {
    rate.frame_duration().0 / 1000
}

impl CopiedKeyframes {
    /// Whether some of them can go onto `e`.
    pub fn fits(&self, e: &EffectInstance) -> bool {
        self.lanes.iter().any(|l| l.same(e) || l.alike(e))
    }
}

impl CopiedLane {
    fn param_def(&self) -> Option<&'static ParamDef> {
        filmcraft_project::find_effect(&self.from.effect)?.param(&self.param)
    }

    /// Whether `e` is the same kind of effect, with the parameter (and mask) copied from.
    fn same(&self, e: &EffectInstance) -> bool {
        e.effect == self.from.effect
            && match self.mask {
                Some(m) => e.masks.get(m).is_some_and(|m| m.param(&self.param).is_some()),
                None => e.params.contains_key(&self.param) || self.param_def().is_some(),
            }
    }

    /// Whether `e`, another kind of effect, has the same characteristic.
    fn alike(&self, e: &EffectInstance) -> bool {
        let (Some(a), Some(b)) = (self.param_def(), e.def().and_then(|d| d.param(&self.param))) else { return false };
        self.mask.is_none() && b.animatable && a.label == b.label && std::mem::discriminant(&a.kind) == std::mem::discriminant(&b.kind)
    }

    /// The effect they were copied from, among its clip's `effects`.
    fn home(&self, effects: &[EffectInstance]) -> Option<usize> {
        let layer = (self.uid != 0).then(|| effects.iter().position(|e| layer_uid(e) == self.uid && e.effect == self.from.effect));
        layer.unwrap_or_else(|| self.from.index(effects)).filter(|i| effects.get(*i).is_some_and(|e| self.same(e)))
    }

    /// The effects of clip `clip` they go onto. `picked`: those chosen for them.
    fn landing(&self, clip: ClipId, effects: &[EffectInstance], picked: &[usize], others: &[CopiedLane]) -> Vec<usize> {
        let home = if clip == self.from.clip { self.home(effects) } else { None };
        let from_here = |o: &CopiedLane| o.from == self.from;
        // the same parameter of two effects copied together: each goes to its own
        let crowded = others.iter().any(|o| !from_here(o) && o.param == self.param && o.mask == self.mask);
        if !crowded {
            if let Some(h) = home.filter(|h| picked.contains(h)) {
                return vec![h];
            }
            let of =
                |takes: &dyn Fn(&EffectInstance) -> bool| -> Vec<usize> { picked.iter().copied().filter(|i| effects.get(*i).is_some_and(takes)).collect() };
            let same = of(&|e| self.same(e));
            if !same.is_empty() {
                return same;
            }
            if others.iter().all(from_here) {
                let alike = of(&|e| self.alike(e));
                // the chosen effect takes the others only: this one is left, not put elsewhere
                if !alike.is_empty() || !of(&|e| others.iter().any(|o| o.same(e) || o.alike(e))).is_empty() {
                    return alike;
                }
            }
        }
        if home.is_some() {
            return home.into_iter().collect();
        }
        let same: Vec<usize> = effects.iter().enumerate().filter(|(_, e)| self.same(e)).map(|(i, _)| i).collect();
        let counterpart = same.get(self.from.instance).or(same.first()).copied();
        // a graphic of shapes only still takes what a text layer's transform had
        let layer = || effects.iter().position(|e| is_layer_id(&self.from.effect) && is_layer(e) && self.alike(e));
        counterpart.or_else(layer).into_iter().collect()
    }
}

fn selected(s: &Session) -> Selected {
    let layers = s.state.selection.first().copied().filter(|_| !s.state.graphic_layers.is_empty()).map(|c| (c, s.state.graphic_layers.clone()));
    Selected { effects: s.selected_effects(), layers }
}

/// The effects of `clip` selected since the keyframes were copied.
fn picked(s: &Session, then: &Selected, clip: ClipId, effects: &[EffectInstance]) -> Vec<usize> {
    let now = selected(s);
    if now.effects != then.effects {
        let of: Vec<usize> = now.effects.iter().filter(|e| e.clip == clip).filter_map(|e| e.index(effects)).collect();
        if !of.is_empty() {
            return of;
        }
    }
    match &now.layers {
        Some((c, layers)) if now.layers != then.layers && *c == clip => {
            let at = layer_indices(effects);
            layers.iter().filter_map(|l| at.get(*l).copied()).collect()
        }
        _ => Vec::new(),
    }
}

fn copy(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.copyKeyframes";
    let raw = p.get("keyframes").and_then(Value::as_array).ok_or_else(|| bad(CMD, "need keyframes"))?;
    if raw.is_empty() || raw.len() > MAX_KEYS {
        return Err(bad(CMD, "keyframe count must be between 1 and 4096"));
    }
    let keys: Vec<Key> = serde_json::from_value(Value::Array(raw.clone())).map_err(|_| bad(CMD, "invalid keyframe reference"))?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let mut lanes: BTreeMap<Lane, (CopiedLane, Tick)> = BTreeMap::new();
    for key in keys {
        let clip = ClipId(key.clip);
        let (tid, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "clip does not exist"))?;
        let effect = it.effects.get(key.effect).ok_or_else(|| bad(CMD, "effect does not exist"))?;
        let param = match key.mask {
            Some(mask) => effect.masks.get(mask).and_then(|m| m.param(&key.param)),
            None => effect.params.get(&key.param),
        }
        .ok_or_else(|| bad(CMD, "parameter does not exist"))?;
        let k = param.keyframes.iter().find(|k| k.time == key.time).ok_or_else(|| bad(CMD, "keyframe does not exist"))?;
        let from = EffectSel::of(clip, &it.effects, key.effect).ok_or_else(|| bad(CMD, "effect does not exist"))?;
        let (lane, _) = lanes.entry((key.clip, key.effect, key.mask, key.param.clone())).or_insert_with(|| {
            let kind = q.track(tid).map(|t| t.kind).unwrap_or_default();
            (CopiedLane { kind, from, uid: layer_uid(effect), mask: key.mask, param: key.param, lead: Tick::ZERO, keys: Vec::new() }, it.start)
        });
        // (sequence times for now)
        if !lane.keys.iter().any(|(_, x)| x.time == k.time) {
            lane.keys.push((shown_at(it, k.time), k.clone()));
        }
    }
    let first = lanes.values().flat_map(|(l, _)| l.keys.iter().map(|k| k.0)).min().unwrap_or_default();
    let mut effects: Vec<(ClipId, usize)> = lanes.keys().filter(|l| l.2.is_none()).map(|l| (ClipId(l.0), l.1)).collect();
    effects.dedup();
    let lanes: Vec<CopiedLane> = lanes
        .into_values()
        .map(|(mut lane, start)| {
            lane.lead = first - start;
            lane.keys.iter_mut().for_each(|k| k.0 -= first);
            lane
        })
        .collect();
    let copied = lanes.iter().map(|l| l.keys.len()).sum::<usize>();
    select_source(s, &effects);
    s.state.keyframe_clipboard = Some(CopiedKeyframes { lanes, then: selected(s) });
    // one clipboard: Paste pastes what was copied last
    s.state.effect_clipboard = None;
    s.state.graphic_clipboard.clear();
    s.state.clipboard.clear();
    s.state.clipboard_transitions.clear();
    s.state.clipboard_markers.clear();
    s.state.clipboard_source = None;
    s.state.caption_clipboard.clear();
    Ok(json!({"copied": copied}))
}

/// Select the effects the keyframes were copied from (those of the first clip), and the layers they
/// are, so that choosing another one is a choice of where they go.
fn select_source(s: &mut Session, from: &[(ClipId, usize)]) {
    let Some(&(clip, _)) = from.first() else { return };
    let Some(effects) = s.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it.effects.clone()) else { return };
    let of: Vec<usize> = from.iter().filter(|f| f.0 == clip).map(|f| f.1).collect();
    let layers: Vec<usize> = layer_indices(&effects).iter().enumerate().filter(|(_, i)| of.contains(i)).map(|(l, _)| l).collect();
    crate::effect_clipboard::set_selection(s, of.iter().filter_map(|i| EffectSel::of(clip, &effects, *i)).collect());
    if !layers.is_empty() && s.state.selection.first() == Some(&clip) {
        s.state.graphic_layers = layers;
    }
}

/// `value` as `def` takes it (another kind of effect may have a narrower range).
fn fitted(value: &ParamValue, def: Option<&ParamDef>) -> ParamValue {
    match (value, def.map(|d| &d.kind)) {
        (ParamValue::Float(v), Some(ParamKind::Float { min, max, .. })) if min <= max => ParamValue::Float(v.clamp(*min, *max)),
        _ => value.clone(),
    }
}

pub(crate) fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.pasteKeyframes";
    let copied = s.state.keyframe_clipboard.clone().ok_or_else(|| bad(CMD, "copy keyframes in Effect Controls first"))?;
    let time = sequence_time_p(s, p, "", CMD)?;
    let playhead = s.playhead();
    let chosen = p.get("effect").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok());
    let targets = clips_p(s, p);
    if chosen.is_none() && p.get("effect").is_some_and(|e| !e.is_null()) || chosen.is_some() && targets.len() != 1 {
        return Err(bad(CMD, "`effect` is the index of an effect of one clip"));
    }
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let rate = q.settings.frame_rate;
    let mut pasted: BTreeMap<Lane, Vec<Keyframe>> = BTreeMap::new();
    let mut placed = vec![false; copied.lanes.len()];
    let (mut outside, mut in_place, mut clips) = (0, false, 0);
    for clip in targets {
        let Some((tid, it)) = q.find_item(clip) else { continue };
        let kind = q.track(tid).map(|t| t.kind).unwrap_or_default();
        clips += 1;
        let picked = match chosen {
            Some(i) => vec![i],
            None => picked(s, &copied.then, clip, &it.effects),
        };
        let over = it.range().contains(playhead);
        for (n, lane) in copied.lanes.iter().enumerate().filter(|(_, l)| l.kind == kind) {
            let at = time.unwrap_or(if over { playhead } else { it.start + lane.lead });
            let home = if clip == lane.from.clip { lane.home(&it.effects) } else { None };
            for i in lane.landing(clip, &it.effects, &picked, &copied.lanes).into_iter().filter(|i| chosen.is_none_or(|c| c == *i)) {
                if time.is_none() && !over && home == Some(i) {
                    // where they came from: there is nowhere else to put them
                    in_place = true;
                    continue;
                }
                let Some(e) = it.effects.get(i) else { continue };
                let def = if lane.mask.is_none() { e.def().and_then(|d| d.param(&lane.param)) } else { None };
                let to = pasted.entry((clip.0, i, lane.mask, lane.param.clone())).or_default();
                for (after, k) in &lane.keys {
                    let t = on_frame(rate, Tick(at.0.saturating_add(after.0)));
                    let m = media_at(it, t.0).ok_or_else(|| bad(CMD, "the keyframes would land too far away"))?;
                    outside += usize::from(!it.range().contains(t));
                    to.push(Keyframe { time: m, value: fitted(&k.value, def), ..k.clone() });
                }
                if let Some(done) = placed.get_mut(n) {
                    *done = true;
                }
            }
        }
    }
    let left = placed.iter().filter(|done| !**done).count();
    if pasted.is_empty() {
        return Err(bad(
            CMD,
            if clips == 0 {
                "select a clip to paste the keyframes onto".to_string()
            } else if in_place {
                "move the playhead onto the clip, to where the first keyframe goes".to_string()
            } else {
                let of = copied.lanes.first().and_then(|l| Some((filmcraft_project::find_effect(&l.from.effect)?.name, l.param_def()?.label)));
                let (effect, param) = of.unwrap_or(("effect", "parameter"));
                if chosen.is_some() {
                    format!("that effect has no {param} to paste these keyframes onto")
                } else {
                    format!("the clip has no {effect} with {param} to paste these keyframes onto")
                }
            },
        ));
    }
    let same_time = near(rate);
    let keys = s.edit_sequence("Paste Keyframes", |q, _, _| {
        let mut out = Vec::new();
        for (lane, keys) in &pasted {
            if let Some((_, it)) = q.find_item_mut(ClipId(lane.0))
                && let Some(e) = it.effects.get_mut(lane.1).filter(|e| lane.2.is_none() && !e.params.contains_key(&lane.3))
                && let Some(d) = e.def().and_then(|d| d.param(&lane.3))
            {
                // a parameter the effect got after this clip was saved
                e.params.insert(lane.3.clone(), Param::new(d.default.clone()));
            }
            let param = param_mut(q, lane, CMD)?;
            for k in keys {
                let mut k = k.clone();
                if let Some(there) = param.keyframes.iter().find(|x| (x.time.0.saturating_sub(k.time.0)).abs() <= same_time) {
                    k.time = there.time;
                }
                param.keyframes.retain(|x| x.time != k.time);
                out.push(Key { clip: lane.0, effect: lane.1, param: lane.3.clone(), mask: lane.2, time: k.time });
                let i = param.keyframes.partition_point(|x| x.time < k.time);
                param.keyframes.insert(i, k);
            }
        }
        Ok(out)
    })?;
    Ok(json!({"keyframes": keys, "outside": outside, "left": left}))
}

/// Whether there are copied keyframes to paste.
fn has_keyframes(s: &Session) -> std::result::Result<(), String> {
    crate::commands::has_seq(s)?;
    if s.state.keyframe_clipboard.is_some() { Ok(()) } else { Err("no keyframes copied".into()) }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "effects.copyKeyframes",
            label: "Copy Keyframes",
            menu: &[],
            shortcut: None,
            params: r#"{"keyframes":[{"clip":id,"effect":index,"param":str,"mask":n?,"time":mediaTicks}]}"#,
            enabled: crate::commands::has_seq,
            run: copy,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "effects.pasteKeyframes",
            label: "Paste Keyframes",
            menu: &[],
            shortcut: None,
            params: r#"{"clips":[id]?,"effect":index?,"time":ticks?}"#,
            enabled: has_keyframes,
            run: paste,
            journal: true,
            named: NamedKeys::NONE,
        },
    ]
}

#[cfg(test)]
mod tests;
