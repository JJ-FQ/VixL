//! VixL: the Keyframe Interpolation panel. Curve presets for the keyframes selected in Effect
//! Controls (`keyframePresets.*`): a click on a curve gives the segments between the selected
//! keyframes that shape, keeping their times and values. **Mirror** shows and applies each curve
//! turned around in time, its counterpart. **Create Preset** saves the curves between the selected
//! keyframes of one property under a name; such a preset applies wherever as many keyframes are
//! selected (a two-keyframe curve applies to every segment of a longer run).
//!
//! Automation ids: `keyframePresets.preset.<name>`, `keyframePresets.mirror`,
//! `keyframePresets.create`, `keyframePresets.name`, `keyframePresets.save`,
//! `keyframePresets.cancel`.

use std::collections::BTreeMap;

use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_engine::keyframe_presets::CurvePreset;
use filmcraft_project::keyframe::cubic_bezier_y_for_x;
use serde_json::json;

use crate::FilmcraftApp;
use crate::theme::Tokens;

const TILE: egui::Vec2 = egui::vec2(96.0, 62.0);
const LABEL_H: f32 = 18.0;
const GAP: f32 = 8.0;

/// How many keyframes are selected on each property.
fn selected_runs(app: &FilmcraftApp) -> Vec<usize> {
    let mut lanes: BTreeMap<(u64, usize, Option<usize>, &str), usize> = BTreeMap::new();
    for k in &app.ui.keyframe_selection {
        *lanes.entry((k.clip, k.effect, k.mask, k.param.as_str())).or_default() += 1;
    }
    lanes.into_values().collect()
}

/// Whether `preset` applies to runs of these lengths (as `keyframePresets.apply` decides).
fn fits(preset: &CurvePreset, runs: &[usize]) -> bool {
    let n = preset.keys();
    !runs.is_empty() && runs.iter().all(|r| *r == n || (n == 2 && *r >= 2))
}

/// The value at normalized time `u` of a preset's curves laid end to end.
fn value_at(preset: &CurvePreset, u: f64) -> f64 {
    let n = preset.segments.len().max(1) as f64;
    let s = ((u * n).floor() as usize).min(preset.segments.len().saturating_sub(1));
    let local = u * n - s as f64;
    // each segment rises by one step of the whole: a three-keyframe preset climbs in two
    let base = s as f64 / n;
    match preset.segments.get(s).copied().flatten() {
        Some([x1, y1, x2, y2]) => base + cubic_bezier_y_for_x(x1, y1, x2, y2, local) / n,
        None => base,
    }
}

/// A preset's curve drawn in `r`, with faint lines at its start and end values.
fn paint_curve(p: &egui::Painter, r: Rect, preset: &CurvePreset, color: Color32, guide: Color32) {
    const STEPS: usize = 48;
    let ys: Vec<f64> = (0..=STEPS).map(|i| value_at(preset, i as f64 / STEPS as f64)).collect();
    let lo = ys.iter().copied().fold(0.0_f64, f64::min);
    let hi = ys.iter().copied().fold(1.0_f64, f64::max);
    let inner = r.shrink2(vec2(10.0, 9.0));
    let y_of = |v: f64| inner.max.y - ((v - lo) / (hi - lo).max(1e-6)) as f32 * inner.height();
    for v in [0.0, 1.0] {
        p.line_segment([pos2(inner.min.x, y_of(v)), pos2(inner.max.x, y_of(v))], Stroke::new(1.0, guide));
    }
    let pts: Vec<Pos2> = ys.iter().enumerate().map(|(i, v)| pos2(inner.min.x + i as f32 / STEPS as f32 * inner.width(), y_of(*v))).collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.8, color)));
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let presets = app.session.keyframe_presets.all();
    let runs = selected_runs(app);
    let mirror = app.ui.kf_presets_mirror;
    let mut apply: Option<String> = None;
    let mut delete: Option<String> = None;
    let mut autos: Vec<(String, Rect, String)> = Vec::new();
    let mut b = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 6.0))).id_salt("kf-presets"));
    b.set_clip_rect(rect);
    // header: what is selected, Mirror, Create Preset
    b.horizontal(|ui| {
        let count = app.ui.keyframe_selection.len();
        let text = if count == 0 { tl!("Select keyframes in Effect Controls").to_string() } else { tlf!("{n} keyframes selected", n = count) };
        ui.label(egui::RichText::new(text).color(t.text_dim));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let create = ui.add_enabled(app.ui.gfx_stack.new_preset.is_none() && runs.len() == 1 && runs[0] >= 2, egui::Button::new(tl!("Create Preset…")));
            let create = create.on_hover_text(tl!("Save the curves between the selected keyframes of one property as a preset"));
            autos.push(("keyframePresets.create".into(), create.rect, "Create Preset".into()));
            if create.clicked() {
                app.ui.gfx_stack.new_preset = Some(String::new());
            }
            let mut m = mirror;
            let r = ui.checkbox(&mut m, tl!("Mirror")).on_hover_text(tl!("Each curve turned around in time: a fast start becomes a fast finish"));
            autos.push(("keyframePresets.mirror".into(), r.rect, "Mirror".into()));
            if m != mirror {
                app.ui.kf_presets_mirror = m;
            }
        });
    });
    // naming a new preset
    if let Some(mut name) = app.ui.gfx_stack.new_preset.clone() {
        let mut save = false;
        let mut cancel = false;
        b.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text(tl!("Preset name")).desired_width((ui.available_width() - 130.0).max(80.0)));
            let r = crate::widgets::accessible_name(r, "Preset name");
            autos.push(("keyframePresets.name".into(), r.rect, "Preset name".into()));
            if !r.has_focus() && !r.lost_focus() && name.is_empty() {
                r.request_focus();
            }
            save = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let s = ui.add_enabled(!name.trim().is_empty(), egui::Button::new(tl!("Save")));
            autos.push(("keyframePresets.save".into(), s.rect, "Save".into()));
            save |= s.clicked();
            let c = ui.button(tl!("Cancel"));
            autos.push(("keyframePresets.cancel".into(), c.rect, "Cancel".into()));
            cancel = c.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
        });
        if cancel {
            app.ui.gfx_stack.new_preset = None;
        } else if save && !name.trim().is_empty() {
            match app.session.execute("keyframePresets.save", json!({"name": name.trim(), "keyframes": app.ui.keyframe_selection})) {
                Ok(_) => app.ui.gfx_stack.new_preset = None,
                Err(e) => {
                    app.ui.status = e.to_string();
                    app.ui.gfx_stack.new_preset = Some(name);
                }
            }
        } else {
            app.ui.gfx_stack.new_preset = Some(name);
        }
    }
    b.add_space(4.0);
    egui::ScrollArea::vertical().id_salt("kf-presets-scroll").auto_shrink([false, false]).show(&mut b, |ui| {
        // the user's own first: they are the ones made for this work
        for (heading, builtin) in [(tl!("My Presets"), false), (tl!("Built-in"), true)] {
            let group: Vec<&CurvePreset> = presets.iter().filter(|p| p.builtin == builtin).collect();
            if group.is_empty() {
                continue;
            }
            ui.label(egui::RichText::new(heading).font(Tokens::semibold(11.5)).color(t.text_dim));
            let per_row = (((ui.available_width() + GAP) / (TILE.x + GAP)).floor() as usize).max(1);
            for chunk in group.chunks(per_row) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for preset in chunk {
                        let shown = if mirror { preset.mirrored() } else { (*preset).clone() };
                        let ok = fits(preset, &runs);
                        let (r, resp) = ui.allocate_exact_size(vec2(TILE.x, TILE.y + LABEL_H), Sense::click());
                        let label = crate::i18n::t(&preset.name).to_string();
                        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ok, &label));
                        let tile = Rect::from_min_size(r.min, TILE);
                        let hot = ok && resp.hovered();
                        ui.painter().rect_filled(tile, 6.0, if hot { t.hover } else { t.panel_bg });
                        ui.painter().rect_stroke(tile, 6.0, Stroke::new(1.0, if hot { t.accent } else { t.separator }), egui::StrokeKind::Inside);
                        let curve = if ok { t.text } else { t.text_faint };
                        paint_curve(ui.painter(), tile, &shown, curve, t.separator);
                        let lr = Rect::from_min_max(pos2(r.min.x, tile.max.y), r.max);
                        ui.painter().with_clip_rect(lr).text(
                            lr.center(),
                            Align2::CENTER_CENTER,
                            &label,
                            Tokens::ui(11.0),
                            if ok { t.text_dim } else { t.text_faint },
                        );
                        autos.push((format!("keyframePresets.preset.{}", preset.name), r, label.clone()));
                        let tip = if preset.keys() == 2 {
                            tl!("Apply to the selected keyframes (two or more of each property)").to_string()
                        } else {
                            tlf!("Apply to {n} selected keyframes of each property", n = preset.keys())
                        };
                        let resp = resp.on_hover_text(tip);
                        if resp.clicked() {
                            apply = Some(preset.name.clone());
                        }
                        if !builtin {
                            resp.context_menu(|ui| {
                                if ui.button(tl!("Delete Preset")).clicked() {
                                    delete = Some(preset.name.clone());
                                    ui.close();
                                }
                            });
                        }
                    }
                });
                ui.add_space(GAP);
            }
        }
    });
    for (id, r, l) in autos {
        app.auto.add(&id, r, &l);
    }
    if let Some(name) = apply {
        let r = if app.ui.keyframe_selection.is_empty() {
            Err(tl!("Select keyframes in Effect Controls first").to_string())
        } else {
            app.session
                .execute("keyframePresets.apply", json!({"preset": name, "keyframes": app.ui.keyframe_selection, "mirror": mirror}))
                .map_err(|e| e.to_string())
        };
        if let Err(e) = r {
            app.ui.status = e;
        }
    }
    if let Some(name) = delete
        && let Err(e) = app.session.execute("keyframePresets.delete", json!({"name": name}))
    {
        app.ui.status = e.to_string();
    }
}
