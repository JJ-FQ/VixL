//! VixL: an audio clip's fade in and fade out, the Timeline's fade handles. A fade is a one-sided
//! audio transition (the default audio transition, Constant Power unless changed) on the clip's
//! head or tail, so it shows, plays, exports and edits like any other transition; the handles set
//! its length with `clip.setAudioFade`.

use filmcraft_edit as edit;
use filmcraft_project::vtransition::find_transition;
use filmcraft_project::{ClipId, EffectKind, Track, TrackItem, TrackKind, Transition, TransitionAlign, TransitionId};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, has_seq, str_p, u64_p};
use crate::{EngineError, Result, Session};

const CMD: &str = "clip.setAudioFade";

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Set Audio Fade",
        menu: &[],
        shortcut: None,
        params: r#"{"clip":id,"edge":"in"|"out","duration":ticks}"#,
        enabled: has_seq,
        run: set_fade,
        journal: true,
        named: NamedKeys::NONE,
    }]
}

/// The transition on `clip`'s head (`head`) or tail on `track`, and whether it is one-sided (a
/// fade from or to nothing) rather than a crossfade with the neighbouring clip.
pub fn fade(track: &Track, clip: ClipId, head: bool) -> Option<(&Transition, bool)> {
    track
        .transitions
        .iter()
        .find(|t| if head { t.to == Some(clip) } else { t.from == Some(clip) })
        .map(|t| (t, if head { t.from.is_none() } else { t.to.is_none() }))
}

/// How far `t`, on `it`'s head (`head`) or tail, reaches into the clip.
pub fn reach(t: &Transition, it: &TrackItem, head: bool) -> Tick {
    let r = if head { t.end().0.saturating_sub(it.start.0) } else { it.end().0.saturating_sub(t.start.0) };
    Tick(r.clamp(0, it.duration.0.max(0)))
}

/// `clip.setAudioFade`: give the audio clip's head (`edge` in) or tail (`out`) a fade of
/// `duration` (rounded to whole frames, at most what the other end's fade leaves of the clip);
/// zero, or less than half a frame, removes it. One undo step. An edge with a crossfade is left to
/// that transition's own handles.
fn set_fade(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = ClipId(u64_p(p, "clip").ok_or_else(|| bad(CMD, "`clip` is an audio clip id"))?);
    let head = match str_p(p, "edge") {
        Some("in") => true,
        Some("out") => false,
        _ => return Err(bad(CMD, "`edge` is in or out")),
    };
    let want = p.get("duration").and_then(Value::as_i64).ok_or_else(|| bad(CMD, "`duration` is a length in ticks"))?.max(0);
    let effect = s.state.default_audio_transition.clone();
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let rate = q.settings.frame_rate;
    let frame = rate.frame_duration();
    let (tid, it) = q.find_item(clip).ok_or_else(|| bad(CMD, format!("no clip {}", clip.0)))?;
    let track = q.tracks(TrackKind::Audio).iter().find(|t| t.id == tid).ok_or_else(|| bad(CMD, "fades are for clips on audio tracks"))?;
    if track.locked {
        return Err(edit::EditError::Locked.into());
    }
    let existing = fade(track, clip, head);
    if existing.is_some_and(|(_, one_sided)| !one_sided) {
        return Err(bad(CMD, "that end has a crossfade with the next clip: change it by the transition's own handles"));
    }
    let existing = existing.map(|(t, _)| t.id);
    let other = fade(track, clip, !head).map_or(Tick(0), |(t, _)| reach(t, it, !head));
    let room = it.duration.0.saturating_sub(other.0).max(0);
    let frames = if frame.0 > 0 { (want.min(room) as f64 / frame.0 as f64).round() as i64 } else { 0 };
    let duration = rate.tick_of(frames).min(Tick(room));
    let (start, end) = (it.start, it.end());
    let side = if head { "In" } else { "Out" };
    if duration < frame.max(Tick(1)) {
        let Some(id) = existing else { return Ok(json!({"transition": null, "duration": 0})) };
        s.edit_sequence(&format!("Remove Audio Fade {side}"), |q, _, _| Ok(edit::transitions::remove(q, &[id])?))?;
        return Ok(json!({"transition": null, "duration": 0}));
    }
    let at = if head { start } else { end - duration };
    let id = match existing {
        Some(id) => {
            s.edit_sequence(&format!("Audio Fade {side}"), |q, _, _| Ok(edit::transitions::set_span(q, id, at, duration, frame, frame)?))?;
            id
        }
        None => {
            let def = find_transition(&effect, EffectKind::AudioTransition)
                .or_else(|| find_transition("constant_power", EffectKind::AudioTransition))
                .ok_or_else(|| bad(CMD, "no audio transition to fade with"))?;
            let tr = Transition {
                id: TransitionId(0),
                effect: def.instance(),
                start: at,
                duration,
                from: if head { None } else { Some(clip) },
                to: if head { Some(clip) } else { None },
                align: if head { TransitionAlign::StartAtCut } else { TransitionAlign::EndAtCut },
                reverse: false,
            };
            s.edit_sequence(&format!("Audio Fade {side}"), |q, ctx, _| Ok(edit::add_transition(q, tid, tr, ctx)?))?
        }
    };
    Ok(json!({"transition": id.0, "duration": duration.0}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An audio clip on its own (the demo's music bed is one): its first clip on the first audio
    /// track, with the sequence active.
    fn audio_clip(s: &Session) -> (ClipId, Tick, Tick) {
        let q = s.active_sequence().expect("the demo has a sequence");
        let it = q.tracks(TrackKind::Audio).iter().flat_map(|t| t.items.iter()).max_by_key(|it| it.duration).expect("the demo has audio");
        (it.id, it.start, it.duration)
    }

    fn fades(s: &Session, clip: ClipId) -> (Option<Transition>, Option<Transition>) {
        let q = s.active_sequence().expect("sequence");
        let (tid, _) = q.find_item(clip).expect("clip");
        let track = q.tracks(TrackKind::Audio).iter().find(|t| t.id == tid).expect("audio track");
        (fade(track, clip, true).map(|(t, _)| t.clone()), fade(track, clip, false).map(|(t, _)| t.clone()))
    }

    /// The handles' command: a fade at each end, resized, kept clear of the other, removed at
    /// zero, each change one undo step; and only on audio clips.
    #[test]
    fn fades_go_on_resize_and_come_off_an_audio_clips_ends() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).expect("the demo opens");
        let (clip, start, length) = audio_clip(&s);
        let rate = s.sequence_rate();
        let second = Tick(filmcraft_time::TICKS_PER_SECOND).min(length.mul_ratio(1, 4));
        let set = |s: &mut Session, edge: &str, d: Tick| s.execute(CMD, json!({"clip": clip.0, "edge": edge, "duration": d.0}));
        let undo = s.history.undo.len();
        set(&mut s, "in", second).expect("fade in");
        let (fin, _) = fades(&s, clip);
        let fin = fin.expect("a fade in");
        assert_eq!((fin.start, fin.from, fin.to), (start, None, Some(clip)), "from nothing, on the clip's head");
        assert!((fin.duration.0 - second.0).abs() <= rate.frame_duration().0);
        set(&mut s, "out", second.mul_ratio(1, 2)).expect("fade out");
        let (_, fout) = fades(&s, clip);
        let fout = fout.expect("a fade out");
        assert_eq!((fout.end(), fout.from, fout.to), (start + length, Some(clip), None), "to nothing, on its tail");
        set(&mut s, "in", second.mul_ratio(2, 1)).expect("longer");
        assert!(fades(&s, clip).0.is_some_and(|t| t.duration > fin.duration), "the fade in grew");
        set(&mut s, "in", length.mul_ratio(4, 1)).expect("clamped");
        let (a, b) = fades(&s, clip);
        assert!(a.zip(b).is_some_and(|(a, b)| a.end() <= b.start), "the fades never overlap");
        set(&mut s, "out", Tick(0)).expect("removed");
        assert!(fades(&s, clip).1.is_none(), "zero removes the fade out");
        assert_eq!(s.history.undo.len(), undo + 5, "one undo step each");
        let video = s.active_sequence().and_then(|q| q.tracks(TrackKind::Video).iter().find_map(|t| t.items.first().map(|i| i.id))).expect("a video clip");
        assert!(s.execute(CMD, json!({"clip": video.0, "edge": "in", "duration": second.0})).is_err(), "not on a video clip");
    }
}
