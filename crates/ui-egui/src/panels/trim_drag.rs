//! VixL: what is shown while the edge of something in the Timeline is dragged: at the pointer its
//! length before the drag and now, and in the Program monitor (View ▸ Show Composite While
//! Trimming, on by default) the finished picture at that edge, every track and effect in it, as the
//! edit would leave it.
//!
//! The picture is a frame of the project with the edit made ([`filmcraft_engine::trim_preview`]),
//! worked out once per position of the edge ([`follow`], kept in `TlState::trim`) under a revision
//! of its own, and asked for like the frame under a scrubbed playhead: the newest position replaces
//! the ones the pointer has left, and the last one ready stands in until it is. The project itself
//! is not touched before the release.
//!
//! Automation ids: `timeline.dragLength`, `program.trimPreview`.

use std::sync::Arc;

use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use filmcraft_edit::Edge;
use filmcraft_engine::trim_preview::{self, EdgeDrag};
use filmcraft_project::{Project, Sequence};
use filmcraft_time::{Tick, format_time};

use crate::FilmcraftApp;
use crate::panels::timeline::Drag;
use crate::theme::Tokens;

/// The project a drag in progress would leave, for the Program monitor.
#[derive(Clone, Debug)]
pub struct Shown {
    /// The drag, how far it has got and the project revision this was worked out for.
    of: (EdgeDrag, Tick, u64),
    pub project: Arc<Project>,
    /// Its frames' key: no project has it.
    pub revision: u64,
    pub time: Tick,
    pub edge: Edge,
}

/// The drag of a clip's edge that `d` is, and how far it has got. (A remix only changes sound.)
fn edge_drag(d: &Drag) -> Option<(EdgeDrag, Tick, Edge)> {
    match *d {
        Drag::Trim { clip, edge, mode, delta, linked, .. } => Some((EdgeDrag::Trim { clip, edge, mode, linked }, delta, edge)),
        Drag::Roll { left, right, delta, .. } => Some((EdgeDrag::Roll { left, right }, delta, Edge::In)),
        Drag::Stretch { clip, edge, delta, linked, .. } => Some((EdgeDrag::Stretch { clip, edge, linked }, delta, edge)),
        _ => None,
    }
}

/// Bring the picture up to date with the drag in progress, or drop it.
pub fn follow(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let drag = app.tl.drag.as_ref().and_then(edge_drag).filter(|_| app.ui.program.composite_trim && !app.playback.playing);
    let Some((drag, delta, edge)) = drag else {
        app.tl.trim = None;
        return;
    };
    let of = (drag, delta, app.session.revision);
    if app.tl.trim.as_ref().is_some_and(|s| s.of == of) {
        return;
    }
    // an edge that cannot move there keeps the last picture; the release says why
    if let Ok(p) = trim_preview::preview(&app.session, drag, delta) {
        let revision = filmcraft_engine::next_stamp(app.session.revision);
        app.tl.trim = Some(Shown { of, project: p.project, revision, time: p.time, edge });
        // the Program monitor may have been drawn already
        ctx.request_repaint();
    }
}

/// What the Program monitor shows instead of the frame at the playhead, while an edge is dragged.
pub fn shown(app: &FilmcraftApp) -> Option<Shown> {
    app.tl.drag.as_ref().and_then(edge_drag).and(app.tl.trim.clone())
}

/// Say on the picture that it is the clip's edge, not the playhead.
pub fn paint_label(app: &mut FilmcraftApp, ui: &egui::Ui, pic: Rect, s: &Shown) {
    let Some(q) = app.session.active_sequence() else { return };
    let tc = format_time(s.time, q.settings.frame_rate, q.settings.drop_frame, q.settings.display, 48000);
    let text = if s.edge == Edge::In { tlf!("Start: {time}", time = tc) } else { tlf!("End: {time}", time = tc) };
    let area = pic.intersect(ui.clip_rect());
    let r = tag(ui.painter(), &app.tokens, std::slice::from_ref(&text), |size| Rect::from_min_size(pos2(area.min.x + 8.0, area.max.y - 8.0 - size.y), size));
    app.auto.add("program.trimPreview", r, &text);
}

/// The lengths a drag changes: whose (`None` for the only one), before it and now.
fn lengths(seq: &Sequence, d: &Drag) -> Vec<(Option<String>, Tick, Tick)> {
    let of = |clip| seq.find_item(clip).map(|(_, i)| i);
    let least = seq.settings.frame_rate.frame_duration();
    let one = |was: Tick, grows: Tick| vec![(None, was, (was + grows).max(least))];
    match d {
        Drag::Trim { clip, edge, delta, .. } | Drag::Stretch { clip, edge, delta, .. } => {
            of(*clip).map(|i| one(i.duration, if *edge == Edge::In { -*delta } else { *delta })).unwrap_or_default()
        }
        Drag::Remix { clip, delta, .. } => of(*clip).map(|i| one(i.duration, *delta)).unwrap_or_default(),
        Drag::Roll { left, right, delta, .. } => {
            [(left, *delta), (right, -*delta)].into_iter().filter_map(|(c, by)| of(*c).map(|i| (Some(i.name.clone()), i.duration, i.duration + by))).collect()
        }
        Drag::Transition { id, edge: Some(_), duration, .. } => {
            seq.all_tracks().find_map(|t| t.transitions.iter().find(|x| x.id == *id)).map(|x| vec![(None, x.duration, *duration)]).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// Show at the pointer (`at`) the lengths the drag in progress changes.
pub fn paint_lengths(app: &mut FilmcraftApp, p: &Painter, seq: &Sequence, area: Rect, at: Pos2) {
    let rows = app.tl.drag.as_ref().map(|d| lengths(seq, d)).unwrap_or_default();
    paint_rows(app, p, seq, area, at, &rows);
}

/// Show at the pointer the length of one thing being dragged longer or shorter.
pub fn paint_length(app: &mut FilmcraftApp, p: &Painter, seq: &Sequence, area: Rect, at: Pos2, was: Tick, now: Tick) {
    paint_rows(app, p, seq, area, at, &[(None, was, now)]);
}

fn paint_rows(app: &mut FilmcraftApp, p: &Painter, seq: &Sequence, area: Rect, at: Pos2, rows: &[(Option<String>, Tick, Tick)]) {
    if rows.is_empty() {
        return;
    }
    let time = |t: Tick| format_time(t, seq.settings.frame_rate, seq.settings.drop_frame, seq.settings.display, 48000);
    let change = |was: Tick, now: Tick| format!("{}{}", if now < was { "-" } else { "+" }, time((now - was).abs()));
    let mut lines = Vec::new();
    for (name, was, now) in rows {
        lines.extend(name.as_ref().map(|n| short(n)));
        lines.push(tlf!("Original: {time}", time = time(*was)));
        lines.push(tlf!("New: {time} ({change})", time = time(*now), change = change(*was, *now)));
    }
    // under the pointer, or over it at the bottom of the Timeline
    let r = tag(p, &app.tokens, &lines, |size| {
        let y = if at.y + 22.0 + size.y <= area.max.y { at.y + 22.0 } else { (at.y - 14.0 - size.y).max(area.min.y) };
        let x = (at.x - size.x / 2.0).min(area.max.x - size.x).max(area.min.x);
        Rect::from_min_size(pos2(x, y), size)
    });
    app.auto.add("timeline.dragLength", r, &lines.join("\n"));
}

/// A clip's name, cut to a length that leaves room for the times.
fn short(name: &str) -> String {
    const MOST: usize = 28;
    if name.chars().count() <= MOST { name.to_string() } else { name.chars().take(MOST - 1).chain(['…']).collect() }
}

/// A dark box with `lines`, where `place` puts one of its size.
fn tag(p: &Painter, t: &Tokens, lines: &[String], place: impl FnOnce(egui::Vec2) -> Rect) -> Rect {
    let galley = p.layout_no_wrap(lines.join("\n"), Tokens::semibold(11.0), Color32::WHITE);
    let r = place(galley.size() + vec2(14.0, 8.0));
    p.rect_filled(r, 4.0, Color32::from_black_alpha(215));
    p.rect_stroke(r, 4.0, Stroke::new(1.0, t.accent), StrokeKind::Inside);
    p.galley(Align2::CENTER_CENTER.align_size_within_rect(galley.size(), r).min, galley, Color32::WHITE);
    r
}
