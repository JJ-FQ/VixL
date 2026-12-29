//! VixL: Premiere Pro projects. The projects here are written by the tests in the shape of the
//! projects we were given to open (docs/gaps.md G2), with made-up media.

use std::io::Write;

use base64::Engine as _;
use filmcraft_interchange::{Format, ImportOptions, Imported, Report, detect, import_with};
use filmcraft_project::{Interpolation, ItemKind, ParamValue, Sequence, TrackItem};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

const SEC: i64 = TICKS_PER_SECOND;
/// Where Premiere's own graphics start in their media (an hour in).
const GRAPHIC_IN: i64 = 3600 * SEC;

/// A project being written: its objects, numbered as Premiere numbers them.
#[derive(Default)]
struct Px {
    objects: Vec<String>,
    next: u32,
}

impl Px {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }
    fn put(&mut self, xml: String) {
        self.objects.push(xml);
    }
    fn xml(&self) -> String {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<PremiereData Version=\"3\">\n{}\n</PremiereData>\n", self.objects.join("\n"))
    }
    fn gz(&self) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(self.xml().as_bytes()).unwrap();
        e.finish().unwrap()
    }

    fn media(&mut self, uid: &str, path: &str, w: u32, h: u32, secs: i64) -> u32 {
        let (v, a) = (self.id(), self.id());
        self.put(format!(
            "<VideoStream ObjectID=\"{v}\"><FrameRect>0,0,{w},{h}</FrameRect><FrameRate>4233600000</FrameRate><Duration>{}</Duration></VideoStream>",
            secs * SEC
        ));
        self.put(format!(
            "<AudioStream ObjectID=\"{a}\"><AudioChannelLayout>[{{\"channellabel\":100}},{{\"channellabel\":101}}]</AudioChannelLayout><FrameRate>5292000</FrameRate><Duration>{}</Duration></AudioStream>",
            secs * SEC
        ));
        self.put(format!("<Media ObjectUID=\"{uid}\"><Title>{uid}</Title><ActualMediaFilePath>{path}</ActualMediaFilePath><VideoStream ObjectRef=\"{v}\"/><AudioStream ObjectRef=\"{a}\"/></Media>"));
        let src = self.id();
        self.put(format!("<VideoMediaSource ObjectID=\"{src}\"><MediaSource><Media ObjectURef=\"{uid}\"/></MediaSource></VideoMediaSource>"));
        src
    }

    fn still(&mut self, uid: &str, path: &str, w: u32, h: u32) -> u32 {
        let v = self.id();
        self.put(format!(
            "<VideoStream ObjectID=\"{v}\"><FrameRect>0,0,{w},{h}</FrameRect><IsStill>true</IsStill><FrameRate>4233600000</FrameRate></VideoStream>"
        ));
        self.put(format!(
            "<Media ObjectUID=\"{uid}\"><Title>{uid}</Title><ActualMediaFilePath>{path}</ActualMediaFilePath><VideoStream ObjectRef=\"{v}\"/></Media>"
        ));
        let src = self.id();
        self.put(format!("<VideoMediaSource ObjectID=\"{src}\"><MediaSource><Media ObjectURef=\"{uid}\"/></MediaSource></VideoMediaSource>"));
        src
    }

    /// Premiere's own media for a graphic (no file behind it).
    fn graphic_media(&mut self) -> u32 {
        self.put("<Media ObjectUID=\"graphic\"><Title>Graphic</Title><FilePath>4242</FilePath></Media>".into());
        let src = self.id();
        self.put(format!("<VideoMediaSource ObjectID=\"{src}\"><MediaSource><Media ObjectURef=\"graphic\"/></MediaSource></VideoMediaSource>"));
        src
    }

    fn sequence_source(&mut self, seq_uid: &str) -> u32 {
        let src = self.id();
        self.put(format!(
            "<VideoSequenceSource ObjectID=\"{src}\"><SequenceSource><Sequence ObjectURef=\"{seq_uid}\"/></SequenceSource></VideoSequenceSource>"
        ));
        src
    }

    /// A parameter: a constant, or keyframes (each `time,value,interp,0,in speed,in influence,out
    /// speed,out influence`).
    fn param(&mut self, id: u32, name: &str, value: &str, keys: &[String]) -> u32 {
        let o = self.id();
        let keys = if keys.is_empty() { String::new() } else { format!("<Keyframes>{};</Keyframes>", keys.join(";")) };
        self.put(format!(
            "<VideoComponentParam ObjectID=\"{o}\"><ParameterID>{id}</ParameterID><Name>{name}</Name><StartKeyframe>-91445760000000000,{value},0,0,0,0,0,0</StartKeyframe>{keys}</VideoComponentParam>"
        ));
        o
    }

    fn component(&mut self, match_name: &str, display: &str, params: &[u32]) -> u32 {
        self.component_with(match_name, display, params, "")
    }

    /// One that works only inside a mask (`mask`: its component).
    fn masked_component(&mut self, match_name: &str, display: &str, params: &[u32], mask: u32) -> u32 {
        let sub = format!("<SubComponents><SubComponent Index=\"0\" ObjectRef=\"{mask}\"/></SubComponents>");
        self.component_with(match_name, display, params, &sub)
    }

    fn component_with(&mut self, match_name: &str, display: &str, params: &[u32], sub: &str) -> u32 {
        let o = self.id();
        let ps: String = params.iter().enumerate().map(|(i, p)| format!("<Param Index=\"{i}\" ObjectRef=\"{p}\"/>")).collect();
        self.put(format!(
            "<VideoFilterComponent ObjectID=\"{o}\"><Component><Params>{ps}</Params><DisplayName>{display}</DisplayName></Component>{sub}<MatchName>{match_name}</MatchName></VideoFilterComponent>"
        ));
        o
    }

    fn text_component(&mut self, source_text: &[u8], x: f64, y: f64) -> u32 {
        let b64 = base64::engine::general_purpose::STANDARD.encode(source_text);
        let t = self.id();
        self.put(format!(
            "<ArbVideoComponentParam ObjectID=\"{t}\"><ParameterID>1</ParameterID><Name>Source Text</Name><StartKeyframe>-91445760000000000,,0,0,0,0,0,0</StartKeyframe><StartKeyframeValue Encoding=\"base64\" BinaryHash=\"h{t}\">{b64}</StartKeyframeValue></ArbVideoComponentParam>"
        ));
        let pos = self.id();
        self.put(format!(
            "<PointComponentParam ObjectID=\"{pos}\"><ParameterID>3</ParameterID><Name>Position</Name><StartKeyframe>-91445760000000000,{x}:{y},0,0,0,0,0,0</StartKeyframe></PointComponentParam>"
        ));
        self.component("AE.ADBE Text", "Text", &[t, pos])
    }

    fn chain(&mut self, components: &[u32]) -> u32 {
        let o = self.id();
        let cs: String = components.iter().enumerate().map(|(i, c)| format!("<Component Index=\"{i}\" ObjectRef=\"{c}\"/>")).collect();
        self.put(format!("<VideoComponentChain ObjectID=\"{o}\"><ComponentChain><Components>{cs}</Components></ComponentChain></VideoComponentChain>"));
        o
    }

    /// A clip on a track: `(start, len, in_point)`, the first two in the sequence, the last in its
    /// source.
    fn clip(&mut self, tag: &str, src: u32, name: &str, (start, len, in_point): (i64, i64, i64), chain: Option<u32>, head: Option<u32>) -> u32 {
        let (clip, sub, item) = (self.id(), self.id(), self.id());
        let kind = if tag == "Audio" { "AudioClip" } else { "VideoClip" };
        self.put(format!(
            "<{kind} ObjectID=\"{clip}\"><Clip><Node><Properties><asl.clip.label.name>BE.Prefs.LabelColors.5</asl.clip.label.name></Properties></Node><Source ObjectRef=\"{src}\"/><InPoint>{in_point}</InPoint><OutPoint>{}</OutPoint></Clip></{kind}>",
            in_point + len
        ));
        self.put(format!("<SubClip ObjectID=\"{sub}\"><Clip ObjectRef=\"{clip}\"/><Name>{name}</Name></SubClip>"));
        let chain = chain.map(|c| format!("<ComponentOwner><Components ObjectRef=\"{c}\"/></ComponentOwner>")).unwrap_or_default();
        let head = head.map(|h| format!("<HeadTransition ObjectRef=\"{h}\"/>")).unwrap_or_default();
        self.put(format!(
            "<{tag}ClipTrackItem ObjectID=\"{item}\"><ClipTrackItem>{chain}<TrackItem><Start>{start}</Start><End>{}</End></TrackItem><SubClip ObjectRef=\"{sub}\"/>{head}</ClipTrackItem></{tag}ClipTrackItem>",
            start + len
        ));
        item
    }

    fn dissolve(&mut self, start: i64, len: i64, alignment: i64) -> u32 {
        let o = self.id();
        self.put(format!(
            "<VideoTransitionTrackItem ObjectID=\"{o}\"><TransitionTrackItem><TrackItem><Start>{start}</Start><End>{}</End></TrackItem><DisplayName>Cross Dissolve</DisplayName><MatchName>AE.ADBE Cross Dissolve New</MatchName><Alignment>{alignment}</Alignment></TransitionTrackItem></VideoTransitionTrackItem>",
            start + len
        ));
        o
    }

    fn track(&mut self, tag: &str, uid: &str, clips: &[u32], transitions: &[u32]) {
        let list = |v: &[u32]| -> String { v.iter().enumerate().map(|(i, c)| format!("<TrackItem Index=\"{i}\" ObjectRef=\"{c}\"/>")).collect() };
        self.put(format!(
            "<{tag}ClipTrack ObjectUID=\"{uid}\"><ClipTrack><ClipItems><TrackItems>{}</TrackItems></ClipItems><TransitionItems><TrackItems>{}</TrackItems></TransitionItems><Track><IsMuted>false</IsMuted></Track></ClipTrack></{tag}ClipTrack>",
            list(clips),
            list(transitions)
        ));
    }

    /// A 2560×1440, 60 fps, 48 kHz sequence of the given tracks; `links` are groups of clips.
    fn sequence(&mut self, uid: &str, name: &str, video: &[&str], audio: &[&str], links: &[&[u32]]) {
        let (vg, ag) = (self.id(), self.id());
        let tracks = |v: &[&str]| -> String { v.iter().enumerate().map(|(i, t)| format!("<Track Index=\"{i}\" ObjectURef=\"{t}\"/>")).collect() };
        self.put(format!(
            "<VideoTrackGroup ObjectID=\"{vg}\"><TrackGroup><Tracks>{}</Tracks><FrameRate>4233600000</FrameRate></TrackGroup><FrameRect>0,0,2560,1440</FrameRect></VideoTrackGroup>",
            tracks(video)
        ));
        self.put(format!(
            "<AudioTrackGroup ObjectID=\"{ag}\"><TrackGroup><Tracks>{}</Tracks><FrameRate>5292000</FrameRate></TrackGroup></AudioTrackGroup>",
            tracks(audio)
        ));
        let mut ls = String::new();
        for (i, group) in links.iter().enumerate() {
            let l = self.id();
            let items: String = group.iter().enumerate().map(|(k, c)| format!("<TrackItem Index=\"{k}\" ObjectRef=\"{c}\"/>")).collect();
            self.put(format!("<Link ObjectID=\"{l}\"><TrackItemGroup><TrackItems>{items}</TrackItems></TrackItemGroup></Link>"));
            ls.push_str(&format!("<Link Index=\"{i}\" ObjectRef=\"{l}\"/>"));
        }
        self.put(format!(
            "<Sequence ObjectUID=\"{uid}\"><Name>{name}</Name><TrackGroups><TrackGroup Index=\"0\"><Second ObjectRef=\"{vg}\"/></TrackGroup><TrackGroup Index=\"1\"><Second ObjectRef=\"{ag}\"/></TrackGroup></TrackGroups><PersistentGroupContainer><LinkContainer><Links>{ls}</Links></LinkContainer></PersistentGroupContainer></Sequence>"
        ));
    }
}

/// A Source Text value: a length, a marker and a FlatBuffers document of one run of `words`
/// (`size` as the project stores it), the run's font and the paragraph alignment.
fn source_text(words: &str, font: &str, size: f32, align: u32) -> Vec<u8> {
    let mut fb = Fb::default();
    fb.u32(0); // root offset, patched below
    let (root, rf) = fb.table(&[Some(4)]);
    fb.patch(0, root);
    let (doc, df) = fb.table(&[Some(4), Some(4), None, None, Some(4)]);
    fb.patch(rf[0], doc);
    fb.put_u32_at(df[4], align);
    let runs = fb.vector_header(1);
    fb.patch(df[0], runs);
    let (run, runf) = fb.table(&[Some(4), Some(4)]);
    fb.patch(runs + 4, run);
    let s = fb.string(words);
    fb.patch(runf[0], s);
    let (style, sf) = fb.table(&[None, None, None, None, None, None, Some(4)]);
    fb.patch(runf[1], style);
    fb.put_u32_at(sf[6], size.to_bits());
    let fonts = fb.vector_header(1);
    fb.patch(df[1], fonts);
    let f = fb.string(font);
    fb.patch(fonts + 4, f);
    let mut out = (fb.b.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(&[0x44, 0x33, 0x22, 0x11]);
    out.extend_from_slice(&fb.b);
    out
}

/// Just enough of a FlatBuffers writer for [`source_text`]: every offset points forward.
#[derive(Default)]
struct Fb {
    b: Vec<u8>,
}

impl Fb {
    fn align(&mut self) {
        while !self.b.len().is_multiple_of(4) {
            self.b.push(0);
        }
    }
    fn u32(&mut self, v: u32) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u32_at(&mut self, at: usize, v: u32) {
        self.b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    /// Point the offset at `at` to `target`.
    fn patch(&mut self, at: usize, target: usize) {
        self.put_u32_at(at, (target - at) as u32);
    }
    /// A vtable, then its table with 4-byte fields; returns the table and where each field is.
    fn table(&mut self, fields: &[Option<usize>]) -> (usize, Vec<usize>) {
        self.align();
        let vt = self.b.len();
        let mut offsets = Vec::new();
        let mut at = 4;
        for f in fields {
            offsets.push(if f.is_some() { at } else { 0 });
            at += f.unwrap_or(0);
        }
        self.b.extend_from_slice(&((4 + 2 * fields.len()) as u16).to_le_bytes());
        self.b.extend_from_slice(&(at as u16).to_le_bytes());
        for o in &offsets {
            self.b.extend_from_slice(&(*o as u16).to_le_bytes());
        }
        self.align();
        let t = self.b.len();
        self.b.extend_from_slice(&((t - vt) as i32).to_le_bytes());
        self.b.resize(t + at, 0);
        (t, offsets.iter().map(|o| if *o == 0 { 0 } else { t + o }).collect())
    }
    fn vector_header(&mut self, n: u32) -> usize {
        self.align();
        let v = self.b.len();
        self.u32(n);
        for _ in 0..n {
            self.u32(0);
        }
        v
    }
    fn string(&mut self, s: &str) -> usize {
        self.align();
        let at = self.b.len();
        self.u32(s.len() as u32);
        self.b.extend_from_slice(s.as_bytes());
        self.b.push(0);
        at
    }
}

fn import(bytes: &[u8]) -> (Imported, Report) {
    assert_eq!(detect(bytes, Some("prproj")), Some(Format::Prproj));
    import_with(bytes, Format::Prproj, &ImportOptions::default()).unwrap()
}

fn sequence<'a>(imp: &'a Imported, name: &str) -> &'a Sequence {
    let item = imp.project.items.values().find(|i| i.name == name).unwrap();
    item.as_sequence().unwrap()
}

fn clip<'a>(seq: &'a Sequence, name: &str) -> &'a TrackItem {
    seq.all_tracks().flat_map(|t| t.items.iter()).find(|c| c.name == name).unwrap()
}

/// One sequence: a 1080p clip on V1 with its audio on A1 (linked), its picture zoomed by Crop and
/// faded in with keyframes, a dissolve at its head, and an effect we do not have.
fn edit() -> Px {
    let mut px = Px::default();
    let src = px.media("game", "C:\\Media\\game.mp4", 1920, 1080, 600);
    let in_point = 100 * SEC;
    let fade = px.param(1, "Opacity", "100.", &[format!("{},0.,5,0,0,0.5,0,0.5", in_point), format!("{},100.,5,0,-150,0.5,0,0.5", in_point + SEC / 2)]);
    let opacity = px.component("AE.ADBE Opacity", "Opacity", &[fade]);
    let crop = [px.param(1, "Left", "0.1", &[]), px.param(5, "Zoom", "true", &[])];
    let crop = px.component("AE.ADBE AECrop", "Crop", &crop);
    let odd = px.component("AE.Vendor Sparkle", "Sparkle Storm", &[]);
    let chain = px.chain(&[opacity, crop, odd]);
    let head = px.dissolve(2 * SEC, SEC / 2, 0);
    let v = px.clip("Video", src, "game.mp4", (2 * SEC, 3 * SEC, in_point), Some(chain), Some(head));
    let a = px.clip("Audio", src, "game.mp4", (2 * SEC, 3 * SEC, in_point), None, None);
    px.track("Video", "v1", &[v], &[head]);
    px.track("Audio", "a1", &[a], &[]);
    px.sequence("main", "Main", &["v1"], &["a1"], &[&[v, a]]);
    px
}

#[test]
fn a_premiere_project_brings_its_sequence_clips_and_links() {
    let (imp, _) = import(&edit().gz());
    let seq = sequence(&imp, "Main");
    assert_eq!((seq.settings.width, seq.settings.height), (2560, 1440));
    assert_eq!(seq.settings.sample_rate, 48_000);
    let video = seq.video_tracks[0].items.first().unwrap();
    let audio = seq.audio_tracks[0].items.first().unwrap();
    assert_eq!(video.start, Tick(2 * SEC));
    assert_eq!(video.source_in, Tick(100 * SEC));
    assert!(video.link.is_some() && video.link == audio.link, "the clip and its audio move together");
    let media = imp.project.item(video.item).and_then(|i| i.as_media()).unwrap();
    assert!(matches!(&media.media, filmcraft_project::MediaRef::File { path } if path == "C:\\Media\\game.mp4"), "the media path is kept as stored");
}

#[test]
fn keyframes_play_where_the_clip_shows_them_and_keep_their_ease() {
    let (imp, _) = import(&edit().gz());
    let video = &sequence(&imp, "Main").video_tracks[0].items[0];
    let fade = video.effect("opacity").and_then(|e| e.param("opacity")).unwrap();
    // the clip is cut from 100 s into its file, and the fade is over its first half second
    let shown = |after: i64| fade.value_at(video.effect_time_at(video.start + Tick(after))).as_f64().unwrap();
    assert_eq!((shown(0), shown(SEC / 2), shown(2 * SEC)), (0.0, 100.0, 100.0));
    assert!(shown(SEC / 8) < shown(SEC / 4), "it rises: {} {}", shown(SEC / 8), shown(SEC / 4));
    let last = fade.keyframes.last().unwrap();
    assert_eq!(last.interp, Interpolation::Bezier);
    // arriving falling while the value rises: the curve overshoots before it settles
    assert!(last.in_rise.is_some_and(|r| r < 0.0), "{:?}", last.in_rise);
}

#[test]
fn crop_zoom_on_a_smaller_picture_fills_the_sequence_frame() {
    let (imp, report) = import(&edit().gz());
    let video = &sequence(&imp, "Main").video_tracks[0].items[0];
    assert!(video.effect("crop").and_then(|e| e.param("zoom")).is_some_and(|p| p.value == ParamValue::Bool(true)));
    assert!(video.effect("crop").and_then(|e| e.param("scale")).is_some_and(|p| p.value == ParamValue::Bool(true)));
    assert!(video.fits_frame(), "1080p media zoomed by Crop fills the 1440p frame");
    assert!(report.to_string().contains("Crop ▸ Scale"), "{report}");
    // the fit belongs to the effect: with the Crop off the clip has its own size again
    let mut off = video.clone();
    off.effect_mut("crop").unwrap().enabled = false;
    assert!(!off.fits_frame());
}

#[test]
fn a_transition_on_one_side_of_a_cut_keeps_that_side() {
    let (imp, _) = import(&edit().gz());
    let track = &sequence(&imp, "Main").video_tracks[0];
    let t = track.transitions.first().unwrap();
    assert_eq!(t.effect.effect, "cross_dissolve");
    assert!(t.from.is_none() && t.to == Some(track.items[0].id), "a dissolve in at the clip's head");
}

#[test]
fn effects_we_do_not_have_are_named_in_the_report() {
    let (imp, report) = import(&edit().gz());
    assert!(report.to_string().contains("Sparkle Storm"), "{report}");
    let video = &sequence(&imp, "Main").video_tracks[0].items[0];
    assert!(video.effects.iter().all(|e| !e.effect.contains("sparkle")));
}

/// An image's clip starts an hour into its media, as a title's does. Ours start at 0, with the
/// keyframes where they were in the clip.
#[test]
fn an_images_fade_plays_from_the_start_of_its_clip() {
    let mut px = Px::default();
    let src = px.still("badge", "C:\\Media\\badge.png", 500, 400);
    let key = |after: i64, v: f64| format!("{},{v},0,0,0,0.5,0,0.5", GRAPHIC_IN + after);
    let fade = px.param(1, "Opacity", "100.", &[key(0, 0.0), key(SEC, 100.0), key(2 * SEC, 100.0), key(3 * SEC, 0.0)]);
    let fade = px.component("AE.ADBE Opacity", "Opacity", &[fade]);
    let chain = px.chain(&[fade]);
    let v = px.clip("Video", src, "badge.png", (5 * SEC, 3 * SEC, GRAPHIC_IN), Some(chain), None);
    px.track("Video", "v1", &[v], &[]);
    px.sequence("main", "Main", &["v1"], &[], &[]);
    let (imp, _) = import(&px.gz());
    let clip = &sequence(&imp, "Main").video_tracks[0].items[0];
    let shown = |after: i64| clip.effect("opacity").unwrap().f64_at("opacity", clip.effect_time_at(clip.start + Tick(after)));
    assert_eq!((shown(0), shown(SEC), shown(2 * SEC)), (0.0, 100.0, 100.0));
    assert!(shown(SEC / 2) > 0.0 && shown(SEC / 2) < 100.0);
    assert_eq!(clip.source_in, Tick::ZERO, "an image has no hour of its own to skip");
}

/// An adjustment layer that tilts an outro into place, and a Crop that a mask limits to a part of
/// the picture.
#[test]
fn perspective_and_blur_effects_keep_their_keyframes_and_a_masked_one_is_off() {
    let mut px = Px::default();
    let src = px.media("outro", "C:\\Media\\outro.mp4", 1920, 1080, 60);
    let key = |t: i64, v: f64| format!("{t},{v},5,0,0,0.5,0,0.5");
    let swivel = px.param(1, "Swivel", "0.", &[key(SEC, 0.0), key(2 * SEC, -24.0)]);
    let tilt = px.param(2, "Tilt", "-17.", &[]);
    let turn = px.component("AE.ADBE Basic 3D", "Basic 3D", &[swivel, tilt]);
    let blur = [px.param(1, "Direction", "90.", &[]), px.param(2, "Blur Length", "12.", &[])];
    let blur = px.component("AE.ADBE Motion Blur", "Directional Blur", &blur);
    let border = px.param(2, "Border", "21.", &[]);
    let edges = px.component("AE.ADBE Roughen Edges", "Roughen Edges", &[border]);
    let mask = px.component("AE.ADBE AEMask", "Mask", &[]);
    let left = px.param(1, "Left", "100.", &[]);
    let crop = px.masked_component("AE.ADBE AECrop", "Crop", &[left], mask);
    let chain = px.chain(&[blur, turn, edges, crop]);
    let v = px.clip("Video", src, "outro.mp4", (0, 4 * SEC, 0), Some(chain), None);
    px.track("Video", "v1", &[v], &[]);
    px.sequence("main", "Main", &["v1"], &[], &[]);
    let (imp, report) = import(&px.gz());
    let clip = &sequence(&imp, "Main").video_tracks[0].items[0];
    let value = |effect: &str, param: &str| clip.effect(effect).and_then(|e| e.param(param)).and_then(|p| p.value.as_f64());
    assert_eq!(value("basic_3d", "tilt"), Some(-17.0));
    assert_eq!((value("directional_blur", "direction"), value("directional_blur", "length")), (Some(90.0), Some(12.0)));
    assert_eq!(value("roughen_edges", "border"), Some(21.0));
    let turns: Vec<_> = clip.effect("basic_3d").and_then(|e| e.param("swivel")).unwrap().keyframes.iter().map(|k| (k.time, k.value.as_f64())).collect();
    assert_eq!(turns, [(Tick(SEC), Some(0.0)), (Tick(2 * SEC), Some(-24.0))]);
    // over the whole picture the Crop would hide the clip
    assert!(clip.effect("crop").is_some_and(|e| !e.enabled));
    assert!(clip.effect("basic_3d").is_some_and(|e| e.enabled));
    assert!(report.to_string().contains("mask on \"Crop\""), "{report}");
}

#[test]
fn a_title_brings_its_words_font_and_alignment() {
    let mut px = Px::default();
    let g = px.graphic_media();
    let text = px.text_component(&source_text("Match No. 1\rRound two", "SourceSansPro-SemiboldIt", 20.0, 2), 0.5, 0.25);
    let chain = px.chain(&[text]);
    let c = px.clip("Video", g, "Graphic", (SEC, 2 * SEC, GRAPHIC_IN), Some(chain), None);
    px.track("Video", "v1", &[c], &[]);
    px.sequence("main", "Main", &["v1"], &[], &[]);
    let (imp, report) = import(&px.gz());
    let seq = sequence(&imp, "Main");
    let title = clip(seq, "Match No. 1");
    assert!(matches!(imp.project.item(title.item).map(|i| &i.kind), Some(ItemKind::Graphic { .. })));
    let layer = title.effects.iter().find(|e| e.effect == filmcraft_project::graphic::TEXT_LAYER).unwrap();
    let get = |k: &str| layer.param(k).map(|p| p.value.clone());
    assert_eq!(get("text"), Some(ParamValue::Text("Match No. 1\nRound two".into())));
    assert_eq!(get("font"), Some(ParamValue::Text("Source Sans Pro".into())));
    assert_eq!(get("font_style"), Some(ParamValue::Text("Semibold Italic".into())));
    assert_eq!(get("align"), Some(ParamValue::Choice(1)), "centred");
    let pos = layer.param("position").and_then(|p| p.value.as_vec2()).unwrap();
    assert!(pos.x > 1279.0 && pos.x < 1281.0 && pos.y < 720.0, "placed where the project put it: {pos:?}");
    assert!(report.to_string().contains("estimated"), "the size is an estimate and says so: {report}");
}

#[test]
fn a_sequence_nested_in_itself_imports_without_looping() {
    let mut px = Px::default();
    let a_src = px.sequence_source("a");
    let b_src = px.sequence_source("b");
    let in_a = px.clip("Video", b_src, "B", (0, SEC, 0), None, None);
    let in_b = px.clip("Video", a_src, "A", (0, SEC, 0), None, None);
    px.track("Video", "va", &[in_a], &[]);
    px.track("Video", "vb", &[in_b], &[]);
    px.sequence("a", "A", &["va"], &[], &[]);
    px.sequence("b", "B", &["vb"], &[], &[]);
    let (imp, report) = import(&px.gz());
    let nested = sequence(&imp, "A").all_tracks().chain(sequence(&imp, "B").all_tracks()).map(|t| t.items.len()).sum::<usize>();
    assert_eq!(nested, 1, "only the clip that closes the loop is left out");
    assert!(report.to_string().contains("nested in itself"), "{report}");
}

#[test]
fn damaged_projects_fail_or_import_without_panicking() {
    let good = edit();
    let gz = good.gz();
    let xml = good.xml().into_bytes();
    let blob = source_text("Hello", "Gotham-Bold", 20.0, 2);
    let mut inputs: Vec<Vec<u8>> = vec![gz[..gz.len() / 2].to_vec(), xml[..xml.len() / 3].to_vec(), b"<PremiereData Version=\"3\"></PremiereData>".to_vec()];
    // flipped bytes in the document and in a title's Source Text
    let mut seed = 0x9e37_79b9_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    for _ in 0..40 {
        let mut x = xml.clone();
        for _ in 0..8 {
            let i = next() % x.len();
            x[i] = b"<>/\"0123456789-:,;ab"[next() % 20];
        }
        inputs.push(x);
        let mut b = blob.clone();
        for _ in 0..6 {
            let i = next() % b.len();
            b[i] = (next() % 256) as u8;
        }
        let mut px = Px::default();
        let g = px.graphic_media();
        let t = px.text_component(&b, 0.5, 0.5);
        let chain = px.chain(&[t]);
        let c = px.clip("Video", g, "Graphic", (0, SEC, GRAPHIC_IN), Some(chain), None);
        px.track("Video", "v1", &[c], &[]);
        px.sequence("main", "Main", &["v1"], &[], &[]);
        inputs.push(px.gz());
    }
    for input in inputs {
        let _ = import_with(&input, Format::Prproj, &ImportOptions::default());
    }
}
