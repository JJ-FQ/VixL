//! VixL: Copy, Cut and Paste of the keyframes selected in Effect Controls
//! (`effects.copyKeyframes`, `effects.pasteKeyframes`): their keys while the panel has the
//! keyboard, and the rows of its menus. Pasted keyframes are the ones selected.

use filmcraft_project::ClipId;
use serde_json::{Value, json};

use super::selected_clips;
use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::state::KeyframeRef;

/// The menus' own actions, run by [`run`] (`super::run` hands them over).
pub(super) const COPY: &str = "vixl.copyKeyframes";
pub(super) const CUT: &str = "vixl.cutKeyframes";
pub(super) const PASTE: &str = "vixl.pasteKeyframes";

/// Copy, Cut and Paste (`id`) in Effect Controls with keyframes selected, or copied last. None when
/// the command is not for keyframes. Paste in the other panels is the engine's `edit.paste`; what
/// it pasted goes through [`pasted`] too.
pub(crate) fn command(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if app.ui.focused != PanelKind::EffectControls || ctx.text_edit_focused() || params.as_object().is_some_and(|m| !m.is_empty()) {
        return None;
    }
    match id {
        "edit.copy" | "edit.cut" if !app.ui.keyframe_selection.is_empty() => {
            let keys = app.ui.keyframe_selection.clone();
            Some(copy(app, ctx, &keys, id == "edit.cut"))
        }
        "edit.paste" if app.session.state.keyframe_clipboard.is_some() => Some(paste(app, None)),
        _ => None,
    }
}

/// Copy `keys`, and with `cut` delete them.
fn copy(app: &mut FilmcraftApp, ctx: &egui::Context, keys: &[KeyframeRef], cut: bool) -> Result<Value, String> {
    let copied = app.session.execute("effects.copyKeyframes", json!({"keyframes": keys})).map_err(|e| e.to_string())?;
    crate::clip_share::copied_other(app, ctx, tlf!("{n} keyframes", n = copied["copied"].as_u64().unwrap_or(0)));
    if cut {
        super::delete_keyframes(app, keys, tl!("Cut Keyframes"))?;
    }
    Ok(copied)
}

/// Paste the copied keyframes: onto effect `to`, or where they belong on the clips the panel shows.
fn paste(app: &mut FilmcraftApp, to: Option<(ClipId, usize)>) -> Result<Value, String> {
    let p = match to {
        Some((clip, effect)) => json!({"clips": [clip.0], "effect": effect}),
        None => json!({"clips": selected_clips(app).iter().map(|(c, _, _)| c.0).collect::<Vec<_>>()}),
    };
    let r = app.session.execute("effects.pasteKeyframes", p).map_err(|e| e.to_string())?;
    pasted(app, &r);
    Ok(r)
}

/// After command `id` answered `r`: a Paste may have pasted keyframes ([`pasted`]).
pub(crate) fn after_command(app: &mut FilmcraftApp, id: &str, r: &Result<Value, String>) {
    if let Ok(v) = r
        && matches!(id, "edit.paste" | "edit.pasteInsert" | "effects.pasteKeyframes")
        && v["keyframes"].is_array()
    {
        pasted(app, v);
    }
}

/// After a Paste that pasted keyframes (its reply `r`): they become the ones selected, and the
/// status bar says which could not go in or can't be seen.
fn pasted(app: &mut FilmcraftApp, r: &Value) {
    let Ok(keys) = serde_json::from_value::<Vec<KeyframeRef>>(r["keyframes"].clone()) else { return };
    app.ui.keyframe_selection = keys;
    let count = |k: &str| r[k].as_u64().unwrap_or(0);
    match (count("left"), count("outside")) {
        (0, 0) => {}
        (0, n) => app.ui.status = tlf!("Keyframes pasted; {n} of them lie outside the clip", n = n),
        (n, _) => app.ui.status = tlf!("Keyframes pasted; {n} of the copied properties are not in this effect", n = n),
    }
}

/// Whether the copied keyframes can go onto effect `effect` of `clip`.
pub(super) fn fits(app: &FilmcraftApp, clip: ClipId, effect: usize) -> bool {
    let e = app.session.active_sequence().and_then(|q| q.find_item(clip)).and_then(|(_, it)| it.effects.get(effect));
    app.session.state.keyframe_clipboard.as_ref().zip(e).is_some_and(|(k, e)| k.fits(e))
}

/// The Cut, Copy and Paste rows of the keyframe menu: `keys` are the keyframes it is for, `to` the
/// effect Paste is for (None: the ones selected, or those the keyframes belong to).
pub(super) fn menu_rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, keys: &[KeyframeRef], to: Option<(u64, usize)>, actions: &mut Vec<(String, Value)>) {
    let copied = app.session.state.keyframe_clipboard.is_some() && to.is_none_or(|(c, i)| fits(app, ClipId(c), i));
    for (label, key, cmd, enabled) in
        [(tl!("Cut"), "cut", CUT, !keys.is_empty()), (tl!("Copy"), "copy", COPY, !keys.is_empty()), (tl!("Paste"), "paste", PASTE, copied)]
    {
        let response = crate::menus::checked_entry(ui, label, enabled, None);
        app.auto.add(&format!("effectControls.keyframeMenu.{key}"), response.rect, label);
        if response.clicked() {
            actions.push((cmd.into(), json!({"keyframes": keys, "to": to})));
            ui.close();
        }
    }
}

/// Run a menu's action; false when `cmd` is not one of these.
pub(super) fn run(app: &mut FilmcraftApp, ctx: &egui::Context, cmd: &str, p: &Value) -> bool {
    let r = match cmd {
        COPY | CUT => {
            let keys: Vec<KeyframeRef> = serde_json::from_value(p["keyframes"].clone()).unwrap_or_default();
            copy(app, ctx, &keys, cmd == CUT)
        }
        PASTE => {
            let to = match serde_json::from_value::<Option<(u64, usize)>>(p["to"].clone()) {
                Ok(Some((clip, effect))) => Some((ClipId(clip), effect)),
                _ => None,
            };
            paste(app, to)
        }
        _ => return false,
    };
    if let Err(e) = r {
        app.ui.status = e;
    }
    true
}
