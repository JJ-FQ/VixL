//! VixL: several effects selected in Effect Controls, copied together and pasted onto other clips.
//!
//! - `effects.select {"clip", "effect", "toggle":true}`: Ctrl- (Cmd-) click: adds the effect to
//!   the effects selected on that clip, or takes it out. `effects.select {"clip", "effects":[…]}`:
//!   Shift-click: selects these, the first as the one whose handles the Program monitor shows.
//!   (A plain `effects.select` selects one effect, as before.)
//! - `effects.copy {"clip"?, "effects":[index]?}`: copies effects (by default the selected ones,
//!   in the order they run) to the effect clipboard. Fixed effects (Motion, Opacity, Volume…) are
//!   copied too; a graphic's layers and groups are not (the layer list copies those). Replies
//!   `{"copied"}`.
//! - `effects.paste {"clips":[id]?}`: pastes the clipboard's effects onto clips (by default the
//!   selected ones) of the kind they were copied from, video or audio, as one undo step: a fixed
//!   effect replaces the clip's own, the others go on top of its effects, as Apply puts them.
//!   Keyframes keep their distance from the clip's start. Replies `{"clips", "effects"}`.
//! - `effects.remove {"clip", "indices":[n]}` removes several effects at once (Delete with
//!   several selected).
//!
//! Paste (`edit.paste`) pastes copied effects onto the selected clips when effects were copied
//! last.

use filmcraft_project::{ClipId, EffectInstance, TrackItem, TrackKind};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, bool_p, clip_p, clips_p};
use crate::{EffectSel, EngineError, Result, Session};

/// Effects copied from one clip (`effects.copy`).
#[derive(Clone, Debug)]
pub struct CopiedEffects {
    /// Video or audio effects: they paste onto clips of that kind.
    pub kind: TrackKind,
    /// The clip they were copied from, as it was: their keyframes are timed against it.
    pub from: TrackItem,
    pub effects: Vec<EffectInstance>,
}

/// Whether `e` can be copied to another clip: a graphic's layers and groups belong to it, and the
/// Essential Sound effects to its settings.
pub fn copyable(e: &EffectInstance) -> bool {
    e.def().is_some() && !filmcraft_project::graphic_stack::is_graphic_part(e) && !e.essential
}

/// An effect index (or the id of the clip's first effect of that kind) in `v`.
fn effect_index(v: &Value, effects: &[EffectInstance]) -> Option<usize> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < effects.len()),
        Value::String(id) => effects.iter().position(|e| &e.effect == id),
        _ => None,
    }
}

/// `effects.select` with `toggle` or `effects` (see the module docs). None when `p` asks for
/// neither, for the plain selection.
pub(crate) fn select_more(s: &mut Session, p: &Value) -> Option<Result<Value>> {
    const CMD: &str = "effects.select";
    let toggle = bool_p(p, "toggle") == Some(true);
    let list = p.get("effects").and_then(Value::as_array);
    if !toggle && list.is_none() {
        return None;
    }
    Some((|| {
        let clip = clip_p(p, "clip").ok_or_else(|| bad(CMD, "need `clip`"))?;
        let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let (_, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "no such clip"))?;
        let mut picked: Vec<EffectSel> = Vec::new();
        if let Some(list) = list {
            for v in list {
                let i = effect_index(v, &it.effects).ok_or_else(|| bad(CMD, "no such effect on clip"))?;
                let e = EffectSel::of(clip, &it.effects, i).ok_or_else(|| bad(CMD, "no such effect on clip"))?;
                if !picked.contains(&e) {
                    picked.push(e);
                }
            }
        } else {
            let i = p.get("effect").and_then(|v| effect_index(v, &it.effects)).ok_or_else(|| bad(CMD, "no such effect on clip"))?;
            let e = EffectSel::of(clip, &it.effects, i).ok_or_else(|| bad(CMD, "no such effect on clip"))?;
            // the effects selected on this clip, with this one added or taken out
            picked = s.selected_effects().into_iter().filter(|x| x.clip == clip).collect();
            match picked.iter().position(|x| *x == e) {
                Some(at) => {
                    picked.remove(at);
                }
                None => picked.push(e),
            }
        }
        set_selection(s, picked);
        Ok(Value::Null)
    })())
}

/// The effects selected once some were removed (`effects.remove`): `left`, the first leading.
pub(crate) fn reselect(s: &mut Session, left: Vec<EffectSel>) {
    let mask = s.state.selected_mask;
    set_selection(s, left);
    s.state.selected_mask = mask;
}

/// Select `picked` (the first one leads; none clears the effect selection). A selected effect
/// replaces the mask selection.
pub(crate) fn set_selection(s: &mut Session, mut picked: Vec<EffectSel>) {
    if picked.is_empty() {
        s.state.selected_effect = None;
        s.state.more_effects.clear();
        s.state.more_effects_with = None;
        return;
    }
    let first = picked.remove(0);
    s.state.selected_effect = Some(first.clone());
    s.state.more_effects = picked;
    s.state.more_effects_with = Some(first);
    s.state.selected_mask = None;
}

fn copy(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.copy";
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (clip, indices) = match p.get("effects").and_then(Value::as_array) {
        Some(list) => {
            let clip = clip_p(p, "clip").ok_or_else(|| bad(CMD, "need `clip` with `effects`"))?;
            let (_, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "no such clip"))?;
            let mut v = Vec::new();
            for x in list {
                v.push(effect_index(x, &it.effects).ok_or_else(|| bad(CMD, "no such effect on clip"))?);
            }
            (clip, v)
        }
        None => {
            let sel = s.selected_effects();
            let clip = sel.first().map(|e| e.clip).ok_or_else(|| bad(CMD, "select effects in Effect Controls first"))?;
            let (_, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "no such clip"))?;
            (clip, sel.iter().filter_map(|e| e.index(&it.effects)).collect())
        }
    };
    let (tid, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "no such clip"))?;
    let kind = q.track(tid).map(|t| t.kind).unwrap_or_default();
    let mut indices: Vec<usize> = indices.into_iter().filter(|i| it.effects.get(*i).is_some_and(copyable)).collect();
    // in the order they run, so they run in that order on the clip they are pasted onto
    indices.sort_unstable();
    indices.dedup();
    if indices.is_empty() {
        return Err(bad(CMD, "a graphic's layers are copied in its layer list, not here"));
    }
    let effects: Vec<EffectInstance> = indices.iter().filter_map(|i| it.effects.get(*i).cloned()).collect();
    let n = effects.len();
    s.state.effect_clipboard = Some(CopiedEffects { kind, from: it.clone(), effects });
    // one clipboard: Paste pastes what was copied last
    s.state.keyframe_clipboard = None;
    s.state.clipboard.clear();
    s.state.clipboard_transitions.clear();
    s.state.clipboard_markers.clear();
    s.state.clipboard_source = None;
    s.state.caption_clipboard.clear();
    Ok(json!({"copied": n}))
}

pub(crate) fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.paste";
    let copied = s.state.effect_clipboard.clone().ok_or_else(|| bad(CMD, "copy effects in Effect Controls first"))?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let targets: Vec<ClipId> =
        clips_p(s, p).into_iter().filter(|c| q.find_item(*c).and_then(|(tid, _)| q.track(tid)).is_some_and(|t| t.kind == copied.kind)).collect();
    if targets.is_empty() {
        let what = if copied.kind == TrackKind::Audio { "audio" } else { "video" };
        return Err(bad(CMD, format!("select {what} clips to paste the effects onto")));
    }
    let n = copied.effects.len();
    let clips = s.edit_sequence("Paste Effects", |q, _, _| {
        let mut done = 0;
        for c in &targets {
            let Some((_, dst)) = q.find_item_mut(*c) else { continue };
            let before = dst.clone();
            for e in &copied.effects {
                let mut e = e.clone();
                crate::clip_ops::retime_effect(&mut e, &copied.from, &before, false);
                let fixed = e.def().is_some_and(|d| d.intrinsic);
                match dst.effects.iter_mut().find(|x| fixed && x.effect == e.effect) {
                    Some(slot) => *slot = e,
                    // at the end of the stack, as Apply puts an effect
                    None => dst.effects.push(e),
                }
            }
            if *dst != before {
                done += 1;
            }
        }
        Ok(done)
    })?;
    Ok(json!({"clips": clips, "effects": n}))
}

/// Whether there are copied effects to paste.
pub(crate) fn has_effects(s: &Session) -> std::result::Result<(), String> {
    crate::commands::has_seq(s)?;
    if s.state.effect_clipboard.is_some() { Ok(()) } else { Err("no effects copied".into()) }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "effects.copy",
            label: "Copy Effects",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id?,"effects":[index]?}"#,
            enabled: crate::commands::has_seq,
            run: copy,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "effects.paste",
            label: "Paste Effects",
            menu: &[],
            shortcut: None,
            params: r#"{"clips":[id]?}"#,
            enabled: has_effects,
            run: paste,
            journal: true,
            named: NamedKeys::NONE,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_time::Tick;

    /// The demo project with Gaussian Blur (keyframed) and Tint on the first V1 clip; its clips.
    fn fixture() -> (Session, Vec<TrackItem>) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clips = s.active_sequence().unwrap().video_tracks[0].items.clone();
        let a = clips[0].id.0;
        for fx in ["gaussian_blur", "tint"] {
            s.execute("effects.apply", json!({"clips": [a], "effect": fx})).unwrap();
        }
        // a keyframe one second into the clip
        let t = clips[0].start + Tick(filmcraft_time::TICKS_PER_SECOND);
        s.execute("effects.setParam", json!({"clip": a, "effect": "gaussian_blur", "param": "blurriness", "value": 40.0, "keyframe": true, "time": t.0}))
            .unwrap();
        (s, clips)
    }

    fn effects_of(s: &Session, c: ClipId) -> Vec<EffectInstance> {
        s.active_sequence().unwrap().find_item(c).unwrap().1.effects.clone()
    }

    fn index_of(s: &Session, c: ClipId, id: &str) -> usize {
        effects_of(s, c).iter().position(|e| e.effect == id).unwrap()
    }

    #[test]
    fn ctrl_click_selects_several_effects_and_a_plain_click_one_again() {
        let (mut s, clips) = fixture();
        let a = clips[0].id;
        s.execute("effects.select", json!({"clip": a.0, "effect": "gaussian_blur"})).unwrap();
        s.execute("effects.select", json!({"clip": a.0, "effect": "tint", "toggle": true})).unwrap();
        s.execute("effects.select", json!({"clip": a.0, "effect": "motion", "toggle": true})).unwrap();
        let ids: Vec<String> = s.selected_effects().into_iter().map(|e| e.effect).collect();
        assert_eq!(ids, ["gaussian_blur", "tint", "motion"], "the first one clicked leads");
        // a second Ctrl-click takes one out; taking out the leader hands the lead on
        s.execute("effects.select", json!({"clip": a.0, "effect": "gaussian_blur", "toggle": true})).unwrap();
        assert_eq!(s.selected_effects().len(), 2);
        assert_eq!(s.state.selected_effect.as_ref().map(|e| e.effect.as_str()), Some("tint"));
        // a plain click selects only that one, the leading one too
        s.execute("effects.select", json!({"clip": a.0, "effect": "tint"})).unwrap();
        assert_eq!(s.selected_effects().len(), 1);
        s.execute("effects.select", json!({"clip": a.0, "effect": "motion", "toggle": true})).unwrap();
        s.execute("effects.select", json!({"clip": a.0, "effect": "tint"})).unwrap();
        assert_eq!(s.selected_effects().len(), 1);
        // Shift-click names the run of effects
        s.execute("effects.select", json!({"clip": a.0, "effects": ["tint", "gaussian_blur"]})).unwrap();
        assert_eq!(s.selected_effects().len(), 2);
        // another clip's effect selected (the Timeline selection changed) starts again
        s.execute("effects.select", json!({"clip": clips[1].id.0, "effect": "motion", "toggle": true})).unwrap();
        assert!(s.selected_effects().iter().all(|e| e.clip == clips[1].id));
        assert!(s.execute("effects.select", json!({"clip": a.0, "effects": [99]})).is_err());
    }

    #[test]
    fn copied_effects_paste_onto_every_selected_clip_as_one_undo_step() {
        let (mut s, clips) = fixture();
        let (a, b, c) = (clips[0].id, clips[1].id, clips[2].id);
        s.execute("effects.select", json!({"clip": a.0, "effect": "gaussian_blur"})).unwrap();
        s.execute("effects.select", json!({"clip": a.0, "effect": "tint", "toggle": true})).unwrap();
        assert_eq!(s.execute("effects.copy", json!({})).unwrap()["copied"], 2);
        let before_b = effects_of(&s, b).len();
        s.execute("timeline.select", json!({"clips": [b.0, c.0]})).unwrap();
        let undo = s.history.undo.len();
        let r = s.execute("edit.paste", json!({})).unwrap();
        assert_eq!(r["clips"], 2, "{r}");
        assert_eq!(s.history.undo.len(), undo + 1);
        // where the keyframe is in a clip, from the clip's start
        let into = |s: &Session, t: ClipId| {
            let it = s.active_sequence().unwrap().find_item(t).unwrap().1.clone();
            let k = it.effects.iter().find(|e| e.effect == "gaussian_blur").unwrap().params["blurriness"].keyframes[0].time;
            k - it.source_in
        };
        for t in [b, c] {
            assert!(index_of(&s, t, "gaussian_blur") < index_of(&s, t, "tint"), "they run in the order they ran");
            assert_eq!(into(&s, t), into(&s, a), "the keyframe is as far into this clip as into the first");
        }
        assert_eq!(effects_of(&s, b).len(), before_b + 2);
        assert_eq!(effects_of(&s, clips[3].id).len(), clips[3].effects.len(), "a clip not selected keeps its effects");
        s.undo();
        assert_eq!(effects_of(&s, b).len(), before_b);
    }

    #[test]
    fn a_copied_fixed_effect_replaces_the_clips_own() {
        let (mut s, clips) = fixture();
        let (a, b) = (clips[0].id, clips[1].id);
        s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
        s.execute("effects.copy", json!({"clip": a.0, "effects": ["motion"]})).unwrap();
        s.execute("effects.paste", json!({"clips": [b.0]})).unwrap();
        let fx = effects_of(&s, b);
        assert_eq!(fx.iter().filter(|e| e.effect == "motion").count(), 1, "still one Motion");
        let motion = fx.iter().find(|e| e.effect == "motion").unwrap();
        assert_eq!(motion.params["scale"].value, effects_of(&s, a).iter().find(|e| e.effect == "motion").unwrap().params["scale"].value);
    }

    #[test]
    fn paste_pastes_what_was_copied_last() {
        let (mut s, clips) = fixture();
        let (a, b) = (clips[0].id, clips[1].id);
        s.execute("effects.copy", json!({"clip": a.0, "effects": ["tint"]})).unwrap();
        // clips copied after the effects: Paste pastes clips
        s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
        s.execute("edit.copy", json!({})).unwrap();
        // pasted after the last clip, so none is overwritten
        let end = s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.end())).max().unwrap();
        s.execute("playhead.set", json!({"time": end.0})).unwrap();
        assert!(s.state.effect_clipboard.is_none());
        let n = s.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>();
        s.execute("edit.paste", json!({})).unwrap();
        assert!(s.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>() > n, "clips were pasted");
        // effects copied after clips: Paste pastes effects
        s.execute("effects.copy", json!({"clip": a.0, "effects": ["tint"]})).unwrap();
        assert!(s.state.clipboard.is_empty());
        s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
        let before = effects_of(&s, b).len();
        s.execute("edit.paste", json!({})).unwrap();
        assert_eq!(effects_of(&s, b).len(), before + 1);
    }

    #[test]
    fn video_effects_paste_only_onto_video_clips() {
        let (mut s, clips) = fixture();
        let a = clips[0].id;
        let audio = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
        s.execute("effects.copy", json!({"clip": a.0, "effects": ["tint"]})).unwrap();
        assert!(s.execute("effects.paste", json!({"clips": [audio.id.0]})).is_err(), "no video clip to paste onto");
        assert_eq!(effects_of(&s, audio.id), audio.effects);
        // with a video clip among them, only that one gets the effect
        let r = s.execute("effects.paste", json!({"clips": [audio.id.0, clips[1].id.0]})).unwrap();
        assert_eq!(r["clips"], 1);
        assert_eq!(effects_of(&s, audio.id), audio.effects);
    }

    #[test]
    fn several_effects_are_removed_at_once_and_fixed_ones_stay() {
        let (mut s, clips) = fixture();
        let a = clips[0].id;
        let blur = index_of(&s, a, "gaussian_blur");
        let tint = index_of(&s, a, "tint");
        let motion = index_of(&s, a, "motion");
        s.execute("effects.select", json!({"clip": a.0, "effects": [blur, tint, motion]})).unwrap();
        let n = effects_of(&s, a).len();
        let undo = s.history.undo.len();
        s.execute("effects.remove", json!({"clip": a.0, "indices": [blur, tint, motion]})).unwrap();
        assert_eq!(s.history.undo.len(), undo + 1);
        let fx = effects_of(&s, a);
        assert_eq!(fx.len(), n - 2);
        assert!(fx.iter().any(|e| e.effect == "motion"));
        let left: Vec<String> = s.selected_effects().into_iter().map(|e| e.effect).collect();
        assert_eq!(left, ["motion"], "Motion stays selected");
        assert!(s.execute("effects.remove", json!({"clip": a.0, "indices": [index_of(&s, a, "motion")]})).is_err());
    }
}
