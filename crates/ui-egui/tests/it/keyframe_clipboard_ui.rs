//! VixL: keyframes copied, cut and pasted in Effect Controls, with the keys and the menus: later in
//! the same clip, onto another clip's effect, and onto another layer of a graphic.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls};
use filmcraft_project::graphic::TEXT_LAYER;
use filmcraft_project::{ClipId, TrackItem};
use filmcraft_ui_egui::ClipboardMedia;
use filmcraft_ui_egui::state::KeyframeRef;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with its first video clip selected in Effect Controls, and the second one.
    fn demo() -> (Self, u64, u64) {
        let mut d = Driver::open(demo_session(), builder().with_step_dt(1.0 / 60.0));
        let seq = d.exec("sequence.inspect", json!({}));
        let id = |i: usize| seq["video"][0]["items"][i]["clip"].as_u64().unwrap();
        let (a, b) = (id(0), id(1));
        d.exec("timeline.select", json!({"clips": [a]}));
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        (d, a, b)
    }
    fn item(&self, clip: u64) -> TrackItem {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone()
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.frames(2);
        self.element_rect(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn click(&mut self, id: &str, button: &str) {
        reveal_in_effect_controls(self, id, Self::rect);
        self.ok("ui.click", json!({"id": id, "button": button}));
        self.frames(3);
    }
    /// A row of the open menu.
    fn choose(&mut self, row: &str) {
        self.rect(row);
        self.ok("ui.click", json!({"id": row}));
        self.frames(3);
    }
    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }
    fn index(&self, clip: u64, effect: &str) -> usize {
        self.item(clip).effects.iter().position(|e| e.effect == effect).unwrap()
    }
    /// Keyframes of `param` of effect `effect` at these times (seconds) and values.
    fn animate(&mut self, clip: u64, effect: usize, param: &str, keys: &[(f64, serde_json::Value)]) -> Vec<KeyframeRef> {
        for (seconds, value) in keys {
            self.exec("effects.setParam", json!({"clip": clip, "effect": effect, "param": param, "value": value, "keyframe": true, "seconds": seconds}));
        }
        self.frames(2);
        self.item(clip).effects[effect].params[param]
            .keyframes
            .iter()
            .map(|k| KeyframeRef { clip, effect, param: param.into(), mask: None, time: k.time })
            .collect()
    }
    fn id_of(&self, k: &KeyframeRef) -> String {
        format!("effectControls.{}.{}.keyframe.{}", self.item(k.clip).effects[k.effect].effect, k.param, k.time.0)
    }
    fn select(&mut self, keys: &[KeyframeRef]) {
        for (i, k) in keys.iter().enumerate() {
            let id = self.id_of(k);
            reveal_in_effect_controls(self, &id, Self::rect);
            self.ok("ui.click", json!({"id": id, "modifiers": {"shift": i > 0}}));
            self.frames(3);
        }
        assert_eq!(self.app().ui.keyframe_selection, keys);
    }
    fn count(&self, clip: u64, effect: usize, param: &str) -> usize {
        self.item(clip).effects[effect].params[param].keyframes.len()
    }
    fn undo_len(&self) -> usize {
        self.harness.state().session.history.undo.len()
    }
    /// Right-click the empty corner of the keyframe lane.
    fn lane_menu(&mut self) {
        self.ok("ui.click", json!({"id": "effectControls.lane", "fx": 0.97, "fy": 0.97, "button": "right"}));
        self.frames(3);
    }
}

#[test]
fn copied_keyframes_paste_at_the_playhead_and_onto_another_clip() {
    let (mut d, a, b) = Driver::demo();
    let motion = d.index(a, "motion");
    let keys = d.animate(a, motion, "scale", &[(0.5, json!(50.0)), (1.0, json!(80.0))]);
    d.select(&keys);
    let clips = d.item(a).effects.len();
    // files copied somewhere else before the keyframes: Paste is for the keyframes
    d.app().hooks.clipboard_media = Some(Box::new(|| Some(ClipboardMedia::Files(vec!["/nowhere/old.png".into()]))));
    d.key("Cmd+C");
    d.exec("playhead.set", json!({"seconds": 2}));
    let undo = d.undo_len();
    d.key("Cmd+V");
    assert_eq!((d.count(a, motion, "scale"), d.undo_len()), (4, undo + 1));
    let pasted = d.app().ui.keyframe_selection.clone();
    assert_eq!(pasted.len(), 2, "the pasted keyframes are the ones selected");
    assert!(pasted.iter().all(|k| !keys.contains(k) && k.clip == a));
    assert_eq!(d.item(a).effects.len(), clips);
    // the other clip selected in the Timeline, and Paste there
    d.exec("timeline.select", json!({"clips": [b]}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let count = |d: &Driver| d.harness.state().session.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>();
    let before = count(&d);
    d.key("Cmd+V");
    let to = d.index(b, "motion");
    assert_eq!((d.count(b, to, "scale"), count(&d)), (2, before), "the keyframes, not the files or a clip");
    assert!(d.app().ui.keyframe_selection.iter().all(|k| k.clip == b));
}

#[test]
fn keyframes_paste_onto_the_layer_clicked_in_essential_graphics() {
    let mut d = Driver::open(demo_session(), builder().with_step_dt(1.0 / 60.0));
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 0}));
    let clip = d.exec("graphics.newText", json!({"text": "ONE"}))["clip"].as_u64().unwrap();
    d.exec("graphics.newText", json!({"clip": clip, "text": "TWO"}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    // the list and Effect Controls beside each other
    for panel in ["Text", "EssentialGraphics", "EffectControls"] {
        d.ok("ui.panel.show", json!({"panel": panel}));
    }
    d.frames(4);
    let text: Vec<usize> = d.item(clip).effects.iter().enumerate().filter(|(_, e)| e.effect == TEXT_LAYER).map(|(i, _)| i).collect();
    let (one, two) = (text[0], text[1]);
    let keys = d.animate(clip, one, "rotation", &[(0.0, json!(0.0)), (1.0, json!(90.0))]);
    d.app().ui.keyframe_selection = keys;
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.key("Cmd+C");
    // the other text layer, clicked in the layer list, and Paste there
    d.ok("ui.click", json!({"id": "graphics.layers.1"}));
    d.frames(3);
    d.key("Cmd+V");
    assert_eq!((d.count(clip, one, "rotation"), d.count(clip, two, "rotation")), (2, 2), "{}", d.app().ui.status);
    let effects = d.item(clip).effects;
    assert_eq!(effects[one].params["rotation"].keyframes, effects[two].params["rotation"].keyframes);
}

#[test]
fn cut_moves_keyframes_and_a_clicked_effect_is_copied_instead_of_them() {
    let (mut d, a, _) = Driver::demo();
    d.exec("effects.apply", json!({"clips": [a], "effect": "gaussian_blur"}));
    let motion = d.index(a, "motion");
    let keys = d.animate(a, motion, "scale", &[(0.5, json!(50.0)), (1.0, json!(80.0))]);
    d.select(&keys);
    let undo = d.undo_len();
    d.key("Cmd+X");
    assert_eq!((d.count(a, motion, "scale"), d.undo_len()), (0, undo + 1));
    d.exec("playhead.set", json!({"seconds": 1.5}));
    d.key("Cmd+V");
    assert_eq!(d.count(a, motion, "scale"), 2);
    assert_eq!(d.app().ui.keyframe_selection.len(), 2);
    // an effect's header clicked after that: it is what Copy copies
    d.click("effectControls.effect.gaussian_blur", "left");
    assert!(d.app().ui.keyframe_selection.is_empty());
    d.key("Cmd+C");
    let s = &d.harness.state().session.state;
    assert!(s.keyframe_clipboard.is_none() && s.effect_clipboard.is_some());
}

#[test]
fn the_menus_cut_copy_and_paste_keyframes() {
    let (mut d, a, _) = Driver::demo();
    let blur = d.exec("effects.apply", json!({"clips": [a], "effect": "gaussian_blur"}))["applied"][0]["index"].as_u64().unwrap() as usize;
    d.exec("effects.apply", json!({"clips": [a], "effect": "gaussian_blur"}));
    let motion = d.index(a, "motion");
    let keys = d.animate(a, motion, "scale", &[(0.5, json!(50.0)), (1.0, json!(80.0)), (1.5, json!(20.0))]);
    // nothing selected and nothing copied: no menu
    d.lane_menu();
    assert!(d.element_rect("effectControls.keyframeMenu.paste").is_none());
    // a keyframe's own menu copies only it, unless it is one of those selected
    let id = d.id_of(&keys[2]);
    d.click(&id, "right");
    d.choose("effectControls.keyframeMenu.copy");
    d.exec("playhead.set", json!({"seconds": 2}));
    d.lane_menu();
    assert!(d.element_rect("effectControls.keyframeMenu.clear").is_none(), "nothing is selected to clear");
    d.choose("effectControls.keyframeMenu.paste");
    assert_eq!(d.count(a, motion, "scale"), 4);
    d.exec("edit.undo", json!({}));
    d.select(&keys[..2]);
    let id = d.id_of(&keys[0]);
    d.click(&id, "right");
    d.choose("effectControls.keyframeMenu.cut");
    assert_eq!(d.count(a, motion, "scale"), 1);
    // the menu of an effect's header: only where they fit
    d.exec("playhead.set", json!({"seconds": 2}));
    d.click("effectControls.effect.motion", "right");
    d.choose("effectControls.effect.motion.pasteKeyframes");
    assert_eq!(d.count(a, motion, "scale"), 3);
    d.click("effectControls.effect.gaussian_blur", "right");
    d.choose("effectControls.effect.gaussian_blur.pasteKeyframes");
    assert_eq!(d.count(a, motion, "scale"), 3, "the row is greyed out on an effect without Scale");
    d.key("Escape");
    // blurriness from one Gaussian Blur to the other, by its header's menu
    let keys = d.animate(a, blur, "blurriness", &[(0.5, json!(10.0)), (1.0, json!(40.0))]);
    d.app().ui.keyframe_selection = keys;
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.key("Cmd+C");
    let other = d.item(a).effects.iter().rposition(|e| e.effect == "gaussian_blur").unwrap();
    assert_ne!(other, blur);
    d.exec("effects.select", json!({"clip": a, "effect": other}));
    d.key("Cmd+V");
    assert_eq!((d.count(a, blur, "blurriness"), d.count(a, other, "blurriness")), (2, 2));
}
