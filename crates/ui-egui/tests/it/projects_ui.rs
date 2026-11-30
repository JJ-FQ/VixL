//! VixL: several projects open in one window. Opening a project keeps the open ones; the Timeline's
//! tab strip groups each project's sequences behind its name and the Project panel lists the
//! projects; switching keeps each project's changes, undo history and sequences apart; clips copy
//! across; Close Project, Close All Projects and Quit ask about each project's unsaved changes;
//! every open project keeps a recovery journal, and after a crash or a quit with unsaved changes
//! all of them are offered back.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_engine::Session;
use filmcraft_engine::autosave::AutosaveConfig;
use filmcraft_engine::project::{ClipId, Label};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn new(session: Session) -> Self {
        Self::open(session, builder())
    }

    /// `projects.list`: every open project in tab order.
    fn projects(&mut self) -> Vec<Value> {
        self.exec("projects.list", json!({})).as_array().cloned().unwrap_or_default()
    }

    fn names(&mut self) -> Vec<String> {
        self.projects().iter().map(|p| p["name"].as_str().unwrap_or_default().to_string()).collect()
    }

    /// The shown project's name.
    fn shown(&mut self) -> String {
        self.app().session.project.name.clone()
    }

    /// File ▸ Open Recent (or Open with a path): opens `path` from the UI.
    fn open_from_menu(&mut self, path: &str) -> Value {
        let v = self.ok("ui.menu.invoke", json!({"id": "file.open", "params": {"path": path}}));
        self.frames(3);
        v
    }

    /// Make an unsaved change: the first clip of the shown sequence turns `label`.
    fn label_first(&mut self, label: &str) -> ClipId {
        let c = self.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
        self.exec("timeline.select", json!({"clips": [c.0]}));
        self.ok("ui.menu.invoke", json!({"id": format!("edit.label.{label}")}));
        assert!(self.app().session.is_dirty());
        c
    }

    fn label_of(&mut self, clip: ClipId) -> Option<Label> {
        let p = &self.app().session.project;
        p.sequences().filter_map(|i| p.sequence(i.id)).find_map(|q| q.find_item(clip).map(|(_, it)| it.label))
    }

    fn close_window(&mut self) {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(3);
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vixl-projects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The demo saved as `a.fcproj`, `b.fcproj` and `c.fcproj` in `dir` (Save As names each project
/// after its file); the session is left on `a.fcproj` with nothing unsaved.
fn saved_projects(d: &mut Driver, dir: &Path) -> [String; 3] {
    let path = |n: &str| dir.join(format!("{n}.fcproj")).to_string_lossy().into_owned();
    for n in ["c", "b", "a"] {
        d.exec("file.saveAs", json!({"path": path(n)}));
    }
    assert!(!d.app().session.is_dirty());
    [path("a"), path("b"), path("c")]
}

/// Opening a project from the UI keeps the open one, with its unsaved changes and its undo
/// history; both show in the Timeline's tab strip and the Project panel, and a click on either
/// brings it back as it was left.
#[test]
fn opening_a_project_keeps_the_open_one_and_switching_keeps_each_as_it_was() {
    let dir = temp_dir("open");
    let mut d = Driver::demo();
    let [a, b, _] = saved_projects(&mut d, &dir);
    let clip = d.label_first("yellow");
    let undo_a = d.app().session.history.undo.len();

    let r = d.open_from_menu(&b);
    assert_eq!(r["path"], json!(b));
    assert!(d.app().ui.clip_dialog.is_none(), "nothing to ask: the open project stays open");
    assert_eq!(d.names(), ["a", "b"]);
    assert_eq!(d.shown(), "b");
    assert!(!d.app().session.is_dirty());
    assert_eq!(d.label_of(clip), Some(Label::Iris), "B is the saved demo: {:?}", d.label_of(clip));
    for id in ["timeline.project.0", "timeline.project.1", "project.switch.0", "project.switch.1"] {
        assert!(d.has(id), "{id} is shown");
    }
    // B's own history: its undo does not reach A's change
    assert_eq!(d.app().session.history.undo.len(), 0);

    d.click("timeline.project.0");
    assert_eq!(d.shown(), "a");
    assert!(d.app().session.is_dirty(), "A's change is kept");
    assert_eq!(d.label_of(clip), Some(Label::Yellow));
    assert_eq!(d.app().session.history.undo.len(), undo_a);
    assert_eq!(d.app().session.path.as_deref(), Some(a.as_str()));
    let list = d.projects();
    assert_eq!((list[0]["active"].clone(), list[0]["dirty"].clone()), (json!(true), json!(true)));
    assert_eq!((list[1]["active"].clone(), list[1]["dirty"].clone()), (json!(false), json!(false)));

    // the Project panel switches too, and opening an open project shows it instead of a copy
    d.click("project.switch.1");
    assert_eq!(d.shown(), "b");
    d.click("timeline.project.0");
    let r = d.open_from_menu(&b);
    assert_eq!(r["alreadyOpen"], json!(true));
    assert_eq!(d.names(), ["a", "b"]);
    assert_eq!(d.shown(), "b");
    // Window ▸ Projects and Next / Previous Project
    d.ok("ui.menu.invoke", json!({"id": "window.project.0"}));
    assert_eq!(d.shown(), "a");
    d.ok("ui.menu.invoke", json!({"id": "projects.next"}));
    assert_eq!(d.shown(), "b");
    d.ok("ui.menu.invoke", json!({"id": "projects.next"}));
    assert_eq!(d.shown(), "a", "wraps round");
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Debug)]
struct OsFile(PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// Project files dropped on the window open beside the open project, each of them, with nothing
/// asked about the open project's unsaved changes (it stays open with them).
#[test]
fn dropped_project_files_open_beside_the_open_project() {
    let dir = temp_dir("drop");
    let mut d = Driver::demo();
    let [_, b, c] = saved_projects(&mut d, &dir);
    d.label_first("yellow");
    for p in [&b, &c] {
        d.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(PathBuf::from(p))));
    }
    d.frames(1);
    d.harness.input_mut().dropped_files.clear();
    d.frames(3);
    assert!(d.app().ui.clip_dialog.is_none());
    assert_eq!(d.names(), ["a", "b", "c"]);
    assert_eq!(d.projects()[0]["dirty"], json!(true), "a keeps its change");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A new project opens beside the open one; the demo or a new project left as it was is replaced
/// by the next project opened instead of staying open.
#[test]
fn new_projects_open_beside_and_untouched_ones_are_replaced() {
    let dir = temp_dir("new");
    let mut d = Driver::demo();
    let [a, b, _] = saved_projects(&mut d, &dir);
    d.ok("ui.menu.invoke", json!({"id": "file.newProject", "params": {"name": "Fresh"}}));
    assert_eq!(d.names(), ["a", "Fresh"]);
    // the untouched new project gives its place to the next one opened
    d.open_from_menu(&b);
    assert_eq!(d.names(), ["a", "b"]);
    // Home's demo project opens beside them too, instead of replacing b
    d.ok("ui.menu.invoke", json!({"id": "file.openDemoProject"}));
    assert_eq!(d.projects().len(), 3);
    d.ok("ui.menu.invoke", json!({"id": "projects.close", "params": {"index": 2}}));
    assert_eq!(d.names(), ["a", "b"]);
    // with the setting off, opening replaces the open project, as before
    d.app().session.prefs.general.projects_side_by_side = false;
    d.exec("file.newProject", json!({"name": "Replaced"}));
    assert_eq!(d.names(), ["a", "Replaced"]);
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Clips copied in one open project paste into another in the same window, sources and all;
/// the project they came from is unchanged.
#[test]
fn clips_copy_from_one_open_project_to_another() {
    let dir = temp_dir("paste");
    let mut d = Driver::demo();
    let _ = saved_projects(&mut d, &dir);
    // a new project beside it, with an empty sequence and no media
    d.ok("ui.menu.invoke", json!({"id": "file.newProject", "params": {"name": "Target project"}}));
    d.exec("file.newSequence", json!({"name": "Target"}));
    assert_eq!(d.names(), ["a", "Target project"]);
    let items_b = d.app().session.project.items.len();
    d.click("timeline.project.0");
    assert_eq!(d.shown(), "a");
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].clone();
    d.exec("timeline.select", json!({"clips": [clip.id.0]}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    let a_before = d.app().session.revision;

    d.click("timeline.project.1");
    assert_eq!(d.shown(), "Target project");
    let shown = d.app().session.state.active_sequence.and_then(|q| d.app().session.project.item(q)).map(|i| i.name.clone());
    assert_eq!(shown.as_deref(), Some("Target"), "it shows its own sequence");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.menu.invoke", json!({"id": "edit.paste"}));
    let q = d.app().session.active_sequence().unwrap();
    assert!(q.video_tracks.iter().flat_map(|t| &t.items).any(|it| it.name == clip.name), "the clip came across");
    assert!(d.app().session.project.items.len() > items_b, "with its source");
    // one undo takes the paste back, in this project only
    d.ok("ui.menu.invoke", json!({"id": "edit.undo"}));
    assert_eq!(d.app().session.project.items.len(), items_b);

    d.click("timeline.project.0");
    assert_eq!(d.app().session.revision, a_before, "the project copied from is unchanged");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Close Project closes the shown project and shows the next one; with unsaved changes it asks
/// first, and Don't Save leaves the file as it was saved.
#[test]
fn close_project_shows_the_next_open_project() {
    let dir = temp_dir("close");
    let mut d = Driver::demo();
    let [a, b, c] = saved_projects(&mut d, &dir);
    d.open_from_menu(&b);
    d.open_from_menu(&c);
    assert_eq!(d.names(), ["a", "b", "c"]);
    // B, unchanged, closes at once: C (the next tab) shows
    d.click("timeline.project.1");
    d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
    d.frames(2);
    assert_eq!(d.names(), ["a", "c"]);
    assert_eq!(d.shown(), "c");
    // C, the last tab, with a change: asked first; then A shows
    let clip = d.label_first("yellow");
    d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
    d.frames(2);
    assert!(d.has("closeProject.dontSave"));
    // the window stays on the project asked about until the prompt is answered
    let refused = d.call("engine.execute", json!({"command": "projects.activate", "params": {"index": 0}}));
    assert_eq!(refused["ok"], json!(false), "{refused}");
    d.click("timeline.project.0");
    assert_eq!(d.shown(), "c");
    d.click("closeProject.dontSave");
    assert_eq!(d.names(), ["a"]);
    assert_eq!(d.shown(), "a");
    // a project's × in the strip closes it too (with one project open, the strip is the sequences' again)
    d.open_from_menu(&c);
    assert_eq!(d.label_of(clip), Some(Label::Iris), "Don't Save left C as it was saved");
    d.click("timeline.project.1.close");
    assert_eq!(d.names(), ["a"]);
    assert!(!d.has("timeline.project.0"));
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Close All Projects and Quit go through the open projects in tab order: those without unsaved
/// changes close without a question, each one with changes comes to the window and is asked about;
/// Cancel stops there.
#[test]
fn close_all_and_quit_ask_about_each_project_with_unsaved_changes() {
    let dir = temp_dir("quit");
    let mut d = Driver::demo();
    let [a, b, c] = saved_projects(&mut d, &dir);
    let clip = d.label_first("yellow");
    d.open_from_menu(&b);
    d.open_from_menu(&c);
    d.label_first("green");
    d.click("timeline.project.1");
    assert_eq!(d.shown(), "b");

    // Quit: A is asked about first (Cancel stops, nothing closes)
    d.close_window();
    assert_eq!(d.shown(), "a");
    assert!(d.has("quit.cancel"));
    d.click("quit.cancel");
    assert!(!d.app().quit_confirmed);
    assert_eq!(d.names(), ["a", "b", "c"]);
    // Quit again: A is saved, B has nothing to ask, C is not saved; then the window closes
    d.close_window();
    d.click("quit.save");
    assert_eq!(d.shown(), "c");
    assert!(d.has("quit.dontSave"));
    d.click("quit.dontSave");
    assert!(d.app().quit_confirmed);
    d.app().quit_confirmed = false;

    // A's change was saved, C's was not
    let mut check = Driver::demo();
    check.exec("file.open", json!({"path": a}));
    assert_eq!(check.label_of(clip), Some(Label::Yellow));
    check.exec("file.open", json!({"path": c}));
    assert_eq!(check.label_of(clip), Some(Label::Iris));
    drop(check);

    // Close All Projects: unchanged ones close at once, a changed one is asked about
    let mut d = Driver::demo();
    let _ = saved_projects(&mut d, &dir);
    d.open_from_menu(&b);
    d.open_from_menu(&c);
    d.label_first("green");
    d.ok("ui.menu.invoke", json!({"id": "file.closeAllProjects"}));
    d.frames(2);
    assert_eq!(d.names(), ["c"], "A and B closed without a question");
    assert!(d.has("closeProject.dontSave"));
    d.click("closeProject.dontSave");
    assert_eq!(d.projects().len(), 1);
    assert!(d.app().session.path.is_none() && !d.app().session.is_dirty(), "an empty project is left");
    // Close All Other Projects keeps the shown one
    d.open_from_menu(&a);
    d.open_from_menu(&b);
    d.ok("ui.menu.invoke", json!({"id": "file.closeAllOtherProjects"}));
    d.frames(2);
    assert_eq!(d.names(), ["b"]);
    let _ = std::fs::remove_dir_all(&dir);
}

fn wait_for_journals(d: &mut Driver, data: &Path, n: usize) {
    let t0 = Instant::now();
    loop {
        d.frames(2);
        let snapshots = std::fs::read_dir(data.join("Recovery"))
            .map(|rd| rd.filter_map(Result::ok).filter(|e| e.path().join("snapshot.fcproj").is_file()).count())
            .unwrap_or(0);
        if snapshots >= n {
            return;
        }
        assert!(t0.elapsed() < Duration::from_secs(20), "timed out waiting for {n} recovery journals ({snapshots} written)");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn session_with_journal(data: &Path) -> Session {
    let mut s = demo_session();
    let mut cfg = AutosaveConfig::new(data);
    cfg.journal_debounce = Duration::from_millis(20);
    s.start_autosave(cfg).unwrap();
    s
}

/// Every open project keeps its own recovery journal: after a crash, the next launch offers each
/// one's unsaved changes, and Recover All opens them side by side, each with its changes.
#[test]
fn after_a_crash_every_open_project_is_offered_and_recover_all_opens_them_side_by_side() {
    let dir = temp_dir("crash");
    let data = dir.join("data");
    let mut d = Driver::new(session_with_journal(&data));
    let [_, b, _] = saved_projects(&mut d, &dir);
    let clip = d.label_first("yellow");
    d.open_from_menu(&b);
    d.label_first("green");
    d.exec("file.newBin", json!({"name": "Only in B"}));
    wait_for_journals(&mut d, &data, 2);
    // the process dies: the journals stay, their locks are free
    drop(d);

    let mut next = Session::default();
    next.start_autosave(AutosaveConfig::new(&data)).unwrap();
    assert_eq!(next.recovery_candidates().len(), 2, "both projects' unsaved changes are offered");
    let mut d = Driver::new(next);
    assert!(d.has("recovery.recoverAll"));
    d.click("recovery.recoverAll");
    d.frames(2);
    assert!(!d.has("recovery.recover"), "nothing is left to offer");
    let list = d.projects();
    let mut names: Vec<String> = list.iter().map(|p| p["name"].as_str().unwrap().to_string()).collect();
    names.sort();
    assert_eq!(names, ["a", "b"]);
    assert!(list.iter().all(|p| p["dirty"] == json!(true)), "recovered changes are unsaved: {list:?}");
    let a_index = list.iter().position(|p| p["name"] == "a").unwrap();
    d.ok("ui.menu.invoke", json!({"id": format!("window.project.{a_index}")}));
    assert_eq!(d.label_of(clip), Some(Label::Yellow));
    let b_index = list.iter().position(|p| p["name"] == "b").unwrap();
    d.ok("ui.menu.invoke", json!({"id": format!("window.project.{b_index}")}));
    assert_eq!(d.label_of(clip), Some(Label::Green));
    let has_bin = d.app().session.project.root.children.iter().any(|c| matches!(c, filmcraft_engine::project::BinEntry::Bin(b) if b.name == "Only in B"));
    assert!(has_bin, "B's new bin came back");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Quitting with unsaved changes in several projects (a scripted quit, which does not ask) keeps
/// each project's changes for the next launch; a project with nothing unsaved leaves no journal.
#[test]
fn quitting_keeps_each_open_projects_unsaved_changes_for_the_next_launch() {
    let dir = temp_dir("exit");
    let data = dir.join("data");
    let mut d = Driver::new(session_with_journal(&data));
    let [_, b, c] = saved_projects(&mut d, &dir);
    d.label_first("yellow");
    d.open_from_menu(&b);
    d.open_from_menu(&c);
    d.label_first("green");
    wait_for_journals(&mut d, &data, 2);
    eframe::App::on_exit(d.app());
    drop(d);

    let mut next = Session::default();
    next.start_autosave(AutosaveConfig::new(&data)).unwrap();
    let mut offered: Vec<(String, bool)> = next.recovery_candidates().iter().map(|c| (c.meta.project_name.clone(), c.meta.clean_exit)).collect();
    offered.sort();
    assert_eq!(offered, [("a".to_string(), true), ("c".to_string(), true)]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project waiting in the background keeps auto-saving: its journal follows its later changes
/// too, so a crash after switching away loses nothing.
#[test]
fn a_waiting_project_keeps_its_journal_up_to_date() {
    let dir = temp_dir("waiting");
    let data = dir.join("data");
    let mut d = Driver::new(session_with_journal(&data));
    let [_, b, _] = saved_projects(&mut d, &dir);
    d.open_from_menu(&b);
    d.label_first("yellow");
    wait_for_journals(&mut d, &data, 1);
    // B waits while A is edited; then B is changed once more and A shown again before the crash
    d.click("timeline.project.0");
    d.label_first("green");
    d.click("timeline.project.1");
    d.exec("file.newBin", json!({"name": "Late change"}));
    d.click("timeline.project.0");
    let t0 = Instant::now();
    let journaled_late_change = |data: &Path| {
        std::fs::read_dir(data.join("Recovery"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|e| std::fs::read(e.path().join("snapshot.fcproj")).is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains("Late change")))
    };
    while !journaled_late_change(&data) {
        assert!(t0.elapsed() < Duration::from_secs(20), "the waiting project's journal did not follow its change");
        d.frames(2);
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What must hold after every step of [`a_long_mixed_session_across_several_projects_stays_consistent`].
fn assert_consistent(d: &mut Driver, step: usize, op: &str) {
    let ctx = format!("step {step} ({op})");
    assert!(d.app().ui_error.is_none(), "{ctx}: a panel failed: {:?}", d.app().ui_error);
    let list = d.projects();
    assert!(!list.is_empty(), "{ctx}");
    assert_eq!(list.iter().filter(|p| p["active"] == json!(true)).count(), 1, "{ctx}: one shown project: {list:?}");
    let shown = d.shown();
    assert!(list.iter().any(|p| p["active"] == json!(true) && p["name"] == json!(shown)), "{ctx}: {list:?}");
    // the strip groups by project only with several open
    d.frames(1);
    assert_eq!(d.has("timeline.project.0"), list.len() > 1, "{ctx}");
    let s = &d.app().session;
    if let Some(seq) = s.state.active_sequence {
        assert!(s.project.sequence(seq).is_some(), "{ctx}: the shown sequence is the project's");
        let q = s.project.sequence(seq).unwrap();
        for c in &s.state.selection {
            assert!(q.find_item(*c).is_some(), "{ctx}: a selected clip is not in the shown sequence");
        }
    }
    for id in &s.state.open_sequences {
        assert!(s.project.sequence(*id).is_some(), "{ctx}: an open sequence tab is not the project's");
    }
}

/// Many steps of everyday work spread over several open projects (open, new, switch by tab, chip
/// and menu, edit, undo, redo, play, copy, paste, save, close with and without unsaved changes),
/// in a fixed pseudo-random order: after each one the window shows one project consistently and
/// nothing failed. Then every project with unsaved changes has a recovery journal, and a quit
/// keeps exactly those for the next launch.
#[test]
fn a_long_mixed_session_across_several_projects_stays_consistent() {
    for seed in [0x5eed_1234_abcd, 7, 2026] {
        mixed_session(seed);
    }
}

fn mixed_session(mut seed: u64) {
    let dir = temp_dir(&format!("mixed-{seed}"));
    let data = dir.join("data");
    let mut d = Driver::new(session_with_journal(&data));
    let paths = saved_projects(&mut d, &dir);
    let mut ops = [0usize; 14];
    let mut next = move |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % n.max(1)
    };
    for step in 0..160 {
        let count = d.projects().len();
        let op = next(14);
        let name = match op {
            0 => {
                let p = paths[next(3)].clone();
                d.open_from_menu(&p);
                "open"
            }
            1 if count < 5 => {
                d.ok("ui.menu.invoke", json!({"id": "file.newProject", "params": {"name": format!("New {step}")}}));
                d.exec("file.newSequence", json!({"name": "Main"}));
                "new"
            }
            2 if count > 1 => {
                d.click(&format!("timeline.project.{}", next(count)));
                "tab"
            }
            3 if count > 1 => {
                d.click(&format!("project.switch.{}", next(count)));
                "chip"
            }
            4 => {
                let first = d.app().session.active_sequence().and_then(|q| q.video_tracks.iter().flat_map(|t| &t.items).next().map(|c| c.id));
                match first {
                    Some(c) => {
                        d.exec("timeline.select", json!({"clips": [c.0]}));
                        let label = ["yellow", "green", "violet", "iris"][next(4)];
                        d.ok("ui.menu.invoke", json!({"id": format!("edit.label.{label}")}));
                    }
                    None => drop(d.exec("file.newBin", json!({"name": format!("Bin {step}")}))),
                }
                "edit"
            }
            5 => {
                let _ = d.call("ui.menu.invoke", json!({"id": "edit.undo"}));
                "undo"
            }
            6 => {
                let _ = d.call("ui.menu.invoke", json!({"id": "edit.redo"}));
                "redo"
            }
            7 if d.app().session.active_sequence().is_some() => {
                d.ok("ui.menu.invoke", json!({"id": "playback.toggle"}));
                d.frames(4);
                "play"
            }
            8 => {
                let first = d.app().session.active_sequence().and_then(|q| q.video_tracks.iter().flat_map(|t| &t.items).next().map(|c| c.id));
                if let Some(c) = first {
                    d.exec("timeline.select", json!({"clips": [c.0]}));
                    d.ok("ui.set", json!({"focused": "Timeline"}));
                    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
                }
                "copy"
            }
            9 if d.app().session.active_sequence().is_some() => {
                d.ok("ui.set", json!({"focused": "Timeline"}));
                let _ = d.call("ui.menu.invoke", json!({"id": "edit.paste"}));
                "paste"
            }
            10 if count > 1 => {
                d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
                d.frames(2);
                if d.has("closeProject.dontSave") {
                    d.click("closeProject.dontSave");
                }
                "close"
            }
            11 if d.app().session.path.is_some() => {
                d.ok("ui.menu.invoke", json!({"id": "file.save"}));
                "save"
            }
            12 => {
                d.ok("ui.menu.invoke", json!({"id": "projects.next"}));
                "next"
            }
            13 if count > 2 => {
                d.ok("ui.menu.invoke", json!({"id": "file.closeAllOtherProjects"}));
                d.frames(2);
                while d.has("closeProject.dontSave") {
                    d.click("closeProject.dontSave");
                }
                "closeOthers"
            }
            _ => "skip",
        };
        if name != "skip" {
            ops[op] += 1;
        }
        d.frames(2);
        assert!(d.app().ui.clip_dialog.is_none(), "seed {seed} step {step} ({name}): a prompt was left open");
        assert_consistent(&mut d, step, &format!("seed {seed}: {name}"));
    }
    if d.app().playback.playing {
        d.ok("ui.menu.invoke", json!({"id": "playback.toggle"}));
    }
    assert!(ops.iter().all(|n| *n > 0), "seed {seed}: every kind of step ran: {ops:?}");

    // every project with unsaved changes has a journal of them; no other project has one
    let dirty = d.projects().iter().filter(|p| p["dirty"] == json!(true)).count();
    let journals = |data: &Path| {
        std::fs::read_dir(data.join("Recovery")).into_iter().flatten().filter_map(Result::ok).filter(|e| e.path().join("snapshot.fcproj").is_file()).count()
    };
    let t0 = Instant::now();
    while journals(&data) != dirty {
        assert!(t0.elapsed() < Duration::from_secs(20), "{} journals for {dirty} projects with unsaved changes", journals(&data));
        d.frames(2);
        std::thread::sleep(Duration::from_millis(20));
    }
    eframe::App::on_exit(d.app());
    drop(d);
    let mut next_launch = Session::default();
    next_launch.start_autosave(AutosaveConfig::new(&data)).unwrap();
    assert_eq!(next_launch.recovery_candidates().len(), dirty, "each project's unsaved changes are offered");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `FILMCRAFT_UI_SHOTS`: the Timeline's tab strip and the Project panel with three projects open.
#[test]
fn shot_of_three_open_projects() {
    if crate::support::shots_dir().is_none() {
        return;
    }
    let dir = temp_dir("shot");
    let mut d = Driver::open(demo_session(), crate::support::with_shots(builder().with_size(egui::vec2(1600.0, 1000.0))));
    let [_, b, c] = saved_projects(&mut d, &dir);
    d.label_first("yellow");
    d.open_from_menu(&b);
    d.exec("file.newSequence", json!({"name": "Trailer cut"}));
    d.open_from_menu(&c);
    d.exec("file.newSequence", json!({"name": "Nested intro"}));
    d.click("timeline.project.1");
    crate::support::save_shot(&mut d, 10, "projects_three.png");
    let _ = std::fs::remove_dir_all(&dir);
}
