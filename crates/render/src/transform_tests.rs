//! VixL: Transform's Position and Scale put a picture past its own frame, and what lies there shows
//! wherever the sequence's frame does: alone, with its own motion blur, with effects after it, on
//! media and on titles, from the CPU renderer and from the plan the GPU draws.

use super::*;
use crate::gpufx::FxOp;
use crate::plan::{DeviceCaps, FramePlan, PlanLayer, execute_cpu, plan_frame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{Generator, MediaSource};
use filmcraft_project::graphic::new_text_layer;
use filmcraft_project::{EffectInstance, Label, Mask, MaskPath, MediaClip, MediaRef, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

const FPS: FrameRate = FrameRate::FPS_24;
const W: u32 = 320;
const H: u32 = 180;

fn effect(id: &str, params: &[(&str, ParamValue)]) -> EffectInstance {
    let mut e = find_effect(id).unwrap_or_else(|| panic!("{id}")).instance();
    for (k, v) in params {
        e.params.get_mut(*k).unwrap_or_else(|| panic!("{id}.{k}")).value = v.clone();
    }
    e
}

fn at(x: f64, y: f64) -> ParamValue {
    ParamValue::Vec2(Vec2::new(x, y))
}

fn fl(v: f64) -> ParamValue {
    ParamValue::Float(v)
}

/// A Transform with its anchor in the picture's middle, there or moved by `dx` source pixels.
fn transform(dx: f64, scale: f64) -> EffectInstance {
    effect("transform", &[("anchor", at(160.0, 90.0)), ("position", at(160.0 + dx, 90.0)), ("scale_height", fl(scale))])
}

/// A Transform sliding from the middle to `dx` over the clip's first second, with or without its own
/// shutter.
fn sliding(dx: f64, shutter: bool) -> EffectInstance {
    let mut e = transform(0.0, 100.0);
    e.params.get_mut("shutter_override").unwrap().value = ParamValue::Bool(shutter);
    e.params.get_mut("shutter_angle").unwrap().value = fl(360.0);
    let p = e.params.get_mut("position").unwrap();
    p.put_keyframe(Tick::ZERO, at(160.0, 90.0));
    p.put_keyframe(FPS.tick_of(24), at(160.0 + dx, 90.0));
    e
}

struct Scene {
    p: Project,
    seq: ItemId,
    map: SourceMap,
}

impl Scene {
    /// A red picture the size of the sequence's frame, which Motion shows at `scale` percent in the
    /// middle (50: x 80..240, y 45..135), with `effects`.
    fn red(scale: f64, effects: Vec<EffectInstance>) -> Self {
        let mut p = Project::new("t");
        let g = GeneratorSource::new(Generator::ColorMatte { color: [1.0, 0.0, 0.0, 1.0] }, W, H, FPS, Tick(10 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let clip = MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        };
        let item = p.add_item("red", Label::Iris, ItemKind::Media(Box::new(clip)), None);
        let mut map = SourceMap::default();
        map.0.insert(item, Arc::new(g) as SharedSource);
        Self::of(p, item, map, scale, effects)
    }

    /// A title on a canvas the size of the sequence's frame.
    fn title(scale: f64, effects: Vec<EffectInstance>) -> Self {
        Self::title_in((W, H), scale, effects)
    }

    /// One on a `size` canvas, in a sequence of that size.
    fn title_in((width, height): (u32, u32), scale: f64, effects: Vec<EffectInstance>) -> Self {
        let mut p = Project::new("t");
        let item = p.add_item("T", Label::Rose, ItemKind::Graphic { width, height, rate: FPS }, None);
        Self::in_frame((width, height), p, item, SourceMap::default(), scale, effects)
    }

    fn of(p: Project, item: ItemId, map: SourceMap, scale: f64, effects: Vec<EffectInstance>) -> Self {
        Self::in_frame((W, H), p, item, map, scale, effects)
    }

    fn in_frame((width, height): (u32, u32), mut p: Project, item: ItemId, map: SourceMap, scale: f64, effects: Vec<EffectInstance>) -> Self {
        let seq = p.new_sequence("s", SequenceSettings { width, height, frame_rate: FPS, ..Default::default() }, 1, 1, None);
        let mut clip = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(48)), FPS).unwrap();
        clip.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = fl(scale);
        clip.effects.extend(effects);
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);
        Self { p, seq, map }
    }

    /// A picture with detail, over the whole of the sequence's frame.
    fn sea(effects: Vec<EffectInstance>) -> Self {
        let mut p = Project::new("t");
        let g = GeneratorSource::demo(filmcraft_media::DemoScene::OceanSunset);
        let info = g.info().clone();
        let scale = 100.0 * W as f64 / info.video.as_ref().unwrap().width as f64;
        let media = MediaRef::Generator(g.generator.clone());
        let (interpret, markers) = (Default::default(), vec![]);
        let clip = MediaClip { media, info, interpret, mark_in: None, mark_out: None, markers, offline: false, proxy: None, identity: None };
        let item = p.add_item("sea", Label::Iris, ItemKind::Media(Box::new(clip)), None);
        let mut map = SourceMap::default();
        map.0.insert(item, Arc::new(g) as SharedSource);
        Self::of(p, item, map, scale, effects)
    }

    /// A title whose text drifts to the right, with `effects` after it.
    fn drifting(effects: Vec<EffectInstance>) -> Self {
        let mut text = new_text_layer("DRIFT", Vec2::new(60.0, 110.0), 50.0);
        let k = text.params.get_mut("position").unwrap();
        k.put_keyframe(Tick::ZERO, at(60.0, 110.0));
        k.put_keyframe(FPS.tick_of(48), at(130.0, 110.0));
        Self::title(100.0, [vec![text], effects].concat())
    }

    /// The sea under an adjustment layer with `e`.
    fn adjusted(e: EffectInstance) -> Self {
        let mut s = Self::sea(vec![]);
        let item = s.p.add_item("adj", Label::Iris, ItemKind::AdjustmentLayer { width: W, height: H, rate: FPS, duration: FPS.tick_of(48) }, None);
        let mut clip = s.p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(48)), FPS).unwrap();
        clip.effects.push(e);
        let mut track = s.p.sequence(s.seq).unwrap().video_tracks[0].clone();
        track.items = vec![clip];
        s.p.sequence_mut(s.seq).unwrap().video_tracks.push(track);
        s
    }

    /// Frame `f` from the plan for the GPU, and as the CPU renders it.
    fn both(&self, f: i64, scale: f32) -> (Image, Image) {
        let (t, opts) = (FPS.tick_of(f), RenderOptions { scale, ..Default::default() });
        let reference = render_sequence(&self.p, self.seq, t, opts, &self.map);
        (execute_cpu(&plan_frame(&self.p, self.seq, t, opts, DeviceCaps::ALL, &self.map)), reference)
    }

    fn clip(&mut self) -> &mut TrackItem {
        &mut self.p.sequence_mut(self.seq).unwrap().video_tracks[0].items[0]
    }

    /// Frame `f` as the CPU renders it, once the plan for the GPU was checked to show the same.
    fn frame(&self, f: i64, scale: f32) -> Image {
        let (got, reference) = self.both(f, scale);
        let off = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(off < 2e-3, "frame {f} at {scale}: the plan differs from the CPU renderer by {off}");
        reference
    }

    /// The one layer the GPU draws of frame `f`.
    fn layer(&self, f: i64) -> PlanLayer {
        match plan_frame(&self.p, self.seq, FPS.tick_of(f), RenderOptions::default(), DeviceCaps::ALL, &self.map) {
            FramePlan::Layers { mut layers, .. } if layers.len() == 1 => layers.remove(0),
            _ => panic!("not one layer"),
        }
    }
}

/// The columns of the middle row where `img` shows something, in full-size pixels.
fn columns(img: &Image, scale: f32) -> (f32, f32) {
    let y = img.h / 2;
    let on: Vec<usize> = (0..img.w).filter(|x| img.get(*x, y)[3] > 0.5).collect();
    match (on.first(), on.last()) {
        (Some(a), Some(b)) => (*a as f32 / scale, (*b + 1) as f32 / scale),
        _ => (0.0, 0.0),
    }
}

fn close(got: (f32, f32), want: (f32, f32)) -> bool {
    (got.0 - want.0).abs() <= 2.5 && (got.1 - want.1).abs() <= 2.5
}

#[test]
fn a_transform_moves_and_enlarges_a_clip_past_its_own_frame() {
    // (shown at half size: 100 source pixels are 50 on screen)
    for (effects, want) in [
        (vec![transform(100.0, 100.0)], (130.0, 290.0)),
        (vec![transform(0.0, 150.0)], (40.0, 280.0)),
        (vec![transform(-60.0, 150.0)], (10.0, 250.0)),
        // two of them: the second places what the first left
        (vec![transform(100.0, 100.0), transform(0.0, 50.0)], (145.0, 225.0)),
        (vec![transform(400.0, 100.0), transform(-300.0, 100.0)], (130.0, 290.0)),
        // the effects after it work on the picture where it now is
        (vec![transform(100.0, 100.0), effect("gaussian_blur", &[("blurriness", fl(2.0))])], (130.0, 290.0)),
        (vec![transform(100.0, 100.0), effect("lumetri", &[("exposure", fl(-0.5))])], (130.0, 290.0)),
        (vec![transform(0.0, 150.0), effect("ultra_key", &[])], (40.0, 280.0)),
        (vec![transform(100.0, 100.0), effect("gaussian_blur", &[("blurriness", fl(2.0))]), transform(-100.0, 100.0)], (80.0, 240.0)),
        // a crop cuts where it does on the picture (a quarter in from the left: x 120), and the
        // sides it leaves alone stay open
        (vec![transform(100.0, 100.0), effect("crop", &[("left", fl(50.0))])], (160.0, 290.0)),
        (vec![transform(-100.0, 100.0), effect("crop", &[("left", fl(25.0))])], (120.0, 190.0)),
    ] {
        for scale in [1.0, 0.5] {
            let names: Vec<&str> = effects.iter().map(|e| e.effect.as_str()).collect();
            let got = columns(&Scene::red(50.0, effects.clone()).frame(3, scale), scale);
            assert!(close(got, want), "{names:?} at {scale}: {got:?}, not {want:?}");
        }
    }
}

#[test]
fn motion_blur_carries_a_clip_past_its_own_frame() {
    let still = Scene::red(50.0, vec![sliding(240.0, false)]);
    let blurred = Scene::red(50.0, vec![sliding(240.0, true)]);
    let after = Scene::red(50.0, vec![sliding(240.0, true), effect("tint", &[])]);
    for f in [6, 12, 18] {
        // 10 source pixels a frame: 5 on screen
        let want = (80.0 + 5.0 * f as f32, 240.0 + 5.0 * f as f32);
        for (what, s) in [("no shutter", &still), ("its shutter", &blurred), ("an effect after", &after)] {
            let got = columns(&s.frame(f, 1.0), 1.0);
            assert!(close(got, (want.0, want.1.min(320.0))), "frame {f}, {what}: {got:?}, not {want:?}");
        }
        let img = blurred.frame(f, 1.0);
        let soft = (0..320).filter(|x| (0.05..0.95).contains(&img.get(*x, 90)[3])).count();
        assert!(soft >= 3, "frame {f}: the edge is smeared by the movement ({soft} columns)");
    }
}

/// A Transform with nothing after it costs no effect pass: it is part of where the clip is drawn.
#[test]
fn a_transform_at_the_end_places_the_clip() {
    let same = |a: &Image, b: &Image| a.px.iter().zip(&b.px).all(|(a, b)| (a - b).abs() < 1e-4);
    let s = Scene::red(100.0, vec![transform(0.0, 50.0)]);
    assert!(s.layer(3).fx.is_none(), "drawn directly");
    assert!(same(&s.frame(3, 1.0), &Scene::red(50.0, vec![]).frame(3, 1.0)), "Transform's Scale is Motion's");
    // with its Opacity
    let mut faded = transform(0.0, 50.0);
    faded.params.get_mut("opacity").unwrap().value = fl(40.0);
    let a = Scene::red(100.0, vec![faded.clone()]).frame(3, 1.0).get(160, 90)[3];
    assert!((a - 0.4).abs() < 0.01, "{a}");
    // the effects before it still run
    let s = Scene::red(50.0, vec![effect("tint", &[]), transform(100.0, 100.0)]);
    let ops = s.layer(3).fx.expect("tint").ops.clone();
    assert!(!ops.is_empty() && !ops.iter().any(|o| matches!(o, FxOp::Resample(_))), "{ops:?}");
    // one that is off does nothing, on its own or between others
    let off = EffectInstance { enabled: false, ..transform(100.0, 100.0) };
    let s = Scene::red(50.0, vec![transform(60.0, 100.0), off]);
    assert!(close(columns(&s.frame(3, 1.0), 1.0), (110.0, 270.0)));
}

/// The working canvas only grows when more of the picture is to be seen, and keeps its size while
/// the picture moves, so the GPU keeps its textures.
#[test]
fn the_canvas_is_no_larger_than_what_shows() {
    let blur = || effect("tint", &[]);
    // the clip fills the output: what Transform pushes past its frame is out of sight
    let full = Scene::red(100.0, vec![transform(100.0, 150.0), blur()]).layer(3);
    assert_eq!(full.size(), full.fx.as_ref().expect("fx").size);
    let small = Scene::red(50.0, vec![transform(0.0, 300.0), blur()]).layer(3);
    // Motion shows the clip at half size, so the output is two of its pictures across
    let ((w, h), (pw, ph)) = (small.size(), small.fx.as_ref().expect("fx").size);
    assert!(w >= 2 * pw && h >= 2 * ph, "all of the output: {w}x{h} of {pw}x{ph}");
    assert!(w < 2 * pw + 128 && h < 2 * ph + 128, "and little more: {w}x{h} of {pw}x{ph}");
    let slide = Scene::red(50.0, vec![sliding(240.0, true), blur()]);
    let mut sizes: Vec<(u32, u32)> = (4..20).map(|f| slide.layer(f).size()).collect();
    sizes.sort_unstable();
    sizes.dedup();
    assert!(sizes.len() <= 4, "{sizes:?}");
    // out of sight altogether
    let gone = Scene::red(50.0, vec![transform(2000.0, 100.0), blur()]);
    assert!(gone.frame(3, 1.0).px.iter().all(|v| *v == 0.0));
}

#[test]
fn shadows_and_masks_follow_the_picture_out_of_its_frame() {
    let shadow = |dx: f64| {
        let black = ParamValue::Color([0.0, 0.0, 0.0, 1.0]);
        effect("drop_shadow", &[("color", black), ("direction", fl(90.0)), ("distance", fl(dx)), ("opacity", fl(100.0)), ("softness", fl(0.0))])
    };
    let red = |p: [f32; 4]| p[0] > 0.9 && p[3] > 0.9;
    let black = |p: [f32; 4]| p[0] < 0.05 && p[3] > 0.9;
    // the shadow of the moved picture, and the picture moved with its shadow
    for effects in [vec![transform(60.0, 100.0), shadow(60.0)], vec![shadow(60.0), transform(60.0, 100.0)]] {
        let img = Scene::red(50.0, effects).frame(3, 1.0);
        assert!(red(img.get(260, 90)) && black(img.get(285, 90)), "{:?} {:?}", img.get(260, 90), img.get(285, 90));
        assert!(img.get(306, 90)[3] < 0.01 && img.get(100, 90)[3] < 0.01);
    }
    // an opacity mask lies on the picture's plane: x 200..400 of its pixels are 180..280 on screen
    let mut s = Scene::red(50.0, vec![transform(100.0, 100.0)]);
    s.clip().effect_mut("opacity").unwrap().masks.push(Mask::new("m", MaskPath::rect(200.0, 0.0, 400.0, 180.0)));
    let got = columns(&s.frame(3, 1.0), 1.0);
    assert!(close(got, (180.0, 280.0)), "{got:?}");
    // and so does the mask of an effect after the Transform
    let mut invert = effect("invert", &[]);
    invert.masks.push(Mask::new("m", MaskPath::rect(360.0, 0.0, 420.0, 180.0)));
    let img = Scene::red(50.0, vec![transform(100.0, 100.0), invert]).frame(3, 1.0);
    assert!(red(img.get(240, 90)) && !red(img.get(275, 90)), "{:?} {:?}", img.get(240, 90), img.get(275, 90));
    assert!(img.get(275, 90)[3] > 0.9, "the picture is there: {:?}", img.get(275, 90));
}

/// An effect laid out by the picture's own size, after a Transform, still gets the picture's frame.
#[test]
fn an_effect_laid_out_by_the_picture_keeps_the_pictures_frame() {
    let ramp = Scene::red(50.0, vec![effect("ramp", &[])]).frame(3, 1.0);
    let moved = Scene::red(50.0, vec![transform(0.0, 150.0), effect("ramp", &[])]).frame(3, 1.0);
    assert!(close(columns(&moved, 1.0), columns(&ramp, 1.0)));
    let off = ramp.px.iter().zip(&moved.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    assert!(off < 0.02, "the same gradient over a larger picture: {off}");
}

/// The columns a title paints in, any row.
fn painted(img: &Image) -> (usize, usize) {
    let on: Vec<usize> = (0..img.w).filter(|x| (0..img.h).any(|y| img.get(*x, y)[3] > 0.2)).collect();
    (on.first().copied().unwrap_or(0), on.last().copied().unwrap_or(0))
}

#[test]
fn a_title_is_placed_past_its_own_frame() {
    let text = || new_text_layer("KILLS", Vec2::new(200.0, 100.0), 40.0);
    // Motion shows the title's frame at half size (x 80..240)
    let (x0, x1) = painted(&Scene::title(50.0, vec![text(), transform(0.0, 100.0)]).frame(3, 1.0));
    assert!(x0 > 150 && x1 < 245, "{x0}..{x1}");
    let mut stack = vec![
        ("placed", vec![text(), transform(100.0, 100.0)], 50),
        ("with an effect after", vec![text(), transform(100.0, 100.0), effect("tint", &[])], 50),
        ("sliding", vec![text(), sliding(200.0, false)], 50),
        ("sliding, blurred", vec![text(), sliding(200.0, true)], 50),
        ("sliding, an effect after", vec![text(), sliding(200.0, false), effect("tint", &[])], 50),
    ];
    for (what, effects, by) in stack.drain(..) {
        let (a, b) = painted(&Scene::title(50.0, effects).frame(12, 1.0));
        assert!(a.abs_diff(x0 + by) <= 4 && b.abs_diff(x1 + by) <= 4, "{what}: {a}..{b}, not {}..{}", x0 + by, x1 + by);
    }
}

/// A line of text longer than the frame comes into view as a Transform slides it, with a glow of
/// its own or without: the part past the frame was never drawn.
#[test]
fn a_transform_brings_the_text_past_the_frame_into_view() {
    let line = || new_text_layer("ONE TWO THREE FOUR FIVE", Vec2::new(20.0, 100.0), 60.0);
    for under in [vec![], vec![effect("gaussian_blur", &[("blurriness", fl(2.0))])]] {
        for shutter in [false, true] {
            let effects: Vec<EffectInstance> = std::iter::once(line()).chain(under.clone()).chain([sliding(-300.0, shutter)]).collect();
            let s = Scene::title(100.0, effects);
            let (x0, x1) = painted(&s.frame(12, 1.0));
            // (it may start at the space between two words)
            assert!(x0 <= 40 && x1 >= 300, "{} effects under, shutter {shutter}: {x0}..{x1}", under.len());
            // one picture for every frame
            assert!(Arc::ptr_eq(&s.layer(5).frame, &s.layer(12).frame));
        }
    }
}

/// VixL: a title's effects run on the part of its frame that its text covers and they reach, not on all
/// of it, and show the same as on the whole frame: glows, a shadow, a gradient laid out by the frame, a
/// crop, a mask, and a Transform with an effect after it.
#[test]
fn a_titles_effects_run_only_where_its_text_is() {
    const FRAME: (u32, u32) = (1920, 1080);
    // the text is a corner of its frame
    let text = |(x, y): (f64, f64)| new_text_layer("VIXL", Vec2::new(x, y), 90.0);
    let glow = || effect("alpha_glow", &[("glow", fl(30.0))]);
    let blur = |by: f64| effect("gaussian_blur", &[("blurriness", fl(by))]);
    let mut masked = effect("invert", &[]);
    masked.masks.push(Mask::new("m", MaskPath::rect(0.0, 0.0, 420.0, 1080.0)));
    let half = effect("transform", &[("anchor", at(960.0, 540.0)), ("position", at(960.0, 540.0)), ("scale_height", fl(50.0))]);
    let stacks: Vec<(&str, Vec<EffectInstance>)> = vec![
        ("an effect", vec![effect("invert", &[])]),
        ("a glow", vec![glow()]),
        ("glows", vec![glow(), effect("drop_shadow", &[]), effect("wonder_glow", &[("radius", fl(20.0))])]),
        ("a gradient", vec![effect("four_color_gradient", &[]), glow()]),
        ("a ramp", vec![effect("ramp", &[]), blur(8.0)]),
        ("a crop", vec![effect("crop", &[("left", fl(18.0))]), glow()]),
        ("a mask", vec![masked, glow()]),
        ("a pop-in", vec![half, glow()]),
    ];
    // (this one is laid out by the picture's frame, and at 100 % it leaves the picture alone)
    let whole_frame = || effect("gradient", &[("blend", fl(100.0))]);
    let share = |(w, h): (u32, u32)| w as f64 * h as f64 / (FRAME.0 as f64 * FRAME.1 as f64);
    for (what, effects) in stacks {
        // (the second one so near the corner that its glow is cut there)
        for place in [(300.0, 200.0), (1640.0, 1010.0)] {
            // moving, so that its effects are run on every frame
            let moving = |over: Vec<EffectInstance>| {
                let mut t = text(place);
                let p = t.params.get_mut("position").unwrap();
                p.put_keyframe(Tick::ZERO, at(place.0, place.1));
                p.put_keyframe(FPS.tick_of(24), at(place.0 + 48.0, place.1));
                Scene::title_in(FRAME, 100.0, [t].into_iter().chain(over).chain(effects.clone()).collect())
            };
            let s = moving(vec![]);
            let l = s.layer(3);
            let fx = l.fx.as_ref().expect("on the GPU");
            let mut size = fx.size;
            let mut largest = share(size);
            for op in &fx.ops {
                size = op.size_after(size);
                largest = largest.max(share(size));
            }
            assert!(largest < 0.35, "{what} at {place:?}: works on {largest:.2} of the frame");
            let (part, whole) = (s.frame(3, 1.0), moving(vec![whole_frame()]).frame(3, 1.0));
            let worst = part.px.iter().zip(&whole.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            assert!(worst < 2e-3, "{what} at {place:?}: {worst} off the whole frame's");
            assert!(part.px.iter().any(|v| *v > 0.1), "{what} at {place:?}: nothing shows");
        }
    }
}

/// Sum of a picture's coverage: its area in full-size pixels.
fn area(img: &Image, scale: f32) -> f32 {
    img.px.as_chunks::<4>().0.iter().map(|p| p[3]).sum::<f32>() / (scale * scale)
}

/// `e` alone, then with effects after it that need it drawn on a canvas of its own.
fn followed(e: &EffectInstance) -> impl Iterator<Item = Vec<EffectInstance>> {
    [None, Some("tint"), Some("gaussian_blur")].into_iter().map(|after| [Some(e.clone()), after.map(|id| effect(id, &[]))].into_iter().flatten().collect())
}

/// Wiggle and the other effects that move or turn a picture do not cut it at its own frame.
#[test]
fn a_picture_that_wiggles_is_not_cut_at_its_own_frame() {
    // (at a quarter of its size, 80×45 on screen, far from the sequence's edges)
    let (amount, blur) = (("amount", fl(60.0)), ("motion_blur", fl(100.0)));
    let slide = [("from", at(-200.0, 60.0)), ("to", at(200.0, -60.0)), blur.clone()];
    let mut cut = Vec::new();
    for e in [
        effect("wiggle", std::slice::from_ref(&amount)),
        effect("wiggle", &[amount.clone(), ("rotation", fl(25.0)), ("frequency", fl(5.0))]),
        effect("camera_shake", &[amount.clone(), ("rotation", fl(20.0)), ("zoom", fl(0.0))]),
        effect("camera_shake", &[amount, ("zoom", fl(0.0)), blur]),
        effect("move", &slide[..2]),
        effect("move", &slide),
        effect("spin", &[]),
        effect("rotate_3d", &[("rot_z", fl(40.0)), ("perspective", fl(0.0))]),
    ] {
        for scale in [1.0, 0.5] {
            let whole = area(&Scene::red(25.0, vec![]).frame(0, scale), scale);
            for effects in followed(&e) {
                let names: Vec<&str> = effects.iter().map(|e| e.effect.as_str()).collect();
                let s = Scene::red(25.0, effects.clone());
                for f in [2, 9, 17, 30, 43] {
                    let shows = area(&s.frame(f, scale), scale) / whole;
                    if (shows - 1.0).abs() > 0.012 {
                        cut.push(format!("{names:?} at {scale}, frame {f}: {:.1} % of the picture shows", shows * 100.0));
                    }
                }
            }
        }
    }
    assert!(cut.is_empty(), "{cut:#?}");
    // with nothing after it, it costs no effect pass
    assert!(Scene::red(25.0, vec![effect("wiggle", &[])]).layer(9).fx.is_none());
}

/// Nor do those that enlarge it, or pin its corners past its frame.
#[test]
fn a_picture_that_grows_past_its_own_frame_is_whole() {
    let grow = effect("grow", &[("from", fl(50.0)), ("to", fl(200.0))]);
    let shrink = effect("shrink", &[("from", fl(200.0)), ("to", fl(50.0))]);
    let pin = |x: f64, y: f64| at(x, y);
    let corners = [("upper_left", pin(-60.0, -40.0)), ("upper_right", pin(380.0, 0.0)), ("lower_right", pin(320.0, 180.0)), ("lower_left", pin(0.0, 180.0))];
    // (twice the area between the four corners, over that of the picture's own)
    let quad =
        ((-60.0 * 0.0 - 380.0 * -40.0) + (380.0 * 180.0 - 320.0 * 0.0) + (320.0 * 180.0 - 0.0 * 180.0) + (0.0 * -40.0 - -60.0 * 180.0)) / (2.0 * 320.0 * 180.0);
    let whole = area(&Scene::red(25.0, vec![]).frame(0, 1.0), 1.0);
    for (e, size) in
        [(grow, (|p: f32| (0.5 + 1.5 * p).powi(2)) as fn(f32) -> f32), (shrink, |p| (2.0 - 1.5 * p).powi(2)), (effect("corner_pin", &corners), |_| 0.0)]
    {
        for effects in followed(&e) {
            let s = Scene::red(25.0, effects);
            for f in [0, 12, 24, 47] {
                let want = if e.effect == "corner_pin" { quad } else { size(f as f32 / 48.0) };
                let shows = area(&s.frame(f, 1.0), 1.0) / whole;
                assert!((shows / want - 1.0).abs() < 0.03, "{} at frame {f}: {shows}, not {want}", e.effect);
            }
        }
    }
}

/// A picture that wiggled out of its frame is pinned as a whole: what shows is as large as the geometry
/// says.
#[test]
fn what_wiggled_out_of_the_frame_is_pinned_too() {
    use crate::vfx::distort::{h_apply, moves, square_to_quad};
    let wiggle = effect("wiggle", &[("amount", fl(60.0)), ("rotation", fl(25.0)), ("frequency", fl(5.0))]);
    let corners = [Vec2::new(-60.0, -40.0), Vec2::new(380.0, 0.0), Vec2::new(320.0, 180.0), Vec2::new(0.0, 180.0)];
    let ids = ["upper_left", "upper_right", "lower_right", "lower_left"];
    let pinned: Vec<(&str, ParamValue)> = ids.into_iter().zip(corners.map(|c| at(c.x, c.y))).collect();
    let s = Scene::red(25.0, vec![wiggle.clone(), effect("corner_pin", &pinned)]);
    let whole = area(&Scene::red(25.0, vec![]).frame(0, 1.0), 1.0);
    let pin = square_to_quad(corners);
    for f in [2, 9, 17, 30, 43] {
        let item = &s.p.sequence(s.seq).unwrap().video_tracks[0].items[0];
        let cx = source_cx(&s.p, s.p.sequence(s.seq).unwrap(), item, FPS.tick_of(f));
        let (m, _) = moves(&wiggle, &cx, 320, 180).unwrap()[0];
        let quad = [(0.0, 0.0), (320.0, 0.0), (320.0, 180.0), (0.0, 180.0)].map(|(x, y)| {
            let p = m.apply(Vec2::new(x, y));
            h_apply(&pin, p.x / 320.0, p.y / 180.0).unwrap()
        });
        let twice: f64 = (0..4).map(|i| (quad[i], quad[(i + 1) % 4])).map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum();
        let (want, shows) = (twice as f32 / (2.0 * 320.0 * 180.0), area(&s.frame(f, 1.0), 1.0) / whole);
        assert!((shows / want - 1.0).abs() < 0.03, "frame {f}: {shows}, not {want}");
    }
}

/// Every effect the GPU runs shows on it what it does on the CPU, all through the clip: on media, on a
/// title whose text moves, and on an adjustment layer. (Those that run from the clip's start to its
/// end stood still on the GPU when it was not told how long the clip is.)
#[test]
fn every_effect_on_the_gpu_plays_as_on_the_cpu() {
    let gpu: Vec<&str> = filmcraft_project::effect_defs().iter().map(|d| d.id).filter(|id| crate::gpufx::on_gpu(id)).collect();
    assert!(gpu.len() > 70, "{}", gpu.len());
    let mut moves = std::collections::BTreeSet::new();
    let mut off = Vec::new();
    for id in gpu {
        let mut e = find_effect(id).unwrap().instance();
        filmcraft_project::resolve_auto_points(&mut e, (W, H), (W, H));
        for (what, s) in [("media", Scene::sea(vec![e.clone()])), ("title", Scene::drifting(vec![e.clone()])), ("adjustment", Scene::adjusted(e.clone()))] {
            let mut seen: Option<Image> = None;
            for f in [1, 20, 46] {
                let (got, reference) = s.both(f, 0.5);
                let worst = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
                if worst > 2e-3 {
                    off.push(format!("{id} on {what}, frame {f}: {worst}"));
                }
                if what == "adjustment" && seen.as_ref().is_some_and(|s| s.px != reference.px) {
                    moves.insert(id);
                }
                seen = Some(reference);
            }
        }
    }
    assert!(off.is_empty(), "{off:#?}");
    for id in ["wiggle", "camera_shake", "move", "spin", "grow", "shrink", "noise"] {
        assert!(moves.contains(id), "{id} moves on an adjustment layer: {moves:?}");
    }
}

/// An effect among a moving title's layers that reads more than the picture keeps the title on the CPU.
#[test]
fn a_timecode_among_a_moving_titles_layers_shows_the_time() {
    let mut time = effect("metadata_burnin", &[]);
    filmcraft_project::graphic_stack::set_group(&mut time, 0);
    let mut s = Scene::drifting(vec![time, new_text_layer("ON TOP", Vec2::new(40.0, 60.0), 20.0), effect("tint", &[])]);
    let (a, b) = (s.frame(3, 1.0), s.frame(4, 1.0));
    assert!(a.px != b.px);
    s.clip().effects.retain(|e| e.effect != "metadata_burnin");
    assert!(s.frame(3, 1.0).px != a.px, "the timecode was there");
}
