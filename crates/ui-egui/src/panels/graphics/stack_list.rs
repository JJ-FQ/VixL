//! VixL: the Essential Graphics layer list. A graphic's layers, groups and standard effects,
//! front first, each group's members indented under it ([`graphic_stack`]).
//!
//! - **Click** a row to select it (Ctrl / Shift adds to the selection); clicking a layer or an effect
//!   also takes Effect Controls to it. **Double-click** a text layer to edit its text on the Program
//!   monitor, a group to rename it; the arrow twirls it open or shut; the eye hides it and what is
//!   in it.
//! - **Drag** a row to move it: onto the top or bottom half of a row to go in front of or behind
//!   it, onto the middle of a group to go in it. An effect works on what is behind it in its group
//!   (at the top level, on everything behind it).
//! - The row's menu (right-click) groups, ungroups, renames and deletes.
//!
//! Automation ids: `graphics.stack.<entry>` (`.visible`, `.twirl`, `.rename`) for every row, by
//! its index in the clip's effects, and `graphics.layers.<layer>` (`.visible`) for layer rows.

use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_project::graphic::{self, layer_display_name, layer_indices};
use filmcraft_project::graphic_stack::{self as gs, StackRow};
use filmcraft_project::{ClipId, TrackItem};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

const ROW_H: f32 = 26.0;
const INDENT: f32 = 14.0;

/// The selected group and effect rows of `clip` (the list's own selection).
fn row_selection(app: &FilmcraftApp, clip: ClipId) -> Vec<usize> {
    if app.ui.gfx_stack.rows.0 == clip.0 { app.ui.gfx_stack.rows.1.clone() } else { Vec::new() }
}

/// Every selected row as an entry (effect index): the selected layers, groups and effects.
pub(super) fn selected_entries(app: &FilmcraftApp, clip: ClipId, it: &TrackItem) -> Vec<usize> {
    let idx = layer_indices(&it.effects);
    let mut v: Vec<usize> = app.session.state.graphic_layers.iter().filter_map(|l| idx.get(*l).copied()).collect();
    v.extend(row_selection(app, clip).into_iter().filter(|i| it.effects.get(*i).is_some_and(gs::in_stack)));
    v.sort_unstable();
    v.dedup();
    v
}

/// The one row the arrange and delete buttons act on.
pub(super) fn current_entry(app: &FilmcraftApp, clip: ClipId, it: &TrackItem) -> Option<usize> {
    let rows = row_selection(app, clip);
    let idx = layer_indices(&it.effects);
    match (app.session.state.graphic_layers.as_slice(), rows.as_slice()) {
        ([l], []) => idx.get(*l).copied(),
        ([], [r]) => it.effects.get(*r).filter(|e| gs::in_stack(e)).map(|_| *r),
        _ => None,
    }
}

/// Take Effect Controls to entry `i` of `clip`: it scrolls there and opens it, and comes to the
/// front unless that would hide the panel showing this list.
fn reveal(app: &mut FilmcraftApp, clip: ClipId, i: usize) {
    use crate::dock::LayoutExt as _;
    app.ui.gfx_stack.reveal = Some((clip.0, i));
    app.ui.collapsed_fx.retain(|k| *k != format!("{}:{}", clip.0, i));
    if app.ui.dock.is_visible(PanelKind::EffectControls) {
        return;
    }
    let hosts: Vec<PanelKind> = [PanelKind::EssentialGraphics, PanelKind::Properties].into_iter().filter(|p| app.ui.dock.is_visible(*p)).collect();
    let mut trial = app.ui.dock.clone();
    let _ = trial.apply(craft_behavior::dock::Action::activate(PanelKind::EffectControls));
    if hosts.iter().all(|p| trial.is_visible(*p)) {
        let _ = app.apply_dock(craft_behavior::dock::Action::activate(PanelKind::EffectControls));
    }
}

/// Where a dragged row would go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Drop {
    Above(usize),
    Below(usize),
    Into(usize),
}

/// The drop under `y`, from the rows as drawn (front first).
fn drop_at(rows: &[(Rect, StackRow, Option<bool>)], y: f32, back: Option<usize>) -> Option<Drop> {
    let (first, last) = (rows.first()?, rows.last()?);
    if y < first.0.min.y {
        return Some(Drop::Above(first.1.index));
    }
    if y > last.0.max.y {
        // under the list: the back of the top level
        return back.map(Drop::Below);
    }
    let (r, row, open) = rows.iter().find(|(r, _, _)| y >= r.min.y && y <= r.max.y)?;
    let f = (y - r.min.y) / r.height().max(1.0);
    Some(match open {
        // a group: its top edge is in front of it, the middle (and, when it is open, the bottom
        // edge, which its first member sits under) is in it
        Some(true) if f < 0.3 => Drop::Above(row.index),
        Some(true) => Drop::Into(row.index),
        Some(false) if f < 0.3 => Drop::Above(row.index),
        Some(false) if f > 0.7 => Drop::Below(row.index),
        Some(false) => Drop::Into(row.index),
        None if f < 0.5 => Drop::Above(row.index),
        None => Drop::Below(row.index),
    })
}

/// The layer list of graphic `clip`.
pub(super) fn stack_list(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    it: &TrackItem,
    autos: &mut Vec<(String, Rect, String)>,
    actions: &mut Vec<(String, Value)>,
) {
    let t = app.tokens;
    let fx = &it.effects;
    let idx = layer_indices(fx);
    let sel_layers: Vec<usize> = app.session.state.graphic_layers.iter().filter_map(|l| idx.get(*l).copied()).collect();
    let sel_rows = row_selection(app, clip);
    let sel_effect = app.session.state.selected_effect.as_ref().filter(|s| s.clip == clip).and_then(|s| s.index(fx));
    let collapsed = app.ui.gfx_stack.collapsed.clone();
    let shut = |i: usize| collapsed.contains(&(clip.0, gs::group_uid(&fx[i])));
    let rows = gs::rows(fx, &shut);
    let many = ui.input(|i| i.modifiers.command || i.modifiers.shift);
    let mut drawn: Vec<(Rect, StackRow, Option<bool>)> = Vec::new();
    for row in &rows {
        let i = row.index;
        let e = &fx[i];
        let li = idx.iter().position(|x| *x == i);
        let group = gs::is_group(e);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click_and_drag());
        let on = sel_layers.contains(&i) || sel_rows.contains(&i) || (li.is_none() && !group && sel_effect == Some(i));
        if on {
            ui.painter().rect_filled(r, 2.0, Color32::from_rgb(0x2e, 0x3d, 0x55));
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 2.0, t.hover);
        }
        let x0 = r.min.x + 6.0 + row.depth as f32 * INDENT;
        let dim = if e.enabled { t.text } else { t.text_faint };
        // a group's twirl and folder; a layer's kind; an effect's "fx"
        let mut on_control = false;
        if group {
            let tw = Rect::from_center_size(pos2(x0 + 5.0, r.center().y), vec2(10.0, 10.0));
            icons::paint(ui.painter(), tw, if shut(i) { Icon::ChevronRight } else { Icon::ChevronDown }, t.text_dim);
            let twr = ui.interact(tw.expand(3.0), egui::Id::unique(("gfx-stack-twirl", clip.0, i)), Sense::click());
            autos.push((format!("graphics.stack.{i}.twirl"), tw, "Twirl".into()));
            if twr.clicked() {
                let key = (clip.0, gs::group_uid(e));
                let c = &mut app.ui.gfx_stack.collapsed;
                if let Some(p) = c.iter().position(|k| *k == key) {
                    c.remove(p);
                } else {
                    c.push(key);
                }
                on_control = true;
            }
            icons::paint(ui.painter(), Rect::from_center_size(pos2(x0 + 22.0, r.center().y), vec2(14.0, 14.0)), Icon::Folder, t.text_dim);
        } else {
            let kind = if li.is_none() {
                "fx"
            } else if e.effect == graphic::TEXT_LAYER {
                "T"
            } else {
                "◆"
            };
            let font = Tokens::semibold(12.0);
            ui.painter().text(pos2(x0 + 22.0, r.center().y), Align2::CENTER_CENTER, kind, font, t.text_dim);
        }
        let name = if group {
            gs::group_name(e)
        } else if let Some(l) = li {
            layer_display_name(e, l)
        } else {
            e.def().map_or_else(|| e.effect.clone(), |d| crate::i18n::t(d.name).to_string())
        };
        // renaming a group in place
        let renaming = app.ui.gfx_stack.rename.as_ref().is_some_and(|(c, at, _)| *c == clip.0 && *at == i);
        let name_rect = Rect::from_min_max(pos2(x0 + 34.0, r.min.y + 3.0), pos2(r.max.x - 30.0, r.max.y - 3.0));
        if renaming {
            let mut text = app.ui.gfx_stack.rename.as_ref().map(|(_, _, s)| s.clone()).unwrap_or_default();
            let te = ui.put(name_rect, egui::TextEdit::singleline(&mut text).font(Tokens::ui(12.0)));
            let te = crate::widgets::accessible_name(te, "Group name");
            autos.push((format!("graphics.stack.{i}.rename"), te.rect, "Group name".into()));
            if !te.has_focus() && !te.lost_focus() {
                te.request_focus();
            }
            let (enter, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
            if escape {
                app.ui.gfx_stack.rename = None;
            } else if te.lost_focus() || enter {
                app.ui.gfx_stack.rename = None;
                if !text.trim().is_empty() && text != name {
                    actions.push(("effects.setParam".into(), json!({"clip": clip.0, "effect": i, "param": "name", "value": text.trim()})));
                }
            } else if let Some(r) = app.ui.gfx_stack.rename.as_mut() {
                r.2 = text;
            }
        } else {
            let p = ui.painter().with_clip_rect(name_rect);
            p.text(pos2(name_rect.min.x, r.center().y), Align2::LEFT_CENTER, &name, Tokens::ui(12.0), dim);
        }
        // the eye
        let er = Rect::from_center_size(pos2(r.max.x - 14.0, r.center().y), vec2(16.0, 16.0));
        let eresp = ui.interact(er, egui::Id::unique(("gfx-eye", clip.0, i)), Sense::click());
        icons::paint(ui.painter(), er.shrink(2.0), if e.enabled { Icon::Eye } else { Icon::EyeOff }, t.text_dim);
        autos.push((format!("graphics.stack.{i}.visible"), er, "Toggle visibility".into()));
        autos.push((format!("graphics.stack.{i}"), r, name.clone()));
        if let Some(l) = li {
            autos.push((format!("graphics.layers.{l}.visible"), er, "Toggle visibility".into()));
            autos.push((format!("graphics.layers.{l}"), r, name.clone()));
        }
        if eresp.clicked() {
            on_control = true;
            actions.push(match li {
                Some(l) => ("graphics.set".into(), json!({"clip": clip.0, "layer": l, "props": {"enabled": !e.enabled}})),
                None => ("effects.toggleEnabled".into(), json!({"clip": clip.0, "index": i})),
            });
        }
        // select
        if resp.clicked() && !on_control && !renaming {
            select(app, clip, it, i, li, many, actions);
        }
        if resp.double_clicked() && group {
            app.ui.gfx_stack.rename = Some((clip.0, i, name.clone()));
        }
        if resp.double_clicked()
            && !many
            && e.effect == graphic::TEXT_LAYER
            && let Some(l) = li
            && let Err(e) = super::edit_layer_text(app, ui.ctx(), clip, l)
        {
            app.ui.status = e;
        }
        if resp.drag_started() && !renaming {
            app.ui.gfx_stack.drag = Some((clip.0, i));
        }
        resp.context_menu(|ui| row_menu(app, ui, clip, it, i, group, &name, actions));
        drawn.push((r, *row, group.then(|| !shut(i) && !gs::children(fx, &gs::parents(fx), Some(i)).is_empty())));
    }
    if rows.is_empty() {
        ui.label(egui::RichText::new(tl!("No layers yet")).color(t.text_faint));
    }
    drag_rows(app, ui, clip, it, &drawn, actions);
}

/// A click on row `i`: a layer selects it (as the Program monitor does), a group or effect
/// selects its row, an effect is also selected in Effect Controls; Ctrl / Shift adds or removes.
fn select(app: &mut FilmcraftApp, clip: ClipId, it: &TrackItem, i: usize, li: Option<usize>, many: bool, actions: &mut Vec<(String, Value)>) {
    let mut rows = if many { row_selection(app, clip) } else { Vec::new() };
    let mut layers = if many { app.session.state.graphic_layers.clone() } else { Vec::new() };
    match li {
        Some(l) => {
            if let Some(p) = layers.iter().position(|x| *x == l) {
                layers.remove(p);
            } else {
                layers.push(l);
            }
        }
        None => {
            if let Some(p) = rows.iter().position(|x| *x == i) {
                rows.remove(p);
            } else {
                rows.push(i);
            }
        }
    }
    app.ui.gfx_stack.rows = (clip.0, rows);
    actions.push(("graphics.selectLayer".into(), json!({"clip": clip.0, "layers": layers})));
    // a layer or an effect is also the one selected in Effect Controls
    let group = it.effects.get(i).is_some_and(gs::is_group);
    if !group && !many {
        actions.push(("effects.select".into(), json!({"clip": clip.0, "effect": i})));
        reveal(app, clip, i);
    }
}

/// The menu of row `i`.
#[allow(clippy::too_many_arguments)]
fn row_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, i: usize, group: bool, name: &str, actions: &mut Vec<(String, Value)>) {
    let mut entries = selected_entries(app, clip, it);
    if !entries.contains(&i) {
        entries = vec![i];
    }
    if ui.button(tl!("Group")).clicked() {
        actions.push(("graphics.group".into(), json!({"clip": clip.0, "entries": entries})));
        app.ui.gfx_stack.rows = (clip.0, Vec::new());
        ui.close();
    }
    if group {
        if ui.button(tl!("Ungroup")).clicked() {
            actions.push(("graphics.ungroup".into(), json!({"clip": clip.0, "entry": i})));
            app.ui.gfx_stack.rows = (clip.0, Vec::new());
            ui.close();
        }
        if ui.button(tl!("Rename…")).clicked() {
            app.ui.gfx_stack.rename = Some((clip.0, i, name.to_string()));
            ui.close();
        }
    }
    if ui.button(tl!("Delete")).clicked() {
        actions.push(("graphics.deleteEntry".into(), json!({"clip": clip.0, "entry": i})));
        app.ui.gfx_stack.rows = (clip.0, Vec::new());
        ui.close();
    }
}

/// A row dragged over the list: a line where it would go (a frame around a group it would go
/// in), and the move on release.
fn drag_rows(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    it: &TrackItem,
    drawn: &[(Rect, StackRow, Option<bool>)],
    actions: &mut Vec<(String, Value)>,
) {
    let Some((c, from)) = app.ui.gfx_stack.drag else { return };
    if c != clip.0 || from >= it.effects.len() {
        app.ui.gfx_stack.drag = None;
        return;
    }
    if crate::framework::escape_pressed(ui.ctx()) {
        app.ui.gfx_stack.drag = None;
        return;
    }
    let Some(p) = ui.ctx().pointer_interact_pos() else { return };
    let back = gs::children(&it.effects, &gs::parents(&it.effects), None).first().copied();
    let target = drop_at(drawn, p.y, back).filter(|d| !matches!(d, Drop::Above(x) | Drop::Below(x) | Drop::Into(x) if *x == from));
    if let Some(d) = target {
        let row_of = |x: usize| drawn.iter().find(|(_, r, _)| r.index == x);
        let accent = app.tokens.accent;
        match d {
            Drop::Into(g) => {
                if let Some((r, _, _)) = row_of(g) {
                    ui.painter().rect_stroke(r.shrink(1.0), 2.0, Stroke::new(1.5, accent), egui::StrokeKind::Inside);
                }
            }
            Drop::Above(x) | Drop::Below(x) => {
                if let Some((r, row, _)) = row_of(x) {
                    let y = if matches!(d, Drop::Above(_)) { r.min.y } else { r.max.y };
                    let x0 = r.min.x + 6.0 + row.depth as f32 * INDENT;
                    ui.painter().line_segment([pos2(x0, y), pos2(r.max.x, y)], Stroke::new(2.0, accent));
                }
            }
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    if ui.input(|i| !i.pointer.any_down()) {
        app.ui.gfx_stack.drag = None;
        if let Some(d) = target {
            let mut params = json!({"clip": clip.0, "entry": from});
            let (key, x) = match d {
                Drop::Above(x) => ("above", x),
                Drop::Below(x) => ("below", x),
                Drop::Into(x) => ("into", x),
            };
            params[key] = json!(x);
            actions.push(("graphics.moveEntry".into(), params));
            app.ui.gfx_stack.rows = (clip.0, Vec::new());
        }
    }
}
