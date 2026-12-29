//! VixL: Premiere Pro projects (`.prproj`), import only.
//!
//! A project is gzip-compressed XML: a flat list of objects that point at each other by
//! `ObjectRef` (a number, another object's `ObjectID`) or `ObjectURef` (a UUID, its `ObjectUID`).
//! Times are in the same ticks as ours (254 016 000 000 a second), so they need no conversion.
//! What this reader knows of the format comes from projects their owners gave us to open
//! (docs/gaps.md G2), not from Premiere itself.
//!
//! Read: sequences (frame size, frame rate, sample rate), their video and audio tracks (locked,
//! muted), clips of media files, nested sequences, graphics and adjustment layers (in and out
//! points, speed, labels, links), transitions on either or both sides of a cut, the common effects
//! (Motion, Opacity, Crop, Transform, Gaussian and Directional Blur, Drop Shadow, Basic 3D, Roughen
//! Edges, Brightness & Contrast, VR Glow, Volume) with their keyframes, and text layers (words,
//! font, alignment, place, scale, shadow). An effect limited by a mask comes in switched off.
//! Everything else is named in the report. Text sizes are estimated (see [`TEXT_SIZE_SCALE`]).

use std::collections::{HashMap, HashSet};
use std::io::Read;

use base64::Engine as _;
use filmcraft_geom::Vec2;
use filmcraft_project::{
    ClipId, EffectInstance, Interpolation, ItemId, ItemKind, Keyframe, Label, Param, ParamKind, ParamValue, Sequence, Track, TrackItem, TrackKind, Transition,
    TransitionAlign, find_effect, graphic,
};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use roxmltree::{Document, Node};

use crate::common::{Builder, MediaSpec, gain_to_db, resolve_path, settings_for, transition_effect};
use crate::{Error, Format, ImportOptions, Imported, Report, Result};

/// The XML inside a project, at most (a hostile file must not inflate without bound).
const MAX_XML_BYTES: u64 = 1 << 30;
/// Elements a project may hold (a real one of an hour has some hundred thousand).
const MAX_NODES: u32 = 40_000_000;
/// Keyframes read for one parameter.
const MAX_KEYS: usize = 100_000;
/// Tracks of one kind a sequence keeps.
const MAX_TRACKS: usize = 128;
/// A text layer's size in its project, times this, is the size in our pixels. Projects we have
/// seen store a size about a quarter of what the title shows; the importer's report says the
/// sizes are estimated.
pub const TEXT_SIZE_SCALE: f64 = 4.0;
/// The `StartKeyframe` time: "the value before any keyframe".
const START_KEY: i64 = -91_445_760_000_000_000;

/// Whether `bytes` are a Premiere project: gzip that inflates to `<PremiereData`, or that XML.
pub(crate) fn sniff(bytes: &[u8]) -> bool {
    let head = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut buf = Vec::new();
        let _ = flate2::read::GzDecoder::new(bytes).take(4096).read_to_end(&mut buf);
        buf
    } else {
        bytes.get(..bytes.len().min(4096)).unwrap_or_default().to_vec()
    };
    String::from_utf8_lossy(&head).contains("<PremiereData")
}

fn inflate(bytes: &[u8]) -> Result<Vec<u8>> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(bytes.to_vec());
    }
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(MAX_XML_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::parse(Format::Prproj, format!("the project does not decompress: {e}")))?;
    if out.len() as u64 > MAX_XML_BYTES {
        return Err(Error::parse(Format::Prproj, "the project is larger than 1 GB uncompressed"));
    }
    Ok(out)
}

/// Import a `.prproj` document.
pub(crate) fn import(bytes: &[u8], opts: &ImportOptions, report: &mut Report) -> Result<Imported> {
    let xml = inflate(bytes)?;
    let text = String::from_utf8_lossy(&xml);
    let parse = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: MAX_NODES, ..Default::default() };
    let doc = Document::parse_with_options(&text, parse).map_err(|e| Error::parse(Format::Prproj, e.to_string()))?;
    let root = doc.root_element();
    if !root.has_tag_name("PremiereData") {
        return Err(Error::parse(Format::Prproj, "not a Premiere project (no PremiereData)"));
    }
    let g = Graph::new(root);
    let name = opts.name.clone().unwrap_or_else(|| "Premiere Project".into());
    let mut r = Reader {
        g: &g,
        b: Builder::new(&name),
        opts,
        report,
        media: HashMap::new(),
        graphics: HashMap::new(),
        adjustments: HashMap::new(),
        seqs: HashMap::new(),
        texts: 0,
    };
    r.read()?;
    Ok(r.b.finish())
}

// ---------------------------------------------------------------------------------------------
// The object graph
// ---------------------------------------------------------------------------------------------

struct Graph<'a, 'i> {
    by_id: HashMap<&'a str, Node<'a, 'i>>,
    by_uid: HashMap<&'a str, Node<'a, 'i>>,
    /// Binary values stored once and referred to by hash elsewhere.
    blobs: HashMap<&'a str, &'a str>,
    root: Node<'a, 'i>,
}

impl<'a, 'i> Graph<'a, 'i> {
    fn new(root: Node<'a, 'i>) -> Self {
        let mut by_id = HashMap::new();
        let mut by_uid = HashMap::new();
        for n in root.children().filter(Node::is_element) {
            if let Some(id) = n.attribute("ObjectID") {
                by_id.insert(id, n);
            }
            if let Some(id) = n.attribute("ObjectUID") {
                by_uid.insert(id, n);
            }
        }
        let mut blobs = HashMap::new();
        for n in root.descendants().filter(|n| n.attribute("BinaryHash").is_some()) {
            if let (Some(h), Some(t)) = (n.attribute("BinaryHash"), n.text())
                && !t.trim().is_empty()
            {
                blobs.insert(h, t);
            }
        }
        Self { by_id, by_uid, blobs, root }
    }

    /// The object a reference element points at (or the element itself when it is no reference).
    fn obj(&self, n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
        if let Some(r) = n.attribute("ObjectRef") {
            return self.by_id.get(r).copied();
        }
        if let Some(r) = n.attribute("ObjectURef") {
            return self.by_uid.get(r).copied();
        }
        Some(n)
    }

    /// The object referred to by the child at `path`.
    fn at(&self, n: Node<'a, 'i>, path: &[&str]) -> Option<Node<'a, 'i>> {
        at(n, path).and_then(|c| self.obj(c))
    }

    /// The base64 text of a binary element, following a hash to where it is stored.
    fn blob(&self, n: Node<'a, 'i>) -> Option<Vec<u8>> {
        let t = n.text().filter(|t| !t.trim().is_empty()).or_else(|| n.attribute("BinaryHash").and_then(|h| self.blobs.get(h).copied()))?;
        let clean: String = t.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD.decode(clean).ok()
    }
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(name))
}

fn children<'a, 'i>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children().filter(move |c| c.has_tag_name(name))
}

fn at<'a, 'i>(n: Node<'a, 'i>, path: &[&str]) -> Option<Node<'a, 'i>> {
    path.iter().try_fold(n, |n, p| child(n, p))
}

fn text<'a>(n: Node<'a, '_>, path: &[&str]) -> Option<&'a str> {
    at(n, path)?.text().map(str::trim)
}

fn tick(n: Node<'_, '_>, path: &[&str]) -> Option<Tick> {
    text(n, path)?.parse::<i64>().ok().map(Tick)
}

fn is_true(n: Node<'_, '_>, path: &[&str]) -> bool {
    text(n, path) == Some("true")
}

/// `0,0,w,h` → `(w, h)`.
fn rect_size(s: &str) -> Option<(u32, u32)> {
    let v: Vec<i64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    match v.as_slice() {
        [x0, y0, x1, y1] if x1 > x0 && y1 > y0 => Some((u32::try_from(x1 - x0).ok()?, u32::try_from(y1 - y0).ok()?)),
        _ => None,
    }
}

/// Ticks per frame → a frame rate (exact: the tick is a whole fraction of a second).
fn rate_of(ticks_per_frame: Option<Tick>) -> Option<FrameRate> {
    let t = ticks_per_frame?.0;
    (t > 0).then(|| FrameRate::new(TICKS_PER_SECOND, t))
}

/// Ticks per sample → samples a second.
fn sample_rate_of(ticks_per_sample: Option<Tick>) -> Option<u32> {
    let t = ticks_per_sample?.0;
    (t > 0).then(|| u32::try_from(TICKS_PER_SECOND / t).ok()).flatten()
}

fn label_of(clip: Node<'_, '_>) -> Option<Label> {
    let name = text(clip, &["Clip", "Node", "Properties", "asl.clip.label.name"]).or_else(|| text(clip, &["Node", "Properties", "asl.clip.label.name"]))?;
    let n: usize = name.rsplit('.').next()?.parse().ok()?;
    Label::ALL.get(n).copied()
}

// ---------------------------------------------------------------------------------------------
// Parameters and keyframes
// ---------------------------------------------------------------------------------------------

/// One stored keyframe: time (media ticks), value as written, interpolation code, and the
/// incoming / outgoing speed (units a second) and influence (0..1).
struct RawKey<'a> {
    t: i64,
    v: &'a str,
    interp: u32,
    in_speed: f64,
    in_infl: f64,
    out_speed: f64,
    out_infl: f64,
}

fn raw_key(s: &str) -> Option<RawKey<'_>> {
    let f: Vec<&str> = s.split(',').collect();
    let num = |i: usize| f.get(i).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
    Some(RawKey {
        t: f.first()?.trim().parse().ok()?,
        v: f.get(1)?.trim(),
        interp: f.get(2).and_then(|v| v.trim().parse().ok()).unwrap_or(0),
        in_speed: num(4).unwrap_or(0.0),
        in_infl: num(5).unwrap_or(1.0 / 3.0).clamp(0.0, 1.0),
        out_speed: num(6).unwrap_or(0.0),
        out_infl: num(7).unwrap_or(1.0 / 3.0).clamp(0.0, 1.0),
    })
}

fn as_f(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}
fn as_b(s: &str) -> Option<bool> {
    match s {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}
fn as_p(s: &str) -> Option<(f64, f64)> {
    let (x, y) = s.split_once(':')?;
    Some((as_f(x)?, as_f(y)?))
}
/// A colour: 16 bits each of alpha, red, green and blue, the top 8 of each used.
fn as_c(s: &str) -> Option<[f32; 4]> {
    let v: u64 = s.parse().ok()?;
    let ch = |shift: u32| f32::from(((v >> shift) & 0xffff) as u16 >> 8) / 255.0;
    Some([ch(32), ch(16), ch(0), ch(48)])
}

/// A clip's keyframes are in its media's time, in the project as in ours. Media without a time of
/// its own (a graphic, an adjustment layer, a still) counts from an hour in there and from 0 here:
/// `origin` is the time there that is 0 here.
#[derive(Clone, Copy)]
struct Clock {
    origin: Tick,
}

impl Clock {
    fn media_time(self, stored: i64) -> Tick {
        Tick(stored.saturating_sub(self.origin.0))
    }
}

/// A parameter of a component, by its stable id.
fn param<'a, 'i>(g: &Graph<'a, 'i>, comp: Node<'a, 'i>, id: u32) -> Option<Node<'a, 'i>> {
    let params = at(comp, &["Component", "Params"]).or_else(|| at(comp, &["AudioComponent", "Component", "Params"]))?;
    children(params, "Param").filter_map(|p| g.obj(p)).find(|p| text(*p, &["ParameterID"]).and_then(|v| v.parse::<u32>().ok()) == Some(id))
}

/// A parameter of a component, by its (English) name.
fn param_named<'a, 'i>(g: &Graph<'a, 'i>, comp: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    let params = at(comp, &["Component", "Params"]).or_else(|| at(comp, &["AudioComponent", "Component", "Params"]))?;
    children(params, "Param").filter_map(|p| g.obj(p)).find(|p| text(*p, &["Name"]) == Some(name))
}

/// A parameter's value as ours: constant, or keyframed. `map` turns one stored value into ours
/// (`None`: not a value we can use).
fn convert(p: Node<'_, '_>, clock: Clock, map: &dyn Fn(&str) -> Option<ParamValue>, report: &mut Report) -> Option<Param> {
    let start = text(p, &["StartKeyframe"]).and_then(raw_key).and_then(|k| map(k.v));
    let animated = text(p, &["IsTimeVarying"]) != Some("false");
    let keys: Vec<RawKey<'_>> = match text(p, &["Keyframes"]) {
        Some(k) if animated => k.split(';').filter(|s| !s.trim().is_empty()).take(MAX_KEYS).filter_map(raw_key).filter(|k| k.t != START_KEY).collect(),
        _ => Vec::new(),
    };
    let mut out: Vec<(Keyframe, f64, f64)> = Vec::new();
    for k in &keys {
        let Some(v) = map(k.v) else { continue };
        let interp = match k.interp {
            0 => Interpolation::Linear,
            1 => Interpolation::Hold,
            4 => Interpolation::ContinuousBezier,
            5 => Interpolation::Bezier,
            7 => Interpolation::AutoBezier,
            other => {
                report.info(format!("keyframe interpolation {other} was read as Bezier"));
                Interpolation::Bezier
            }
        };
        let mut kf = Keyframe::new(clock.media_time(k.t), v);
        kf.interp = interp;
        kf.in_influence = k.in_infl.max(0.01);
        kf.out_influence = k.out_infl.max(0.01);
        out.push((kf, k.in_speed, k.out_speed));
    }
    out.sort_by_key(|(k, _, _)| k.time);
    out.dedup_by_key(|(k, _, _)| k.time);
    // A Bezier handle's height from its speed: speed × handle length (influence × segment), as a
    // fraction of the change across the segment. Speed 0 is the flat handle we draw anyway.
    for i in 0..out.len().saturating_sub(1) {
        let (a, b) = (&out[i], &out[i + 1]);
        let (Some(va), Some(vb)) = (a.0.value.as_f64(), b.0.value.as_f64()) else { continue };
        let dv = vb - va;
        let secs = (b.0.time - a.0.time).0 as f64 / TICKS_PER_SECOND as f64;
        if dv.abs() < 1e-9 || secs <= 0.0 || !matches!(a.0.interp, Interpolation::Bezier | Interpolation::ContinuousBezier) {
            continue;
        }
        let rise = |speed: f64, infl: f64| (speed * infl * secs / dv).clamp(-filmcraft_project::keyframe::MAX_RISE, filmcraft_project::keyframe::MAX_RISE);
        let (out_speed, out_infl, in_speed, in_infl) = (a.2, a.0.out_influence, b.1, b.0.in_influence);
        if out_speed != 0.0 {
            out[i].0.out_rise = Some(rise(out_speed, out_infl));
        }
        if in_speed != 0.0 {
            out[i + 1].0.in_rise = Some(rise(in_speed, in_infl));
        }
    }
    let keyframes: Vec<Keyframe> = out.into_iter().map(|(k, _, _)| k).collect();
    let value = start.or_else(|| keyframes.first().map(|k| k.value.clone()))?;
    Some(Param { value, keyframes, loose: None })
}

fn set(e: &mut EffectInstance, id: &str, p: Option<Param>) {
    if let Some(p) = p {
        e.params.insert(id.to_string(), p);
    }
}

fn instance(id: &str) -> Option<EffectInstance> {
    find_effect(id).map(filmcraft_project::EffectDef::instance)
}

// ---------------------------------------------------------------------------------------------
// The reader
// ---------------------------------------------------------------------------------------------

/// What a clip's effects are placed in: the sequence's frame, the clip's own picture, and when
/// its keyframes are.
#[derive(Clone, Copy)]
struct Space {
    frame: (f64, f64),
    source: (f64, f64),
    clock: Clock,
}

struct SeqInfo {
    id: ItemId,
    size: (u32, u32),
    rate: FrameRate,
}

struct Reader<'g, 'a, 'i, 'r> {
    g: &'g Graph<'a, 'i>,
    b: Builder,
    opts: &'r ImportOptions,
    report: &'r mut Report,
    /// Media objects (by their id) → our items, and the size of their pictures.
    media: HashMap<String, (ItemId, Option<(u32, u32)>)>,
    graphics: HashMap<(u32, u32, FrameRate), ItemId>,
    adjustments: HashMap<String, ItemId>,
    seqs: HashMap<String, SeqInfo>,
    /// Text layers read.
    texts: usize,
}

/// A clip being read, before its transitions and links are known.
struct ReadClip {
    item: TrackItem,
    /// The project's object id of the track item (links refer to it).
    object: String,
}

impl<'a, 'i> Reader<'_, 'a, 'i, '_> {
    fn read(&mut self) -> Result<()> {
        let sequences: Vec<Node<'a, 'i>> = children(self.g.root, "Sequence").filter(|s| s.attribute("ObjectUID").is_some()).collect();
        if sequences.is_empty() {
            return Err(Error::Empty);
        }
        // every sequence first, so a nested one has its item before a clip refers to it
        for s in &sequences {
            let uid = s.attribute("ObjectUID").unwrap_or_default().to_string();
            let name = text(*s, &["Name"]).unwrap_or("Sequence").to_string();
            let (size, rate, sample_rate) = self.sequence_format(*s);
            let mut settings = settings_for(rate, size.0, size.1, false);
            if let Some(sr) = sample_rate {
                settings.sample_rate = sr;
            }
            let id = self.b.reserve_sequence(&name, settings, None);
            self.seqs.insert(uid, SeqInfo { id, size, rate });
        }
        let nests = self.nesting(&sequences);
        let nested: HashSet<&str> = nests.values().flatten().map(String::as_str).collect();
        for s in &sequences {
            let uid = s.attribute("ObjectUID").unwrap_or_default();
            if !nested.contains(uid)
                && let Some(info) = self.seqs.get(uid)
            {
                self.b.top.push(info.id);
            }
        }
        // A sequence nested in itself, at any depth, would never finish drawing: the clips that
        // close the loop are left out (walking down from the sequences nothing nests).
        let uids: Vec<&str> = sequences.iter().filter_map(|s| s.attribute("ObjectUID")).collect();
        let order: Vec<&str> = uids.iter().filter(|u| !nested.contains(*u)).chain(uids.iter().filter(|u| nested.contains(*u))).copied().collect();
        let cyclic = cyclic_edges(&order, &nests);
        for s in &sequences {
            self.sequence(*s, &cyclic);
        }
        if self.b.top.is_empty() {
            // every sequence is in another (a loop): list them all
            let ids: Vec<ItemId> = sequences.iter().filter_map(|s| s.attribute("ObjectUID")).filter_map(|u| self.seqs.get(u)).map(|i| i.id).collect();
            self.b.top = ids;
        }
        if self.texts > 0 {
            self.report.info(format!("{} text layer(s): their sizes are estimated from the project; check one against the original", self.texts));
        }
        Ok(())
    }

    fn sequence_format(&self, s: Node<'a, 'i>) -> ((u32, u32), FrameRate, Option<u32>) {
        let mut size = (1920, 1080);
        let mut rate = FrameRate::default();
        let mut sample_rate = None;
        for group in self.track_groups(s) {
            if group.has_tag_name("VideoTrackGroup") {
                if let Some(sz) = text(group, &["FrameRect"]).and_then(rect_size) {
                    size = sz;
                }
                if let Some(r) = rate_of(tick(group, &["TrackGroup", "FrameRate"])) {
                    rate = r;
                }
            } else if group.has_tag_name("AudioTrackGroup") {
                sample_rate = sample_rate_of(tick(group, &["TrackGroup", "FrameRate"]));
            }
        }
        (size, rate, sample_rate)
    }

    fn track_groups(&self, s: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
        at(s, &["TrackGroups"]).map(|tg| children(tg, "TrackGroup").filter_map(|t| self.g.at(t, &["Second"])).collect()).unwrap_or_default()
    }

    fn tracks(&self, group: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
        at(group, &["TrackGroup", "Tracks"]).map(|t| children(t, "Track").filter_map(|t| self.g.obj(t)).collect()).unwrap_or_default()
    }

    fn items(&self, track: Node<'a, 'i>, list: &str) -> Vec<Node<'a, 'i>> {
        at(track, &["ClipTrack", list, "TrackItems"]).map(|t| children(t, "TrackItem").filter_map(|t| self.g.obj(t)).collect()).unwrap_or_default()
    }

    /// For each sequence (uid), the sequences its clips nest.
    fn nesting(&self, sequences: &[Node<'a, 'i>]) -> HashMap<String, Vec<String>> {
        let mut out = HashMap::new();
        for s in sequences {
            let uid = s.attribute("ObjectUID").unwrap_or_default().to_string();
            let mut nested = Vec::new();
            for group in self.track_groups(*s) {
                for track in self.tracks(group) {
                    for item in self.items(track, "ClipItems") {
                        if let Some(n) = self.source_of(item).and_then(|(src, _)| self.nested_uid(src)) {
                            nested.push(n);
                        }
                    }
                }
            }
            out.insert(uid, nested);
        }
        out
    }

    /// A track item's source object, and its clip (in and out points).
    fn source_of(&self, item: Node<'a, 'i>) -> Option<(Node<'a, 'i>, Node<'a, 'i>)> {
        let sub = self.g.at(item, &["ClipTrackItem", "SubClip"])?;
        let clip = self.g.at(sub, &["Clip"])?;
        let src = self.g.at(clip, &["Clip", "Source"])?;
        Some((src, clip))
    }

    fn nested_uid(&self, src: Node<'a, 'i>) -> Option<String> {
        if !(src.has_tag_name("VideoSequenceSource") || src.has_tag_name("AudioSequenceSource")) {
            return None;
        }
        let seq = self.g.at(src, &["SequenceSource", "Sequence"])?;
        seq.attribute("ObjectUID").map(str::to_string)
    }

    fn sequence(&mut self, s: Node<'a, 'i>, cyclic: &HashSet<(String, String)>) {
        let uid = s.attribute("ObjectUID").unwrap_or_default().to_string();
        let Some(info) = self.seqs.get(&uid) else { return };
        let (id, size, rate) = (info.id, info.size, info.rate);
        let Some(mut seq) = self.b.p.sequence(id).cloned() else { return };
        let mut placed: HashMap<String, (TrackKind, usize, ClipId)> = HashMap::new();
        for group in self.track_groups(s) {
            let kind = if group.has_tag_name("VideoTrackGroup") {
                TrackKind::Video
            } else if group.has_tag_name("AudioTrackGroup") {
                TrackKind::Audio
            } else {
                continue;
            };
            let tracks = self.tracks(group);
            if tracks.len() > MAX_TRACKS {
                self.report.warn(format!("only the first {MAX_TRACKS} tracks of a kind were read"));
            }
            for (ti, tnode) in tracks.into_iter().take(MAX_TRACKS).enumerate() {
                let mut track = self.b.track(kind, ti);
                if let Some(n) = text(tnode, &["ClipTrack", "Track", "Name"]).filter(|n| !n.is_empty()) {
                    track.name = n.to_string();
                }
                track.locked = is_true(tnode, &["ClipTrack", "Track", "IsLocked"]);
                track.enabled = !is_true(tnode, &["ClipTrack", "Track", "IsMuted"]);
                let mut clips = Vec::new();
                for item in self.items(tnode, "ClipItems") {
                    if let Some((src, _)) = self.source_of(item)
                        && let Some(n) = self.nested_uid(src)
                        && cyclic.contains(&(uid.clone(), n))
                    {
                        self.report.warn("a sequence nested in itself was left out where it closes the loop");
                        continue;
                    }
                    if let Some(c) = self.clip(
                        item,
                        kind,
                        Space { frame: (f64::from(size.0), f64::from(size.1)), source: (0.0, 0.0), clock: Clock { origin: Tick::ZERO } },
                        rate,
                    ) {
                        clips.push(c);
                    }
                }
                let transitions = self.transitions(tnode, kind, &clips);
                for c in &clips {
                    placed.insert(c.object.clone(), (kind, ti, c.item.id));
                }
                track.items = clips.into_iter().map(|c| c.item).collect();
                track.transitions = transitions;
                track.sort();
                push_track(&mut seq, kind, track);
            }
        }
        self.links(s, &mut seq, &placed);
        self.b.put_sequence(id, seq);
    }

    /// Video and audio clips that move together.
    fn links(&mut self, s: Node<'a, 'i>, seq: &mut Sequence, placed: &HashMap<String, (TrackKind, usize, ClipId)>) {
        let Some(links) = at(s, &["PersistentGroupContainer", "LinkContainer", "Links"]) else { return };
        for l in children(links, "Link").filter_map(|l| self.g.obj(l)) {
            let Some(items) = at(l, &["TrackItemGroup", "TrackItems"]).or_else(|| at(l, &["TrackItems"])) else { continue };
            let members: Vec<ClipId> =
                children(items, "TrackItem").filter_map(|t| t.attribute("ObjectRef")).filter_map(|r| placed.get(r)).map(|(_, _, c)| *c).collect();
            if members.len() < 2 {
                continue;
            }
            let link = self.b.link_id();
            for t in seq.all_tracks_mut() {
                for it in &mut t.items {
                    if members.contains(&it.id) {
                        it.link = Some(link);
                    }
                }
            }
        }
    }

    fn transitions(&mut self, track: Node<'a, 'i>, kind: TrackKind, clips: &[ReadClip]) -> Vec<Transition> {
        // which clip each transition object belongs to, from the clips' own references
        let mut sides: HashMap<String, (Option<ClipId>, Option<ClipId>)> = HashMap::new();
        for item in self.items(track, "ClipItems") {
            let Some(id) = item.attribute("ObjectID") else { continue };
            let Some(c) = clips.iter().find(|c| c.object == id) else { continue };
            if let Some(h) = at(item, &["ClipTrackItem", "HeadTransition"]).and_then(|n| n.attribute("ObjectRef")) {
                sides.entry(h.to_string()).or_default().1 = Some(c.item.id);
            }
            if let Some(t) = at(item, &["ClipTrackItem", "TailTransition"]).and_then(|n| n.attribute("ObjectRef")) {
                sides.entry(t.to_string()).or_default().0 = Some(c.item.id);
            }
        }
        let mut out = Vec::new();
        for t in self.items(track, "TransitionItems") {
            let Some(tt) = child(t, "TransitionTrackItem") else { continue };
            let (Some(start), Some(end)) = (tick(tt, &["TrackItem", "Start"]), tick(tt, &["TrackItem", "End"])) else { continue };
            if end <= start {
                continue;
            }
            let (from, to) = t.attribute("ObjectID").and_then(|id| sides.get(id)).copied().unwrap_or_default();
            if from.is_none() && to.is_none() {
                continue;
            }
            let display = text(tt, &["DisplayName"]).unwrap_or_default();
            let matched = text(tt, &["MatchName"]).unwrap_or_default();
            let audio = kind == TrackKind::Audio;
            let effect = match matched {
                "AE.ADBE Cross Dissolve New" => instance("cross_dissolve"),
                "Constant Power" => instance("constant_power"),
                "Constant Gain" => instance("constant_gain"),
                "Exponential Fade" => instance("exponential_fade"),
                _ => None,
            }
            .unwrap_or_else(|| transition_effect(display, audio, self.report));
            if audio && display != matched && !display.is_empty() {
                self.report.info(format!("audio fade \"{display}\" kept its length; its custom curve became {matched}"));
            }
            let duration = end - start;
            let offset = tick(tt, &["Alignment"]).unwrap_or(Tick::ZERO);
            let align = if offset.0 <= 0 {
                TransitionAlign::StartAtCut
            } else if offset >= duration {
                TransitionAlign::EndAtCut
            } else {
                TransitionAlign::CenterAtCut
            };
            let id = filmcraft_project::TransitionId(self.b.alloc());
            out.push(Transition { id, effect, start, duration, from, to, align, reverse: is_true(t, &["Reverse"]) });
        }
        out
    }

    /// One clip of a track: its source, times, label and effects.
    fn clip(&mut self, item: Node<'a, 'i>, kind: TrackKind, mut space: Space, seq_rate: FrameRate) -> Option<ReadClip> {
        let object = item.attribute("ObjectID")?.to_string();
        let start = tick(item, &["ClipTrackItem", "TrackItem", "Start"])?;
        let end = tick(item, &["ClipTrackItem", "TrackItem", "End"])?;
        if end <= start {
            return None;
        }
        let sub = self.g.at(item, &["ClipTrackItem", "SubClip"])?;
        let (src, clip) = self.source_of(item)?;
        let master = self.g.at(sub, &["MasterClip"]);
        let in_point = tick(clip, &["Clip", "InPoint"]).unwrap_or(Tick::ZERO);
        let duration = end - start;
        // The out point is not a reliable measure of speed (it is snapped to the media's frames
        // and to its end), so a clip plays at its stored speed, or at normal speed.
        let mut speed = text(clip, &["Clip", "PlaybackSpeed"]).and_then(as_f).filter(|s| s.abs() > 1e-3 && s.abs() < 1000.0).unwrap_or(1.0);
        if speed != 1.0 {
            self.report.info("clips with a changed speed were read (check them)");
        }
        let mut name = text(sub, &["Name"]).or_else(|| master.and_then(|m| text(m, &["Name"]))).unwrap_or("Clip").to_string();
        let adjustment = is_true(clip, &["AdjustmentLayer"]) || master.is_some_and(|m| is_true(m, &["IsAdjustmentLayer"]));
        let chain = self.g.at(item, &["ClipTrackItem", "ComponentOwner", "Components"]);
        let has_text = chain.is_some_and(|c| self.components(c).iter().any(|c| text(*c, &["MatchName"]) == Some("AE.ADBE Text")));
        let (source_item, source_in, synthetic) = if let Some(n) = self.nested_uid(src) {
            let info = self.seqs.get(&n)?;
            space.source = (f64::from(info.size.0), f64::from(info.size.1));
            (info.id, in_point, false)
        } else {
            let media = self.g.at(src, &["MediaSource", "Media"])?;
            if adjustment && kind == TrackKind::Video {
                let key = master.and_then(|m| m.attribute("ObjectUID")).unwrap_or("adjustment").to_string();
                let size = (space.frame.0 as u32, space.frame.1 as u32);
                let id = match self.adjustments.get(&key) {
                    Some(id) => *id,
                    None => {
                        let dur = tick(src, &["OriginalDuration"]).filter(|d| d.0 > 0).unwrap_or(Tick(TICKS_PER_SECOND * 3600));
                        let kind = ItemKind::AdjustmentLayer { width: size.0, height: size.1, rate: seq_rate, duration: dur };
                        let id = self.b.p.add_item(&name, Label::Lavender, kind, None);
                        self.adjustments.insert(key, id);
                        id
                    }
                };
                space.source = space.frame;
                (id, Tick::ZERO, true)
            } else if self.is_synthetic(media) {
                if kind != TrackKind::Video || !has_text {
                    let title = text(media, &["Title"]).unwrap_or("generated media");
                    self.report.warn(format!("\"{title}\" clips were left out (only text graphics and adjustment layers of Premiere's own media are read)"));
                    return None;
                }
                let size = (space.frame.0 as u32, space.frame.1 as u32);
                let id = *self
                    .graphics
                    .entry((size.0, size.1, seq_rate))
                    .or_insert_with(|| self.b.p.add_item("Graphic", Label::Rose, ItemKind::Graphic { width: size.0, height: size.1, rate: seq_rate }, None));
                space.source = space.frame;
                (id, Tick::ZERO, true)
            } else {
                let (id, pic) = self.media_item(media)?;
                space.source = pic.map_or(space.frame, |(w, h)| (f64::from(w), f64::from(h)));
                let still = self.b.p.item(id).and_then(|i| i.as_media()).is_some_and(|m| m.info.kind == filmcraft_media::MediaKind::Still);
                (id, if still { Tick::ZERO } else { in_point }, still)
            }
        };
        space.clock = Clock { origin: if synthetic { in_point } else { Tick::ZERO } };
        if synthetic {
            speed = 1.0;
        }
        let mut ti = self.b.clip(source_item, kind, &name, start, duration, source_in);
        ti.speed = speed;
        if let Some(l) = label_of(clip) {
            ti.label = l;
        }
        if let Some(chain) = chain {
            match kind {
                TrackKind::Video => self.video_effects(chain, space, &mut ti),
                TrackKind::Audio => self.audio_effects(chain, space.clock, &mut ti),
            }
        }
        if has_text && name == "Graphic" {
            // the timeline shows a title by its words, as Premiere's does
            if let Some(words) = ti.effects.iter().find(|e| e.effect == graphic::TEXT_LAYER).and_then(|e| e.param("text")).and_then(|p| match &p.value {
                ParamValue::Text(t) => Some(t.clone()),
                _ => None,
            }) {
                name = words.lines().next().unwrap_or_default().chars().take(60).collect();
                if !name.is_empty() {
                    ti.name = name;
                }
            }
        }
        for e in &mut ti.effects {
            clamp_to_ranges(e);
        }
        graphic::ensure_layer_uids(&mut ti.effects);
        Some(ReadClip { item: ti, object })
    }

    /// Premiere's own media (graphics, colour mattes, black video): no file behind them.
    fn is_synthetic(&self, media: Node<'a, 'i>) -> bool {
        let path = text(media, &["ActualMediaFilePath"]).or_else(|| text(media, &["FilePath"])).unwrap_or_default();
        path.is_empty() || path.chars().all(|c| c.is_ascii_digit())
    }

    /// Our item for a media file, with the size of its picture.
    fn media_item(&mut self, media: Node<'a, 'i>) -> Option<(ItemId, Option<(u32, u32)>)> {
        let key = media.attribute("ObjectUID").or_else(|| media.attribute("ObjectID")).unwrap_or_default().to_string();
        if let Some(v) = self.media.get(&key) {
            return Some(*v);
        }
        let stored = text(media, &["ActualMediaFilePath"]).filter(|p| !p.is_empty()).or_else(|| text(media, &["FilePath"])).unwrap_or_default();
        let path = if stored.is_empty() {
            resolve_path(text(media, &["RelativePath"]).unwrap_or_default(), self.opts.base_dir.as_deref())
        } else {
            resolve_path(stored, self.opts.base_dir.as_deref())
        };
        if path.is_empty() {
            return None;
        }
        let title = text(media, &["Title"]).map(str::to_string).unwrap_or_else(|| crate::common::file_name(&path).to_string());
        let video = self.g.at(media, &["VideoStream"]);
        let audio = self.g.at(media, &["AudioStream"]);
        let pic = video.and_then(|v| text(v, &["FrameRect"])).and_then(rect_size);
        let still = video.is_some_and(|v| is_true(v, &["IsStill"]));
        let vrate = video.and_then(|v| rate_of(tick(v, &["FrameRate"]))).filter(|r| crate::common::plausible_rate(*r));
        let channels = audio.and_then(|a| text(a, &["AudioChannelLayout"])).map(|l| l.matches("channellabel").count().max(1) as u32);
        let srate = audio.and_then(|a| sample_rate_of(tick(a, &["FrameRate"])));
        let duration = [video.and_then(|v| tick(v, &["Duration"])), audio.and_then(|a| tick(a, &["Duration"]))].into_iter().flatten().filter(|d| d.0 > 0).max();
        let spec = MediaSpec {
            duration: if still { None } else { duration },
            video: pic.map(|(w, h)| (w, h, vrate.unwrap_or_default())),
            audio: channels.map(|c| (srate.unwrap_or(48_000), c)),
            start_tc: None,
            kind: if still {
                Some(filmcraft_media::MediaKind::Still)
            } else if pic.is_none() && channels.is_some() {
                Some(filmcraft_media::MediaKind::AudioOnly)
            } else {
                None
            },
        };
        let id = self.b.file_media(&path, &title, &path, &spec, None);
        self.media.insert(key, (id, pic));
        Some((id, pic))
    }

    fn components(&self, chain: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
        at(chain, &["ComponentChain", "Components"]).map(|c| children(c, "Component").filter_map(|c| self.g.obj(c)).collect()).unwrap_or_default()
    }

    fn video_effects(&mut self, chain: Node<'a, 'i>, space: Space, ti: &mut TrackItem) {
        let mut layers = Vec::new();
        let mut effects = Vec::new();
        let mut crop_zoom_fills = false;
        for c in self.components(chain) {
            let matched = text(c, &["MatchName"]).unwrap_or_default();
            let bypass = is_true(c, &["Component", "Bypass"]);
            let shown = text(c, &["Component", "DisplayName"]).unwrap_or(matched).to_string();
            match matched {
                "AE.ADBE Motion" => self.motion(c, space, ti, bypass),
                "AE.ADBE Opacity" => self.opacity(c, space, ti, bypass),
                "AE.ADBE Text" => {
                    if let Some(mut l) = self.text_layer(c, space) {
                        l.enabled = !bypass;
                        layers.push(l);
                    }
                }
                _ => {
                    let Some(mut e) = self.effect(matched, c, space) else {
                        self.report.warn(format!("effect \"{shown}\" is not converted"));
                        continue;
                    };
                    if e.effect == "crop" && e.param("zoom").and_then(|p| p.value.as_bool()) == Some(true) {
                        crop_zoom_fills = true;
                    }
                    e.enabled = !bypass && !self.masked(c, &shown);
                    effects.push(e);
                }
            }
        }
        // Premiere's Crop with Zoom fills the sequence's frame with the cropped picture, so a
        // smaller picture (1080p media in a 1440p sequence) grows to the frame; ours fills the
        // clip's own picture, so the clip scales to the frame as well.
        if crop_zoom_fills
            && (space.source.0 < space.frame.0 - 0.5 || space.source.1 < space.frame.1 - 0.5)
            && !matches!(self.b.p.item(ti.item).map(|i| &i.kind), Some(ItemKind::Sequence(_)))
        {
            for e in effects.iter_mut().filter(|e| e.effect == "crop" && e.param("zoom").and_then(|p| p.value.as_bool()) == Some(true)) {
                e.params.insert("scale".into(), Param::new(ParamValue::Bool(true)));
            }
            self.report.info("clips with Crop ▸ Zoom smaller than the sequence frame got Crop ▸ Scale, which fits them to the frame");
        }
        // layers first (the back of the graphic), then the effects on the whole graphic
        ti.effects.extend(layers);
        ti.effects.extend(effects);
    }

    /// Whether the effect `c` works only inside a mask. We do not read its path, and over the whole
    /// picture the effect would do something else (a full Crop hides all of the clip), so it comes
    /// switched off.
    fn masked(&mut self, c: Node<'a, 'i>, shown: &str) -> bool {
        let masked = child(c, "SubComponents")
            .is_some_and(|s| children(s, "SubComponent").filter_map(|m| self.g.obj(m)).any(|m| text(m, &["MatchName"]) == Some("AE.ADBE AEMask")));
        if masked {
            self.report.warn(format!("the mask on \"{shown}\" is not converted, so the effect is switched off"));
        }
        masked
    }

    fn motion(&mut self, c: Node<'a, 'i>, space: Space, ti: &mut TrackItem, bypass: bool) {
        let (fw, fh) = space.frame;
        let (sw, sh) = space.source;
        let clock = space.clock;
        let Some(mut m) = ti.effect("motion").cloned() else { return };
        m.enabled = !bypass;
        let r = &mut *self.report;
        let pos = |s: &str| as_p(s).map(|(x, y)| ParamValue::Vec2(Vec2::new(x * fw, y * fh)));
        let anchor = |s: &str| as_p(s).map(|(x, y)| ParamValue::Vec2(Vec2::new(x * sw, y * sh)));
        let float = |s: &str| as_f(s).map(ParamValue::Float);
        let boolean = |s: &str| as_b(s).map(ParamValue::Bool);
        set(&mut m, "position", param(self.g, c, 1).and_then(|p| convert(p, clock, &pos, r)));
        set(&mut m, "scale", param(self.g, c, 2).and_then(|p| convert(p, clock, &float, r)));
        set(&mut m, "scale_width", param(self.g, c, 3).and_then(|p| convert(p, clock, &float, r)));
        set(&mut m, "uniform_scale", param(self.g, c, 4).and_then(|p| convert(p, clock, &boolean, r)));
        set(&mut m, "rotation", param(self.g, c, 5).and_then(|p| convert(p, clock, &float, r)));
        set(&mut m, "anchor", param(self.g, c, 6).and_then(|p| convert(p, clock, &anchor, r)));
        set(&mut m, "anti_flicker", param(self.g, c, 7).and_then(|p| convert(p, clock, &float, r)));
        // Motion's own crop (newer projects): our Crop effect, after the others
        let crop: Vec<Option<Param>> = (8..=11).map(|id| param(self.g, c, id).and_then(|p| convert(p, clock, &float, r))).collect();
        if crop.iter().flatten().any(|p| p.is_animated() || p.value.as_f64().is_some_and(|v| v != 0.0))
            && let Some(mut e) = instance("crop")
        {
            for (id, p) in ["left", "top", "right", "bottom"].into_iter().zip(crop) {
                set(&mut e, id, p);
            }
            ti.effects.push(e);
        }
        if let Some(slot) = ti.effect_mut("motion") {
            *slot = m;
        }
    }

    fn opacity(&mut self, c: Node<'a, 'i>, space: Space, ti: &mut TrackItem, bypass: bool) {
        let Some(mut o) = ti.effect("opacity").cloned() else { return };
        o.enabled = !bypass;
        let float = |s: &str| as_f(s).map(ParamValue::Float);
        if let Some(p) = param(self.g, c, 1).or_else(|| param_named(self.g, c, "Opacity")).and_then(|p| convert(p, space.clock, &float, self.report)) {
            o.params.insert("opacity".into(), p);
        }
        // Premiere numbers Normal 18; its other blend modes are not in our order
        if let Some(b) = param(self.g, c, 2).and_then(|p| text(p, &["StartKeyframe"])).and_then(raw_key).and_then(|k| as_f(k.v))
            && b != 18.0
        {
            self.report.warn("blend modes other than Normal are not converted");
        }
        if let Some(slot) = ti.effect_mut("opacity") {
            *slot = o;
        }
    }

    /// A standard effect we have, with its parameters.
    fn effect(&mut self, matched: &str, c: Node<'a, 'i>, space: Space) -> Option<EffectInstance> {
        let clock = space.clock;
        let (lw, lh) = space.source;
        let g = self.g;
        let r = &mut *self.report;
        let float = |s: &str| as_f(s).map(ParamValue::Float);
        let boolean = |s: &str| as_b(s).map(ParamValue::Bool);
        let choice = |s: &str| as_f(s).map(|v| ParamValue::Choice(v.max(0.0) as u32));
        let color = |s: &str| as_c(s).map(ParamValue::Color);
        let point = |s: &str| as_p(s).map(|(x, y)| ParamValue::Vec2(Vec2::new(x * lw, y * lh)));
        let mut get = |id: u32, map: &dyn Fn(&str) -> Option<ParamValue>| param(g, c, id).and_then(|p| convert(p, clock, map, r));
        let (id, params): (&str, Vec<(&str, Option<Param>)>) = match matched {
            "AE.ADBE AECrop" => (
                "crop",
                vec![
                    ("left", get(1, &float)),
                    ("top", get(2, &float)),
                    ("right", get(3, &float)),
                    ("bottom", get(4, &float)),
                    ("zoom", get(5, &boolean)),
                    ("feather", get(6, &float)),
                ],
            ),
            "AE.ADBE Geometry2" => {
                // "Use Composition's Shutter Angle" off: the effect's own angle blurs the motion
                let own_shutter = |s: &str| as_b(s).map(|v| ParamValue::Bool(!v));
                (
                    "transform",
                    vec![
                        ("anchor", get(1, &point)),
                        ("position", get(2, &point)),
                        ("uniform_scale", get(11, &boolean)),
                        ("scale_height", get(3, &float)),
                        ("scale_width", get(4, &float)),
                        ("skew", get(5, &float)),
                        ("skew_axis", get(6, &float)),
                        ("rotation", get(7, &float)),
                        ("opacity", get(8, &float)),
                        ("shutter_override", get(9, &own_shutter)),
                        ("shutter_angle", get(10, &float)),
                    ],
                )
            }
            "AE.ADBE Gaussian Blur 2" => {
                ("gaussian_blur", vec![("blurriness", get(1, &float)), ("dimensions", get(2, &choice)), ("repeat_edge", get(3, &boolean))])
            }
            "AE.ADBE Drop Shadow" => {
                let opacity = |s: &str| as_f(s).map(|v| ParamValue::Float(v * 100.0 / 255.0));
                (
                    "drop_shadow",
                    vec![
                        ("color", get(1, &color)),
                        ("opacity", get(2, &opacity)),
                        ("direction", get(3, &float)),
                        ("distance", get(4, &float)),
                        ("softness", get(5, &float)),
                        ("only", get(6, &boolean)),
                    ],
                )
            }
            "AE.ADBE Brightness & Contrast 2" => ("brightness_contrast", vec![("brightness", get(1, &float)), ("contrast", get(2, &float))]),
            "AE.ADBE Motion Blur" => ("directional_blur", vec![("direction", get(1, &float)), ("length", get(2, &float))]),
            "AE.ADBE Basic 3D" => {
                let highlight = get(4, &boolean).is_some_and(|p| p.value.as_bool() == Some(true));
                let params = vec![("swivel", get(1, &float)), ("tilt", get(2, &float)), ("distance", get(3, &float))];
                if highlight {
                    r.warn("Basic 3D's specular highlight is not converted");
                }
                ("basic_3d", params)
            }
            "AE.ADBE Roughen Edges" => (
                "roughen_edges",
                vec![
                    ("edge_type", get(1, &choice)),
                    ("border", get(2, &float)),
                    ("sharpness", get(3, &float)),
                    ("influence", get(4, &float)),
                    ("scale", get(5, &float)),
                    ("stretch", get(6, &float)),
                    ("offset", get(7, &point)),
                    ("complexity", get(8, &float)),
                    ("evolution", get(9, &float)),
                    ("edge_color", get(10, &color)),
                ],
            ),
            "AE.Mettle SkyBox Glow" => {
                let threshold = |s: &str| as_f(s).map(|v| ParamValue::Float(if v <= 1.0 { v * 100.0 } else { v }));
                (
                    "vr_glow",
                    vec![
                        ("threshold", get(2, &threshold)),
                        ("radius", get(3, &float)),
                        ("brightness", get(4, &float)),
                        ("saturation", get(5, &float)),
                        ("use_tint", get(6, &boolean)),
                        ("tint", get(7, &color)),
                    ],
                )
            }
            _ => return None,
        };
        let mut e = instance(id)?;
        for (k, p) in params {
            set(&mut e, k, p);
        }
        Some(e)
    }

    fn audio_effects(&mut self, chain: Node<'a, 'i>, clock: Clock, ti: &mut TrackItem) {
        for c in self.components(chain) {
            let matched = text(c, &["FilterMatchName"]).unwrap_or_default();
            let shown = text(c, &["AudioComponent", "Component", "DisplayName"]).unwrap_or(matched).to_string();
            if matched.starts_with("Internal Volume") {
                let Some(mut v) = ti.effect("volume").cloned() else { continue };
                let db = |s: &str| as_f(s).map(|g| ParamValue::Float(gain_to_db(g).clamp(-287.5, 15.0)));
                if let Some(p) = param_named(self.g, c, "Level").and_then(|p| convert(p, clock, &db, self.report)) {
                    v.params.insert("level".into(), p);
                }
                if let Some(p) = param_named(self.g, c, "Bypass").and_then(|p| convert(p, clock, &|s| as_b(s).map(ParamValue::Bool), self.report)) {
                    v.params.insert("bypass".into(), p);
                }
                if let Some(slot) = ti.effect_mut("volume") {
                    *slot = v;
                }
            } else if matched.starts_with("Internal Channel Volume") || matched.starts_with("Internal Panner") {
                // left as they are in a new clip unless something was changed
                let changed = at(c, &["AudioComponent", "Component", "Params"])
                    .map(|ps| children(ps, "Param").filter_map(|p| self.g.obj(p)).any(|p| text(p, &["Keyframes"]).is_some()))
                    .unwrap_or(false);
                if changed {
                    self.report.warn(format!("{shown} keyframes are not converted"));
                }
            } else {
                self.report.warn(format!("audio effect \"{shown}\" is not converted"));
            }
        }
    }

    /// A text layer from a Text component: words, font and alignment from its Source Text, place
    /// and scale from its own parameters.
    fn text_layer(&mut self, c: Node<'a, 'i>, space: Space) -> Option<EffectInstance> {
        let blob = param(self.g, c, 1).and_then(|p| child(p, "StartKeyframeValue")).and_then(|v| self.g.blob(v));
        let Some(doc) = blob.as_deref().and_then(TextDoc::read) else {
            self.report.warn("a text layer could not be read and was left out");
            return None;
        };
        if param(self.g, c, 1).and_then(|p| text(p, &["Keyframes"])).is_some() {
            self.report.warn("text that changes over time keeps its first words");
        }
        self.texts += 1;
        let (fw, fh) = space.frame;
        let clock = space.clock;
        let size = doc.size.map_or(100.0, |s| s * TEXT_SIZE_SCALE).clamp(1.0, 2000.0);
        let mut e = graphic::new_text_layer(&doc.text, Vec2::new(fw / 2.0, fh / 2.0), size);
        let r = &mut *self.report;
        let pos = |s: &str| as_p(s).map(|(x, y)| ParamValue::Vec2(Vec2::new(x * fw, y * fh)));
        let float = |s: &str| as_f(s).map(ParamValue::Float);
        set(&mut e, "position", param(self.g, c, 3).and_then(|p| convert(p, clock, &pos, r)));
        set(&mut e, "scale", param(self.g, c, 4).and_then(|p| convert(p, clock, &float, r)));
        // Uniform Scale off: Horizontal Scale is the width's own scale
        let uniform = param(self.g, c, 6).and_then(|p| text(p, &["StartKeyframe"])).and_then(raw_key).and_then(|k| as_b(k.v)).unwrap_or(true);
        if !uniform {
            set(&mut e, "scale_width", param(self.g, c, 5).and_then(|p| convert(p, clock, &float, r)));
            e.params.insert("uniform_scale".into(), Param::new(ParamValue::Bool(false)));
        }
        set(&mut e, "rotation", param(self.g, c, 7).and_then(|p| convert(p, clock, &float, r)));
        set(&mut e, "opacity", param(self.g, c, 8).and_then(|p| convert(p, clock, &float, r)));
        set(&mut e, "anchor", param(self.g, c, 9).and_then(|p| convert(p, clock, &pos, r)));
        if let Some(font) = doc.font.as_deref() {
            let (family, style) = font_names(font);
            e.params.insert("font".into(), Param::new(ParamValue::Text(family)));
            e.params.insert("font_style".into(), Param::new(ParamValue::Text(style)));
        }
        // Left 0, Right 1, Center 2, Justify 3 and up → ours: Left, Center, Right, Justify
        let align = match doc.align {
            1 => 2,
            2 => 1,
            a if a >= 3 => 3,
            _ => 0,
        };
        e.params.insert("align".into(), Param::new(ParamValue::Choice(align)));
        if let Some(sh) = doc.shadow {
            e.params.insert("shadow".into(), Param::new(ParamValue::Bool(true)));
            e.params.insert("shadow_opacity".into(), Param::new(ParamValue::Float(sh.opacity.clamp(0.0, 100.0))));
            e.params.insert("shadow_angle".into(), Param::new(ParamValue::Float(sh.angle)));
            e.params.insert("shadow_distance".into(), Param::new(ParamValue::Float(sh.distance.clamp(0.0, 1000.0))));
            e.params.insert("shadow_size".into(), Param::new(ParamValue::Float(0.0)));
            e.params.insert("shadow_blur".into(), Param::new(ParamValue::Float(sh.blur.clamp(0.0, 1000.0))));
        }
        Some(e)
    }
}

/// Keep each number inside its parameter's range (a project can hold anything).
fn clamp_to_ranges(e: &mut EffectInstance) {
    let Some(def) = find_effect(&e.effect) else { return };
    for (id, p) in &mut e.params {
        let Some(ParamKind::Float { min, max, .. }) = def.param(id).map(|d| &d.kind) else { continue };
        let (min, max) = (*min, *max);
        if min.is_nan() || max.is_nan() || max < min {
            continue;
        }
        p.map_values(|v| match v {
            ParamValue::Float(x) => ParamValue::Float(if x.is_finite() { x.clamp(min, max) } else { min }),
            v => v,
        });
    }
}

fn push_track(seq: &mut Sequence, kind: TrackKind, track: Track) {
    seq.tracks_mut(kind).push(track);
}

/// The nestings `(sequence, nested)` that close a loop: walking down from each sequence in
/// `order`, the ones that lead back to a sequence the walk is still inside. Cutting them leaves
/// every other nesting in place.
fn cyclic_edges(order: &[&str], nests: &HashMap<String, Vec<String>>) -> HashSet<(String, String)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Seen {
        Inside,
        Done,
    }
    let mut seen: HashMap<&str, Seen> = HashMap::new();
    let mut out = HashSet::new();
    for &root in order {
        if seen.contains_key(root) {
            continue;
        }
        seen.insert(root, Seen::Inside);
        // each sequence on the walk, with how many of its nestings were followed
        let mut stack: Vec<(&str, usize)> = vec![(root, 0)];
        while let Some(top) = stack.last_mut() {
            let (node, i) = *top;
            top.1 += 1;
            match nests.get(node).and_then(|n| n.get(i)) {
                Some(next) => match seen.get(next.as_str()) {
                    None => {
                        seen.insert(next, Seen::Inside);
                        stack.push((next, 0));
                    }
                    Some(Seen::Inside) => {
                        out.insert((node.to_string(), next.clone()));
                    }
                    Some(Seen::Done) => {}
                },
                None => {
                    seen.insert(node, Seen::Done);
                    stack.pop();
                }
            }
        }
    }
    out
}

/// A PostScript font name → family and style: `Gotham-Bold` → `Gotham`, `Bold`;
/// `SourceSansPro-SemiboldIt` → `Source Sans Pro`, `Semibold Italic`.
fn font_names(ps: &str) -> (String, String) {
    let (family, style) = ps.split_once('-').unwrap_or((ps, "Regular"));
    let family = family.trim_end_matches("MT").trim_end_matches("PS");
    let spaced = |s: &str| {
        let mut out = String::new();
        let mut prev: Option<char> = None;
        for ch in s.chars() {
            if ch.is_ascii_uppercase() && prev.is_some_and(|p| p.is_ascii_lowercase()) {
                out.push(' ');
            }
            out.push(ch);
            prev = Some(ch);
        }
        out
    };
    let style = style.trim_end_matches("MT");
    let style = if style.ends_with("It") && !style.ends_with("Italic") { format!("{}alic", style) } else { style.to_string() };
    let family = if family.contains(' ') { family.to_string() } else { spaced(family) };
    (family, if style.is_empty() { "Regular".into() } else { spaced(&style) })
}

// ---------------------------------------------------------------------------------------------
// Source Text
// ---------------------------------------------------------------------------------------------

/// What a text layer's Source Text holds that we use.
#[derive(Debug, Default, PartialEq)]
struct TextDoc {
    text: String,
    font: Option<String>,
    /// Font size as the project stores it (see [`TEXT_SIZE_SCALE`]).
    size: Option<f64>,
    /// 0 left, 1 right, 2 centre, 3 justify.
    align: u32,
    shadow: Option<TextShadow>,
}

#[derive(Debug, PartialEq)]
struct TextShadow {
    opacity: f64,
    angle: f64,
    distance: f64,
    blur: f64,
}

impl TextDoc {
    /// Source Text is a length (8 bytes), a marker (4) and a FlatBuffers table: the document's
    /// table holds the text runs (words and their style, whose size is a float), the fonts' names,
    /// the paragraph alignment and the shadow.
    fn read(blob: &[u8]) -> Option<TextDoc> {
        let start = if blob.get(8..12) == Some(&[0x44, 0x33, 0x22, 0x11][..]) { 12 } else { 0 };
        let fb = Fb(blob.get(start..)?);
        let root = fb.table(fb.u32(0)? as usize)?;
        let doc = fb.sub_table(&root, 0)?;
        let mut text = String::new();
        let mut size = None;
        for run in fb.vector(&doc, 0)?.filter_map(|p| fb.table(p)) {
            if let Some(t) = fb.string(&run, 0) {
                text.push_str(t);
            }
            if size.is_none() {
                size = fb.sub_table(&run, 1).and_then(|s| fb.f32_field(&s, 6)).map(f64::from).filter(|s| s.is_finite() && *s > 0.0);
            }
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let font = fb.vector(&doc, 1).and_then(|mut v| v.next()).and_then(|p| fb.string_at(p)).map(str::to_string);
        let align = fb.u32_field(&doc, 4).unwrap_or(0);
        let shadow = (fb.u8_field(&doc, 11) == Some(1)).then(|| TextShadow {
            opacity: fb.f32_field(&doc, 12).map_or(75.0, f64::from),
            angle: fb.f32_field(&doc, 13).map_or(135.0, f64::from),
            distance: fb.f32_field(&doc, 14).map_or(10.0, f64::from),
            blur: fb.f32_field(&doc, 15).map_or(0.0, f64::from),
        });
        Some(TextDoc { text, font, size, align, shadow })
    }
}

/// A bounds-checked FlatBuffers reader (tables, strings and vectors of offsets).
struct Fb<'a>(&'a [u8]);

/// A table: its position and its vtable's.
struct Table {
    pos: usize,
    vt: usize,
    vt_len: usize,
}

impl Fb<'_> {
    fn bytes<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        self.0.get(at..at.checked_add(N)?)?.try_into().ok()
    }
    fn u8(&self, at: usize) -> Option<u8> {
        self.0.get(at).copied()
    }
    fn u16(&self, at: usize) -> Option<u16> {
        self.bytes(at).map(u16::from_le_bytes)
    }
    fn u32(&self, at: usize) -> Option<u32> {
        self.bytes(at).map(u32::from_le_bytes)
    }
    fn i32(&self, at: usize) -> Option<i32> {
        self.bytes(at).map(i32::from_le_bytes)
    }
    fn f32(&self, at: usize) -> Option<f32> {
        self.bytes(at).map(f32::from_le_bytes)
    }
    fn table(&self, pos: usize) -> Option<Table> {
        let vt = i64::try_from(pos).ok()?.checked_sub(i64::from(self.i32(pos)?))?;
        let vt = usize::try_from(vt).ok()?;
        let vt_len = usize::from(self.u16(vt)?);
        (vt_len >= 4 && vt_len % 2 == 0 && vt.checked_add(vt_len)? <= self.0.len()).then_some(Table { pos, vt, vt_len })
    }
    /// Where field `i` of a table is, if it is present.
    fn field(&self, t: &Table, i: usize) -> Option<usize> {
        let slot = 4 + 2 * i;
        if slot + 2 > t.vt_len {
            return None;
        }
        let off = usize::from(self.u16(t.vt + slot)?);
        (off != 0).then(|| t.pos.checked_add(off)).flatten()
    }
    fn indirect(&self, at: usize) -> Option<usize> {
        at.checked_add(self.u32(at)? as usize).filter(|p| *p < self.0.len())
    }
    fn sub_table(&self, t: &Table, i: usize) -> Option<Table> {
        self.table(self.indirect(self.field(t, i)?)?)
    }
    fn string_at(&self, pos: usize) -> Option<&str> {
        let n = self.u32(pos)? as usize;
        let body = pos.checked_add(4)?;
        std::str::from_utf8(self.0.get(body..body.checked_add(n)?)?).ok()
    }
    fn string(&self, t: &Table, i: usize) -> Option<&str> {
        self.string_at(self.indirect(self.field(t, i)?)?)
    }
    /// The positions of the items a vector of offsets points at.
    fn vector(&self, t: &Table, i: usize) -> Option<impl Iterator<Item = usize> + '_> {
        let v = self.indirect(self.field(t, i)?)?;
        let n = (self.u32(v)? as usize).min(4096);
        Some((0..n).filter_map(move |k| self.indirect(v + 4 + 4 * k)))
    }
    fn f32_field(&self, t: &Table, i: usize) -> Option<f32> {
        self.f32(self.field(t, i)?).filter(|v| v.is_finite())
    }
    fn u32_field(&self, t: &Table, i: usize) -> Option<u32> {
        self.u32(self.field(t, i)?)
    }
    fn u8_field(&self, t: &Table, i: usize) -> Option<u8> {
        self.u8(self.field(t, i)?)
    }
}
