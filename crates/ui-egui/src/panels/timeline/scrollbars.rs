use super::layout::{max_scroll, min_pps, timeline_extent};
use super::{Drag, FilmcraftApp, Rect, Sense, Stroke, Tokens, pos2, vec2};
use crate::widgets::ZoomThumbPart;

/// The narrowest the zoom scroll bar's thumb gets: room for its two handles and a part between
/// them to grab.
const MIN_THUMB_W: f32 = 44.0;

/// VixL: the stretch of time the zoom scroll bar stands for (seconds): the sequence and a little
/// room after it (a tenth of it, 2 s to 60 s), or as far as the view reaches past that. The view
/// can still go ten minutes past the end ([`timeline_extent`], by the wheel or the keys), but a bar
/// standing for those ten minutes left a short sequence a sliver of it: the thumb at its narrowest
/// whatever was in view, and a handle drag zooming in big jumps.
pub fn zoom_bar_extent(seq_seconds: f64, scroll: f64, vis: f64) -> f64 {
    let seq = if seq_seconds.is_finite() { seq_seconds.max(0.0) } else { 0.0 };
    let room = (seq * 0.1).clamp(2.0, 60.0);
    let reach = if (scroll + vis).is_finite() { scroll + vis } else { 0.0 };
    (seq + room).max(reach).min(timeline_extent(seq).max(vis))
}

/// Where the zoom scroll bar's thumb is: (left edge, width, seconds of scroll per point of thumb
/// travel). The thumb is as wide as the share of [`zoom_bar_extent`] in view (never narrower than
/// [`MIN_THUMB_W`]) and its travel covers that extent, so it reaches both ends of the bar and moves
/// with the pointer when dragged.
fn zoom_thumb(bar: Rect, seq_seconds: f64, scroll: f64, pps: f64) -> (f32, f32, f64) {
    let vis = bar.width() as f64 / pps.max(1e-9);
    let total = zoom_bar_extent(seq_seconds, scroll, vis).max(vis);
    let w = ((vis / total) as f32 * bar.width()).clamp(MIN_THUMB_W.min(bar.width()), bar.width());
    let travel = (bar.width() - w).max(0.0);
    let range = (total - vis).max(0.0);
    let at = if range > 0.0 { (scroll / range).clamp(0.0, 1.0) as f32 * travel } else { 0.0 };
    (bar.min.x + at, w, if travel > 0.5 { range / travel as f64 } else { 0.0 })
}

/// VixL: the view after a zoom scroll bar handle moves: `vis` seconds in view become `vis + grow`
/// (never less than 50 ms, never past the zoom limits), centred on the playhead at `ph` as far as
/// the timeline's ends allow. Returns the left edge (seconds) and points a second.
pub(super) fn handle_zoom(vis: f64, grow: f64, ph: f64, width: f32, seq_seconds: f64) -> (f64, f64) {
    let span = if (vis + grow).is_finite() { (vis + grow).max(0.05) } else { vis.max(0.05) };
    let pps = (f64::from(width.max(1.0)) / span).clamp(min_pps(seq_seconds, width), 24_000.0);
    let half = f64::from(width) / pps / 2.0;
    let ph = if ph.is_finite() { ph } else { 0.0 };
    ((ph - half).clamp(0.0, max_scroll(seq_seconds, width, pps)), pps)
}

/// Draw the zoom scroll bar: the thumb reflects the visible range, a press beside it centres the thumb under the pointer, and the thumb and track are
/// registered for automation.
pub(super) fn zoom_scrollbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, seq_seconds: f64, t: &Tokens) {
    let p = ui.painter();
    p.rect_filled(bar, bar.height() / 2.0, t.separator);
    let v = &mut app.ui.timeline;
    let vis = bar.width() as f64 / v.pps;
    let total = zoom_bar_extent(seq_seconds, v.scroll, vis).max(vis);
    let (left, w, per_point) = zoom_thumb(bar, seq_seconds, v.scroll, v.pps);
    let thumb = Rect::from_min_max(pos2(left, bar.min.y), pos2(left + w, bar.max.y));
    let hover = ui.rect_contains_pointer(thumb);
    p.rect_filled(thumb, thumb.height() / 2.0, if hover { t.scroll_thumb_hover } else { t.scroll_thumb });
    for x in [thumb.min.x + thumb.height() / 2.0, thumb.max.x - thumb.height() / 2.0] {
        p.circle_filled(pos2(x, thumb.center().y), 4.5, t.panel_bg);
        p.circle_stroke(pos2(x, thumb.center().y), 4.5, Stroke::new(1.5, t.icon_active));
    }
    app.auto.add("timeline.zoomBar", thumb, "zoom scroll bar");
    app.auto.add("timeline.zoomBar.track", bar, "zoom scroll bar track");
    let resp = ui.interact(bar, egui::Id::unique("tl-zoombar"), Sense::click_and_drag());
    let range = (total - vis).max(0.0);
    // a press beside the thumb brings the thumb's middle under the pointer (and a drag goes on
    // from there)
    let jump = |v: &mut crate::state::TimelineView, x: f32| {
        if per_point > 0.0 {
            v.target_scroll = ((x - bar.min.x - w / 2.0) as f64 * per_point).clamp(0.0, range);
            v.scroll = v.target_scroll;
        }
    };
    if resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos().filter(|pos| !thumb.contains(*pos))
    {
        jump(&mut app.ui.timeline, pos.x);
    }
    // (a drag is known to be one only after the pointer has moved: what was grabbed is what was
    // under the pointer when the button went down)
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(pos) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        let part = ZoomThumbPart::at(thumb, pos);
        if part == ZoomThumbPart::Beside {
            jump(&mut app.ui.timeline, pos.x);
        }
        let mode = match part {
            ZoomThumbPart::Left => 1,
            ZoomThumbPart::Right => 2,
            ZoomThumbPart::Beside | ZoomThumbPart::Middle => 0,
        };
        app.tl.drag = Some(Drag::ZoomBar { grab: pos.x, start: app.ui.timeline.target_scroll, start_pps: app.ui.timeline.target_pps, mode });
    }
    if matches!(app.tl.drag, Some(Drag::ZoomBar { .. }))
        && crate::framework::escape_pressed(ui.ctx())
        && let Some(Drag::ZoomBar { start, start_pps, .. }) = app.tl.drag.take()
    {
        let v = &mut app.ui.timeline;
        v.target_scroll = start;
        v.scroll = start;
        v.target_pps = start_pps;
        v.pps = start_pps;
    }
    if let Some(Drag::ZoomBar { grab, start, mode, .. }) = app.tl.drag.clone()
        && resp.dragged()
    {
        let ph = app.session.playhead().seconds();
        let v = &mut app.ui.timeline;
        match mode {
            // the thumb's middle: scroll, the thumb staying under the pointer
            0 => {
                if let Some(pos) = resp.interact_pointer_pos() {
                    v.target_scroll = (start + (pos.x - grab) as f64 * per_point).clamp(0.0, range);
                    v.scroll = v.target_scroll;
                }
            }
            // VixL: a handle: zoom (inwards in, outwards out), the playhead staying in the middle
            _ => {
                let dx = resp.drag_delta().x as f64 / bar.width().max(1.0) as f64 * total;
                let grow = if mode == 1 { -dx } else { dx };
                let (scroll, pps) = handle_zoom(vis, grow, ph, bar.width(), seq_seconds);
                v.pps = pps;
                v.target_pps = pps;
                v.scroll = scroll;
                v.target_scroll = scroll;
            }
        }
    }
    if resp.drag_stopped() {
        app.tl.drag = None;
    }
    crate::widgets::zoom_thumb_cursor(ui, &resp, thumb, matches!(app.tl.drag, Some(Drag::ZoomBar { mode: 1 | 2, .. })));
}

/// VixL: the shortest a track zoom bar's thumb gets: room for its two handles and a middle to grab.
const MIN_TRACK_THUMB_H: f32 = 30.0;

/// VixL: a grabbed end of a track zoom bar: which end, where it was pressed, and the track height
/// and thumb length then.
#[derive(Clone, Copy)]
struct HeightGrab {
    top: bool,
    y: f32,
    height: f32,
    thumb: f32,
}

/// VixL: the vertical scroll bar beside the video or the audio tracks, with a handle at each end of
/// its thumb like the zoom scroll bar under the Timeline. Dragging the thumb's middle scrolls the
/// tracks; dragging an end outwards (the thumb growing) makes that section's tracks shorter, and
/// inwards taller. The bar shows even when every track is in view, so they can still be made
/// shorter. `max` is how far the section scrolls; the video section scrolls up from its bottom.
pub(super) fn track_zoom_scrollbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, video: bool, max: f32, t: &Tokens) {
    if bar.height() < MIN_TRACK_THUMB_H || !max.is_finite() {
        return;
    }
    let max = max.max(0.0);
    let track = bar.shrink2(vec2(2.0, 0.0));
    let h = (track.height() * track.height() / (track.height() + max)).clamp(MIN_TRACK_THUMB_H, track.height());
    let value = if video { app.ui.timeline.v_scroll } else { app.ui.timeline.a_scroll };
    let along = if max > 0.0 { (value / max).clamp(0.0, 1.0) } else { 0.0 };
    let along = if video { 1.0 - along } else { along };
    let thumb = Rect::from_min_size(pos2(track.min.x, track.min.y + (track.height() - h) * along), vec2(track.width(), h));
    let id = egui::Id::unique(("tl-track-zoom", video));
    let resp = ui.interact(bar, id, Sense::click_and_drag());
    let p = ui.painter();
    p.rect_filled(track, track.width() / 2.0, t.separator);
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let over_thumb = resp.hovered() && pointer.is_some_and(|q| thumb.contains(q));
    p.rect_filled(thumb, thumb.width() / 2.0, if over_thumb { t.scroll_thumb_hover } else { t.scroll_thumb });
    let r = thumb.width() / 2.0;
    for y in [thumb.min.y + r, thumb.max.y - r] {
        p.circle_filled(pos2(thumb.center().x, y), 3.5, t.panel_bg);
        p.circle_stroke(pos2(thumb.center().x, y), 3.5, Stroke::new(1.5, t.icon_active));
    }
    let (name, label) = if video { ("timeline.videoZoomBar", "video track zoom bar") } else { ("timeline.audioZoomBar", "audio track zoom bar") };
    app.auto.add(name, thumb, label);
    // an end handle reaches a little past its circle into the thumb
    let end_at = |q: egui::Pos2| -> Option<bool> {
        if !thumb.expand2(vec2(2.0, 2.0)).contains(q) {
            None
        } else if q.y <= thumb.min.y + 2.0 * r + 2.0 {
            Some(true)
        } else if q.y >= thumb.max.y - 2.0 * r - 2.0 {
            Some(false)
        } else {
            None
        }
    };
    let height = |app: &FilmcraftApp| if video { app.ui.timeline.video_track_h } else { app.ui.timeline.audio_track_h };
    let set_height = |app: &mut FilmcraftApp, h: f32| {
        let h = h.clamp(crate::panels::keyboard::MIN_TRACK_H, crate::panels::keyboard::MAX_TRACK_H);
        if video {
            app.ui.timeline.video_track_h = h;
        } else {
            app.ui.timeline.audio_track_h = h;
        }
    };
    let grab = ui.data(|d| d.get_temp::<HeightGrab>(id));
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(at) = ui.input(|i| i.pointer.press_origin())
        && let Some(top) = end_at(at)
    {
        let g = HeightGrab { top, y: at.y, height: height(app), thumb: h };
        ui.data_mut(|d| d.insert_temp(id, g));
    }
    let grab = grab.or_else(|| ui.data(|d| d.get_temp::<HeightGrab>(id)));
    match grab {
        Some(g) if crate::framework::escape_pressed(ui.ctx()) => {
            set_height(app, g.height);
            ui.data_mut(|d| d.remove::<HeightGrab>(id));
        }
        Some(g) if resp.dragged() => {
            if let Some(q) = resp.interact_pointer_pos() {
                let outwards = if g.top { g.y - q.y } else { q.y - g.y };
                set_height(app, g.height * g.thumb / (g.thumb + outwards).max(8.0));
            }
        }
        Some(_) => {}
        None if resp.dragged() => {
            let d = resp.drag_delta().y / (track.height() - h).max(1.0) * max;
            let v = if video { &mut app.ui.timeline.v_scroll } else { &mut app.ui.timeline.a_scroll };
            *v = (*v + if video { -d } else { d }).clamp(0.0, max);
        }
        None => {}
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove::<HeightGrab>(id));
    }
    let on_end = ui.data(|d| d.get_temp::<HeightGrab>(id)).is_some() || (resp.hovered() && pointer.and_then(end_at).is_some());
    if on_end {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
}
