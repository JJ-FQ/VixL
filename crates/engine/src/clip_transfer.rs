//! VixL: clips that travel between projects.
//!
//! Copied clips live in the session that copied them and name their sources by project item ids,
//! which mean nothing in another project. A [`ClipBundle`] is the copy made portable: the copied
//! clips, transitions, markers and captions, plus every project item they use (media, subclips and
//! their parents, nested sequences and everything in them, graphics, adjustment layers) with the
//! transcripts, source graphics, narrations and LUTs that go with those items.
//!
//! - **Pasting a bundle** into another project (`edit.pasteFrom`) brings in what the project lacks,
//!   then pastes, as one undo step. Media already in the project (the same file) is used as it is;
//!   the rest goes into a bin named after the project it came from. Clips whose source cannot come
//!   along are left out and counted.
//! - **Importing a project file** (`file.import` of a `.fcproj`, [`import_project`]) brings in all of
//!   its items in a bin named after it, its bins kept inside.
//! - A bundle names the session and document it came from ([`Session::origin`]); pasting it back
//!   into that same document is an ordinary paste.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use filmcraft_project::{
    Bin, BinEntry, BinId, Caption, ClipId, EffectInstance, ItemId, ItemKind, Marker, MediaRef, Narration, ParamValue, Project, ProjectItem, ProjectLut,
    Sequence, SourceGraphic, TrackItem, TrackKind, Transcript, Transition,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, bool_p, has_seq};
use crate::{EngineError, Result, Session};

pub const FORMAT: &str = "vixl.clips";
/// The most clips, captions or items a bundle may hold (a hostile bundle stays bounded).
pub const MAX_ENTRIES: usize = 100_000;

/// Copied clips with everything they use, ready for another project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipBundle {
    pub format: String,
    pub version: u32,
    /// The session and document it was copied from ([`Session::origin`]).
    pub origin: (u64, u64),
    /// This copy (a new one for each Copy).
    pub token: u64,
    /// When it was copied (milliseconds since the Unix epoch), to tell the newer of two copies.
    pub copied_at: u64,
    /// The name of the project it came from.
    pub project: String,
    pub clips: Vec<(TrackKind, usize, TrackItem)>,
    #[serde(default)]
    pub markers: Vec<Marker>,
    #[serde(default)]
    pub transitions: Vec<(TrackKind, usize, Transition)>,
    #[serde(default)]
    pub captions: Vec<(usize, Caption)>,
    /// The project items the clips use, and the items those use.
    #[serde(default)]
    pub items: Vec<ProjectItem>,
    #[serde(default)]
    pub transcripts: Vec<(ItemId, Arc<Transcript>)>,
    #[serde(default)]
    pub source_graphics: Vec<(ItemId, SourceGraphic)>,
    #[serde(default)]
    pub narrations: Vec<(ItemId, Narration)>,
    #[serde(default)]
    pub luts: Vec<ProjectLut>,
}

impl ClipBundle {
    /// The names the copied clips are listed by (what Copy puts on the system clipboard as text).
    pub fn text(&self) -> String {
        let names: Vec<&str> = self.clips.iter().map(|(_, _, c)| c.name.as_str()).chain(self.captions.iter().map(|(_, c)| c.text.as_str())).collect();
        let text = names.join("\n");
        if text.trim().is_empty() { format!("{} clips", names.len()) } else { text }
    }

    fn check(&self) -> std::result::Result<(), String> {
        if self.format != FORMAT || self.version > 1 {
            return Err("not clips this version of VixL can paste".into());
        }
        if [self.clips.len(), self.captions.len(), self.items.len(), self.markers.len(), self.transitions.len()].iter().any(|n| *n > MAX_ENTRIES) {
            return Err("too many clips or items to paste".into());
        }
        if self.items.iter().any(|i| i.id.0 >= Project::MAX_NEXT_ID) {
            return Err("the copied items are damaged".into());
        }
        Ok(())
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A number no other copy or session is likely to have.
pub(crate) fn fresh_token() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(now_ms());
    h.write_u32(std::process::id());
    h.write_u64(COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    h.finish()
}

/// Every item `start` uses, and the items those use (subclip parents, what nested sequences hold,
/// multi-camera angles, merged clip parts), that exist in `p`.
fn closure(p: &Project, start: impl IntoIterator<Item = ItemId>) -> BTreeSet<ItemId> {
    let mut seen = BTreeSet::new();
    let mut todo: Vec<ItemId> = start.into_iter().collect();
    while let Some(id) = todo.pop() {
        let Some(it) = p.item(id) else { continue };
        if !seen.insert(id) {
            continue;
        }
        match &it.kind {
            ItemKind::Subclip { parent, .. } => todo.push(*parent),
            ItemKind::Sequence(q) => {
                todo.extend(q.all_tracks().flat_map(|t| t.items.iter().map(|i| i.item)));
                todo.extend(q.multicam.iter().flat_map(|m| m.cameras.iter().filter_map(|c| c.source)));
                if let Some(m) = &q.merged {
                    todo.extend(m.video.iter().chain(&m.audio).copied());
                }
            }
            _ => {}
        }
    }
    seen
}

/// The LUT library ids (`lib:<id>`) a value mentions.
fn lut_refs(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => {
            if let Some(id) = s.strip_prefix("lib:") {
                out.insert(id.to_string());
            }
        }
        Value::Array(a) => a.iter().for_each(|x| lut_refs(x, out)),
        Value::Object(m) => m.values().for_each(|x| lut_refs(x, out)),
        _ => {}
    }
}

/// The session's clipboard as a bundle (None when it holds nothing).
pub fn bundle(s: &Session) -> Option<ClipBundle> {
    let st = &s.state;
    if st.clipboard.is_empty() && st.caption_clipboard.is_empty() {
        return None;
    }
    let p = &s.project;
    let used = closure(p, st.clipboard.iter().map(|c| c.2.item));
    let items: Vec<ProjectItem> = used.iter().filter_map(|i| p.item(*i).cloned()).collect();
    let mut luts = BTreeSet::new();
    lut_refs(&serde_json::to_value(&st.clipboard).unwrap_or_default(), &mut luts);
    lut_refs(&serde_json::to_value(&items).unwrap_or_default(), &mut luts);
    Some(ClipBundle {
        format: FORMAT.into(),
        version: 1,
        origin: s.origin(),
        token: fresh_token(),
        copied_at: now_ms(),
        project: p.name.clone(),
        clips: st.clipboard.clone(),
        markers: st.clipboard_markers.clone(),
        transitions: st.clipboard_transitions.clone(),
        captions: st.caption_clipboard.clone(),
        transcripts: used.iter().filter_map(|i| p.transcripts.get(i).map(|t| (*i, t.clone()))).collect(),
        source_graphics: used.iter().filter_map(|i| p.source_graphics.get(i).map(|g| (*i, g.clone()))).collect(),
        narrations: used.iter().filter_map(|i| p.narrations.get(i).map(|n| (*i, n.clone()))).collect(),
        luts: p.luts.iter().filter(|l| luts.contains(&l.id)).cloned().collect(),
        items,
    })
}

/// Whether pasting `b` into the session needs its items brought in first: it comes from another
/// document, and is not what the session's clipboard already holds (from an earlier paste of it
/// whose items are still in the project).
pub fn needs_import(s: &Session, b: &ClipBundle) -> bool {
    if b.origin == s.origin() {
        return false;
    }
    let held = s.state.clipboard_source == Some(b.token) && s.state.clipboard.iter().all(|c| s.project.item(c.2.item).is_some());
    !held
}

/// What came in: old item id → item in this project, old LUT id → LUT id here.
#[derive(Default)]
struct Map {
    items: HashMap<ItemId, ItemId>,
    luts: HashMap<String, String>,
    /// Items added (not matched to ones already here).
    added: Vec<ItemId>,
}

impl Map {
    fn lut_params(&self, effects: &mut [EffectInstance]) {
        if self.luts.is_empty() {
            return;
        }
        for e in effects {
            for prm in e.params.values_mut() {
                for v in std::iter::once(&mut prm.value).chain(prm.keyframes.iter_mut().map(|k| &mut k.value)) {
                    if let ParamValue::Text(t) = v
                        && let Some(id) = t.strip_prefix("lib:")
                        && let Some(new) = self.luts.get(id)
                    {
                        *t = format!("lib:{new}");
                    }
                }
            }
        }
    }

    /// A clip with its source and LUTs renamed to this project's, or None when its source did not
    /// come along.
    fn clip(&self, it: &TrackItem) -> Option<TrackItem> {
        let item = *self.items.get(&it.item)?;
        let mut c = it.clone();
        c.item = item;
        self.lut_params(&mut c.effects);
        Some(c)
    }

    fn sequence(&self, q: &mut Sequence) {
        for t in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()) {
            let gone: BTreeSet<ClipId> = t.items.iter().filter(|i| !self.items.contains_key(&i.item)).map(|i| i.id).collect();
            t.items.retain(|i| !gone.contains(&i.id));
            t.transitions.retain(|x| !x.from.is_some_and(|c| gone.contains(&c)) && !x.to.is_some_and(|c| gone.contains(&c)));
            for i in &mut t.items {
                i.item = self.items[&i.item];
                self.lut_params(&mut i.effects);
            }
        }
        if let Some(m) = q.multicam.as_mut() {
            for c in &mut m.cameras {
                c.source = c.source.and_then(|s| self.items.get(&s).copied());
            }
        }
        if let Some(m) = q.merged.as_mut() {
            m.video = m.video.and_then(|v| self.items.get(&v).copied());
            m.audio = m.audio.iter().filter_map(|a| self.items.get(a).copied()).collect();
        }
    }
}

/// What a project receives: items and what goes with them.
struct Incoming<'a> {
    items: Vec<&'a ProjectItem>,
    transcripts: Vec<(ItemId, &'a Arc<Transcript>)>,
    source_graphics: Vec<(ItemId, &'a SourceGraphic)>,
    narrations: Vec<(ItemId, &'a Narration)>,
    luts: &'a [ProjectLut],
}

/// The highest id the incoming items use, of any kind (sequences carry track and clip ids).
fn incoming_max_id(items: &[&ProjectItem]) -> u64 {
    let mut probe = Project::new("probe");
    for it in items {
        probe.items.insert(it.id, (*it).clone());
    }
    probe.max_id()
}

/// Bring `inc` into `p`. Items land in the bin `bin` picks for each (the source item id → the bin
/// to put it in); graphics stay out of bins, as their own items do.
fn import(p: &mut Project, inc: &Incoming<'_>, bin: &dyn Fn(ItemId) -> Option<BinId>) -> Map {
    let mut m = Map::default();
    // ids are never reused: start past everything the incoming items carry
    p.next_id = p.next_id.max(incoming_max_id(&inc.items).saturating_add(1)).min(Project::MAX_NEXT_ID);
    for l in inc.luts {
        if let Some(same) = p.luts.iter().find(|x| x.text == l.text) {
            m.luts.insert(l.id.clone(), same.id.clone());
        } else if p.luts.iter().any(|x| x.id == l.id) {
            let id = format!("lut{}", p.alloc_id());
            m.luts.insert(l.id.clone(), id.clone());
            p.luts.push(ProjectLut { id, ..l.clone() });
        } else {
            p.luts.push(l.clone());
        }
    }
    let incoming: HashMap<ItemId, &ProjectItem> = inc.items.iter().map(|i| (i.id, *i)).collect();
    // what each incoming item becomes: one already here, or a new id
    for it in &inc.items {
        let existing = match &it.kind {
            ItemKind::Media(mc) => match &mc.media {
                MediaRef::File { path } => {
                    p.items.values().find(|x| x.as_media().is_some_and(|y| matches!(&y.media, MediaRef::File { path: q } if q == path))).map(|x| x.id)
                }
                // the same generator (bars, a matte, demo footage) under the same name
                MediaRef::Generator(_) => p.items.values().find(|x| x.name == it.name && x.as_media().is_some_and(|y| y.media == mc.media)).map(|x| x.id),
            },
            ItemKind::Graphic { width, height, rate } if !inc.source_graphics.iter().any(|(id, _)| *id == it.id) => {
                Some(crate::graphics::graphic_source(p, *width, *height, *rate))
            }
            _ => None,
        };
        let id = existing.unwrap_or_else(|| {
            let id = ItemId(p.alloc_id());
            m.added.push(id);
            id
        });
        m.items.insert(it.id, id);
    }
    // a subclip whose parent did not come along cannot come either (nor anything using it)
    loop {
        let orphans: Vec<ItemId> = inc
            .items
            .iter()
            .filter(|it| m.added.contains(&m.items.get(&it.id).copied().unwrap_or(ItemId(0))))
            .filter(|it| matches!(it.kind, ItemKind::Subclip { parent, .. } if !m.items.contains_key(&parent)))
            .map(|it| it.id)
            .collect();
        if orphans.is_empty() {
            break;
        }
        for o in orphans {
            if let Some(new) = m.items.remove(&o) {
                m.added.retain(|a| *a != new);
            }
        }
    }
    for (old, new) in m.items.clone() {
        if !m.added.contains(&new) {
            continue;
        }
        let Some(src) = incoming.get(&old) else { continue };
        let mut it = (*src).clone();
        it.id = new;
        it.created = new.0;
        match &mut it.kind {
            ItemKind::Subclip { parent, .. } => *parent = m.items[parent],
            ItemKind::Sequence(q) => m.sequence(Arc::make_mut(q)),
            _ => {}
        }
        let graphic = matches!(it.kind, ItemKind::Graphic { .. });
        p.items.insert(new, it);
        let target = if graphic { None } else { bin(old) };
        match target.and_then(|b| p.root.find_bin_mut(b)) {
            Some(b) => b.children.push(BinEntry::Item(new)),
            None => p.root.children.push(BinEntry::Item(new)),
        }
    }
    for (old, t) in &inc.transcripts {
        if let Some(new) = m.items.get(old) {
            p.transcripts.entry(*new).or_insert_with(|| (*t).clone());
        }
    }
    for (old, g) in &inc.source_graphics {
        if let Some(new) = m.items.get(old).filter(|n| m.added.contains(n)) {
            let mut g = (*g).clone();
            m.lut_params(&mut g.layers);
            p.source_graphics.insert(*new, g);
        }
    }
    for (old, n) in &inc.narrations {
        if let Some(new) = m.items.get(old).filter(|n| m.added.contains(n)) {
            p.narrations.insert(*new, (*n).clone());
        }
    }
    p.next_id = p.next_id.max(p.max_id().saturating_add(1)).min(Project::MAX_NEXT_ID);
    m
}

/// The bin named `name` at the top of the project, made when missing.
fn top_bin(p: &mut Project, name: &str) -> BinId {
    let found = p.root.children.iter().find_map(|c| match c {
        BinEntry::Bin(b) if b.name == name => Some(b.id),
        _ => None,
    });
    found.unwrap_or_else(|| p.add_bin(name, None))
}

/// `edit.pasteFrom {"bundle", "insert"?}`: paste copied clips from another project (or window).
fn paste_from(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "edit.pasteFrom";
    let b: ClipBundle =
        serde_json::from_value(p.get("bundle").cloned().ok_or_else(|| bad(CMD, "need `bundle`"))?).map_err(|e| bad(CMD, format!("not copied clips: {e}")))?;
    b.check().map_err(|e| bad(CMD, e))?;
    let insert = bool_p(p, "insert").unwrap_or(false);
    let n0 = s.history.undo.len();
    let label = if insert { "Paste Insert" } else { "Paste" };
    let mut left_out = 0;
    let mut added = 0;
    if b.origin == s.origin() {
        // copied from this very document: its ids are this project's
        s.state.clipboard = b.clips.clone();
    } else if !b.clips.is_empty() {
        let name = if b.project.trim().is_empty() { "Pasted Clips".to_string() } else { format!("From {}", b.project.trim()) };
        let visible = b.items.iter().any(|i| !matches!(i.kind, ItemKind::Graphic { .. }));
        let (clips, n) = s.edit(label, |pr, _| {
            let target = visible.then(|| top_bin(pr, &name));
            let inc = Incoming {
                items: b.items.iter().collect(),
                transcripts: b.transcripts.iter().map(|(i, t)| (*i, t)).collect(),
                source_graphics: b.source_graphics.iter().map(|(i, g)| (*i, g)).collect(),
                narrations: b.narrations.iter().map(|(i, n)| (*i, n)).collect(),
                luts: &b.luts,
            };
            let m = import(pr, &inc, &|_| target);
            let clips: Vec<(TrackKind, usize, TrackItem)> = b.clips.iter().filter_map(|(k, t, c)| m.clip(c).map(|c| (*k, *t, c))).collect();
            // an empty bin made for nothing goes again
            if m.added.iter().all(|a| pr.item(*a).is_some_and(|i| matches!(i.kind, ItemKind::Graphic { .. })))
                && let Some(t) = target
            {
                pr.root.children.retain(|c| !matches!(c, BinEntry::Bin(x) if x.id == t && x.children.is_empty()));
            }
            Ok((clips, m.added.len()))
        })?;
        left_out = b.clips.len() - clips.len();
        added = n;
        s.state.clipboard = clips;
    } else {
        s.state.clipboard.clear();
    }
    s.state.clipboard_markers = b.markers.clone();
    s.state.caption_clipboard = if b.clips.is_empty() { b.captions.clone() } else { Vec::new() };
    // transitions whose clips were left out are left out with them (paste skips those)
    s.state.clipboard_transitions = b.transitions.clone();
    s.state.clipboard_source = Some(b.token);
    s.state.effect_clipboard = None;
    s.state.keyframe_clipboard = None;
    if s.state.clipboard.is_empty() && s.state.caption_clipboard.is_empty() {
        roll_back(s, n0);
        return Err(EngineError::Other(format!("none of the {} copied clips could come into this project (their media is missing)", b.clips.len())));
    }
    match crate::commands::paste_clipboard(s, insert) {
        Ok(v) => {
            crate::clip_ops::collapse_history(s, n0, label);
            let mut v = if v.is_object() { v } else { json!({}) };
            v["imported"] = json!(added);
            v["leftOut"] = json!(left_out);
            Ok(v)
        }
        Err(e) => {
            roll_back(s, n0);
            Err(e)
        }
    }
}

/// Undo the steps pushed since the history had `n0` (a paste that failed halfway).
fn roll_back(s: &mut Session, n0: usize) {
    while s.history.undo.len() > n0 {
        s.undo();
        s.history.redo.pop();
    }
    s.state.clipboard_source = None;
}

/// `file.import` of a project file: all its items, in a bin named after it with its bins inside.
pub(crate) fn import_project(s: &mut Session, path: &str, bytes: &[u8], bin: Option<BinId>) -> Result<Value> {
    let mut src = filmcraft_format::decode(bytes).map_err(|e| EngineError::Other(e.to_string()))?.project;
    crate::doc_path::absolutize(&mut src, Some(path));
    let name = std::path::Path::new(path).file_stem().map_or_else(|| src.name.clone(), |s| s.to_string_lossy().into_owned());
    let src_items: Vec<&ProjectItem> = src.items.values().collect();
    let count = src_items.len();
    let (sequences, added) = s.edit("Import Project", |p, _| {
        let top = p.add_bin(&name, bin);
        // the project's bins, recreated inside
        let mut bins: BTreeMap<ItemId, BinId> = BTreeMap::new();
        fn walk(p: &mut Project, from: &Bin, into: BinId, bins: &mut BTreeMap<ItemId, BinId>) {
            for c in &from.children {
                match c {
                    BinEntry::Item(i) => {
                        bins.insert(*i, into);
                    }
                    BinEntry::Bin(sub) => {
                        let b = p.add_bin(&sub.name, Some(into));
                        walk(p, sub, b, bins);
                    }
                }
            }
        }
        walk(p, &src.root, top, &mut bins);
        let inc = Incoming {
            items: src_items.clone(),
            transcripts: src.transcripts.iter().map(|(i, t)| (*i, t)).collect(),
            source_graphics: src.source_graphics.iter().map(|(i, g)| (*i, g)).collect(),
            narrations: src.narrations.iter().map(|(i, n)| (*i, n)).collect(),
            luts: &src.luts,
        };
        let m = import(p, &inc, &|old| Some(bins.get(&old).copied().unwrap_or(top)));
        let sequences: Vec<u64> = m.added.iter().filter(|i| p.sequence(**i).is_some()).map(|i| i.0).collect();
        Ok((sequences, m.added.len()))
    })?;
    Ok(json!({"project": name, "items": count, "added": added, "sequences": sequences}))
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "edit.pasteFrom",
        label: "Paste From Another Project",
        menu: &[],
        shortcut: None,
        params: r#"{"bundle":ClipBundle,"insert":bool?}"#,
        enabled: has_seq,
        run: paste_from,
        journal: true,
        named: NamedKeys::NONE,
    }]
}

/// Labels of items a bundle brings, for tests and the status line.
pub fn item_names(b: &ClipBundle) -> Vec<String> {
    b.items.iter().filter(|i| !matches!(i.kind, ItemKind::Graphic { .. })).map(|i| i.name.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_time::Tick;

    /// The demo project with its first video clip (and the sound linked to it) copied.
    fn copied_demo() -> (Session, ClipBundle) {
        let mut a = Session::default();
        a.execute("file.openDemoProject", json!({})).unwrap();
        let clip = a.active_sequence().unwrap().video_tracks[0].items[0].id;
        a.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        a.execute("edit.copy", json!({})).unwrap();
        let b = bundle(&a).expect("a bundle");
        (a, b)
    }

    /// A new project with one empty sequence.
    fn empty_project() -> Session {
        let mut s = Session::default();
        s.execute("file.newProject", json!({"name": "Other"})).unwrap();
        s.execute("file.newSequence", json!({"name": "Main"})).unwrap();
        s
    }

    fn clips(s: &Session) -> Vec<TrackItem> {
        s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.clone()).collect()
    }

    /// Pasted into another project, copied clips bring their sources along into a bin named after
    /// their project, as one undo step; pasting the same copy again brings nothing new, and a later
    /// copy of the same media uses what is already there.
    #[test]
    fn clips_pasted_into_another_project_bring_their_sources() {
        let (_a, b) = copied_demo();
        assert!(!b.items.is_empty());
        let mut s = empty_project();
        assert!(needs_import(&s, &b));
        let before = s.project.items.len();
        let undo = s.history.undo.len();
        let r = s.execute("edit.pasteFrom", json!({"bundle": b})).unwrap();
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
        assert!(r["imported"].as_u64().unwrap() > 0 && r["leftOut"] == 0, "{r}");
        let pasted = clips(&s);
        assert_eq!(pasted.len(), b.clips.len());
        assert!(pasted.iter().all(|c| s.project.item(c.item).is_some()), "every pasted clip has its source here");
        let bin = s.project.root.children.iter().find_map(|c| match c {
            BinEntry::Bin(x) if x.name == format!("From {}", b.project) => Some(x.clone()),
            _ => None,
        });
        assert!(bin.is_some_and(|x| !x.children.is_empty()), "the sources are in a bin named after their project");
        let after = s.project.items.len();
        assert!(after > before);

        // again: the session's clipboard already holds it
        assert!(!needs_import(&s, &b));
        s.execute("edit.paste", json!({})).unwrap();
        assert_eq!(s.project.items.len(), after, "no second copy of the sources");
        // a new copy of the same clips: the same media is used
        let (_a2, b2) = copied_demo();
        s.execute("edit.pasteFrom", json!({"bundle": b2})).unwrap();
        assert_eq!(s.project.items.len(), after, "the same media is not brought in twice");

        // undo takes the paste and what it brought away together
        while s.history.undo.len() > undo {
            s.undo();
        }
        assert_eq!(s.project.items.len(), before);
        assert!(clips(&s).is_empty());
    }

    /// A nested sequence comes along with what it holds; its clips name this project's items.
    #[test]
    fn a_nested_sequence_comes_with_its_clips() {
        let mut a = Session::default();
        a.execute("file.openDemoProject", json!({})).unwrap();
        let first = a.active_sequence().unwrap().video_tracks[0].items[0].id;
        a.execute("timeline.select", json!({"clips": [first.0]})).unwrap();
        a.execute("clip.nest", json!({"name": "Inner"})).unwrap();
        let inner = a.project.items.values().find(|i| i.name == "Inner").map(|i| i.id).unwrap();
        let nest: Vec<u64> = a.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).filter(|c| c.item == inner).map(|c| c.id.0).collect();
        assert!(!nest.is_empty());
        a.execute("timeline.select", json!({"clips": nest})).unwrap();
        a.execute("edit.copy", json!({})).unwrap();
        let b = bundle(&a).unwrap();
        let mut s = empty_project();
        s.execute("edit.pasteFrom", json!({"bundle": b})).unwrap();
        let inner = s
            .project
            .items
            .values()
            .find(|i| i.name == "Inner")
            .and_then(|i| s.project.sequence(i.id).map(|q| (i.id, q.clone())))
            .expect("the nested sequence");
        assert!(clips(&s).iter().any(|c| c.item == inner.0), "the pasted clip plays the nested sequence");
        let held: Vec<ItemId> = inner.1.all_tracks().flat_map(|t| t.items.iter().map(|i| i.item)).collect();
        assert!(!held.is_empty() && held.iter().all(|i| s.project.item(*i).is_some_and(|x| x.as_media().is_some())), "its clips play media of this project");
        assert!(s.project.next_id > s.project.max_id(), "ids stay unique");
    }

    /// A LUT with the id of a different one here comes in under a new id, and the clip uses it.
    #[test]
    fn a_lut_comes_under_its_own_id() {
        let (_a, mut b) = copied_demo();
        let text: Arc<str> = Arc::from("TITLE \"x\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n");
        b.luts = vec![ProjectLut { id: "lut7".into(), name: "Look".into(), source_path: None, format: "cube".into(), text: text.clone() }];
        let mut fx = filmcraft_project::find_effect("lumetri").unwrap().instance();
        fx.params.insert("lut".into(), filmcraft_project::Param::new(ParamValue::Text("lib:lut7".into())));
        b.clips[0].2.effects.push(fx);
        let mut s = empty_project();
        let mut p = (*s.project).clone();
        p.luts.push(ProjectLut { id: "lut7".into(), name: "Other".into(), source_path: None, format: "cube".into(), text: Arc::from("different") });
        s.project = Arc::new(p);
        s.execute("edit.pasteFrom", json!({"bundle": b})).unwrap();
        let lut = s.project.luts.iter().find(|l| l.text == text).expect("the LUT came in");
        assert_ne!(lut.id, "lut7");
        let used = clips(&s).iter().flat_map(|c| c.effects.iter().filter_map(|e| e.params.get("lut")).map(|p| p.value.clone()).collect::<Vec<_>>()).next();
        assert_eq!(used, Some(ParamValue::Text(format!("lib:{}", lut.id))));
    }

    /// Clips whose sources are missing from the copy are left out; with none left nothing changes.
    #[test]
    fn clips_without_their_sources_are_left_out() {
        let (_a, mut b) = copied_demo();
        let mut s = empty_project();
        let keep = b.items.clone();
        b.items.clear();
        let before = s.project.clone();
        assert!(s.execute("edit.pasteFrom", json!({"bundle": b})).is_err());
        assert!(Arc::ptr_eq(&before, &s.project) || *before == *s.project, "nothing changed");
        // one of two sources missing: the other clip comes
        b.items = keep;
        if b.clips.len() > 1 && b.items.len() > 1 {
            let gone = b.clips[1].2.item;
            b.items.retain(|i| i.id != gone);
            let r = s.execute("edit.pasteFrom", json!({"bundle": b})).unwrap();
            assert!(r["leftOut"].as_u64().unwrap() >= 1);
        }
        // damaged bundles are refused
        let (_a, mut b) = copied_demo();
        b.format = "other".into();
        assert!(s.execute("edit.pasteFrom", json!({"bundle": b})).is_err());
        assert!(s.execute("edit.pasteFrom", json!({"bundle": {"nonsense": 1}})).is_err());
    }

    /// Importing a project file brings its items in, in a bin named after it with its bins inside,
    /// and its sequences play this project's copies of their media.
    #[test]
    fn importing_a_project_file_brings_its_items_in_a_bin() {
        let dir = std::env::temp_dir().join(format!("vixl-import-project-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("Trailer.fcproj").to_string_lossy().to_string();
        let mut a = Session::default();
        a.execute("file.openDemoProject", json!({})).unwrap();
        a.execute("file.saveAs", json!({"path": path})).unwrap();
        let sequences = a.project.sequences().count();
        let mut s = empty_project();
        let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
        let bin = s.project.root.children.iter().find_map(|c| match c {
            BinEntry::Bin(x) if x.name == "Trailer" => Some(x.clone()),
            _ => None,
        });
        assert!(bin.is_some(), "{r}");
        assert_eq!(s.project.sequences().count(), sequences + 1, "its sequences came, beside Main");
        for q in s.project.sequences() {
            if let Some(q) = s.project.sequence(q.id) {
                assert!(q.all_tracks().flat_map(|t| &t.items).all(|c| s.project.item(c.item).is_some()), "every clip's source is here");
            }
        }
        assert!(s.project.next_id > s.project.max_id());
        s.undo();
        assert_eq!(s.project.sequences().count(), 1, "one undo step");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = Tick(0);
    }
}
