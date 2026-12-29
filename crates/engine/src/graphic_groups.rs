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
//! - `graphics.copyEntries {"clip"?, "entries":[n]?}` (VixL): copy entries (a group with its
//!   members; by default the selected layers) to the layer clipboard; `graphics.cutEntries` also
//!   removes them, as one undo step. Replies `{"copied"}`, how many entries the clipboard holds.
//! - `graphics.deleteEntries {"clip"?, "entries":[n]?}` (VixL): delete entries (a group with its
//!   members; by default the selected layers) as one undo step, leaving the layer clipboard as it
//!   is (Delete / Backspace in the layer list). Replies `{"deleted"}`.
//! - `graphics.pasteEntries {"clip"?, "above":n?}` (VixL): copies of the layer clipboard's entries
//!   (new layers and groups, keeping their properties and keyframes) in front of entry `above`, in
//!   its group, or at the front of the top level; they become the selected layers. Replies
//!   `{"entries":[n]}`, the pasted entries that are not inside another pasted group.

use filmcraft_project::graphic::{ensure_layer_uids, layer_indices};
use filmcraft_project::graphic_stack::{self as stack, children, group_of, group_uid, in_stack, is_group, parents, set_group, subtree};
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

/// The entries `entries` of a stack with everything in them (no entry twice), in list order.
fn with_members(effects: &[EffectInstance], entries: &[usize]) -> Vec<usize> {
    let pr = parents(effects);
    let mut all: Vec<usize> = entries.iter().flat_map(|i| subtree(effects, &pr, *i)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// The entries a copy or cut takes: `entries`, else the selected layers of `clip`.
fn copied_entries(s: &Session, p: &Value, clip: ClipId, effects: &[EffectInstance], cmd: &str) -> Result<Vec<usize>> {
    let entries: Vec<usize> = match p.get("entries").and_then(Value::as_array) {
        Some(a) => a
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .filter(|i| effects.get(*i).is_some_and(in_stack))
                    .ok_or_else(|| bad(cmd, format!("{v} is not a layer, group or effect of the graphic")))
            })
            .collect::<Result<_>>()?,
        None if s.state.selection.contains(&clip) => {
            let idx = layer_indices(effects);
            s.state.graphic_layers.iter().filter_map(|l| idx.get(*l).copied()).collect()
        }
        None => Vec::new(),
    };
    if entries.is_empty() {
        let what = if cmd == "graphics.deleteEntries" { "delete" } else { "copy" };
        return Err(bad(cmd, format!("select the layers, groups or effects to {what}")));
    }
    Ok(with_members(effects, &entries))
}

fn copy_entries(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.copyEntries";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let entries = copied_entries(s, p, clip, &effects, CMD)?;
    s.state.graphic_clipboard = entries.iter().map(|i| effects[*i].clone()).collect();
    s.state.keyframe_clipboard = None;
    Ok(json!({"copied": entries.len()}))
}

fn cut_entries(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.cutEntries";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let entries = copied_entries(s, p, clip, &effects, CMD)?;
    s.state.graphic_clipboard = entries.iter().map(|i| effects[*i].clone()).collect();
    s.state.keyframe_clipboard = None;
    remove_entries(s, clip, &entries, "Cut Layers")?;
    Ok(json!({"copied": entries.len()}))
}

/// VixL: Delete / Backspace on layers selected in the layer list: they go, the clipboard stays.
fn delete_entries(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.deleteEntries";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    let effects = clip_effects(s, clip)?;
    let entries = copied_entries(s, p, clip, &effects, CMD)?;
    remove_entries(s, clip, &entries, if entries.len() == 1 { "Delete Layer" } else { "Delete Layers" })?;
    Ok(json!({"deleted": entries.len()}))
}

/// Remove `entries` (indices into `clip`'s effects) as one undo step named `label`; the layer
/// selection of a selected clip and its selected effect, now stale, are cleared.
fn remove_entries(s: &mut Session, clip: ClipId, entries: &[usize], label: &str) -> Result<()> {
    edit_stack(s, clip, label, |fx| {
        let mut i = 0;
        fx.retain(|_| {
            i += 1;
            !entries.contains(&(i - 1))
        });
        Ok(())
    })?;
    if s.state.selection.contains(&clip) {
        s.state.graphic_layers.clear();
    }
    if s.state.selected_effect.as_ref().is_some_and(|e| e.clip == clip) {
        s.state.selected_effect = None;
    }
    Ok(())
}

/// Copies of `copied` (a layer clipboard) put into the stack `fx`, in front of entry `above` (in
/// its group) or at the front of the top level: the layers and groups get new uids, each copied
/// member stays in its copied group, and the rest go in the group they are pasted into. Returns the
/// pasted entries' uids, and those of the ones not inside another pasted group.
fn paste_into(fx: &mut Vec<EffectInstance>, copied: &[EffectInstance], above: Option<usize>) -> (Vec<u64>, Vec<u64>) {
    let moved = stack::place_unplaced(fx);
    let above = above.and_then(|a| moved.get(a).copied()).filter(|a| fx.get(*a).is_some_and(in_stack));
    let pr = parents(fx);
    let parent = above.map_or(0, |a| parent_uid(fx, &pr, a));
    let at = match above {
        Some(a) => a + 1,
        None => fx.iter().rposition(in_stack).map_or(fx.len(), |i| i + 1),
    };
    let mut next = fx.iter().chain(copied).filter_map(|e| e.layer.as_ref()).map(|x| x.uid).max().unwrap_or(0);
    // old uid → new uid, for the copied layers and groups
    let mut uids = std::collections::BTreeMap::new();
    for e in copied.iter().filter(|e| stack::is_graphic_part(e)) {
        if let Some(uid) = e.layer.as_ref().map(|x| x.uid).filter(|u| *u != 0) {
            next += 1;
            uids.insert(uid, next);
        }
    }
    let (mut pasted, mut roots) = (Vec::new(), Vec::new());
    let mut copies: Vec<EffectInstance> = Vec::with_capacity(copied.len());
    for e in copied {
        let mut c = e.clone();
        let inner = uids.get(&group_of(e)).copied().filter(|_| copied.iter().any(|g| is_group(g) && group_uid(g) == group_of(e)));
        set_group(&mut c, inner.unwrap_or(parent));
        if let Some(x) = c.layer.as_mut()
            && let Some(new) = uids.get(&x.uid).filter(|_| stack::is_graphic_part(e))
        {
            x.uid = *new;
            pasted.push(*new);
            if inner.is_none() {
                roots.push(*new);
            }
        }
        copies.push(c);
    }
    let at = at.min(fx.len());
    fx.splice(at..at, copies);
    stack::normalize(fx);
    (pasted, roots)
}

fn paste_entries(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "graphics.pasteEntries";
    let clip = target_clip(s, p).ok_or_else(|| bad(CMD, "no graphic clip"))?;
    if s.state.graphic_clipboard.is_empty() {
        return Err(bad(CMD, "copy layers, groups or effects of a graphic first"));
    }
    let effects = clip_effects(s, clip)?;
    let above = if p.get("above").is_some() { Some(entry_p(&effects, p, "above", CMD)?) } else { None };
    let copied = s.state.graphic_clipboard.clone();
    let (pasted, roots) = edit_stack(s, clip, "Paste Layers", |fx| Ok(paste_into(fx, &copied, above)))?;
    let after = clip_effects(s, clip)?;
    if s.state.selection.contains(&clip) {
        s.state.graphic_layers = layers_of(&after, &pasted);
    }
    let entries: Vec<usize> = after.iter().enumerate().filter(|(_, e)| roots.contains(&e.layer.as_ref().map_or(0, |x| x.uid))).map(|(i, _)| i).collect();
    Ok(json!({"clip": clip.0, "entries": entries}))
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
        spec("graphics.copyEntries", "Copy Layers", r#"{"clip":id?,"entries":[n]?}"#, copy_entries),
        spec("graphics.cutEntries", "Cut Layers", r#"{"clip":id?,"entries":[n]?}"#, cut_entries),
        spec("graphics.deleteEntries", "Delete Layers", r#"{"clip":id?,"entries":[n]?}"#, delete_entries),
        spec("graphics.pasteEntries", "Paste Layers", r#"{"clip":id?,"above":n?}"#, paste_entries),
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

    /// VixL: copying a group in the layer list and pasting it pastes a new group with copies of
    /// its layers, in front of the selected entry, not the whole graphic; the copies are new layers
    /// (their own uids), selected, one undo step; a layer copied from one graphic pastes into
    /// another; Cut removes what it copies.
    #[test]
    fn copied_layers_and_groups_paste_as_new_entries_of_the_graphic() {
        let (mut s, clip) = fixture();
        s.execute("graphics.group", json!({"clip": clip.0, "entries": [entry(&s, clip, "ONE"), entry(&s, clip, "TWO")]})).unwrap();
        let before = listing(&s, clip);
        let clips_before: usize = s.active_sequence().unwrap().video_tracks.iter().map(|t| t.items.len()).sum();
        assert!(s.execute("graphics.copyEntries", json!({"clip": clip.0, "entries": []})).is_err(), "nothing to copy");
        let r = s.execute("graphics.copyEntries", json!({"clip": clip.0, "entries": [entry(&s, clip, "Group 01")]})).unwrap();
        assert_eq!(r["copied"], 3, "the group and its two layers");
        assert_eq!(listing(&s, clip), before, "copying changes nothing");

        let undo = s.history.undo.len();
        let r = s.execute("graphics.pasteEntries", json!({"clip": clip.0, "above": entry(&s, clip, "THREE")})).unwrap();
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
        let after = listing(&s, clip);
        assert_eq!(after.len(), before.len() + 3);
        let three = after.iter().position(|r| r.0 == "THREE").unwrap();
        assert_eq!(&after[three - 3..three], [("Group 01".into(), 0), ("TWO".into(), 1), ("ONE".into(), 1)], "a copy of the group in front of THREE");
        let clips_after: usize = s.active_sequence().unwrap().video_tracks.iter().map(|t| t.items.len()).sum();
        assert_eq!(clips_after, clips_before, "no clip pasted on the Timeline");
        let e = fx(&s, clip);
        let uids: Vec<u64> = e.iter().filter(|x| stack::is_graphic_part(x)).filter_map(|x| x.layer.as_ref()).map(|x| x.uid).collect();
        let mut unique = uids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), uids.len(), "the copies are new layers and groups: {uids:?}");
        assert_eq!(r["entries"].as_array().map(Vec::len), Some(1), "the pasted group");
        assert!(is_group(&e[r["entries"][0].as_u64().unwrap() as usize]));
        assert_eq!(s.state.graphic_layers.len(), 2, "the pasted layers are selected");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(listing(&s, clip), before);

        // a layer cut from this graphic pastes into another one, at the front
        let other = ClipId(s.execute("graphics.newText", json!({"text": "OTHER"})).unwrap()["clip"].as_u64().unwrap());
        assert_ne!(other, clip);
        s.execute("graphics.cutEntries", json!({"clip": clip.0, "entries": [entry(&s, clip, "THREE")]})).unwrap();
        assert!(!listing(&s, clip).iter().any(|r| r.0 == "THREE"), "cut removes it");
        s.execute("graphics.pasteEntries", json!({"clip": other.0})).unwrap();
        assert_eq!(listing(&s, other), [("THREE".into(), 0), ("OTHER".into(), 0)]);
    }

    /// VixL: Delete on entries selected in the layer list removes them (a group with its members)
    /// from the graphic as one undo step; the clip and the layer clipboard stay.
    #[test]
    fn deleting_entries_removes_them_not_the_clip() {
        let (mut s, clip) = fixture();
        s.execute("graphics.group", json!({"clip": clip.0, "entries": [entry(&s, clip, "ONE"), entry(&s, clip, "TWO")]})).unwrap();
        s.execute("graphics.copyEntries", json!({"clip": clip.0, "entries": [entry(&s, clip, "THREE")]})).unwrap();
        let (before, clipboard) = (listing(&s, clip), s.state.graphic_clipboard.len());
        let undo = s.history.undo.len();
        let r = s.execute("graphics.deleteEntries", json!({"clip": clip.0, "entries": [entry(&s, clip, "Group 01"), entry(&s, clip, "THREE")]})).unwrap();
        assert_eq!(r["deleted"], 4, "the group, its two layers and THREE");
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
        let after = listing(&s, clip);
        assert!(after.len() < before.len() && !after.iter().any(|r| ["Group 01", "ONE", "TWO", "THREE"].contains(&r.0.as_str())), "{after:?}");
        assert!(s.active_sequence().unwrap().find_item(clip).is_some(), "the clip stays");
        assert_eq!(s.state.graphic_clipboard.len(), clipboard, "the clipboard is untouched");
        assert!(s.execute("graphics.deleteEntries", json!({"clip": clip.0, "entries": []})).is_err(), "nothing to delete");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(listing(&s, clip), before);
    }
}
