//! VixL: what a drag of a clip's edge in the Timeline would leave, before it is let go: the project
//! with the edit made, for the Program monitor's picture during the drag, and the clips' lengths.

use std::sync::Arc;

use filmcraft_edit::{self as edit, Edge, TrimMode};
use filmcraft_project::{ClipId, Project};
use filmcraft_time::Tick;

use crate::{EngineError, Result, Session};

/// An edge being dragged, and the command its release runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeDrag {
    /// `timeline.trim`
    Trim { clip: ClipId, edge: Edge, mode: TrimMode, linked: bool },
    /// `timeline.roll`
    Roll { left: ClipId, right: ClipId },
    /// `timeline.rateStretch`
    Stretch { clip: ClipId, edge: Edge, linked: bool },
}

/// The project with the edit made, and the time in the sequence of the frame at the moved edge:
/// the clip's first or last one, or for a roll the first after the cut.
#[derive(Clone, Debug)]
pub struct TrimPreview {
    pub project: Arc<Project>,
    pub time: Tick,
}

/// What moving the edge by `delta` leaves. The session is not changed.
pub fn preview(s: &Session, drag: EdgeDrag, delta: Tick) -> Result<TrimPreview> {
    let group = |clip: ClipId, linked: bool| if linked { crate::commands::with_links(s, &[clip]) } else { vec![clip] };
    let (project, clip, edge) = match drag {
        EdgeDrag::Trim { clip, edge, mode, linked } => {
            let clips = group(clip, linked);
            (s.preview_sequence_edit(|q, ctx, st| crate::commands::trim_in(q, ctx, st, &clips, edge, mode, delta))?.0, clip, edge)
        }
        EdgeDrag::Roll { left, right } => {
            let follow = s.state.linked_selection;
            (s.preview_sequence_edit(|q, ctx, _| crate::commands::roll_in(q, ctx, (left, right), follow, delta))?.0, right, Edge::In)
        }
        EdgeDrag::Stretch { clip, edge, linked } => {
            let clips = group(clip, linked);
            (s.preview_sequence_edit(|q, ctx, _| Ok(edit::rate_stretch_items(q, &clips, edge, delta, ctx)?))?.0, clip, edge)
        }
    };
    let q = s.state.active_sequence.and_then(|id| project.sequence(id)).ok_or(EngineError::NoSequence)?;
    let (_, it) = q.find_item(clip).ok_or(edit::EditError::NoItem(clip))?;
    let time = match edge {
        Edge::In => it.start,
        Edge::Out => Tick((it.end() - q.settings.frame_rate.frame_duration()).0.max(it.start.0)),
    };
    Ok(TrimPreview { time, project })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The preview is the project the release leaves, whichever edge is dragged, and makes no edit.
    #[test]
    fn a_preview_is_what_the_release_leaves() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        // the music under the cut would refuse a ripple
        for t in ["A2", "A3"] {
            let _ = s.execute("timeline.setTrack", json!({"track": t, "syncLock": false}));
        }
        let track = |s: &Session| s.active_sequence().unwrap().video_tracks[0].items.clone();
        let (a, b) = (track(&s)[0].clone(), track(&s)[1].clone());
        let rate = s.sequence_rate();
        let d = rate.tick_of(-7);
        let edge = |e: Edge| if e == Edge::In { "in" } else { "out" };
        let mut cases = Vec::new();
        for (e, delta) in [(Edge::Out, d), (Edge::In, -d)] {
            for (mode, name) in [(TrimMode::Regular, "regular"), (TrimMode::Ripple, "ripple")] {
                let p = json!({"clip": a.id.0, "edge": edge(e), "mode": name, "delta": delta.0});
                cases.push((EdgeDrag::Trim { clip: a.id, edge: e, mode, linked: true }, delta, "timeline.trim", p));
            }
            let p = json!({"clip": a.id.0, "edge": edge(e), "delta": delta.0});
            cases.push((EdgeDrag::Stretch { clip: a.id, edge: e, linked: true }, delta, "timeline.rateStretch", p));
        }
        cases.push((EdgeDrag::Roll { left: a.id, right: b.id }, d, "timeline.roll", json!({"left": a.id.0, "right": b.id.0, "delta": d.0})));
        for (drag, delta, cmd, p) in cases {
            let (before, revision) = (s.project.clone(), s.revision);
            let shown = preview(&s, drag, delta).unwrap();
            assert!(Arc::ptr_eq(&before, &s.project) && s.revision == revision, "{drag:?} edited the project");
            s.execute(cmd, p).unwrap();
            assert_ne!(*before, *s.project, "{drag:?}");
            let seq = s.state.active_sequence.unwrap();
            assert_eq!(shown.project.sequence(seq), s.project.sequence(seq), "{drag:?}");
            // the frame shown is on the clip whose edge moved
            let on = if matches!(drag, EdgeDrag::Roll { .. }) { b.id } else { a.id };
            assert!(track(&s).iter().find(|i| i.id == on).unwrap().range().contains(shown.time), "{drag:?}");
            s.execute("edit.undo", json!({})).unwrap();
        }
    }
}
