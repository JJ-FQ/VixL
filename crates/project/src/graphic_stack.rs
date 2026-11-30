//! VixL: the layer stack of a graphic clip, as the Essential Graphics panel lists it.
//!
//! A graphic clip's stack is its text and shape layers ([`crate::graphic`]), its **groups** and
//! its standard video effects, in the order of the clip's effect list (first = back). Intrinsic
//! effects (Motion, Opacity…) are not part of it.
//!
//! - **Groups** are instances of the hidden effect [`GROUP_LAYER`] with a uid
//!   ([`LayerExtra::uid`](crate::graphic_design::LayerExtra)). Any entry of the stack belongs to
//!   the group whose uid is its [`LayerExtra::group`](crate::graphic_design::LayerExtra) (0, or a
//!   group that does not exist: the top level). Groups nest. The members of a group come right
//!   before it in the list ([`normalize`] restores that), so the group sits in the stack where its
//!   instance is, and hiding a group hides everything in it.
//! - **Effects** apply to what is below them: an effect at the top level to everything behind it
//!   (inside groups or not), an effect in a group to what is behind it in that group only. The
//!   renderer composes each group (and the top level) front to back from its members and applies
//!   its effects to what it has composed so far.
//! - An effect applied to the clip (`effects.apply`, a preset, a project from before groups) is
//!   **not placed** yet: it sits at the front of the top level wherever it is in the list, so it
//!   works on the whole graphic, as it always has, and layers added later are under it too. Moving
//!   it in the stack or into a group places it ([`place_unplaced`]); from then on its place in the
//!   list is its place in the stack.

use crate::effect::{EffectDef, EffectInstance, EffectKind, ParamDef, ParamKind};
use crate::graphic::is_layer;
use crate::keyframe::ParamValue;

pub const GROUP_LAYER: &str = "graphic_group";

/// Deeper nesting than this is treated as the top level (a hostile file cannot recurse forever).
pub const MAX_DEPTH: usize = 32;

/// The definition of a group (appended to the effect registry; not in the Effects panel).
pub(crate) fn group_def() -> EffectDef {
    EffectDef {
        id: GROUP_LAYER,
        name: "Group",
        kind: EffectKind::Video,
        category: &[],
        params: vec![ParamDef {
            id: "name",
            label: "Group Name",
            kind: ParamKind::Text,
            default: ParamValue::Text(String::new()),
            animatable: false,
            group: None,
        }],
        intrinsic: false,
        accelerated: true,
        float32: true,
        yuv: false,
    }
}

pub fn is_group(e: &EffectInstance) -> bool {
    e.effect == GROUP_LAYER
}

/// A layer or a group: a part of a graphic, not an effect on it.
pub fn is_graphic_part(e: &EffectInstance) -> bool {
    is_layer(e) || is_group(e)
}

/// [`is_graphic_part`] by effect id.
pub fn is_graphic_part_id(id: &str) -> bool {
    crate::graphic::is_layer_id(id) || id == GROUP_LAYER
}

/// Whether an effect of a graphic clip is in its stack: a layer, a group or a standard video effect.
pub fn in_stack(e: &EffectInstance) -> bool {
    is_graphic_part(e) || e.def().is_some_and(|d| !d.intrinsic && d.kind == EffectKind::Video)
}

/// The uid of a group (0 for anything else, or a group not given one yet).
pub fn group_uid(e: &EffectInstance) -> u64 {
    if is_group(e) { e.layer.as_ref().map_or(0, |x| x.uid) } else { 0 }
}

/// The group an entry says it belongs to (0 = the top level).
pub fn group_of(e: &EffectInstance) -> u64 {
    e.layer.as_ref().map_or(0, |x| x.group)
}

/// Put an entry in group `uid` (0 = the top level). An effect is placed by it.
pub fn set_group(e: &mut EffectInstance, uid: u64) {
    e.layer.get_or_insert_with(Default::default).group = uid;
}

/// Whether an entry has its own place in the stack: layers and groups always; an effect once it
/// has been moved in the stack (see the module docs).
pub fn is_placed(e: &EffectInstance) -> bool {
    is_graphic_part(e) || e.layer.is_some()
}

/// Place the effects that are not placed yet where they work now: at the front of the top level
/// (after the last entry of the stack), in their order. Returns each old index's new index.
pub fn place_unplaced(effects: &mut Vec<EffectInstance>) -> Vec<usize> {
    let n = effects.len();
    let unplaced: Vec<usize> = (0..n).filter(|i| in_stack(&effects[*i]) && !is_placed(&effects[*i])).collect();
    let mut order: Vec<usize> = (0..n).filter(|i| !unplaced.contains(i)).collect();
    let after = (0..n).filter(|i| in_stack(&effects[*i]) && is_placed(&effects[*i])).max();
    let at = after.and_then(|a| order.iter().position(|i| *i == a)).map_or(order.len(), |p| p + 1);
    order.splice(at..at, unplaced.iter().copied());
    for i in &unplaced {
        effects[*i].layer.get_or_insert_with(Default::default);
    }
    let mut new_index = vec![0; n];
    for (new, old) in order.iter().enumerate() {
        new_index[*old] = new;
    }
    if !unplaced.is_empty() {
        let mut taken: Vec<Option<EffectInstance>> = std::mem::take(effects).into_iter().map(Some).collect();
        *effects = order.iter().filter_map(|o| taken[*o].take()).collect();
    }
    new_index
}

/// The parent of every entry of the list, by effect index: the index of its group's instance, or
/// None at the top level (and for effects outside the stack). A group that does not exist, or a
/// chain of groups that loops or nests deeper than [`MAX_DEPTH`], counts as the top level.
pub fn parents(effects: &[EffectInstance]) -> Vec<Option<usize>> {
    let by_uid: std::collections::HashMap<u64, usize> =
        effects.iter().enumerate().filter(|(_, e)| is_group(e) && group_uid(e) != 0).map(|(i, e)| (group_uid(e), i)).collect();
    let direct: Vec<Option<usize>> =
        effects.iter().enumerate().map(|(i, e)| if in_stack(e) { by_uid.get(&group_of(e)).copied().filter(|g| *g != i) } else { None }).collect();
    // a chain that loops or runs too deep puts its entry at the top level
    (0..effects.len())
        .map(|i| {
            let mut at = direct[i];
            let mut depth = 0;
            while let Some(g) = at {
                depth += 1;
                if depth > MAX_DEPTH || g == i {
                    return None;
                }
                at = direct[g];
            }
            direct[i]
        })
        .collect()
}

/// Whether `ancestor` (an effect index) contains `i`, directly or through nested groups.
pub fn is_inside(parents: &[Option<usize>], i: usize, ancestor: usize) -> bool {
    let mut at = parents.get(i).copied().flatten();
    let mut depth = 0;
    while let Some(g) = at {
        if g == ancestor {
            return true;
        }
        depth += 1;
        if depth > MAX_DEPTH {
            return false;
        }
        at = parents.get(g).copied().flatten();
    }
    false
}

/// Whether a group that contains `i` is hidden.
pub fn hidden_by_group(effects: &[EffectInstance], parents: &[Option<usize>], i: usize) -> bool {
    let mut at = parents.get(i).copied().flatten();
    let mut depth = 0;
    while let Some(g) = at {
        if !effects[g].enabled {
            return true;
        }
        depth += 1;
        if depth > MAX_DEPTH {
            return false;
        }
        at = parents.get(g).copied().flatten();
    }
    false
}

/// The entries directly in the group at index `group` (None = the top level), back to front: in
/// list order, the top level's effects that are not placed yet in front of everything.
pub fn children(effects: &[EffectInstance], parents: &[Option<usize>], group: Option<usize>) -> Vec<usize> {
    let n = effects.len();
    let mut v: Vec<usize> = (0..n).filter(|&i| in_stack(&effects[i]) && parents[i] == group && (group.is_some() || is_placed(&effects[i]))).collect();
    if group.is_none() {
        v.extend((0..n).filter(|&i| in_stack(&effects[i]) && !is_placed(&effects[i])));
    }
    v
}

/// An entry and everything in it (for a group), in list order.
pub fn subtree(effects: &[EffectInstance], parents: &[Option<usize>], i: usize) -> Vec<usize> {
    (0..effects.len()).filter(|&j| j == i || (in_stack(&effects[j]) && is_inside(parents, j, i))).collect()
}

/// One row of the Essential Graphics layer list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackRow {
    /// Index in the clip's effects.
    pub index: usize,
    /// How many groups it is in.
    pub depth: usize,
}

/// The stack front first, each group followed by its members (also front first): the rows of the
/// Essential Graphics layer list. `collapsed(index)` hides a group's members.
pub fn rows(effects: &[EffectInstance], collapsed: &dyn Fn(usize) -> bool) -> Vec<StackRow> {
    fn walk(
        effects: &[EffectInstance],
        parents: &[Option<usize>],
        group: Option<usize>,
        depth: usize,
        collapsed: &dyn Fn(usize) -> bool,
        out: &mut Vec<StackRow>,
    ) {
        for i in children(effects, parents, group).into_iter().rev() {
            out.push(StackRow { index: i, depth });
            if is_group(&effects[i]) && depth < MAX_DEPTH && !collapsed(i) {
                walk(effects, parents, Some(i), depth + 1, collapsed, out);
            }
        }
    }
    let parents = parents(effects);
    let mut out = Vec::new();
    walk(effects, &parents, None, 0, collapsed, &mut out);
    out
}

/// Reorder the stack so each group's members come right before it, keeping the order within each
/// group; entries outside the stack keep their places. Returns the new order as old indices
/// (`order[new] = old`).
pub fn normalize(effects: &mut Vec<EffectInstance>) -> Vec<usize> {
    fn emit(effects: &[EffectInstance], parents: &[Option<usize>], group: Option<usize>, depth: usize, out: &mut Vec<usize>) {
        for i in children(effects, parents, group) {
            if is_group(&effects[i]) && depth < MAX_DEPTH {
                emit(effects, parents, Some(i), depth + 1, out);
            }
            out.push(i);
        }
    }
    let parents = parents(effects);
    let mut stack = Vec::new();
    emit(effects, &parents, None, 0, &mut stack);
    // anything the walk missed (only possible past MAX_DEPTH) stays, in its order
    let seen: std::collections::HashSet<usize> = stack.iter().copied().collect();
    stack.extend((0..effects.len()).filter(|i| in_stack(&effects[*i]) && !seen.contains(i)));
    let slots: Vec<usize> = (0..effects.len()).filter(|i| in_stack(&effects[*i])).collect();
    let mut order: Vec<usize> = (0..effects.len()).collect();
    for (slot, old) in slots.iter().zip(&stack) {
        order[*slot] = *old;
    }
    if order.iter().enumerate().any(|(n, o)| n != *o) {
        let mut taken: Vec<Option<EffectInstance>> = std::mem::take(effects).into_iter().map(Some).collect();
        *effects = order.iter().filter_map(|o| taken[*o].take()).collect();
    }
    order
}

/// A new, empty group named `name` in group `parent` (0 = the top level), with uid `uid`.
pub fn new_group(name: &str, uid: u64, parent: u64) -> EffectInstance {
    let mut e = group_def().instance();
    e.params.insert("name".into(), crate::keyframe::Param::new(ParamValue::Text(name.into())));
    let x = e.layer.get_or_insert_with(Default::default);
    x.uid = uid;
    x.group = parent;
    e
}

/// The display name of a group: its name, else "Group".
pub fn group_name(e: &EffectInstance) -> String {
    match e.param("name").map(|p| &p.value) {
        Some(ParamValue::Text(s)) if !s.trim().is_empty() => s.clone(),
        _ => "Group".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphic::new_text_layer;
    use filmcraft_geom::Vec2;

    fn text(name: &str, group: u64) -> EffectInstance {
        let mut e = new_text_layer(name, Vec2::ZERO, 10.0);
        set_group(&mut e, group);
        e
    }

    fn names(effects: &[EffectInstance], rows: &[StackRow]) -> Vec<(String, usize)> {
        rows.iter()
            .map(|r| {
                let e = &effects[r.index];
                let n = if is_group(e) { group_name(e) } else { crate::graphic::layer_display_name(e, r.index) };
                (n, r.depth)
            })
            .collect()
    }

    /// Members scattered through the list come together right before their group, nested groups
    /// included, and the rows list each group above its members, front first.
    #[test]
    fn groups_gather_their_members_and_list_front_first() {
        let mut fx = vec![text("A", 1), text("B", 0), new_group("Outer", 1, 0), text("C", 2), new_group("Inner", 2, 1), text("D", 1)];
        let order = normalize(&mut fx);
        assert_eq!(order.len(), 6);
        let rows = rows(&fx, &|_| false);
        assert_eq!(
            names(&fx, &rows),
            [("Outer".into(), 0), ("D".into(), 1), ("Inner".into(), 1), ("C".into(), 2), ("A".into(), 1), ("B".into(), 0)],
            "B stays behind the group; inside it D is in front of Inner, which holds C"
        );
        let p = parents(&fx);
        let outer = fx.iter().position(|e| group_name(e) == "Outer" && is_group(e)).unwrap();
        assert_eq!(subtree(&fx, &p, outer).len(), 5, "the group, A, Inner, C and D");
        assert_eq!(rows.len(), 6);
        let collapsed = super::rows(&fx, &|i| i == outer);
        assert_eq!(collapsed.len(), 2, "a collapsed group hides its members");
    }

    /// An effect not placed yet is at the front of the top level wherever it is in the list;
    /// placing it keeps it there, now by its place in the list.
    #[test]
    fn an_effect_not_placed_yet_is_in_front_of_everything() {
        let blur = || crate::effect::find_effect("gaussian_blur").unwrap().instance();
        let mut fx = vec![blur(), text("A", 0), text("B", 0)];
        let front = rows(&fx, &|_| false)[0].index;
        assert_eq!(front, 0, "listed first, shown in front");
        let moved = place_unplaced(&mut fx);
        assert_eq!(moved, [2, 0, 1]);
        assert!(is_placed(&fx[2]) && fx[2].effect == "gaussian_blur");
        assert_eq!(rows(&fx, &|_| false)[0].index, 2, "still in front");
    }

    /// A group that names itself or loops through another is the top level, not a hang.
    #[test]
    fn looping_groups_fall_back_to_the_top_level() {
        let mut a = new_group("A", 1, 2);
        let b = new_group("B", 2, 1);
        let c = text("C", 1);
        set_group(&mut a, 2);
        let mut fx = vec![c, a, b];
        let p = parents(&fx);
        assert!(p.iter().all(Option::is_none), "{p:?}");
        normalize(&mut fx);
        assert_eq!(rows(&fx, &|_| false).len(), 3);
    }
}
