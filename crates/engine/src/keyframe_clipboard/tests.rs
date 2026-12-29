use super::*;
use filmcraft_project::graphic::{SHAPE_LAYER, TEXT_LAYER};
use filmcraft_time::TICKS_PER_SECOND;

const SEC: i64 = TICKS_PER_SECOND;

/// The demo project; the clips of V1.
fn fixture() -> (Session, Vec<TrackItem>) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clips = s.active_sequence().unwrap().video_tracks[0].items.clone();
    (s, clips)
}

fn item(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

fn index_of(s: &Session, c: ClipId, id: &str) -> usize {
    item(s, c).effects.iter().position(|e| e.effect == id).unwrap()
}

/// Set a keyframe at sequence time `at`.
fn set(s: &mut Session, c: ClipId, effect: usize, param: &str, value: Value, at: i64) {
    s.execute("effects.setParam", json!({"clip": c.0, "effect": effect, "param": param, "value": value, "keyframe": true, "time": at})).unwrap();
}

/// The parameter's keyframes: how long after the clip's start each is shown, in ticks, and its value.
fn keys(s: &Session, c: ClipId, effect: usize, param: &str) -> Vec<(i64, ParamValue)> {
    let it = item(s, c);
    let p = it.effects[effect].params[param].clone();
    p.keyframes.iter().map(|k| ((shown_at(&it, k.time) - it.start).0, k.value.clone())).collect()
}

/// References to the parameter's keyframes, as Effect Controls selects them.
fn refs(s: &Session, c: ClipId, effect: usize, param: &str) -> Vec<Value> {
    let it = item(s, c);
    it.effects[effect].params[param].keyframes.iter().map(|k| json!({"clip": c.0, "effect": effect, "param": param, "time": k.time.0})).collect()
}

fn copy_all(s: &mut Session, c: ClipId, effect: usize, params: &[&str]) {
    let all: Vec<Value> = params.iter().flat_map(|p| refs(s, c, effect, p)).collect();
    let n = all.len();
    assert_eq!(s.execute("effects.copyKeyframes", json!({"keyframes": all})).unwrap()["copied"], n);
}

fn float(v: f64) -> ParamValue {
    ParamValue::Float(v)
}

/// Two Scale keyframes, half a second and one second into the clip, the first one eased.
fn scaled(s: &mut Session, clip: &TrackItem) -> usize {
    let motion = index_of(s, clip.id, "motion");
    set(s, clip.id, motion, "scale", json!(50.0), clip.start.0 + SEC / 2);
    set(s, clip.id, motion, "scale", json!(80.0), clip.start.0 + SEC);
    let first = refs(s, clip.id, motion, "scale").remove(0);
    s.execute("effects.setInterpolation", json!({"keyframes": [first], "interpolation": "easeOut"})).unwrap();
    motion
}

fn near_all(got: &[(i64, ParamValue)], want: &[(i64, f64)]) {
    let same = got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g.0 - w.0).abs() <= SEC / 10_000 && g.1 == float(w.1));
    assert!(same, "{got:?} instead of {want:?}");
}

#[test]
fn keyframes_paste_at_the_playhead_in_the_same_clip_as_one_undo_step() {
    let (mut s, clips) = fixture();
    let a = &clips[0];
    let motion = scaled(&mut s, a);
    s.execute("timeline.select", json!({"clips": [a.id.0]})).unwrap();
    copy_all(&mut s, a.id, motion, &["scale"]);
    s.execute("playhead.set", json!({"time": a.start.0 + 2 * SEC})).unwrap();
    let at = (s.playhead() - a.start).0;
    let undo = s.history.undo.len();
    let r = s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.history.undo.len(), undo + 1);
    assert_eq!((r["keyframes"].as_array().unwrap().len(), &r["outside"], &r["left"]), (2, &json!(0), &json!(0)), "{r}");
    near_all(&keys(&s, a.id, motion, "scale"), &[(SEC / 2, 50.0), (SEC, 80.0), (at, 50.0), (at + SEC / 2, 80.0)]);
    let k = &item(&s, a.id).effects[motion].params["scale"].keyframes;
    assert_eq!((k[2].interp, k[2].out_influence, k[2].out_rise), (k[0].interp, k[0].out_influence, k[0].out_rise), "with their interpolation");
    // the reply names them as Effect Controls selects them
    assert_eq!(
        r["keyframes"],
        json!([
            {"clip": a.id.0, "effect": motion, "param": "scale", "time": k[2].time.0},
            {"clip": a.id.0, "effect": motion, "param": "scale", "time": k[3].time.0},
        ])
    );
    s.undo();
    assert_eq!(keys(&s, a.id, motion, "scale").len(), 2);
    // pasted half a second on: the one at that time is replaced, not doubled
    s.execute("effects.pasteKeyframes", json!({"time": a.start.0 + SEC})).unwrap();
    near_all(&keys(&s, a.id, motion, "scale"), &[(SEC / 2, 50.0), (SEC, 50.0), (SEC + SEC / 2, 80.0)]);
}

#[test]
fn keyframes_paste_onto_the_same_effect_of_another_clip() {
    let (mut s, clips) = fixture();
    let (a, b) = (&clips[0], &clips[1]);
    let motion = scaled(&mut s, a);
    copy_all(&mut s, a.id, motion, &["scale"]);
    s.execute("timeline.select", json!({"clips": [b.id.0]})).unwrap();
    let to = index_of(&s, b.id, "motion");
    // the playhead is not over that clip: as far from its start as in the first
    s.execute("playhead.set", json!({"time": a.start.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    near_all(&keys(&s, b.id, to, "scale"), &[(SEC / 2, 50.0), (SEC, 80.0)]);
    s.undo();
    // over it: at the playhead
    s.execute("playhead.set", json!({"time": b.start.0 + SEC / 4})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let at = (s.playhead() - b.start).0;
    assert!(at > 0);
    near_all(&keys(&s, b.id, to, "scale"), &[(at, 50.0), (at + SEC / 2, 80.0)]);
    assert_eq!(keys(&s, a.id, motion, "scale").len(), 2, "the clip copied from keeps its own");
}

#[test]
fn spacing_stays_the_same_on_clips_of_another_speed_or_reversed() {
    for (speed, reverse) in [(2.0, false), (0.5, false), (1.0, true), (2.0, true)] {
        let (mut s, clips) = fixture();
        let (a, b) = (&clips[0], &clips[1]);
        s.edit_sequence("test", |q, _, _| {
            let (_, it) = q.find_item_mut(b.id).unwrap();
            it.speed = speed;
            it.reverse = reverse;
            Ok(())
        })
        .unwrap();
        let motion = scaled(&mut s, a);
        copy_all(&mut s, a.id, motion, &["scale"]);
        s.execute("effects.pasteKeyframes", json!({"clips": [b.id.0], "time": b.start.0 + SEC})).unwrap();
        let mut got = keys(&s, b.id, index_of(&s, b.id, "motion"), "scale");
        got.sort_by_key(|k| k.0);
        near_all(&got, &[(SEC, 50.0), (SEC + SEC / 2, 80.0)]);
        // and pasted again over them, none is doubled
        s.execute("effects.pasteKeyframes", json!({"clips": [b.id.0], "time": b.start.0 + SEC})).unwrap();
        assert_eq!(keys(&s, b.id, index_of(&s, b.id, "motion"), "scale").len(), 2, "{speed} {reverse}");
    }
}

/// A graphic with two text layers and a shape, and the effect index of each.
fn graphic(s: &mut Session) -> (TrackItem, [usize; 3]) {
    s.execute("file.newSequence", json!({"width": 640, "height": 360})).unwrap();
    s.execute("playhead.set", json!({"time": 0})).unwrap();
    let clip = ClipId(s.execute("graphics.newText", json!({"text": "ONE"})).unwrap()["clip"].as_u64().unwrap());
    s.execute("graphics.newText", json!({"clip": clip.0, "text": "TWO"})).unwrap();
    s.execute("graphics.newShape", json!({"clip": clip.0})).unwrap();
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let it = item(s, clip);
    let of = |id: &str| -> Vec<usize> { it.effects.iter().enumerate().filter(|(_, e)| e.effect == id).map(|(i, _)| i).collect() };
    let (text, shape) = (of(TEXT_LAYER), of(SHAPE_LAYER));
    assert_eq!((text.len(), shape.len()), (2, 1));
    let at = [text[0], text[1], shape[0]];
    (it, at)
}

#[test]
fn keyframes_go_to_the_layer_chosen_after_copying_them() {
    let (mut s, _) = fixture();
    let (g, [one, two, shape]) = graphic(&mut s);
    set(&mut s, g.id, one, "position", json!([100.0, 120.0]), 0);
    set(&mut s, g.id, one, "position", json!([300.0, 120.0]), SEC);
    set(&mut s, g.id, one, "opacity", json!(20.0), 0);
    copy_all(&mut s, g.id, one, &["position", "opacity"]);
    let want = keys(&s, g.id, one, "position");
    // nothing else chosen: back onto the layer they are from
    s.execute("effects.pasteKeyframes", json!({"time": 2 * SEC})).unwrap();
    assert_eq!((keys(&s, g.id, one, "position").len(), keys(&s, g.id, two, "position").len()), (4, 0));
    s.undo();
    // the other text layer, chosen in the graphic's layer list
    let layer = |s: &Session, i: usize| layer_indices(&item(s, g.id).effects).iter().position(|x| *x == i).unwrap();
    let l = layer(&s, two);
    s.execute("graphics.selectLayer", json!({"clip": g.id.0, "layers": [l]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(keys(&s, g.id, two, "position"), want);
    assert_eq!(keys(&s, g.id, two, "opacity").len(), 1);
    assert_eq!(keys(&s, g.id, one, "position"), want);
    // the shape, chosen in Effect Controls: another kind of layer with the same transform
    s.execute("effects.select", json!({"clip": g.id.0, "effect": shape})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(keys(&s, g.id, shape, "position"), want);
    // Motion takes Position too, when it is the one chosen; it has no Opacity
    let motion = index_of(&s, g.id, "motion");
    let r = s.execute("effects.pasteKeyframes", json!({"clips": [g.id.0], "effect": motion})).unwrap();
    assert_eq!(keys(&s, g.id, motion, "position"), want);
    assert_eq!((&r["left"], keys(&s, g.id, one, "opacity").len()), (&json!(1), 1), "{r}");
}

#[test]
fn keyframes_paste_onto_another_text_element() {
    let (mut s, _) = fixture();
    let (g, [one, ..]) = graphic(&mut s);
    set(&mut s, g.id, one, "rotation", json!(0.0), 0);
    set(&mut s, g.id, one, "rotation", json!(90.0), SEC);
    copy_all(&mut s, g.id, one, &["rotation"]);
    s.execute("playhead.set", json!({"time": g.end().0 + SEC})).unwrap();
    s.execute("timeline.select", json!({"clips": []})).unwrap();
    s.execute("graphics.newText", json!({"text": "OTHER"})).unwrap();
    let other = s.state.selection[0];
    assert_ne!(other, g.id);
    s.execute("edit.paste", json!({})).unwrap();
    let text = index_of(&s, other, TEXT_LAYER);
    assert_eq!(keys(&s, other, text, "rotation").iter().map(|k| k.0).collect::<Vec<_>>(), [0, SEC]);
}

#[test]
fn two_effects_copied_together_each_go_to_their_own() {
    let (mut s, _) = fixture();
    let (g, [one, two, _]) = graphic(&mut s);
    set(&mut s, g.id, one, "opacity", json!(10.0), 0);
    set(&mut s, g.id, two, "opacity", json!(70.0), SEC);
    let all: Vec<Value> = [one, two].iter().flat_map(|i| refs(&s, g.id, *i, "opacity")).collect();
    s.execute("effects.copyKeyframes", json!({"keyframes": all})).unwrap();
    s.execute("playhead.set", json!({"time": 2 * SEC})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let at = s.playhead().0;
    near_all(&keys(&s, g.id, one, "opacity"), &[(0, 10.0), (at, 10.0)]);
    near_all(&keys(&s, g.id, two, "opacity"), &[(SEC, 70.0), (at + SEC, 70.0)]);
}

#[test]
fn keyframes_need_a_clip_with_the_same_kind_of_parameter() {
    let (mut s, clips) = fixture();
    let (a, b) = (&clips[0], &clips[1]);
    assert!(s.execute("effects.pasteKeyframes", json!({})).is_err(), "nothing copied");
    s.execute("effects.apply", json!({"clips": [a.id.0], "effect": "gaussian_blur"})).unwrap();
    let blur = index_of(&s, a.id, "gaussian_blur");
    set(&mut s, a.id, blur, "blurriness", json!(40.0), a.start.0 + SEC);
    copy_all(&mut s, a.id, blur, &["blurriness"]);
    let before = item(&s, b.id);
    let undo = s.history.undo.len();
    let e = s.execute("effects.pasteKeyframes", json!({"clips": [b.id.0]})).unwrap_err().to_string();
    assert!(e.contains("Gaussian Blur") && e.contains("Blurriness"), "{e}");
    let audio = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
    assert!(s.execute("effects.pasteKeyframes", json!({"clips": [audio.0]})).is_err());
    s.execute("timeline.select", json!({"clips": []})).unwrap();
    let e = s.execute("edit.paste", json!({})).unwrap_err().to_string();
    assert!(e.contains("select a clip"), "{e}");
    // a chosen effect takes them or nothing does
    let motion = index_of(&s, a.id, "motion");
    for (clips, effect) in [(vec![a.id.0], json!(999)), (vec![a.id.0], json!(motion)), (vec![a.id.0], json!("motion")), (vec![a.id.0, b.id.0], json!(blur))] {
        let p = json!({"clips": clips, "effect": effect});
        assert!(s.execute("effects.pasteKeyframes", p.clone()).is_err(), "{p}");
    }
    assert_eq!((item(&s, b.id), s.history.undo.len()), (before, undo));
    // the playhead away from the clip they are from: there is nowhere else to put them
    s.execute("playhead.set", json!({"time": b.start.0 + SEC / 2})).unwrap();
    let e = s.execute("effects.pasteKeyframes", json!({"clips": [a.id.0]})).unwrap_err().to_string();
    assert!(e.contains("playhead"), "{e}");
}

#[test]
fn paste_pastes_what_was_copied_last() {
    let (mut s, clips) = fixture();
    let (a, b) = (&clips[0], &clips[1]);
    let motion = scaled(&mut s, a);
    s.execute("timeline.select", json!({"clips": [b.id.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    copy_all(&mut s, a.id, motion, &["scale"]);
    assert!(s.state.clipboard.is_empty());
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(keys(&s, b.id, index_of(&s, b.id, "motion"), "scale").len(), 2);
    // effects, then clips copied after the keyframes
    s.execute("effects.copy", json!({"clip": a.id.0, "effects": ["motion"]})).unwrap();
    assert!(s.state.keyframe_clipboard.is_none());
    copy_all(&mut s, a.id, motion, &["scale"]);
    assert!(s.state.effect_clipboard.is_none());
    s.execute("timeline.select", json!({"clips": [b.id.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.keyframe_clipboard.is_none());
    // a graphic's layers, and keyframes after them
    let (g, [one, ..]) = graphic(&mut s);
    set(&mut s, g.id, one, "opacity", json!(10.0), 0);
    copy_all(&mut s, g.id, one, &["opacity"]);
    s.execute("graphics.copyEntries", json!({"clip": g.id.0, "entries": [one]})).unwrap();
    assert!(s.state.keyframe_clipboard.is_none() && !s.state.graphic_clipboard.is_empty());
    copy_all(&mut s, g.id, one, &["opacity"]);
    assert!(s.state.graphic_clipboard.is_empty());
}

#[test]
fn hostile_references_and_times_are_refused() {
    let (mut s, clips) = fixture();
    let a = &clips[0];
    let motion = scaled(&mut s, a);
    let good = refs(&s, a.id, motion, "scale").remove(0);
    let with = |k: &str, v: Value| {
        let mut r = good.clone();
        r[k] = v;
        json!({"keyframes": [r]})
    };
    for p in [
        json!({}),
        json!({"keyframes": []}),
        json!({"keyframes": [1]}),
        json!({"keyframes": vec![good.clone(); MAX_KEYS + 1]}),
        with("clip", json!(u64::MAX)),
        with("effect", json!(4096)),
        with("param", json!("nope")),
        with("mask", json!(3)),
        with("time", json!(i64::MAX)),
        with("extra", json!(1)),
    ] {
        assert!(s.execute("effects.copyKeyframes", p.clone()).is_err(), "{p}");
    }
    assert!(s.state.keyframe_clipboard.is_none());
    // the same keyframe twice is one
    assert_eq!(s.execute("effects.copyKeyframes", json!({"keyframes": [good, good]})).unwrap()["copied"], 1);
    for t in [-1, i64::MAX] {
        assert!(s.execute("effects.pasteKeyframes", json!({"clips": [a.id.0], "time": t})).is_err(), "{t}");
    }
    // past the clip's end they are kept, and counted
    let r = s.execute("effects.pasteKeyframes", json!({"clips": [a.id.0], "time": a.end().0 + SEC})).unwrap();
    assert_eq!(r["outside"], 1, "{r}");
}
