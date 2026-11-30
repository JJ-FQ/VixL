//! VixL: groups and the order of a graphic clip's layer stack (the Essential Graphics layer list).
//!
//! Entries are addressed by their index in the clip's effects (`entry`, `entries`), as
//! `graphics.list` and the panel see them; a group by its entry too. See
//! [`filmcraft_project::graphic_stack`] for how groups and effects stack.
//!
//! - `graphics.group {"clip"?, "entries":[n]?|"layers":[n]?}`: a new group holding the entries
//!   (with what is in them), where the front-most of them was; with none, an empty group at the
//!   front. Replies `{"entry", "group"}` (its index and uid).
//! - `graphics.ungroup {"clip"?, "entry":n}`: the group's members move up to where it was.
//! - `graphics.moveEntry {"clip"?, "entry":n, "above":n | "below":n | "into":n}`: move an entry
//!   (a group with its members) in front of or behind another, in that one's group, or into a
//!   group as its front-most member; with no target, to the front of the top level.
//! - `graphics.deleteEntry {"clip"?, "entry":n}`: delete a layer, a group with its members, or an
//!   effect.
//! - `graphics.arrangeEntry {"clip"?, "entry":n, "to":"forward|backward|front|back"}`: one step
//!   or all the way among the entries of its group.

use filmcraft_project::graphic::{ensure_layer_uids, layer_indices};
use filmcraft_project::graphic_stack::{self as stack, children, group_uid, in_stack, is_group, parents, set_group, subtree};
use filmcraft_project::{ClipId, EffectInstance};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, str_p, u64_p};
use crate::graphics::target_clip;
use crate::{EngineError, Result, Session};

/// Where [`place`] puts an entry.
#[derive(Clone, Copy, Debug)]
pub enum Place {
    /// In front of this entry, in its group.
    Above(usize),
    /// Behind this entry (and what is in it), in its group.
    Below(usize),
    /// The front-most member of this group.
    Into(usize),
    /// The front of the top level.
    Top,
}

/// The uid of the group an entry at `i` is in (0 = the top level).
fn parent_uid(effects: &[EffectInstance], parents: &[Option<usize>], i: usize) -> u64 {
    parents[i].map_or(0, |g| group_uid(&effects[g]))
}

/// Move the entry at `entry` (a group with everything in it) to `to`. Errs, changing nothing, when
/// the target is the entry itself or inside it, or not an entry of the stack.
pub fn place(effects: &mut Vec<EffectInstance>, entry: usize, to: Place) -> std::result::Result<(), &'static str> {
    if !effects.get(entry).is_some_and(in_stack) {
        return Err("no such layer, group or effect");
    }
    // effects applied to the clip take their place first, where they work now (in front)
    let moved = stack::place_unplaced(effects);
    let at = |t: usize| moved.get(t).copied().ok_or("no such target layer, group or effect");
    let entry = moved[entry];
    let to = match to {
        Place::Above(t) => Place::Above(at(t)?),
        Place::Below(t) => Place::Below(at(t)?),
        Place::Into(t) => Place::Into(at(t)?),
        Place::Top => Place::Top,
    };
    let p = parents(effects);
    let moving = subtree(effects, &p, entry);
    let target = match to {
        Place::Above(t) | Place::Below(t) | Place::Into(t) => Some(t),
        Place::Top => None,
    };
    if let Some(t) = target {
        if !effects.get(t).is_some_and(in_stack) {
            return Err("no such target layer, group or effect");
        }
        if moving.contains(&t) {
            return Err("a group cannot move into itself");
        }
    }
    let new_parent = match to {
        Place::Above(t) | Place::Below(t) => parent_uid(effects, &p, t),
        Place::Into(g) if is_group(&effects[g]) => group_uid(&effects[g]),
        Place::Into(_) => return Err("only a group takes layers"),
        Place::Top => 0,
    };
    // where it goes among what stays, counted before anything moves
    let rest_index = |i: usize| i - moving.iter().filter(|m| **m < i).count();
    let at = match to {
        Place::Above(t) => rest_index(t) + 1,
        Place::Below(t) => rest_index(*subtree(effects, &p, t).first().unwrap_or(&t)),
        Place::Into(g) => rest_index(g),
        Place::Top => effects
            .iter()
            .enumerate()
            .filter(|(i, e)| in_stack(e) && !moving.contains(i))
            .map(|(i, _)| rest_index(i) + 1)
            .max()
            .unwrap_or(effects.len() - moving.len()),
    };
    set_group(&mut effects[entry], new_parent);
    let mut taken: Vec<Option<EffectInstance>> = std::mem::take(effects).into_iter().map(Some).collect();
    let moved: Vec<EffectInstance> = moving.iter().filter_map(|i| taken[*i].take()).collect();
    let mut rest: Vec<EffectInstance> = taken.into_iter().flatten().collect();
    let at = at.min(rest.len());
    rest.splice(at..at, moved);
    *effects = rest;
    stack::normalize(effects);
    Ok(())
}

/// The uids of the selected layers, to find them again after the stack changes.
fn layer_uids(effects: &[EffectInstance], layers: &[usize]) -> Vec<u64> {
    let idx = layer_indices(effects);
    layers.iter().filter_map(|l| idx.get(*l)).map(|i| effects[*i].layer.as_ref().map_or(0, |x| x.uid)).filter(|u| *u != 0).collect()
}

fn layers_of(effects: &[EffectInstance], uids: &[u64]) -> Vec<usize> {
    let idx = layer_indices(effects);
    idx.iter().enumerate().filter(|(_, i)| uids.contains(&effects[**i].layer.as_ref().map_or(0, |x| x.uid))).map(|(l, _)| l).collect()
}

fn entry_p(effects: &[EffectInstance], p: &Value, key: &str, cmd: &str) -> Result<usize> {
    let i = u64_p(p, key).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad(cmd, format!("need `{key}`: an entry (effect index)")))?;
    if effects.get(i).is_some_and(in_stack) { Ok(i) } else { Err(bad(cmd, format!("`{key}` {i} is not a layer, group or effect of the graphic"))) }
}

/// Run `f` on the effects of graphic `clip` as one undo step, keeping the selected layers selected.
fn edit_stack<T>(s: &mut Session, clip: ClipId, label: &str, f: impl FnOnce(&mut Vec<EffectInstance>) -> Result<T>) -> Result<T> {
    s.edit_sequence(label, |q, _, st| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        ensure_layer_uids(&mut it.effects);
        let kept = if st.selection.contains(&clip) { layer_uids(&it.effects, &st.graphic_layers) } else { Vec::new() };
        let out = f(&mut it.effects)?;
        if st.selection.contains(&clip) {
            st.graphic_layers = layers_of(&it.effects, &kept);
        }
        Ok(out)
    })
}

fn clip_effects(s: &Session, clip: ClipId) -> Result<Vec<EffectInstance>> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    Ok(q.find_item(clip).ok_or_else(|| bad("graphics", "no such clip"))?.1.effects.clone())
}

fn group(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.group";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let mut entries: Vec<usize> = Vec::new();
    if let Some(a) = p.get("entries").and_then(Value::as_array) {
        for v in a {
            let i = v.as_u64().and_then(|v| usize::try_from(v).ok()).filter(|i| effects.get(*i).is_some_and(in_stack));
            entries.push(i.ok_or_else(|| bad(CMD, format!("{v} is not a layer, group or effect of the graphic")))?);
        }
    }
    if let Some(a) = p.get("layers").and_then(Value::as_array) {
        let idx = layer_indices(&effects);
        for v in a {
            let i = v.as_u64().and_then(|l| idx.get(l as usize).copied());
            entries.push(i.ok_or_else(|| bad(CMD, format!("no layer {v}")))?);
        }
    }
    let name = str_p(p, "name").map(str::to_string);
    let (entry, uid) = edit_stack(s, clip, "Group", |fx| {
        let moved = stack::place_unplaced(fx);
        let entries: Vec<usize> = entries.iter().map(|i| moved[*i]).collect();
        let pr = parents(fx);
        // what is inside another listed group goes with it
        let mut entries: Vec<usize> = entries.iter().copied().filter(|i| !entries.iter().any(|g| g != i && stack::is_inside(&pr, *i, *g))).collect();
        entries.sort_unstable();
        entries.dedup();
        let common = entries.first().map(|i| pr[*i]).filter(|first| entries.iter().all(|i| pr[*i] == *first)).flatten();
        let parent = common.map_or(0, |g| group_uid(&fx[g]));
        let uid = fx.iter().filter_map(|e| e.layer.as_ref()).map(|x| x.uid).max().unwrap_or(0) + 1;
        let used: Vec<String> = fx.iter().filter(|e| is_group(e)).map(stack::group_name).collect();
        let name = name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| (1..).map(|n| format!("Group {n:02}")).find(|n| !used.contains(n)).unwrap_or_default());
        let g = stack::new_group(&name, uid, parent);
        // in front of the front-most entry, or at the front of the top level
        let at = match entries.last() {
            Some(f) => f + 1,
            None => fx.iter().rposition(in_stack).map_or(fx.len(), |i| i + 1),
        };
        fx.insert(at, g);
        for i in &entries {
            set_group(&mut fx[*i], uid);
        }
        stack::normalize(fx);
        let entry = fx.iter().position(|e| is_group(e) && group_uid(e) == uid).unwrap_or(0);
        Ok((entry, uid))
    })?;
    Ok(json!({"clip": clip.0, "entry": entry, "group": uid}))
}

fn ungroup(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.ungroup";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let g = entry_p(&effects, p, "entry", CMD)?;
    if !is_group(&effects[g]) {
        return Err(bad(CMD, "that entry is not a group"));
    }
    edit_stack(s, clip, "Ungroup", |fx| {
        let g = stack::place_unplaced(fx)[g];
        let pr = parents(fx);
        let up = parent_uid(fx, &pr, g);
        for i in children(fx, &pr, Some(g)) {
            set_group(&mut fx[i], up);
        }
        fx.remove(g);
        stack::normalize(fx);
        Ok(())
    })?;
    Ok(Value::Null)
}

fn move_entry(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.moveEntry";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let entry = entry_p(&effects, p, "entry", CMD)?;
    let to = if p.get("above").is_some() {
        Place::Above(entry_p(&effects, p, "above", CMD)?)
    } else if p.get("below").is_some() {
        Place::Below(entry_p(&effects, p, "below", CMD)?)
    } else if p.get("into").is_some() {
        Place::Into(entry_p(&effects, p, "into", CMD)?)
    } else {
        Place::Top
    };
    let mut check = effects.clone();
    place(&mut check, entry, to).map_err(|e| bad(CMD, e))?;
    if check == effects {
        return Ok(json!({"moved": false}));
    }
    edit_stack(s, clip, "Move Layer", |fx| place(fx, entry, to).map_err(|e| bad(CMD, e)))?;
    Ok(json!({"moved": true}))
}

fn delete_entry(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.deleteEntry";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let entry = entry_p(&effects, p, "entry", CMD)?;
    let gone = subtree(&effects, &parents(&effects), entry);
    let label = if is_group(&effects[entry]) {
        "Delete Group"
    } else if filmcraft_project::graphic::is_layer(&effects[entry]) {
        "Delete Graphic Layer"
    } else {
        "Remove Effect"
    };
    edit_stack(s, clip, label, |fx| {
        let mut i = 0;
        fx.retain(|_| {
            i += 1;
            !gone.contains(&(i - 1))
        });
        Ok(())
    })?;
    if s.state.selected_effect.as_ref().is_some_and(|e| e.clip == clip) {
        s.state.selected_effect = None;
    }
    Ok(json!({"deleted": gone.len()}))
}

fn arrange_entry(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.arrangeEntry";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let entry = entry_p(&effects, p, "entry", CMD)?;
    let pr = parents(&effects);
    let siblings = children(&effects, &pr, pr[entry]);
    let at = siblings.iter().position(|i| *i == entry).unwrap_or(0);
    let to = match str_p(p, "to").unwrap_or("forward") {
        "forward" => siblings.get(at + 1).map(|n| Place::Above(*n)),
        "backward" => at.checked_sub(1).map(|b| Place::Below(siblings[b])),
        "front" => siblings.last().filter(|l| **l != entry).map(|l| Place::Above(*l)),
        "back" => siblings.first().filter(|f| **f != entry).map(|f| Place::Below(*f)),
        o => return Err(bad(CMD, format!("unknown `to` `{o}`"))),
    };
    let Some(to) = to else { return Ok(json!({"moved": false})) };
    edit_stack(s, clip, "Arrange Layer", |fx| place(fx, entry, to).map_err(|e| bad(CMD, e)))?;
    Ok(json!({"moved": true}))
}

fn spec(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: crate::commands::has_seq, run, journal: true, named: NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec("graphics.group", "Group Layers", r#"{"clip":id?,"entries":[n]?,"layers":[n]?,"name":str?}"#, group),
        spec("graphics.ungroup", "Ungroup", r#"{"clip":id?,"entry":n}"#, ungroup),
        spec("graphics.moveEntry", "Move Layer", r#"{"clip":id?,"entry":n,"above":n?,"below":n?,"into":n?}"#, move_entry),
        spec("graphics.deleteEntry", "Delete Layer", r#"{"clip":id?,"entry":n}"#, delete_entry),
        spec("graphics.arrangeEntry", "Arrange Layer", r#"{"clip":id?,"entry":n,"to":"forward|backward|front|back"}"#, arrange_entry),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::graphic_stack::rows;

    /// A graphic with three text layers and a standard effect on top, selected.
    fn fixture() -> (Session, ClipId) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = ClipId(s.execute("graphics.newText", json!({"text": "ONE"})).unwrap()["clip"].as_u64().unwrap());
        for t in ["TWO", "THREE"] {
            s.execute("graphics.newText", json!({"clip": clip.0, "text": t})).unwrap();
        }
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": "gaussian_blur"})).unwrap();
        s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        (s, clip)
    }

    fn fx(s: &Session, clip: ClipId) -> Vec<EffectInstance> {
        s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.clone()
    }

    /// The panel's rows: (name, depth), front first.
    fn listing(s: &Session, clip: ClipId) -> Vec<(String, usize)> {
        let e = fx(s, clip);
        rows(&e, &|_| false)
            .iter()
            .map(|r| {
                let x = &e[r.index];
                let n = if is_group(x) {
                    stack::group_name(x)
                } else if filmcraft_project::graphic::is_layer(x) {
                    filmcraft_project::graphic::layer_display_name(x, 0)
                } else {
                    x.effect.clone()
                };
                (n, r.depth)
            })
            .collect()
    }

    fn entry(s: &Session, clip: ClipId, name: &str) -> usize {
        let e = fx(s, clip);
        e.iter()
            .position(|x| {
                (is_group(x) && stack::group_name(x) == name)
                    || (filmcraft_project::graphic::is_layer(x) && filmcraft_project::graphic::layer_display_name(x, 0) == name)
                    || x.effect == name
            })
            .unwrap()
    }

    /// Grouping, moving into and out of a group, ungrouping and deleting a group each change the
    /// list as the panel shows it, as one undo step each, keeping the selected layer selected.
    #[test]
    fn groups_hold_layers_and_effects_and_move_with_them() {
        let (mut s, clip) = fixture();
        assert_eq!(listing(&s, clip), [("gaussian_blur".into(), 0), ("THREE".into(), 0), ("TWO".into(), 0), ("ONE".into(), 0)]);
        s.execute("graphics.selectLayer", json!({"clip": clip.0, "layers": [0]})).unwrap();
        let undo = s.history.undo.len();
        let r = s.execute("graphics.group", json!({"clip": clip.0, "entries": [entry(&s, clip, "ONE"), entry(&s, clip, "TWO")]})).unwrap();
        assert_eq!(s.history.undo.len(), undo + 1);
        assert_eq!(
            listing(&s, clip),
            [("gaussian_blur".into(), 0), ("THREE".into(), 0), ("Group 01".into(), 0), ("TWO".into(), 1), ("ONE".into(), 1)],
            "the group sits where its front-most layer was"
        );
        let one = layer_indices(&fx(&s, clip)).iter().position(|i| filmcraft_project::graphic::layer_display_name(&fx(&s, clip)[*i], 0) == "ONE");
        assert_eq!(s.state.graphic_layers, vec![one.unwrap()], "the selected layer stays selected");
        assert!(r["group"].as_u64().unwrap() > 0);

        // the effect into the group, above TWO: it now works on ONE and TWO only
        s.execute("graphics.moveEntry", json!({"clip": clip.0, "entry": entry(&s, clip, "gaussian_blur"), "into": entry(&s, clip, "Group 01")})).unwrap();
        assert_eq!(listing(&s, clip), [("THREE".into(), 0), ("Group 01".into(), 0), ("gaussian_blur".into(), 1), ("TWO".into(), 1), ("ONE".into(), 1)]);
        // THREE behind ONE, inside the group
        s.execute("graphics.moveEntry", json!({"clip": clip.0, "entry": entry(&s, clip, "THREE"), "below": entry(&s, clip, "ONE")})).unwrap();
        assert_eq!(listing(&s, clip)[4], ("THREE".into(), 1));
        assert!(s.execute("graphics.moveEntry", json!({"clip": clip.0, "entry": entry(&s, clip, "Group 01"), "into": entry(&s, clip, "Group 01")})).is_err());
        // a group in a group, then ungrouped
        s.execute("graphics.group", json!({"clip": clip.0, "entries": [entry(&s, clip, "TWO")], "name": "Inner"})).unwrap();
        assert!(listing(&s, clip).contains(&("TWO".into(), 2)));
        s.execute("graphics.ungroup", json!({"clip": clip.0, "entry": entry(&s, clip, "Inner")})).unwrap();
        assert!(listing(&s, clip).contains(&("TWO".into(), 1)));
        // forward / backward among its group
        s.execute("graphics.arrangeEntry", json!({"clip": clip.0, "entry": entry(&s, clip, "THREE"), "to": "front"})).unwrap();
        assert_eq!(listing(&s, clip)[1], ("THREE".into(), 1));
        // deleting the group deletes what is in it
        let r = s.execute("graphics.deleteEntry", json!({"clip": clip.0, "entry": entry(&s, clip, "Group 01")})).unwrap();
        assert_eq!(r["deleted"], 5);
        assert!(listing(&s, clip).is_empty());
        s.undo();
        assert_eq!(listing(&s, clip).len(), 5);
    }
}
