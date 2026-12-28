//! VixL: Effect Controls: the start and end anchors on the clip bar, by pointer and keyboard, and
//! Crop's Scale checkbox.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_settled_shot, with_shots};
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use filmcraft_project::{ClipId, ParamValue, TrackItem};
use serde_json::json;

driver!(Driver);

const KEY: i64 = 20;

impl Driver {
    /// The demo project's first V1 clip selected in Effect Controls, with keyframes on Motion ▸
    /// Scale at its first and its 20th frame, and 20 frames before its end.
    fn fixture() -> (Self, ClipId) {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_step_dt(1.0 / 60.0)));
        let s = &mut d.app().session;
        let c = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        let rate = s.sequence_rate();
        s.edit_sequence("Keyframes", |q, _, _| {
            let it = q.find_item_mut(c).unwrap().1;
            let (a, b) = (it.source_in, it.source_out());
            let p = it.effect_mut("motion").unwrap().params.get_mut("scale").unwrap();
            p.toggle_animation(a);
            for (t, v) in [(a, 50.0), (a + rate.tick_of(KEY), 60.0), (b - rate.tick_of(KEY), 70.0)] {
                p.set_at(t, ParamValue::Float(v));
            }
            Ok(())
        })
        .unwrap();
        d.exec("timeline.select", json!({"clips": [c.0]}));
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        (d, c)
    }
    fn clip(&mut self, c: ClipId) -> TrackItem {
        self.app().session.active_sequence().unwrap().find_item(c).unwrap().1.clone()
    }
    /// The anchors, in frames.
    fn anchors(&mut self, c: ClipId) -> (i64, i64) {
        let rate = self.app().session.sequence_rate();
        let (a, b) = self.clip(c).time_anchors().unwrap_or_default();
        (rate.frame_at(a), rate.frame_at(b))
    }
    fn undo_steps(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }
    fn center(&mut self, id: &str) -> (f32, f32) {
        self.frames(2);
        let r = self.element(id).unwrap_or_else(|| panic!("no element {id}"));
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
    /// Points a frame of clip `c` takes on the keyframe area.
    fn per_frame(&mut self, c: ClipId) -> f32 {
        let lane = self.element("effectControls.lane").unwrap();
        let rate = self.app().session.sequence_rate();
        lane[2] / rate.frame_at(self.clip(c).duration) as f32
    }
    fn drag(&mut self, id: &str, dx: f32) {
        let (x, y) = self.center(id);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + dx, "y": y}, "steps": 8}));
        self.frames(3);
    }
}

#[test]
fn dragging_the_anchors_holds_keyframes_to_the_clips_ends() {
    let (mut d, c) = Driver::fixture();
    let (w, steps) = (d.per_frame(c), d.undo_steps());
    let playhead = d.app().session.playhead();
    d.drag("effectControls.anchor.start", w * KEY as f32 + 3.0);
    assert_eq!(d.anchors(c), (KEY, 0), "onto the keyframe near where it was let go");
    d.drag("effectControls.anchor.end", -w * KEY as f32 - 3.0);
    assert_eq!(d.anchors(c), (KEY, KEY));
    save_settled_shot(&mut d, "keyframe-anchors.png");
    assert_eq!(d.undo_steps(), steps + 2, "each drag is one undo step");
    assert_eq!(d.app().session.playhead(), playhead, "a handle takes the pointer before the playhead does");

    let before = d.clip(c);
    d.exec("timeline.trim", json!({"clip": c.0, "edge": "in", "deltaFrames": 9}));
    d.exec("timeline.trim", json!({"clip": c.0, "edge": "out", "deltaFrames": -4}));
    let after = d.clip(c);
    let times = |it: &TrackItem| {
        let k = &it.effect("motion").unwrap().param("scale").unwrap().keyframes;
        (k[0].time - it.source_in, k[1].time - it.source_in, it.source_out() - k[2].time)
    };
    assert!(after.duration < before.duration);
    assert_eq!(times(&after), times(&before), "the keyframes kept their distance to the ends");

    // back to the end of the clip turns one off
    let bar = d.element("effectControls.lane").unwrap();
    d.drag("effectControls.anchor.start", -bar[2]);
    assert_eq!(d.anchors(c), (0, KEY));
}

#[test]
fn the_anchors_work_by_keyboard_and_escape_abandons_a_drag() {
    let (mut d, c) = Driver::fixture();
    d.harness.get_by_role_and_label(Role::Slider, "End anchor").focus();
    d.frames(2);
    let playhead = d.app().session.playhead();
    for _ in 0..3 {
        d.ok("ui.key", json!({"key": "ArrowLeft"}));
    }
    assert_eq!(d.anchors(c), (0, 3));
    d.ok("ui.key", json!({"key": "ArrowRight"}));
    assert_eq!(d.anchors(c), (0, 2));
    assert_eq!(d.app().session.playhead(), playhead, "the arrows are the handle's while it has the keyboard");
    assert_eq!(d.harness.get_by_role_and_label(Role::Slider, "End anchor").value().as_deref(), Some("2 frames"));

    let (x, y) = d.center("effectControls.anchor.start");
    let at = |x: f32| egui::pos2(x, y);
    let button =
        |x: f32, pressed: bool| egui::Event::PointerButton { pos: at(x), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    d.harness.event(egui::Event::PointerMoved(at(x)));
    d.harness.event(button(x, true));
    d.frames(2);
    for i in 1..6 {
        d.harness.event(egui::Event::PointerMoved(at(x + 12.0 * i as f32)));
        d.frames(1);
    }
    d.harness.key_press(egui::Key::Escape);
    d.frames(2);
    d.harness.event(button(x + 60.0, false));
    d.frames(3);
    assert_eq!(d.anchors(c), (0, 2), "nothing changed");
}

/// A Crop saved before it had the Scale checkbox still shows it, off, and ticking it fits the clip.
#[test]
fn an_older_crop_gets_the_scale_checkbox() {
    let (mut d, c) = Driver::fixture();
    d.exec("effects.apply", json!({"clips": [c.0], "effect": "crop"}));
    d.app()
        .session
        .edit_sequence("Older project", |q, _, _| {
            q.find_item_mut(c).unwrap().1.effect_mut("crop").unwrap().params.remove("scale");
            Ok(())
        })
        .unwrap();
    d.frames(3);
    assert!(!d.clip(c).fits_frame());
    d.harness.get_by_role_and_label(Role::CheckBox, "Scale").click_accesskit();
    d.frames(3);
    assert!(d.clip(c).fits_frame(), "ticked");
    d.harness.get_by_role_and_label(Role::CheckBox, "Scale").click_accesskit();
    d.frames(3);
    assert!(!d.clip(c).fits_frame(), "and off again");
}
