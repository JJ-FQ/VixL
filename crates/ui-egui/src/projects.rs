//! VixL: several projects open in one window.
//!
//! The window edits one project at a time, [`FilmcraftApp::session`]; the other open projects wait
//! here, each a whole [`Session`] of its own: project, undo history, media pool, render previews,
//! export queue and recovery journal. While they wait they keep auto-saving, keep their journal
//! for crash recovery and keep their background jobs (exports, proxies, tracking) running.
//! Switching parks the window's session and brings another in, the way opening a project replaces
//! it; what belongs to the window rather than to a project (keyboard shortcuts, presets,
//! preferences, the Events panel, the unsaved changes offered for recovery) moves along
//! ([`Session::take_app_state`]).
//!
//! The Timeline's tab strip groups each project's open sequences behind the project's name and the
//! Project panel lists the open projects above its bins. Settings ▸ General ▸ "Keep open projects
//! open when opening or creating another" turns it off: opening a project then replaces the open
//! one, as before.
//!
//! Automation: `projects.list`; `projects.activate {"index"}`; `projects.open {"path"}`;
//! `projects.new {"name"?}`; `projects.close {"index"?, "force"?}`; `projects.next`,
//! `projects.previous`; Window ▸ Projects ▸ `window.project.<n>`. Elements: the Timeline's
//! `timeline.project.<n>` (and `timeline.project.<n>.close`, `timeline.project.<n>.tab.<sequence>`)
//! and the Project panel's `project.switch.<n>`, `<n>` counting the open projects in tab order.

use filmcraft_engine::Session;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::project::ProjectPanelUi;

/// An open project the window is not showing, with the Project panel's place in it.
pub(crate) struct Parked {
    pub(crate) session: Session,
    project_panel: ProjectPanelUi,
    expanded_bins: Vec<u64>,
}

impl Parked {
    fn new(session: Session) -> Self {
        Self { session, project_panel: ProjectPanelUi::default(), expanded_bins: Vec::new() }
    }
}

/// The window's other open projects.
#[derive(Default)]
pub(crate) struct Projects {
    pub(crate) parked: Vec<Parked>,
    /// Every open project by [`Session::instance`], in the order they opened: the tabs' order.
    order: Vec<u64>,
    /// Close All Projects, Close All Other Projects and Quit go through the projects one at a
    /// time, asking about the unsaved changes of each.
    closing: Option<Closing>,
}

struct Closing {
    /// The projects still to close (or, for Quit, still to ask about).
    left: Vec<u64>,
    quit: bool,
    /// Close All Other Projects: the project to show once the others are closed.
    keep: Option<u64>,
}

/// One open project, for the tab strip, the Project panel and `projects.list`.
pub(crate) struct Entry<'a> {
    pub(crate) session: &'a Session,
    /// The project the window shows.
    pub(crate) active: bool,
}

impl Entry<'_> {
    /// The name the tabs show: the project's, with `*` while it has unsaved changes.
    pub(crate) fn label(&self) -> String {
        label(self.session)
    }
}

pub(crate) fn label(s: &Session) -> String {
    if s.is_dirty() { format!("{}*", s.project.name) } else { s.project.name.clone() }
}

/// How many projects are open (the window's included).
pub(crate) fn count(app: &FilmcraftApp) -> usize {
    app.projects.parked.len() + 1
}

/// Every open project, in tab order.
pub(crate) fn entries(app: &FilmcraftApp) -> Vec<Entry<'_>> {
    let mut v: Vec<Entry<'_>> = std::iter::once(Entry { session: &app.session, active: true })
        .chain(app.projects.parked.iter().map(|p| Entry { session: &p.session, active: false }))
        .collect();
    let order = &app.projects.order;
    v.sort_by_key(|e| order.iter().position(|o| *o == e.session.instance).unwrap_or(usize::MAX));
    v
}

/// A project's open sequences for its Timeline tabs: `(item id, name)`.
pub(crate) fn open_sequences(s: &Session) -> Vec<(u64, String)> {
    s.state
        .open_sequences
        .iter()
        .filter_map(|id| s.project.item(*id).filter(|item| matches!(item.kind, filmcraft_project::ItemKind::Sequence(_))).map(|item| (id.0, item.name.clone())))
        .collect()
}

/// The open project at `index` in tab order (its [`Session::instance`]).
pub(crate) fn at(app: &FilmcraftApp, index: usize) -> Option<u64> {
    entries(app).get(index).map(|e| e.session.instance)
}

/// Settings ▸ General: opening or creating a project keeps the open ones.
pub(crate) fn side_by_side(app: &FilmcraftApp) -> bool {
    app.session.prefs.general.projects_side_by_side
}

/// Nothing worth keeping: never saved, nothing changed since it was made (a new project or the
/// demo), and no job running. Opening a project replaces it instead of opening beside it.
fn pristine(s: &Session) -> bool {
    use std::sync::atomic::Ordering;
    s.path.is_none()
        && !s.is_dirty()
        && !s.export_queue.is_active()
        && s.jobs.iter().all(|j| j.progress.finished.load(Ordering::Relaxed))
        && s.media_jobs.is_empty()
        && s.mask_jobs.is_empty()
        && s.scene_jobs.is_empty()
}

fn same_path(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The open project saved at `path`.
fn find_path(app: &FilmcraftApp, path: &str) -> Option<u64> {
    entries(app).iter().find(|e| e.session.path.as_deref().is_some_and(|p| same_path(p, path))).map(|e| e.session.instance)
}

fn session_of(app: &FilmcraftApp, instance: u64) -> Option<&Session> {
    if app.session.instance == instance {
        return Some(&app.session);
    }
    app.projects.parked.iter().find(|p| p.session.instance == instance).map(|p| &p.session)
}

/// Keep the tab order in line with the open projects: closed ones leave it, new ones join it at
/// the end.
fn sync_order(app: &mut FilmcraftApp) {
    let open: Vec<u64> = std::iter::once(app.session.instance).chain(app.projects.parked.iter().map(|p| p.session.instance)).collect();
    app.projects.order.retain(|o| open.contains(o));
    for i in open {
        if !app.projects.order.contains(&i) {
            app.projects.order.push(i);
        }
    }
}

/// A voice-over take is being recorded: the window stays on its project until it ends. (A mixer
/// automation or multi-camera pass ends with playback, which switching stops: it keeps what it
/// recorded.)
fn recording(app: &FilmcraftApp) -> bool {
    app.session.voiceover.recording()
}

/// Bring `incoming` into the window. Returns the window's project it replaced, parked.
/// `window_prefs`: `incoming` takes the window's preferences (a project coming back); without it
/// it keeps its own copy (one just opened, which noted itself among the recent projects).
fn swap_in(app: &mut FilmcraftApp, mut incoming: Parked, window_prefs: bool) -> Parked {
    app.stop();
    app.stop_source();
    // the outgoing sequence's zoom and scroll stay with its project
    app.sync_timeline_view();
    incoming.session.take_app_state(&mut app.session, window_prefs);
    std::mem::swap(&mut app.session, &mut incoming.session);
    std::mem::swap(&mut app.ui.project_panel, &mut incoming.project_panel);
    std::mem::swap(&mut app.ui.expanded_bins, &mut incoming.expanded_bins);
    incoming.session.sync_persistence();
    // what the window showed of the other project: its sequence's view, selections, a gesture
    app.timeline_view_of = None;
    app.timeline_view_last = None;
    app.tl.drag = None;
    app.tl.pressed = None;
    app.tl.layout = None;
    app.watched_render = None;
    app.value_press = None;
    app.escape_cancel = false;
    app.loudness = None;
    app.clip_mismatch = None;
    app.pending_timeline_drop = None;
    app.scrub_sequence = None;
    app.transcript_cache = Default::default();
    app.ui.keyframe_selection.clear();
    app.ui.gfx_stack = Default::default();
    app.ui.eyedropper = None;
    app.ui.transcript_sel = None;
    app.ui.pen_points.clear();
    app.ui.mask_pen = None;
    app.sync_pool();
    app.restart_ime_target();
    if let Some(seq) = app.session.state.active_sequence {
        app.session.events.push(filmcraft_engine::Event::OpenSequence(seq));
    }
    incoming
}

/// Show the open project `instance` in the window.
pub(crate) fn activate(app: &mut FilmcraftApp, instance: u64) -> Result<(), String> {
    if app.session.instance == instance {
        return Ok(());
    }
    let Some(i) = app.projects.parked.iter().position(|p| p.session.instance == instance) else {
        return Err(tl!("That project is not open").into());
    };
    if recording(app) {
        return Err(tl!("Stop recording before switching projects").into());
    }
    let incoming = app.projects.parked.remove(i);
    let outgoing = swap_in(app, incoming, true);
    app.projects.parked.push(outgoing);
    sync_order(app);
    app.ui.status = tlf!("Switched to {project}", project = app.session.project.name);
    Ok(())
}

/// [`activate`] for the user (a tab, a chip, Window ▸ Projects, `projects.activate`): not while
/// a Save Project prompt or a file dialog is waiting for an answer about the shown project.
pub(crate) fn switch(app: &mut FilmcraftApp, instance: u64) -> Result<(), String> {
    // a file dialog's answer goes to the project it was asked for (Save As, Export…)
    let waiting =
        app.ui.clip_dialog.as_ref().is_some_and(|d| matches!(d.command.as_str(), "app.quit" | "file.closeProject" | "file.open")) || app.native_dialog_open();
    if app.session.instance != instance && waiting {
        return Err(tl!("Answer the open dialog first").into());
    }
    activate(app, instance)
}

/// Show the next (`step` 1) or previous (-1) open project, wrapping round.
pub(crate) fn cycle(app: &mut FilmcraftApp, step: i64) -> Result<Value, String> {
    let list: Vec<u64> = entries(app).iter().map(|e| e.session.instance).collect();
    let n = list.len() as i64;
    let at = list.iter().position(|i| *i == app.session.instance).unwrap_or(0) as i64;
    let to = (at + step).rem_euclid(n.max(1)) as usize;
    switch(app, list[to])?;
    Ok(json!({"index": to}))
}

/// A session for one more project: it takes the window, the window's project waits.
fn add(app: &mut FilmcraftApp, session: Session) {
    // the open projects keep their places; the new one's tab comes last
    sync_order(app);
    let outgoing = swap_in(app, Parked::new(session), false);
    app.projects.parked.push(outgoing);
    sync_order(app);
}

/// Open the project at `path` beside the open ones (File ▸ Open, Open Recent, Home, a dropped
/// project file). A project already open comes to the window; a pristine one (the demo, a new
/// project left as it was) is replaced instead of kept.
pub(crate) fn open(app: &mut FilmcraftApp, path: &str) -> Result<Value, String> {
    if let Some(instance) = find_path(app, path) {
        activate(app, instance)?;
        return Ok(json!({"path": path, "alreadyOpen": true}));
    }
    if pristine(&app.session) {
        return app.session.execute("file.open", json!({"path": path})).map_err(|e| e.to_string());
    }
    if recording(app) {
        return Err(tl!("Stop recording before switching projects").into());
    }
    let mut s = app.session.sibling();
    match s.execute("file.open", json!({"path": path})) {
        Ok(v) => {
            add(app, s);
            Ok(v)
        }
        Err(e) => {
            s.shutdown();
            Err(e.to_string())
        }
    }
}

/// File ▸ New ▸ Project (`command` `file.newProject`) or the demo project (`file.openDemoProject`)
/// beside the open projects (a pristine one is replaced).
pub(crate) fn new_project(app: &mut FilmcraftApp, command: &str, params: &Value) -> Result<Value, String> {
    if pristine(&app.session) {
        return app.session.execute(command, params.clone()).map_err(|e| e.to_string());
    }
    if recording(app) {
        return Err(tl!("Stop recording before switching projects").into());
    }
    let mut s = app.session.sibling();
    match s.execute(command, params.clone()) {
        Ok(v) => {
            add(app, s);
            Ok(v)
        }
        Err(e) => {
            s.shutdown();
            Err(e.to_string())
        }
    }
}

/// Recover the unsaved changes `id` (the recovery prompt, `file.recover` from a menu): into the
/// window's project when it is pristine, into that project when it is open with nothing unsaved,
/// else beside the open projects.
pub(crate) fn recover(app: &mut FilmcraftApp, id: &str) -> Result<Value, String> {
    let params = json!({"id": id});
    if !side_by_side(app) || pristine(&app.session) {
        return app.session.execute("file.recover", params).map_err(|e| e.to_string());
    }
    let path = app.session.recovery_candidates().iter().find(|c| c.id == id).and_then(|c| c.meta.project_path.clone());
    if let Some(instance) = path.as_deref().and_then(|p| find_path(app, p))
        && session_of(app, instance).is_some_and(|s| !s.is_dirty())
    {
        activate(app, instance)?;
        return app.session.execute("file.recover", params).map_err(|e| e.to_string());
    }
    if recording(app) {
        return Err(tl!("Stop recording before switching projects").into());
    }
    let back = app.session.instance;
    let s = app.session.sibling();
    add(app, s);
    let r = app.session.execute("file.recover", params).map_err(|e| e.to_string());
    // nothing came in: the empty project goes and the window shows the one it showed
    if r.is_err() && app.session.path.is_none() && !app.session.is_dirty() {
        drop_active(app, Some(back));
    }
    r
}

/// The window's project goes (shut down: its recovery journal is removed when nothing is unsaved,
/// kept otherwise) and `next`, or the open project after it in tab order, takes the window.
fn drop_active(app: &mut FilmcraftApp, next: Option<u64>) {
    if app.projects.parked.is_empty() {
        return;
    }
    let list: Vec<u64> = entries(app).iter().map(|e| e.session.instance).collect();
    let at = list.iter().position(|i| *i == app.session.instance).unwrap_or(0);
    let next = next.filter(|n| app.projects.parked.iter().any(|p| p.session.instance == *n)).unwrap_or_else(|| {
        // the next tab, or the one before when it was the last
        list.get(at + 1).or_else(|| at.checked_sub(1).and_then(|k| list.get(k))).copied().unwrap_or(list[0])
    });
    let Some(i) = app.projects.parked.iter().position(|p| p.session.instance == next) else { return };
    let incoming = app.projects.parked.remove(i);
    let mut closed = swap_in(app, incoming, true);
    closed.session.shutdown();
    sync_order(app);
}

/// After the window's project was closed (File ▸ Close Project): with other projects open, the
/// next one takes the window and the closed one goes, instead of an empty project staying.
pub(crate) fn after_close(app: &mut FilmcraftApp) {
    if app.session.path.is_none() && !app.session.is_dirty() {
        drop_active(app, None);
    }
}

/// Close the open project `instance`, which has nothing unsaved.
fn close_clean(app: &mut FilmcraftApp, instance: u64) -> Result<(), String> {
    if app.session.instance == instance {
        app.session.execute("file.closeProject", json!({})).map_err(|e| e.to_string())?;
        after_close(app);
        return Ok(());
    }
    if let Some(i) = app.projects.parked.iter().position(|p| p.session.instance == instance) {
        let mut p = app.projects.parked.remove(i);
        p.session.execute("file.closeProject", json!({})).map_err(|e| e.to_string())?;
        p.session.shutdown();
        sync_order(app);
    }
    Ok(())
}

/// Close the open project `instance` now, discarding its unsaved changes (and their recovery copy).
fn close_discarding(app: &mut FilmcraftApp, instance: u64) -> Result<(), String> {
    if app.session.instance == instance {
        app.session.execute("file.closeProject", json!({"force": true})).map_err(|e| e.to_string())?;
        after_close(app);
        return Ok(());
    }
    if let Some(i) = app.projects.parked.iter().position(|p| p.session.instance == instance) {
        let mut p = app.projects.parked.remove(i);
        let r = p.session.execute("file.closeProject", json!({"force": true})).map_err(|e| e.to_string());
        p.session.shutdown();
        sync_order(app);
        r?;
    }
    Ok(())
}

/// Close All Projects (`keep` None), Close All Other Projects (`keep` the project to keep) or
/// Quit (`quit`): go through the open projects in tab order. Those without unsaved changes close
/// at once; each one with unsaved changes comes to the window with the Save Project prompt
/// (Cancel stops). Quit closes the window once every project was answered for.
pub(crate) fn start_closing(app: &mut FilmcraftApp, ctx: &egui::Context, quit: bool, keep: Option<u64>) {
    let left: Vec<u64> = entries(app).iter().map(|e| e.session.instance).filter(|i| Some(*i) != keep).collect();
    app.projects.closing = Some(Closing { left, quit, keep });
    step(app, ctx);
}

/// Quit is going through the projects.
pub(crate) fn quitting(app: &FilmcraftApp) -> bool {
    app.projects.closing.as_ref().is_some_and(|c| c.quit)
}

/// Stop going through the projects (the prompt was cancelled, or left behind).
pub(crate) fn cancel_closing(app: &mut FilmcraftApp) {
    app.projects.closing = None;
}

/// Go on with the projects to close: see [`start_closing`]. Called again once a prompt was
/// answered.
pub(crate) fn step(app: &mut FilmcraftApp, ctx: &egui::Context) {
    loop {
        let Some(c) = app.projects.closing.as_mut() else { return };
        let quit = c.quit;
        let Some(next) = c.left.first().copied() else {
            let keep = c.keep;
            app.projects.closing = None;
            if quit {
                app.quit_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if let Some(keep) = keep
                && let Err(e) = activate(app, keep)
            {
                app.ui.status = e;
            }
            return;
        };
        c.left.remove(0);
        let Some(dirty) = session_of(app, next).map(Session::is_dirty) else { continue };
        if !dirty {
            // Quit has nothing to ask: the project shuts down with the window
            if !quit && let Err(e) = close_clean(app, next) {
                app.ui.status = e;
                app.projects.closing = None;
                return;
            }
            continue;
        }
        if let Err(e) = activate(app, next) {
            app.ui.status = e;
            app.projects.closing = None;
            return;
        }
        crate::panels::clip_dialogs::queued_prompt(app, if quit { "app.quit" } else { "file.closeProject" });
        return;
    }
}

/// Whether any open project has unsaved changes.
pub(crate) fn any_dirty(app: &FilmcraftApp) -> bool {
    app.session.is_dirty() || app.projects.parked.iter().any(|p| p.session.is_dirty())
}

/// Every logic pass: the waiting projects auto-save and journal, apply what their background jobs
/// finished, and tell the window what they report (status bar, Events panel).
pub(crate) fn tick(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if app.projects.parked.is_empty() {
        return;
    }
    let (window, projects) = (&mut app.session, &mut app.projects);
    let mut toast = None;
    let mut busy = false;
    for p in &mut projects.parked {
        let s = &mut p.session;
        if s.prefs.auto_save != window.prefs.auto_save {
            s.prefs.auto_save = window.prefs.auto_save.clone();
            if let Some(per) = &s.persistence {
                per.set_prefs(s.prefs.auto_save.clone());
            }
        }
        s.poll_persistence();
        for ev in s.drain_events() {
            if let filmcraft_engine::Event::Toast { message, .. } = ev {
                toast = Some(format!("{}: {message}", s.project.name));
            }
        }
        window.log.take_from(&mut s.log, &s.project.name);
        use std::sync::atomic::Ordering;
        busy |= (s.persistence.is_some() && s.is_dirty())
            || s.export_queue.is_active()
            || s.jobs.iter().any(|j| !j.progress.finished.load(Ordering::Relaxed))
            || !s.media_jobs.is_empty()
            || !s.mask_jobs.is_empty()
            || !s.scene_jobs.is_empty();
    }
    if let Some(t) = toast {
        app.ui.status = t;
    }
    if busy {
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
}

/// The running background job of a waiting project, for the status bar when the window's
/// project runs none: the job and its project's name.
pub(crate) fn running_job(app: &FilmcraftApp) -> Option<(filmcraft_engine::Job, String)> {
    use std::sync::atomic::Ordering;
    app.projects
        .parked
        .iter()
        .find_map(|p| p.session.jobs.iter().rev().find(|j| !j.progress.finished.load(Ordering::Relaxed)).map(|j| (j.clone(), p.session.project.name.clone())))
}

/// The app is exiting: every waiting project shuts down like the window's (a recovery journal
/// with unsaved changes is kept for the next launch, an empty one removed).
pub(crate) fn shutdown(app: &mut FilmcraftApp) {
    for mut p in app.projects.parked.drain(..) {
        p.session.shutdown();
    }
}

/// Window ▸ Projects: the open projects, the shown one ticked, and Next / Previous Project.
pub(crate) fn menu(app: &FilmcraftApp, items: &mut Vec<crate::menus::MenuItem>) {
    for it in items.iter_mut() {
        match it.id.as_str() {
            "file.closeAllOtherProjects" => it.enabled = count(app) > 1,
            "projects.next" | "projects.previous" => it.enabled = count(app) > 1,
            _ => {}
        }
    }
    // (submenu titles are translated where they are drawn)
    let path = vec!["Window".to_string(), "Projects".to_string()];
    let at = items.iter().rposition(|i| i.path.first().map(String::as_str) == Some("Window")).map_or(items.len(), |i| i + 1);
    let rows: Vec<crate::menus::MenuItem> = entries(app)
        .iter()
        .enumerate()
        .map(|(n, e)| crate::menus::MenuItem {
            id: format!("window.project.{n}"),
            label: e.label(),
            path: path.clone(),
            shortcut: None,
            enabled: true,
            checked: Some(e.active),
        })
        .collect();
    items.splice(at..at, rows);
}

/// After the engine ran `id` from the UI: a closed project leaves the window to the next one.
pub(crate) fn after_command(app: &mut FilmcraftApp, id: &str, r: &Result<Value, String>) {
    if r.is_ok() && matches!(id, "file.closeProject" | "file.closeAllProjects") {
        after_close(app);
    }
}

/// The UI's project commands, with the reason of a refusal in the status bar.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, menu: bool) -> Option<Result<Value, String>> {
    let r = route_inner(app, ctx, id, params, menu)?;
    if let Err(e) = &r {
        app.ui.status = e.clone();
    }
    Some(r)
}

/// The UI's project commands (see the module docs); None for other ids. `menu`: from a menu, a
/// shortcut or `ui.menu.invoke` (New ▸ Project and the demo project open beside the open
/// projects), not
/// `engine.execute` (which runs the engine command on the window's project). File ▸ Open goes
/// through `clip_dialogs::ask_before_open`.
fn route_inner(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, menu: bool) -> Option<Result<Value, String>> {
    let index = || params.get("index").and_then(Value::as_u64).map(|i| i as usize);
    if let Some(n) = id.strip_prefix("window.project.") {
        let r = n.parse::<usize>().ok().and_then(|n| at(app, n)).ok_or_else(|| tl!("That project is not open").to_string());
        return Some(r.and_then(|i| switch(app, i)).map(|()| Value::Null));
    }
    match id {
        "projects.list" => {
            let list: Vec<Value> = entries(app)
                .iter()
                .enumerate()
                .map(|(n, e)| {
                    json!({"index": n, "name": e.session.project.name, "path": e.session.path, "dirty": e.session.is_dirty(), "active": e.active,
                        "sequences": e.session.state.open_sequences.iter().map(|s| s.0).collect::<Vec<_>>()})
                })
                .collect();
            Some(Ok(Value::Array(list)))
        }
        "projects.activate" => {
            let Some(i) = index().and_then(|n| at(app, n)) else { return Some(Err(tl!("That project is not open").into())) };
            Some(switch(app, i).map(|()| json!({"name": app.session.project.name})))
        }
        "projects.next" => Some(cycle(app, 1)),
        "projects.previous" => Some(cycle(app, -1)),
        "projects.open" => {
            let Some(path) = params.get("path").and_then(Value::as_str) else { return Some(Err("projects.open: need `path`".into())) };
            Some(open(app, path))
        }
        "projects.new" => Some(new_project(app, "file.newProject", params)),
        "projects.close" => {
            let target = match index() {
                Some(n) => at(app, n),
                None => Some(app.session.instance),
            };
            let Some(target) = target else { return Some(Err(tl!("That project is not open").into())) };
            let force = params.get("force").and_then(Value::as_bool).unwrap_or(false);
            let dirty = session_of(app, target).is_some_and(Session::is_dirty);
            let r = if !dirty {
                close_clean(app, target)
            } else if force {
                close_discarding(app, target)
            } else {
                Err("the project has unsaved changes: save it first, or pass {\"force\": true} to discard them".to_string())
            };
            Some(r.map(|()| json!({"closed": true, "open": count(app)})))
        }
        "file.newProject" | "file.openDemoProject" if menu && side_by_side(app) => Some(new_project(app, id, params)),
        "file.closeAllProjects" | "file.closeAllOtherProjects" if count(app) > 1 => {
            let keep = (id == "file.closeAllOtherProjects").then_some(app.session.instance);
            if params.get("force").and_then(Value::as_bool) == Some(true) {
                let targets: Vec<u64> = entries(app).iter().map(|e| e.session.instance).filter(|i| Some(*i) != keep).collect();
                for t in targets {
                    if let Err(e) = close_discarding(app, t) {
                        return Some(Err(e));
                    }
                }
                if let Some(k) = keep
                    && let Err(e) = activate(app, k)
                {
                    return Some(Err(e));
                }
                return Some(Ok(json!({"open": count(app)})));
            }
            start_closing(app, ctx, false, keep);
            Some(Ok(match &app.ui.clip_dialog {
                Some(d) if d.command == "file.closeProject" => json!({"dialog": "closeProject"}),
                _ => json!({"open": count(app)}),
            }))
        }
        _ => None,
    }
}
