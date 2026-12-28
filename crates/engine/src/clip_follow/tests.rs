use filmcraft_project::{ClipId, Keyframe, ParamValue, TrackItem};
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn clip(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

fn first(s: &Session) -> ClipId {
    s.active_sequence().unwrap().video_tracks[0].items[0].id
}

/// Keyframes of Motion ▸ Scale at these frames of the clip (negative: before its end).
fn animate(s: &mut Session, c: ClipId, frames: &[i64]) {
    let rate = s.sequence_rate();
    s.edit_sequence("Keyframes", |q, _, _| {
        let it = q.find_item_mut(c).unwrap().1;
        let (from, to) = (it.source_in, it.source_out());
        let p = it.effect_mut("motion").unwrap().params.get_mut("scale").unwrap();
        let at = |f: i64| if f < 0 { to + rate.tick_of(f) } else { from + rate.tick_of(f) };
        p.keyframes = frames.iter().enumerate().map(|(i, f)| Keyframe::new(at(*f), ParamValue::Float(50.0 + i as f64))).collect();
        Ok(())
    })
    .unwrap();
}

/// Those keyframes: how many frames after the clip's start, and before its end, each is.
fn frames(s: &Session, c: ClipId) -> Vec<(i64, i64)> {
    let (it, rate) = (clip(s, c), s.sequence_rate());
    let at = |t: Tick| rate.frame_at(rate.snap_nearest(t));
    it.effect("motion").unwrap().param("scale").unwrap().keyframes.iter().map(|k| (at(k.time - it.source_in), at(it.source_out() - k.time))).collect()
}

fn anchor(s: &mut Session, c: ClipId, start: i64, end: i64) {
    s.execute("clip.setKeyframeAnchors", json!({"clip": c.0, "startFrames": start, "endFrames": end})).unwrap();
}

#[test]
fn anchored_keyframes_follow_both_ends_through_trims_and_undo() {
    let mut s = demo();
    let c = first(&s);
    animate(&mut s, c, &[0, 5, -5]);
    anchor(&mut s, c, 10, 10);
    let before = frames(&s, c);
    s.execute("timeline.trim", json!({"clip": c.0, "edge": "in", "deltaFrames": 12})).unwrap();
    s.execute("timeline.trim", json!({"clip": c.0, "edge": "out", "deltaFrames": -7})).unwrap();
    let after = frames(&s, c);
    assert_eq!([after[0].0, after[1].0, after[2].1], [before[0].0, before[1].0, before[2].1], "{before:?} {after:?}");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(frames(&s, c), before, "undo brings the keyframes back with the clip");
}

#[test]
fn without_anchors_keyframes_stay_on_their_picture() {
    let mut s = demo();
    let c = first(&s);
    animate(&mut s, c, &[20, 30]);
    let before = frames(&s, c);
    s.execute("timeline.trim", json!({"clip": c.0, "edge": "in", "deltaFrames": 12})).unwrap();
    assert_eq!(frames(&s, c)[0].0, before[0].0 - 12);
    // and so they do again once the anchors are turned off
    anchor(&mut s, c, 10, 0);
    anchor(&mut s, c, 0, 0);
    assert!(clip(&s, c).anchors.is_none());
    s.execute("timeline.trim", json!({"clip": c.0, "edge": "in", "deltaFrames": -12})).unwrap();
    assert_eq!(frames(&s, c), before);
}

#[test]
fn both_halves_of_a_split_clip_keep_the_animation_at_their_ends() {
    let mut s = demo();
    let c = first(&s);
    animate(&mut s, c, &[0, 5, -5]);
    anchor(&mut s, c, 6, 6);
    let was = frames(&s, c);
    let it = clip(&s, c);
    let mid = s.sequence_rate().snap(it.start + Tick(it.duration.0 / 2));
    s.execute("timeline.razor", json!({"clip": c.0, "time": mid.0})).unwrap();
    let halves: Vec<ClipId> = s.active_sequence().unwrap().video_tracks[0].items.iter().take(2).map(|i| i.id).collect();
    for h in halves {
        let now = frames(&s, h);
        assert_eq!((now[0].0, now[1].0, now[2].1), (was[0].0, was[1].0, was[2].1), "{now:?}");
    }
}

#[test]
fn anchors_must_fit_in_the_clip() {
    let mut s = demo();
    let c = first(&s);
    let rate = s.sequence_rate();
    let n = rate.frame_at(clip(&s, c).duration);
    let set = |s: &mut Session, a: i64, b: i64| s.execute("clip.setKeyframeAnchors", json!({"clip": c.0, "startFrames": a, "endFrames": b}));
    assert!(set(&mut s, n, 5).is_err());
    assert!(clip(&s, c).anchors.is_none(), "a refused edit changes nothing");
    let r = set(&mut s, 8, 5).unwrap();
    assert_eq!((r["startFrames"].as_i64(), r["endFrames"].as_i64()), (Some(8), Some(5)));
    // one left out stays as it is
    s.execute("clip.setKeyframeAnchors", json!({"clip": c.0, "endFrames": 3})).unwrap();
    let seq = s.execute("sequence.inspect", json!({})).unwrap();
    assert_eq!(seq["video"][0]["items"][0]["anchors"], json!({"startFrames": 8, "endFrames": 3}));
}

fn title(s: &mut Session, text: &str) -> ClipId {
    ClipId(s.execute("graphics.newText", json!({"text": text})).unwrap()["clip"].as_u64().unwrap())
}
fn set_text(s: &mut Session, c: ClipId, layer: usize, text: &str) {
    s.execute("graphics.setText", json!({"clip": c.0, "layer": layer, "text": text})).unwrap();
}
/// Give the clip a name of the project's making, as an import does.
fn call_it(s: &mut Session, c: ClipId, name: &str) {
    s.edit_sequence("Name", |q, _, _| {
        q.find_item_mut(c).unwrap().1.name = name.into();
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_text_clip_is_named_after_its_text() {
    let mut s = demo();
    let c = title(&mut s, "First words");
    assert_eq!(clip(&s, c).name, "First words");
    set_text(&mut s, c, 0, "\n Second words \nand a line below");
    assert_eq!(clip(&s, c).name, "Second words");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip(&s, c).name, "First words", "undo takes the name back too");
    // a converted clip, whose name says nothing of its text
    call_it(&mut s, c, "Graphic");
    s.execute("graphics.set", json!({"clip": c.0, "layer": 0, "props": {"size": 90}})).unwrap();
    assert_eq!(clip(&s, c).name, "Graphic", "only a change of the words names it");
    set_text(&mut s, c, 0, "Typed now");
    assert_eq!(clip(&s, c).name, "Typed now");
    set_text(&mut s, c, 0, "");
    assert_eq!(clip(&s, c).name, "Graphic", "no words left");
}

#[test]
fn a_name_the_user_gave_stays() {
    let mut s = demo();
    let c = title(&mut s, "Words");
    s.execute("clip.rename", json!({"clip": c.0, "name": "Lower third"})).unwrap();
    set_text(&mut s, c, 0, "Other words");
    assert_eq!(clip(&s, c).name, "Lower third");
}

#[test]
fn with_several_texts_the_name_stays_with_the_one_it_came_from() {
    let mut s = demo();
    let c = title(&mut s, "Headline");
    s.execute("graphics.newText", json!({"clip": c.0, "text": "Body"})).unwrap();
    assert_eq!(clip(&s, c).name, "Headline");
    set_text(&mut s, c, 1, "Longer body");
    assert_eq!(clip(&s, c).name, "Headline");
    set_text(&mut s, c, 0, "New headline");
    assert_eq!(clip(&s, c).name, "New headline");
    s.execute("graphics.deleteLayer", json!({"clip": c.0, "layer": 0})).unwrap();
    assert_eq!(clip(&s, c).name, "Longer body");
}

#[test]
fn steps_of_one_label_fold_into_one_undo_step() {
    let mut s = demo();
    let c = title(&mut s, "a");
    let mark = s.undo_mark();
    for t in ["ab", "abc"] {
        set_text(&mut s, c, 0, t);
    }
    s.execute("graphics.set", json!({"clip": c.0, "layer": 0, "props": {"size": 90}})).unwrap();
    for t in ["abcd", "abcde"] {
        set_text(&mut s, c, 0, t);
    }
    let steps = |s: &mut Session| s.execute("history.list", json!({})).unwrap()["undo"].as_array().unwrap().len();
    let before = steps(&mut s);
    s.fold_undo_steps(mark, "Edit Text");
    assert_eq!(steps(&mut s), before - 2, "each run of typing is one step; what came between them stays");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip(&s, c).name, "abc");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip(&s, c).name, "a");
}
