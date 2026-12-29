//! VixL: while a clip's edge is dragged in the Timeline: its length before the drag and now at the
//! pointer, and the finished picture at that edge in the Program monitor.

use std::time::{Duration, Instant};

use crate::support::{Drive, Launch, builder, demo_session, driver, save_settled_shot, with_shots};
use egui::{Pos2, pos2};
use filmcraft_project::{ClipId, TrackItem};
use filmcraft_time::format_time;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn fixture() -> (Self, ClipId) {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_step_dt(1.0 / 60.0)));
        d.exec("playhead.set", json!({"seconds": 1.0}));
        let c = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
        d.frames(3);
        (d, c)
    }
    fn send(&mut self, e: egui::Event) {
        self.harness.input_mut().events.push(e);
        self.frames(1);
    }
    fn button(&mut self, pos: Pos2, pressed: bool) {
        self.send(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
    }
    fn clip(&mut self, c: ClipId) -> TrackItem {
        self.app().session.active_sequence().unwrap().find_item(c).unwrap().1.clone()
    }
    /// Press the Out edge of `c` and move it left by `dx` points, a few at a time.
    fn pull_out_edge(&mut self, c: ClipId, dx: f32) -> Pos2 {
        let at = self.ok("ui.timeline.locate", json!({"clip": c.0, "edge": "out"}));
        // near the top of the track: lower down a transition on the cut takes the press
        let top = self.expect_rect(&format!("timeline.clip.{}", c.0))[1] as f32;
        let at = pos2(at["x"].as_f64().unwrap() as f32 - 1.0, top + 8.0);
        self.send(egui::Event::PointerMoved(at));
        self.button(at, true);
        for i in 1..=8 {
            self.send(egui::Event::PointerMoved(at - egui::vec2(dx * i as f32 / 8.0, 0.0)));
        }
        self.frames(2);
        at - egui::vec2(dx, 0.0)
    }
    /// Wait until the Program monitor shows this frame of the project at this revision.
    fn shows(&mut self, frame: i64, revision: u64) {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            self.frames(1);
            let shown = self.app().program_picture();
            if shown.is_some_and(|k| (k.frame, k.revision) == (frame, revision)) {
                return;
            }
            assert!(Instant::now() < until, "waiting for frame {frame} at {revision}, showing {shown:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn shows_the_playhead(&mut self) {
        let s = &self.app().session;
        let (frame, revision) = (s.sequence_rate().frame_at(s.playhead()), s.revision);
        self.shows(frame, revision);
    }
    fn label(&mut self, id: &str) -> Option<String> {
        self.find_element(id).map(|e| e["label"].as_str().unwrap_or_default().to_string())
    }
}

#[test]
fn a_dragged_edge_shows_its_lengths_and_the_picture_there() {
    let (mut d, c) = Driver::fixture();
    d.shows_the_playhead();
    let (was, project) = (d.clip(c), d.app().session.project.clone());
    let end = d.pull_out_edge(c, 60.0);

    // the lengths at the pointer are the clip's before the drag and the one the release leaves
    let label = d.label("timeline.dragLength").expect("the lengths");
    // the picture is the frame at the edge in the edited project, which is not the project's yet
    let trim = d.app().tl.trim.clone().expect("a preview");
    let rate = d.app().session.sequence_rate();
    let frame = rate.frame_at(trim.time);
    d.shows(frame, trim.revision);
    assert_ne!(trim.revision, d.app().session.revision);
    assert!(d.label("program.trimPreview").is_some());
    save_settled_shot(&mut d, "trim-drag.png");
    assert!(std::sync::Arc::ptr_eq(&project, &d.app().session.project), "nothing is edited before the release");

    d.button(end, false);
    d.frames(3);
    let now = d.clip(c);
    assert!(now.duration < was.duration);
    let time = |t| format_time(t, rate, false, Default::default(), 48000);
    assert!(label.contains(&time(was.duration)) && label.contains(&time(now.duration)), "{label}");
    assert_eq!(frame, rate.frame_at(now.end()) - 1, "the clip's last frame");

    // let go, the monitor is back at the playhead and the lengths are gone
    d.shows_the_playhead();
    assert!(d.label("timeline.dragLength").is_none() && d.label("program.trimPreview").is_none());
}

/// While the edge moves its pictures are reduced ones; where it rests the monitor's own follows.
#[test]
fn an_edge_at_rest_shows_the_monitors_own_picture() {
    let (mut d, c) = Driver::fixture();
    d.shows_the_playhead();
    let own = d.app().program_picture().unwrap();
    d.pull_out_edge(c, 60.0);
    let trim = d.app().tl.trim.clone().expect("a preview");
    let frame = d.app().session.sequence_rate().frame_at(trim.time);
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        d.shows(frame, trim.revision);
        let shown = d.app().program_picture().unwrap();
        if (shown.size, shown.draft) == (own.size, own.draft) {
            break;
        }
        assert!(Instant::now() < until, "still {shown:?}, not at {}", own.size);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A position the edge comes back to has its picture still.
#[test]
fn an_edge_that_comes_back_finds_its_picture() {
    let (mut d, c) = Driver::fixture();
    let end = d.pull_out_edge(c, 60.0);
    let revision = |d: &mut Driver| d.app().tl.trim.as_ref().map(|s| s.revision).expect("a preview");
    let first = revision(&mut d);
    d.send(egui::Event::PointerMoved(end - egui::vec2(40.0, 0.0)));
    d.frames(2);
    assert_ne!(revision(&mut d), first);
    d.send(egui::Event::PointerMoved(end));
    d.frames(2);
    assert_eq!(revision(&mut d), first);
}

#[test]
fn the_picture_stays_at_the_playhead_when_turned_off() {
    let (mut d, c) = Driver::fixture();
    d.ok("ui.menu.invoke", json!({"id": "view.compositeWhileTrimming"}));
    d.pull_out_edge(c, 60.0);
    d.shows_the_playhead();
    assert!(d.label("program.trimPreview").is_none());
    assert!(d.label("timeline.dragLength").is_some(), "the lengths show all the same");
}

#[test]
fn escape_drops_the_preview_with_the_drag() {
    let (mut d, c) = Driver::fixture();
    let was = d.clip(c);
    let end = d.pull_out_edge(c, 60.0);
    assert!(d.label("program.trimPreview").is_some());
    let key = |pressed| egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
    d.send(key(true));
    d.send(key(false));
    d.shows_the_playhead();
    d.button(end, false);
    assert_eq!(d.clip(c), was);
}
