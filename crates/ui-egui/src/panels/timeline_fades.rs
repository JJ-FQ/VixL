//! VixL: fade handles on the audio clips of the Timeline. Over an audio clip, or on a selected
//! one, a small handle shows at each top corner (at the end of the clip's fade when it has one);
//! dragging it into the clip fades the audio in at its head or out at its tail, and dragging it
//! back to the corner takes the fade off. The fade is a one-sided audio transition
//! (`clip.setAudioFade`), so it plays, exports and can be edited like any other. A clip too
//! narrow for both handles shows none: zoom in to reach them. An end with a crossfade into the
//! next clip shows none either: the transition's own handles change it.

use egui::{Color32, CursorIcon, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_engine::audio_fades::{fade, reach};
use filmcraft_project::{ClipId, Sequence, TrackKind};
use filmcraft_time::{Tick, TimeDisplay, format_time};
use serde_json::json;

use super::timeline::Layout;
use super::timeline_hit::EDGE_PX;
use crate::FilmcraftApp;
use crate::state::Tool;

/// The handle's side.
const SIZE: f32 = 10.0;
/// The narrowest clip that shows its handles: both, clear of the trim zones at its edges.
const MIN_CLIP_W: f32 = 2.0 * (EDGE_PX + SIZE) + 12.0;

/// The fade being dragged: its clip and end, and the length it would have now.
#[derive(Clone, Copy, Debug)]
struct FadeDrag {
    clip: ClipId,
    head: bool,
    len: Tick,
}

fn drag_id() -> egui::Id {
    egui::Id::unique("tl-audio-fade-drag")
}

/// Show the fade handles of the audio clips in view and run their drags. Runs after the
/// Timeline's own interaction, so a handle is above the clip it sits on.
pub fn interact(app: &mut FilmcraftApp, ui: &mut egui::Ui, seq: &Sequence, layout: &Layout, aclip: Rect) {
    let held: Option<FadeDrag> = ui.data(|d| d.get_temp(drag_id()));
    if held.is_some() && crate::framework::escape_pressed(ui.ctx()) {
        ui.data_mut(|d| d.remove::<FadeDrag>(drag_id()));
        return;
    }
    if held.is_none() && (app.tl.drag.is_some() || app.ui.tool != Tool::Selection) {
        return;
    }
    let area = aclip.intersect(layout.content);
    let rate = seq.settings.frame_rate;
    let frame = rate.frame_duration();
    let selection = app.session.state.selection.clone();
    let mut next = held;
    let mut commit = None;
    for r in layout.rows.iter().filter(|r| r.kind == TrackKind::Audio && !r.lane) {
        let Some(track) = seq.track(r.track).filter(|t| !t.locked) else { continue };
        let row = r.rect.intersect(area);
        if row.height() < SIZE + 4.0 {
            continue;
        }
        for it in &track.items {
            let body = Rect::from_min_max(pos2(layout.x_of(it.start), r.rect.min.y + 1.0), pos2(layout.x_of(it.end()), r.rect.max.y - 1.0));
            let vis = body.intersect(row);
            let mine = held.filter(|h| h.clip == it.id);
            if vis.width() <= 0.0 || body.width() < MIN_CLIP_W {
                continue;
            }
            if mine.is_none() && !selection.contains(&it.id) && !ui.rect_contains_pointer(vis) {
                continue;
            }
            let painter = ui.painter().with_clip_rect(vis);
            for head in [true, false] {
                let current = fade(track, it.id, head);
                if current.is_some_and(|(_, one_sided)| !one_sided) {
                    continue;
                }
                let other = fade(track, it.id, !head).map_or(Tick(0), |(t, _)| reach(t, it, !head));
                let room = Tick(it.duration.0.saturating_sub(other.0).max(0));
                let len = match mine.filter(|h| h.head == head) {
                    Some(h) => h.len,
                    None => current.map_or(Tick(0), |(t, _)| reach(t, it, head)),
                };
                let reach_px = (layout.x_of(it.start + len) - layout.x_of(it.start)).max(0.0);
                let inset = EDGE_PX + SIZE / 2.0;
                let cx = if head { (body.min.x + inset + reach_px).min(body.max.x - inset) } else { (body.max.x - inset - reach_px).max(body.min.x + inset) };
                let handle = Rect::from_center_size(pos2(cx, body.min.y + 2.0 + SIZE / 2.0), vec2(SIZE, SIZE));
                let id = egui::Id::unique(("tl-audio-fade", it.id.0, head));
                let resp = ui.interact(handle, id, Sense::drag());
                let name = if head { tl!("Fade In") } else { tl!("Fade Out") };
                app.auto.add(&format!("timeline.clip.{}.{}", it.id.0, if head { "fadeIn" } else { "fadeOut" }), handle, name);
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    next = Some(FadeDrag { clip: it.id, head, len });
                }
                let dragging = mine.is_some_and(|h| h.head == head);
                if dragging
                    && resp.dragged()
                    && let Some(p) = resp.interact_pointer_pos()
                {
                    let t = layout.tick_at(p.x);
                    let raw = if head { t.0.saturating_sub(it.start.0) } else { it.end().0.saturating_sub(t.0) };
                    let frames = if frame.0 > 0 { (raw.clamp(0, room.0) as f64 / frame.0 as f64).round() as i64 } else { 0 };
                    let len = rate.tick_of(frames).min(room);
                    next = Some(FadeDrag { clip: it.id, head, len });
                    let tc = format_time(len, rate, seq.settings.drop_frame, TimeDisplay::Timecode, 48000);
                    resp.clone().on_hover_text_at_pointer(format!("{name}: {tc}"));
                }
                if dragging && resp.drag_stopped() {
                    commit = mine.map(|h| (h.clip, h.head, h.len));
                    next = None;
                }
                // the fade's ramp while it is dragged, from silence at the clip's edge
                if dragging && len.0 > 0 {
                    let (edge_x, full_x) = if head { (body.min.x, body.min.x + reach_px) } else { (body.max.x, body.max.x - reach_px) };
                    painter.line_segment([pos2(edge_x, body.max.y - 1.0), pos2(full_x, body.min.y + 1.0)], Stroke::new(1.5, Color32::WHITE));
                }
                paint_handle(&painter, handle, head, resp.hovered() || dragging);
            }
        }
    }
    if commit.is_none() && !ui.input(|i| i.pointer.any_down()) {
        next = None;
    }
    ui.data_mut(|d| match next {
        Some(h) => {
            d.insert_temp(drag_id(), h);
        }
        None => {
            d.remove::<FadeDrag>(drag_id());
        }
    });
    if let Some((clip, head, len)) = commit
        && let Err(e) = app.session.execute("clip.setAudioFade", json!({"clip": clip.0, "edge": if head { "in" } else { "out" }, "duration": len.0}))
    {
        app.ui.status = e.to_string();
    }
}

/// A fade handle: a small square with the ramp it makes, rising for a fade in, falling for a fade
/// out.
fn paint_handle(p: &egui::Painter, r: Rect, head: bool, hot: bool) {
    let fill = if hot { Color32::from_gray(0x70) } else { Color32::from_gray(0x4a) };
    p.rect_filled(r, 1.5, fill);
    p.rect_stroke(r, 1.5, Stroke::new(1.0, Color32::from_gray(0xe6)), egui::StrokeKind::Inside);
    let q = r.shrink(2.0);
    let (a, b) = if head { (q.left_bottom(), q.right_top()) } else { (q.left_top(), q.right_bottom()) };
    p.line_segment([a, b], Stroke::new(1.2, Color32::from_gray(0xf0)));
}
