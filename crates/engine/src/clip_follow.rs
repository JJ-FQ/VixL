//! VixL: what a clip does by itself when an edit changes it: its anchored keyframes move with its
//! ends ([`filmcraft_project::anchors`]), and a graphic's name follows its text.

use std::collections::HashSet;
use std::sync::Arc;

use filmcraft_project::{ClipId, ItemId, ItemKind, Project, TrackItem, graphic};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::bad;
use crate::{EngineError, Result, Session};

/// The longest name taken from a text.
const MAX_NAME: usize = 100;

/// Every edit passes through here: bring the clips of the sequences it changed (`old` to `new`) up
/// to date with it.
pub(crate) fn settle(old: &Project, new: &mut Project) {
    let graphics: HashSet<ItemId> = new.items.iter().filter(|(_, i)| matches!(i.kind, ItemKind::Graphic { .. })).map(|(id, _)| *id).collect();
    for (id, it) in &mut new.items {
        let ItemKind::Sequence(q) = &mut it.kind else { continue };
        let was = match old.items.get(id).map(|o| &o.kind) {
            Some(ItemKind::Sequence(o)) if Arc::ptr_eq(o, q) => continue,
            Some(ItemKind::Sequence(o)) => Some(o),
            _ => None,
        };
        if !q.all_tracks().any(|t| t.items.iter().any(|i| i.anchors.is_some() || graphics.contains(&i.item))) {
            continue;
        }
        for (n, track) in Arc::make_mut(q).all_tracks_mut().enumerate() {
            for (k, clip) in track.items.iter_mut().enumerate() {
                let is_graphic = graphics.contains(&clip.item);
                clip.settle_anchors(is_graphic);
                if is_graphic
                    && let Some(was) = was
                    // most clips are where they were
                    && let Some(before) = was
                        .all_tracks()
                        .nth(n)
                        .and_then(|t| t.items.get(k))
                        .filter(|i| i.id == clip.id)
                        .or_else(|| was.find_item(clip.id).map(|(_, i)| i))
                {
                    follow_text(before, clip);
                }
            }
        }
    }
}

/// The text layers of a clip: what tells each apart, and its words.
fn texts(it: &TrackItem) -> Vec<(u64, &str)> {
    it.effects
        .iter()
        .filter(|e| e.effect == graphic::TEXT_LAYER)
        .enumerate()
        .filter_map(|(i, e)| {
            let uid = e.layer.as_ref().map(|l| l.uid).filter(|u| *u != 0);
            // (a layer without an id of its own is told by its place)
            Some((uid.unwrap_or(u64::MAX - i as u64), e.param("text")?.text_ref_at(it.source_in)?))
        })
        .collect()
}

/// The words a text gives its clip as a name: its first line with any.
fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default()
}

/// The name of a graphic clip showing `text`.
pub(crate) fn text_name(text: &str) -> String {
    let line = first_line(text);
    if line.is_empty() { "Graphic".into() } else { line.chars().take(MAX_NAME).collect() }
}

/// Whether a clip's `name` came from `text`, perhaps cut short.
fn named_after(name: &str, text: &str) -> bool {
    let line = first_line(text);
    !name.is_empty() && (line == name || name.chars().count() >= 40 && line.starts_with(name))
}

/// When an edit changed the words of a graphic (`before` to `now`), name the clip after them,
/// unless the user named it (Rename…). With several texts the name stays with the one it came from,
/// or else is that of the text that changed.
pub(crate) fn follow_text(before: &TrackItem, now: &mut TrackItem) {
    if now.custom_name || now.name != before.name {
        return;
    }
    let (old, new) = (texts(before), texts(now));
    if old == new {
        return;
    }
    let text = match old.iter().find(|(_, t)| named_after(&before.name, t)) {
        Some((id, _)) => new.iter().find(|(i, _)| i == id).or_else(|| new.first()),
        None => match new.iter().find(|t| !old.contains(t)) {
            Some(changed) => Some(changed),
            // a text went that the name is not about
            None => return,
        },
    };
    let name = text_name(text.map_or("", |t| t.1));
    now.name = name;
}

/// `clip.setKeyframeAnchors` and `graphics.setResponsiveTime`: hold the keyframes in the first
/// `start` and the last `end` of `clips` to the clips' ends. What is `None` stays as it is. The two
/// must fit in the first clip; in the others (its linked sound) they reach as far as they can.
pub(crate) fn set_anchors(s: &mut Session, cmd: &str, clips: &[ClipId], start: Option<Tick>, end: Option<Tick>, merge: Option<&str>) -> Result<Value> {
    let shared: HashSet<ItemId> = s.project.source_graphics.keys().copied().collect();
    let first = *clips.first().ok_or_else(|| bad(cmd, "select a clip"))?;
    s.edit_sequence_as("Keyframe Anchors", merge, |q, _, _| {
        for c in clips {
            let (_, it) = q.find_item_mut(*c).ok_or(filmcraft_edit::EditError::NoItem(*c))?;
            let (s0, e0) = it.time_anchors().unwrap_or_default();
            let (s1, e1) = (start.unwrap_or(s0).max(Tick::ZERO), end.unwrap_or(e0).max(Tick::ZERO));
            if *c == first && s1.0.saturating_add(e1.0) > it.duration.0 {
                return Err(bad(cmd, "the start and the end are longer than the clip"));
            }
            it.set_anchors(s1, e1, shared.contains(&it.item));
        }
        Ok(())
    })?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let rate = q.settings.frame_rate;
    let set = q.find_item(first).and_then(|(_, i)| i.time_anchors()).unwrap_or_default();
    Ok(json!({"clips": clips.iter().map(|c| c.0).collect::<Vec<_>>(), "start": set.0.0, "end": set.1.0,
        "startFrames": rate.frame_at(set.0), "endFrames": rate.frame_at(set.1)}))
}

#[cfg(test)]
mod tests;
