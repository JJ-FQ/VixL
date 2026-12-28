//! VixL: the start and end anchors on Effect Controls' clip bar. The blue handle at either end is
//! dragged inward over the keyframes that are to stay with that end of the clip, however the clip is
//! trimmed, stretched or split afterwards (`clip.setKeyframeAnchors`), and back out to let them go.

use egui::{Color32, Key, Modifiers, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_project::{ClipId, TrackItem, TrackKind};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use super::{Interaction, Lane};
use crate::FilmcraftApp;

const HANDLE_W: f32 = 7.0;
/// Frames Shift with an arrow key moves a handle.
const BIG_STEP: i64 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Side {
    Start,
    End,
}

/// A handle being dragged.
#[derive(Clone, Copy)]
struct Grab {
    clip: u64,
    side: Side,
    /// How far the pointer is from the edge it moves.
    off: f32,
    /// How much of the clip the anchor would hold if let go now.
    reach: Tick,
    /// Escape was pressed: nothing changes until the button is up.
    cancelled: bool,
}

fn grab_id() -> egui::Id {
    egui::Id::unique("ec-anchor-drag")
}

fn grab(ui: &egui::Ui, clip: ClipId) -> Option<Grab> {
    ui.data(|d| d.get_temp::<Grab>(grab_id())).filter(|g| g.clip == clip.0)
}

/// How much of the clip's start and end its anchors hold, as a drag in progress shows them.
fn reach(ui: &egui::Ui, clip: ClipId, it: &TrackItem) -> (Tick, Tick) {
    let (start, end) = it.anchor_reach();
    match grab(ui, clip).filter(|g| !g.cancelled) {
        Some(Grab { side: Side::Start, reach, .. }) => (reach, end),
        Some(Grab { side: Side::End, reach, .. }) => (start, reach),
        None => (start, end),
    }
}

/// Where the anchored stretches end on the clip bar: the start's right edge, the end's left one.
fn edges(lane: &Lane, it: &TrackItem, (start, end): (Tick, Tick)) -> (f32, f32) {
    let d = it.duration.0.max(1) as f64;
    (lane.x(start.0 as f64 / d), lane.x(1.0 - end.0 as f64 / d))
}

/// Shade the stretches of the clip bar whose keyframes are held.
pub(super) fn shade(ui: &egui::Ui, bar: Rect, lane: &Lane, clip: ClipId, it: &TrackItem, accent: Color32) {
    let held = reach(ui, clip, it);
    let (a, b) = edges(lane, it, held);
    let p = ui.painter().with_clip_rect(bar);
    let y = bar.shrink2(vec2(0.0, 2.0)).y_range();
    if held.0 > Tick::ZERO {
        p.rect_filled(Rect::from_x_y_ranges(lane.x(0.0)..=a, y), 2.0, accent.gamma_multiply(0.45));
    }
    if held.1 > Tick::ZERO {
        p.rect_filled(Rect::from_x_y_ranges(b..=lane.x(1.0), y), 2.0, accent.gamma_multiply(0.45));
    }
}

/// The handles' place on the bar: just inside the edges they move, never over each other.
fn handle_rects(bar: Rect, lane: &Lane, (a, b): (f32, f32)) -> (Rect, Rect) {
    let (left, right) = (lane.x(0.0), lane.x(1.0));
    // (the bar has room for both: see `handles`)
    let end = b.min(right - HANDLE_W).max(left + HANDLE_W);
    let start = (a - HANDLE_W).max(left).min(end - HANDLE_W);
    let at = |x: f32| Rect::from_min_size(pos2(x, bar.min.y + 1.0), vec2(HANDLE_W, bar.height() - 2.0));
    (at(start), at(end))
}

/// The clip bar the handles are on.
pub(super) struct Bar<'a> {
    pub(super) rect: Rect,
    pub(super) lane: Lane,
    pub(super) rate: FrameRate,
    /// The keyframes shown, which a drag snaps to.
    pub(super) keys: &'a Interaction,
}

/// One handle: the screen x of the edge it moves, how much of the clip its anchor holds and how
/// much it can.
struct Handle {
    side: Side,
    edge: f32,
    now: Tick,
    most: Tick,
}

/// The handles, for the first of `clips` (its linked sound is anchored with it).
pub(super) fn handles(app: &mut FilmcraftApp, ui: &mut egui::Ui, on: &Bar, clips: &[(ClipId, TrackItem, TrackKind)], actions: &mut Vec<(String, Value)>) {
    let Bar { rect: bar, lane, rate, .. } = on;
    let Some((clip, it, _)) = clips.first() else { return };
    if lane.x(1.0) - lane.x(0.0) < 4.0 * HANDLE_W {
        return;
    }
    let held = reach(ui, *clip, it);
    let at = edges(lane, it, held);
    let rects = handle_rects(*bar, lane, at);
    let ids: Vec<u64> = clips.iter().map(|(c, _, _)| c.0).collect();
    for (side, r, edge, now, other) in [(Side::Start, rects.0, at.0, held.0, held.1), (Side::End, rects.1, at.1, held.1, held.0)] {
        if !lane.rect.x_range().contains(r.center().x) {
            continue;
        }
        let (key, label, hint) = match side {
            Side::Start => ("start", tl!("Start anchor"), tl!("Drag over keyframes to keep them with the clip's start when its length changes")),
            Side::End => ("end", tl!("End anchor"), tl!("Drag over keyframes to keep them with the clip's end when its length changes")),
        };
        // one frame at least stays between the two
        let frame = rate.frame_duration();
        let most = Tick((it.duration - other - frame).0.max(0));
        let resp = ui.interact(r, egui::Id::unique(("ec-anchor", side)), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        drag(app, ui, &resp, on, *clip, it, &Handle { side, edge, now, most });
        let mut to = None;
        if let Some(g) = grab(ui, *clip).filter(|g| g.side == side && !ui.input(|i| i.pointer.primary_down())) {
            ui.data_mut(|d| d.remove::<Grab>(grab_id()));
            to = (!g.cancelled).then_some((g.reach, false));
        }
        let frames = nudge(ui, &resp, side);
        if frames != 0 {
            to = Some((Tick((now.0 + frames * frame.0).clamp(0, most.0)), true));
        }
        let set = match side {
            Side::Start => it.anchor_reach().0,
            Side::End => it.anchor_reach().1,
        };
        if let Some((to, merge)) = to
            && to != set
        {
            actions.push(("clip.setKeyframeAnchors".into(), json!({"clips": ids, key: to.0, "merge": merge})));
        }
        paint(app, ui, &resp, r, lane);
        let n = rate.frame_at(rate.snap_nearest(now));
        let value = if n == 0 { tl!("off").to_string() } else { tlf!("{n} frames", n = n) };
        if resp.ctx.has_accesskit_node(resp.id) {
            let top = rate.frame_at(most);
            resp.ctx.accesskit_node_builder(resp.id, |node| {
                node.set_role(egui::accesskit::Role::Slider);
                node.set_label(label);
                node.set_value(value.as_str());
                node.set_numeric_value(n as f64);
                node.set_min_numeric_value(0.0);
                node.set_max_numeric_value(top as f64);
                node.add_action(egui::accesskit::Action::Increment);
                node.add_action(egui::accesskit::Action::Decrement);
            });
        }
        app.auto.add(&format!("effectControls.anchor.{key}"), r, &format!("{label}: {value}"));
        let tip = format!("{label}: {value}\n{hint}");
        if resp.has_focus() || resp.dragged() {
            resp.show_tooltip_text(tip);
        } else {
            resp.on_hover_text(tip);
        }
    }
}

/// Follow a drag of a handle: onto frames, and onto the keyframe shown nearest the pointer.
fn drag(app: &mut FilmcraftApp, ui: &egui::Ui, resp: &egui::Response, on: &Bar, clip: ClipId, it: &TrackItem, h: &Handle) {
    let Bar { lane, rate, keys, .. } = on;
    let Handle { side, edge, now, most } = *h;
    if resp.drag_started_by(egui::PointerButton::Primary) {
        let from = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).map_or(edge, |p| p.x);
        ui.data_mut(|d| d.insert_temp(grab_id(), Grab { clip: clip.0, side, off: from - edge, reach: now, cancelled: false }));
    }
    let Some(mut g) = grab(ui, clip).filter(|g| g.side == side) else { return };
    if crate::framework::escape_pressed(ui.ctx()) {
        g.cancelled = true;
    }
    if !g.cancelled
        && resp.dragged_by(egui::PointerButton::Primary)
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let x = pos.x - g.off;
        let after = |t: Tick| if side == Side::Start { t - it.start } else { it.end() - t };
        let to = rate.snap_nearest(it.start + Tick((lane.frac(x) * it.duration.0 as f64) as i64));
        let near = keys.nearest_keyframe(x).filter(|(t, _)| (0..=most.0).contains(&after(*t).0));
        g.reach = Tick(after(near.map_or(to, |(t, _)| t)).0.clamp(0, most.0));
        // which keyframes the anchor covers
        let (a, b) = edges(lane, it, if side == Side::Start { (g.reach, Tick::ZERO) } else { (Tick::ZERO, g.reach) });
        let gx = if side == Side::Start { a } else { b };
        ui.painter().line_segment([pos2(gx, lane.rect.min.y), pos2(gx, lane.rect.max.y)], Stroke::new(1.0, app.tokens.accent));
    }
    ui.data_mut(|d| d.insert_temp(grab_id(), g));
    ui.ctx().request_repaint();
}

/// The frames the arrow keys (or an assistive tool) ask to add to a focused handle's anchor.
fn nudge(ui: &egui::Ui, resp: &egui::Response, side: Side) -> i64 {
    use egui::accesskit::Action;
    let wanted = |a: Action| ui.input(|i| i.num_accesskit_action_requests(resp.id, a)) as i64;
    let mut frames = wanted(Action::Increment) - wanted(Action::Decrement);
    if resp.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        let pressed = ui.input_mut(|i| {
            let mut n = 0;
            for (m, by) in [(Modifiers::SHIFT, BIG_STEP), (Modifiers::NONE, 1)] {
                n += by * (i.count_and_consume_key(m, Key::ArrowRight) as i64 - i.count_and_consume_key(m, Key::ArrowLeft) as i64);
            }
            n
        });
        frames += if side == Side::Start { pressed } else { -pressed };
    }
    frames
}

fn paint(app: &FilmcraftApp, ui: &egui::Ui, resp: &egui::Response, r: Rect, lane: &Lane) {
    let t = &app.tokens;
    let p = ui.painter().with_clip_rect(Rect::from_x_y_ranges(lane.rect.x_range(), r.expand(2.0).y_range()));
    p.rect_filled(r, 2.0, if resp.hovered() || resp.dragged() { t.accent_hover } else { t.accent });
    p.line_segment([pos2(r.center().x, r.min.y + 4.0), pos2(r.center().x, r.max.y - 4.0)], Stroke::new(1.0, t.panel_bg));
    if resp.has_focus() {
        p.rect_stroke(r.expand(1.0), 2.0, Stroke::new(1.5, t.text), egui::StrokeKind::Outside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handles_never_cover_each_other() {
        let bar = Rect::from_min_size(pos2(100.0, 0.0), vec2(200.0, 18.0));
        let lane = Lane::whole(bar);
        for (a, b) in [(100.0, 300.0), (100.0, 100.0), (300.0, 300.0), (200.0, 200.5), (103.0, 104.0), (296.0, 300.0)] {
            let (s, e) = handle_rects(bar, &lane, (a, b));
            assert!(s.max.x <= e.min.x, "{a} {b}: {s} {e}");
            assert!(bar.x_range().contains(s.min.x) && bar.x_range().contains(e.max.x), "{a} {b}: {s} {e}");
        }
    }
}
