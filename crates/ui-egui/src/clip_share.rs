//! VixL: copied clips that paste into other projects, in this window or another VixL window.
//!
//! Copy (and Cut, Lift, Extract) makes a [`ClipBundle`] of what it put on the clipboard: kept
//! here for the projects of this window, and written to `<data dir>/clipboard.json` for other
//! windows, with the text Copy put on the system clipboard (the clip names). Paste takes the
//! newest copy: this window's, or the shared file's when the system clipboard still holds that
//! file's text (so text or files copied since win). A copy from another project is pasted with
//! `edit.pasteFrom`, which brings in the sources it needs; a copy from the project being edited
//! is an ordinary paste.

use filmcraft_engine::clip_transfer::{self, ClipBundle};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::FilmcraftApp;

const FILE: &str = "clipboard.json";
const FORMAT: &str = "vixl.clipboard";
/// The largest shared clipboard read back (a copy of long nested sequences stays well below it).
const MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Shared {
    format: String,
    /// What Copy put on the system clipboard with it.
    text: String,
    bundle: ClipBundle,
}

fn path(app: &FilmcraftApp) -> Option<std::path::PathBuf> {
    app.session.prefs_path.as_deref()?.parent().map(|d| d.join(FILE))
}

/// After Copy, Cut, Lift or Extract filled the clipboard: keep the copy, share it with other
/// windows, and put its text on the system clipboard (so Ctrl+V reaches the app, #199).
pub(crate) fn copied(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(bundle) = clip_transfer::bundle(&app.session) else { return };
    let text = bundle.text();
    ctx.copy_text(text.clone());
    if let Some(path) = path(app) {
        let shared = Shared { format: FORMAT.into(), text, bundle: bundle.clone() };
        let written = serde_json::to_vec(&shared).map_err(|e| e.to_string()).and_then(|bytes| write_whole(&path, &bytes).map_err(|e| e.to_string()));
        if let Err(e) = written {
            log::warn!("{}: other windows can't paste this copy: {e}", path.display());
        }
    }
    app.clip_bundle = Some(bundle);
}

/// After keyframes, effects or a graphic's layers were copied: they are what Paste pastes now, not
/// clips or media copied before. `text` goes on the system clipboard, for the same reason as the
/// clips' text: with nothing it can read there, a window gets no Ctrl+V at all.
pub(crate) fn copied_other(app: &mut FilmcraftApp, ctx: &egui::Context, text: String) {
    crate::menus::remember_stale_clipboard_media(app);
    ctx.copy_text(text);
    app.clip_bundle = None;
}

/// Write `bytes` to `path` whole: another window reading it sees the old copy or the new one.
fn write_whole(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The copy another window shared, when the system clipboard still holds its text.
fn shared(app: &mut FilmcraftApp) -> Option<ClipBundle> {
    let path = path(app)?;
    if std::fs::metadata(&path).ok()?.len() > MAX_BYTES {
        return None;
    }
    let shared: Shared = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    if shared.format != FORMAT {
        return None;
    }
    let text = app.hooks.clipboard_text.as_mut().and_then(|read| read())?;
    // line endings may come back changed by the system clipboard
    (text.replace("\r\n", "\n") == shared.text.replace("\r\n", "\n")).then_some(shared.bundle)
}

/// Paste (Insert) on the Timeline: a copy from another project is pasted with what it needs;
/// None leaves it to the ordinary paste (a copy from this project, or nothing copied in VixL).
pub(crate) fn paste(app: &mut FilmcraftApp, insert: bool) -> Option<Result<Value, String>> {
    let mine = app.clip_bundle.clone();
    let theirs = shared(app).filter(|b| mine.as_ref().is_none_or(|m| b.token != m.token && b.copied_at >= m.copied_at));
    let bundle = theirs.or(mine)?;
    if !clip_transfer::needs_import(&app.session, &bundle) {
        return None;
    }
    let r = app.session.execute("edit.pasteFrom", json!({"bundle": bundle, "insert": insert})).map_err(|e| e.to_string());
    if let Ok(v) = &r {
        let left = v["leftOut"].as_u64().unwrap_or(0);
        app.ui.status = if left > 0 {
            tlf!("Pasted from {project}; {n} clips without their media were left out", project = bundle.project, n = left)
        } else {
            tlf!("Pasted from {project}", project = bundle.project)
        };
    }
    Some(r)
}
