//! VixL: several effects selected in Effect Controls (Ctrl- and Shift-click on their headers),
//! copied with the keyboard and pasted onto another clip; Delete removes them all.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_project::ClipId;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with Gaussian Blur and Tint on the first V1 clip, selected, and Effect
    /// Controls showing it; the first two V1 clips.
    fn fixture() -> (Self, ClipId, ClipId) {
        let mut d = Driver::open(demo_session(), builder().with_step_dt(1.0 / 60.0));
        let seq = d.exec("sequence.inspect", json!({}));
        let id = |i: usize| ClipId(seq["video"][0]["items"][i]["clip"].as_u64().unwrap());
        let (a, b) = (id(0), id(1));
        for fx in ["gaussian_blur", "tint"] {
            d.exec("effects.apply", json!({"clips": [a.0], "effect": fx}));
        }
        d.exec("timeline.select", json!({"clips": [a.0]}));
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        (d, a, b)
    }
    fn selected(&mut self) -> Vec<String> {
        self.app().session.selected_effects().into_iter().map(|e| e.effect).collect()
    }
    fn effects(&mut self, c: ClipId) -> Vec<String> {
        self.app().session.active_sequence().unwrap().find_item(c).unwrap().1.effects.iter().map(|e| e.effect.clone()).collect()
    }
    fn rect(&mut self, id: &str) -> [f32; 4] {
        self.frames(2);
        self.element(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    /// Scrolls Effect Controls' rows up or down with the wheel until element `id` is in the upper
    /// part of the panel's body, below its time ruler.
    fn reveal(&mut self, id: &str) {
        let p = self.rect("panel.EffectControls");
        let mut last = None;
        for _ in 0..40 {
            let e = self.rect(id);
            let dy = if e[1] < p[1] + 60.0 {
                40.0
            } else if e[1] + e[3] > p[1] + p[3] * 0.6 {
                -40.0
            } else {
                return;
            };
            if last == Some(e[1]) {
                return;
            }
            last = Some(e[1]);
            self.ok("ui.scroll", json!({"x": p[0] + 40.0, "y": p[1] + p[3] / 2.0, "dy": dy}));
            self.frames(3);
        }
    }
    /// Click effect `effect`'s header, scrolled into view, with `modifiers` held.
    fn header(&mut self, effect: &str, modifiers: serde_json::Value) {
        let id = format!("effectControls.effect.{effect}");
        self.reveal(&id);
        self.ok("ui.click", json!({"id": id, "modifiers": modifiers}));
        self.frames(3);
    }
}

#[test]
fn ctrl_and_shift_click_select_several_effects_and_a_plain_click_one() {
    let (mut d, _, _) = Driver::fixture();
    d.header("gaussian_blur", json!({}));
    assert_eq!(d.selected(), ["gaussian_blur"]);
    d.header("tint", json!({"command": true}));
    assert_eq!(d.selected(), ["gaussian_blur", "tint"], "Ctrl-click adds");
    d.header("tint", json!({"command": true}));
    assert_eq!(d.selected(), ["gaussian_blur"], "and a second Ctrl-click takes it out");
    // Shift-click selects the run from the first selected to the one clicked, in the panel's order
    d.header("motion", json!({}));
    d.header("tint", json!({"shift": true}));
    let picked = d.selected();
    assert!(picked.len() >= 3 && picked.contains(&"gaussian_blur".to_string()) && picked.first().map(String::as_str) == Some("motion"), "{picked:?}");
    d.header("tint", json!({}));
    assert_eq!(d.selected(), ["tint"]);
}

#[test]
fn copied_effects_paste_onto_another_clip_and_delete_removes_them_all() {
    let (mut d, a, b) = Driver::fixture();
    d.header("gaussian_blur", json!({}));
    d.header("tint", json!({"command": true}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.key", json!({"key": "Cmd+C"}));
    d.frames(2);
    let clips_before = d.exec("sequence.inspect", json!({}))["video"][0]["items"].as_array().map_or(0, Vec::len);
    // the other clip selected in the Timeline, Paste there pastes the effects, not clips
    let before = d.effects(b);
    d.exec("timeline.select", json!({"clips": [b.0]}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.key", json!({"key": "Cmd+V"}));
    d.frames(2);
    let after = d.effects(b);
    assert_eq!(after.len(), before.len() + 2, "{after:?}");
    assert!(after.contains(&"gaussian_blur".to_string()) && after.contains(&"tint".to_string()));
    assert_eq!(d.exec("sequence.inspect", json!({}))["video"][0]["items"].as_array().map_or(0, Vec::len), clips_before, "no clip was pasted");
    // back on the first clip, Delete with both selected removes both, as one undo step
    d.exec("timeline.select", json!({"clips": [a.0]}));
    d.frames(2);
    d.header("gaussian_blur", json!({}));
    d.header("tint", json!({"command": true}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    assert_eq!(d.selected(), ["gaussian_blur", "tint"]);
    let n = d.effects(a).len();
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    let left = d.effects(a);
    assert_eq!(left.len(), n - 2, "{left:?}");
    assert!(d.effects(a).contains(&"motion".to_string()), "the clip stays, with its fixed effects");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.effects(a).len(), n);
}
