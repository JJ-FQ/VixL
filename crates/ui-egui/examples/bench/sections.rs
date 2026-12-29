//! The benchmark sections. Each returns one JSON row per measured case.

use std::sync::Arc;
use std::time::{Duration, Instant};

use filmcraft_engine::Session;
use filmcraft_project::{ItemId, Project, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use filmcraft_ui_egui::frames::{FrameServer, process_cpu_time};
use serde_json::{Value, json};

use crate::Opts;
use crate::fixtures::fixture;
use crate::playback::{self, Bench, Display, load_avg, ms, pct};

/// The GPU export frame renderer factory the bench registers for the export section (the app and
/// CLI register the same thing at startup): filmcraft-gpu's off-screen compositor behind
/// filmcraft-export's frame-renderer hook.
fn gpu_export_frame_renderer_factory() -> Option<Box<dyn filmcraft_export::FrameRenderer>> {
    struct R(filmcraft_gpu::ExportRenderer);
    impl filmcraft_export::FrameRenderer for R {
        fn render(
            &mut self,
            project: &filmcraft_project::Project,
            seq: ItemId,
            t: Tick,
            opts: filmcraft_render::RenderOptions,
            sources: &dyn filmcraft_render::SourceProvider,
        ) -> Option<filmcraft_render::Image> {
            self.0.render(project, seq, t, opts, sources)
        }

        fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
            self.0.caps()
        }

        fn render_rgba8(
            &mut self,
            project: &filmcraft_project::Project,
            seq: ItemId,
            t: Tick,
            opts: filmcraft_render::RenderOptions,
            sources: &dyn filmcraft_render::SourceProvider,
        ) -> Option<(usize, usize, Vec<u8>)> {
            self.0.render_rgba8(project, seq, t, opts, sources)
        }
    }
    filmcraft_gpu::ExportRenderer::new().map(|r| Box::new(R(r)) as Box<dyn filmcraft_export::FrameRenderer>)
}

fn median(v: &[f64]) -> f64 {
    pct(v, 0.5)
}

fn cpu_now() -> Duration {
    process_cpu_time().unwrap_or_default()
}

// ------------------------------------------------------------------------------------ decode

/// (fixture, codec, size)
const DECODE: &[(&str, &str, &str)] = &[
    ("dec_h264_1080.mp4", "H.264", "1080p"),
    ("dec_h264_2160.mp4", "H.264", "2160p"),
    ("dec_hevc_1080.mp4", "HEVC", "1080p"),
    ("dec_hevc_2160.mp4", "HEVC", "2160p"),
    ("dec_hevc10_2160.mp4", "HEVC Main 10", "2160p"),
    ("dec_vp9_1080.webm", "VP9", "1080p"),
    ("dec_vp9_2160.webm", "VP9", "2160p"),
    ("dec_av1_1080.mp4", "AV1", "1080p"),
    ("dec_av1_2160.mp4", "AV1", "2160p"),
    ("dec_prores_1080.mov", "ProRes 422 HQ", "1080p"),
    ("dec_prores_2160.mov", "ProRes 422 HQ", "2160p"),
];

/// Sequential decode of every frame through the media stack (container source, GOP cache,
/// decoder, frame conversion), as playback reads a clip. A fresh source per repeat.
pub fn decode(o: &Opts) -> Vec<Value> {
    let mut rows = Vec::new();
    for &(name, codec, size) in DECODE.iter().filter(|d| o.wants(d.0)) {
        let Some(path) = fixture(name) else {
            eprintln!("decode {name}: skipped (fixture unavailable)");
            continue;
        };
        let bytes: Arc<[u8]> = std::fs::read(&path).expect("read fixture").into();
        let mut fps = Vec::new();
        let mut cpu = Vec::new();
        let mut first = Vec::new();
        let mut frames = 0;
        let mut rate = FrameRate::FPS_23_976;
        let hw0 = filmcraft_codecs::hw::hw_stats();
        for _ in 0..o.repeat {
            let src = match filmcraft_codecs::open_bytes(name, bytes.clone()) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("decode {name}: {e}");
                    break;
                }
            };
            rate = src.info().frame_rate();
            let n = rate.frame_at(src.info().duration).max(1);
            let n = if o.quick { n.min(48) } else { n };
            frames = n;
            let (t0, c0) = (Instant::now(), cpu_now());
            for f in 0..n {
                if let Err(e) = src.video_frame(filmcraft_media::FrameRequest::full(rate.tick_of(f))) {
                    eprintln!("decode {name} frame {f}: {e}");
                    break;
                }
                if f == 0 {
                    first.push(ms(t0.elapsed()));
                }
            }
            let dt = t0.elapsed().as_secs_f64();
            fps.push(n as f64 / dt);
            cpu.push(ms(cpu_now() - c0) / n as f64);
        }
        if fps.is_empty() {
            continue;
        }
        let best = fps.iter().cloned().fold(0.0, f64::max);
        let hw = filmcraft_codecs::hw::hw_stats();
        let row = json!({
            "fixture": name, "codec": codec, "size": size, "frames": frames,
            "fps": best, "fps_min": fps.iter().cloned().fold(f64::MAX, f64::min), "fps_runs": fps,
            "cpu_ms_per_frame": median(&cpu), "first_frame_ms": median(&first), "realtime": best / rate.as_f64(),
            "decode_threads": rayon::current_num_threads(), "load": load_avg(),
            // OS hardware decoder activity during this row: pictures, decoders created, mid-stream
            // fallbacks, streams handed to software (all zero with --hw off)
            "hw_frames": hw.frames - hw0.frames, "hw_sessions": hw.sessions - hw0.sessions,
            "hw_fallbacks": hw.fallbacks - hw0.fallbacks, "hw_declined": hw.declined - hw0.declined,
        });
        eprintln!("decode {name}: {best:.1} fps");
        rows.push(row);
    }
    rows
}

// ------------------------------------------------------------------------------------ seek

/// Cold seeks through the media stack, the three catch-up modes interleaved per target so they
/// see the same machine load: `full` (decode every picture from the keyframe), `keep 2 s` (what a
/// scrub request does: skip non-reference pictures more than 2 s before the target) and `late`
/// (playback catching up: skip every non-reference picture before the target). A fresh source per
/// seek (cold GOP cache). CPU time and samples decoded do not depend on load; wall time does.
pub fn seek(o: &Opts) -> Vec<Value> {
    let seeks = if o.quick { 4 } else { 12 };
    let modes: [(&str, Option<Tick>); 3] = [("full", None), ("keep 2 s", Some(Tick::from_seconds_f64(2.0))), ("late", Some(Tick::ZERO))];
    let mut rows = Vec::new();
    for name in ["a1080.mp4", "a2160.mp4", "hevc2160.mp4"].into_iter().filter(|n| o.wants(n)) {
        let Some(path) = fixture(name) else {
            eprintln!("seek {name}: skipped (fixture unavailable)");
            continue;
        };
        let bytes: Arc<[u8]> = std::fs::read(&path).expect("read fixture").into();
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let (mut wall, mut cpu, mut dec, mut skip) = ([vec![], vec![], vec![]], [vec![], vec![], vec![]], [0u64; 3], [0u64; 3]);
        for _ in 0..seeks {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            for (m, (_, margin)) in modes.iter().enumerate() {
                let src = filmcraft_codecs::open_bytes(name, bytes.clone()).expect("open");
                let rate = src.info().frame_rate();
                let n = rate.frame_at(src.info().duration).max(1);
                let t = rate.tick_of((rng % n as u64) as i64);
                let (g0, t0, c0) = (filmcraft_codecs::gop_stats(), Instant::now(), cpu_now());
                filmcraft_media::cancel::with_catch_up(*margin, || src.video_frame(filmcraft_media::FrameRequest::full(t))).expect("frame");
                wall[m].push(ms(t0.elapsed()));
                cpu[m].push(ms(cpu_now() - c0));
                let g = filmcraft_codecs::gop_stats() - g0;
                dec[m] += g.decoded;
                skip[m] += g.skipped;
            }
        }
        for (m, (mode, _)) in modes.iter().enumerate() {
            let row = json!({
                "fixture": name, "mode": mode, "seeks": seeks,
                "p50_ms": pct(&wall[m], 0.5), "p95_ms": pct(&wall[m], 0.95), "cpu_ms_mean": cpu[m].iter().sum::<f64>() / seeks as f64,
                "decoded_per_seek": dec[m] as f64 / seeks as f64, "skipped_per_seek": skip[m] as f64 / seeks as f64, "load": load_avg(),
            });
            eprintln!("seek {name} {mode}: p50 {:.0} ms, CPU {:.0} ms", pct(&wall[m], 0.5), cpu[m].iter().sum::<f64>() / seeks as f64);
            rows.push(row);
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ playback

fn new_bench(s: &Session, seconds: f64) -> Bench {
    let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), FrameServer::default_workers());
    server.set_profiling(true);
    Bench { server, refresh_hz: 60.0, seconds, draft: false }
}

/// Program-monitor playback through the real scheduler (see `playback.rs`), frames shown vs
/// dropped over N seconds.
pub fn playback(o: &Opts) -> Vec<Value> {
    let seconds = if o.quick { 4.0 } else { 8.0 };
    // (scenario, resolution, scale, draft decoding)
    let cases: &[(&str, &str, f32, bool)] = &[
        ("h264-1080", "full", 1.0, false),
        ("stack3", "full", 1.0, false),
        ("stack3-blend", "full", 1.0, false),
        ("stack3-fx", "full", 1.0, false),
        ("h264-2160", "full", 1.0, false),
        ("h264-2160", "half", 0.5, false),
        ("h264-2160", "half draft", 0.5, true),
        ("h264-2160", "quarter", 0.25, false),
        ("h264-2160", "quarter draft", 0.25, true),
        ("hevc-2160", "full", 1.0, false),
        ("hevc-2160", "half", 0.5, false),
        ("hevc-2160", "half draft", 0.5, true),
        ("vp9-2160", "full", 1.0, false),
        ("vp9-2160", "half", 0.5, false),
        ("vp9-2160", "half draft", 0.5, true),
        ("av1-2160", "full", 1.0, false),
        ("av1-2160", "half", 0.5, false),
        ("av1-2160", "half draft", 0.5, true),
    ];
    let mut rows = Vec::new();
    for &(scenario, res, scale, draft) in cases.iter().filter(|c| o.wants(&format!("{} {}", c.0, c.1))) {
        let Some((s, seq)) = playback::scenario_session(scenario) else {
            eprintln!("playback {scenario}: skipped (fixtures unavailable)");
            continue;
        };
        let fps = s.project.sequence(seq).map(|q| q.settings.frame_rate.as_f64()).unwrap_or(24.0);
        for rep in 0..o.repeat {
            // A fresh frame server per run: caches start cold, as after opening a project.
            let mut bench = new_bench(&s, seconds);
            bench.draft = draft;
            let mut display = Display::new(o.gpu);
            let path = if display.gpu_available() { "gpu" } else { "cpu" };
            let hw0 = filmcraft_codecs::hw::hw_stats();
            let r = bench.play(&s, seq, &mut display, scale, Tick::ZERO, &format!("{scenario} {res} #{}", rep + 1));
            let mut v = playback::to_json(&r, scenario, res, path);
            let frames = (r.shown + r.dropped).max(1) as f64;
            v["drop_pct"] = json!(100.0 * r.dropped as f64 / frames);
            v["decode_ms"] = json!(r.src_wall.iter().sum::<f64>() / r.jobs.max(1) as f64);
            v["ui_p95_ms"] = json!(pct(&r.present, 0.95));
            v["seeks"] = json!(r.gop.seeks);
            v["skipped"] = json!(r.gop.skipped);
            v["draft_frames"] = json!(r.gop.draft);
            // OS hardware decoder activity during the run (zero with --hw off)
            let hw = filmcraft_codecs::hw::hw_stats();
            v["hw_frames"] = json!(hw.frames - hw0.frames);
            v["hw_sessions"] = json!(hw.sessions - hw0.sessions);
            v["hw_fallbacks"] = json!(hw.fallbacks - hw0.fallbacks);
            v["load"] = json!(r.load);
            v["cores_needed"] = json!(r.process_cpu / frames * fps / 1000.0);
            eprintln!("playback {scenario} {res}: {}/{} shown/dropped (load {})", r.shown, r.dropped, r.load);
            rows.push(v);
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ scrub

/// Scrubbing: random seeks and playhead drags at full resolution; time until the exact frame
/// under the playhead is on screen.
pub fn scrub(o: &Opts) -> Vec<Value> {
    let (seeks, drags) = if o.quick { (8, 3) } else { (24, 8) };
    let mut rows = Vec::new();
    for scenario in ["h264-1080", "h264-2160", "hevc-2160"].into_iter().filter(|s| o.wants(s)) {
        let Some((s, seq)) = playback::scenario_session(scenario) else {
            eprintln!("scrub {scenario}: skipped (fixtures unavailable)");
            continue;
        };
        for _ in 0..o.repeat {
            let bench = new_bench(&s, 0.0);
            let mut display = Display::new(o.gpu);
            let r = bench.scrub(&s, seq, &mut display, 1.0, playback::ScrubPlan { seeks, drags, drag_frames: 24, timeout: Duration::from_secs(8) });
            let positions = (seeks + drags) as f64;
            let row = json!({
                "scenario": scenario,
                "seek_p50_ms": pct(&r.seek_ms, 0.5), "seek_p95_ms": pct(&r.seek_ms, 0.95), "seek_max_ms": pct(&r.seek_ms, 1.0),
                "settle_p50_ms": pct(&r.settle_ms, 0.5), "settle_p95_ms": pct(&r.settle_ms, 0.95),
                "drag_shown_pct": 100.0 * r.drag_shown as f64 / r.drag_steps.max(1) as f64,
                "timeouts": r.timeouts, "gop_seeks": r.gop.seeks, "decoded": r.gop.decoded, "skipped": r.gop.skipped,
                "decoded_per_seek": r.gop.decoded as f64 / positions, "process_cpu_ms": r.process_cpu_ms, "load": r.load,
            });
            eprintln!("scrub {scenario}: seek p50 {:.0} ms p95 {:.0} ms (load {})", pct(&r.seek_ms, 0.5), pct(&r.seek_ms, 0.95), r.load);
            rows.push(row);
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ big projects

/// A sequence of 20 tracks (12 video, 8 audio) × 50 clips = 1000 clips of the small clip fixture,
/// 1–3 s each with small gaps, varied source in-points. Returns the sequence and its clip count.
pub fn big_sequence(s: &mut Session, item: ItemId, name: &str, seed: u64) -> (ItemId, usize) {
    let rate = FrameRate::FPS_23_976;
    let src_frames = rate.frame_at(Tick::from_seconds_f64(19.0));
    let mut rng = seed | 1;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    s.edit("bench sequence", |p: &mut Project, st| {
        let settings = SequenceSettings { width: 1920, height: 1080, frame_rate: rate, ..SequenceSettings::default() };
        let seq = p.new_sequence(name, settings, 12, 8, None);
        let mut clips = 0;
        for t in 0..20 {
            let kind = if t < 12 { TrackKind::Video } else { TrackKind::Audio };
            let mut at = (next() % 24) as i64;
            let mut items = Vec::new();
            for _ in 0..50 {
                let len = 24 + (next() % 48) as i64;
                let src_in = (next() % (src_frames - len) as u64) as i64;
                let mut it =
                    p.make_track_item(item, kind, rate.tick_of(at), TimeRange::new(rate.tick_of(src_in), rate.tick_of(len)), rate).expect("track item");
                // "auto" (NaN) Motion points resolve against the frame, as the edit commands do
                for e in &mut it.effects {
                    filmcraft_project::resolve_auto_points(e, (1920, 1080), (640, 360));
                }
                items.push(it);
                at += len + (next() % 12) as i64;
                clips += 1;
            }
            let q = p.sequence_mut(seq).expect("seq");
            if t < 12 {
                q.video_tracks[t].items = items;
            } else {
                q.audio_tracks[t - 12].items = items;
            }
        }
        st.active_sequence = Some(seq);
        st.open_sequences = vec![seq];
        st.playheads.insert(seq, Tick::ZERO);
        Ok((seq, clips))
    })
    .expect("big sequence")
}

// ------------------------------------------------------------------------------------ timeline UI

struct Ui {
    harness: egui_kittest::Harness<'static, filmcraft_ui_egui::FilmcraftApp>,
    tx: std::sync::mpsc::Sender<filmcraft_ui_egui::control::ControlRequest>,
}

impl Ui {
    fn frame(&mut self) {
        let ctx = self.harness.ctx.clone();
        let mut raw = std::mem::take(self.harness.input_mut());
        eframe::App::raw_input_hook(self.harness.state_mut(), &ctx, &mut raw);
        *self.harness.input_mut() = raw;
        self.harness.step();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = filmcraft_ui_egui::control::ControlRequest::new(method, params.clone());
        self.tx.send(req).expect("control");
        for _ in 0..600 {
            self.frame();
            if let Ok(v) = reply.try_recv() {
                return v;
            }
        }
        panic!("no reply to {method} {params}");
    }
}

/// Timeline UI frame time with a 1000-clip / 20-track sequence: the real app under
/// `egui_kittest` (no window), per frame: app update (layout + painting), tessellation, and the
/// wgpu render of the frame when a GPU adapter exists.
pub fn timeline(o: &Opts) -> Vec<Value> {
    let Some(path) = fixture("clip360.mp4") else {
        eprintln!("timeline: skipped (fixture unavailable)");
        return Vec::new();
    };
    let gpu = o.gpu && Display::new(true).gpu_available();
    let frames = if o.quick { 40 } else { 120 };
    let mut rows = Vec::new();
    for _ in 0..o.repeat {
        let mut s = Session::default();
        let item = playback::import(&mut s, &path);
        let (_, clips) = big_sequence(&mut s, item, "Timeline 1000", 7);
        let (tx, rx) = std::sync::mpsc::channel();
        let app = filmcraft_ui_egui::FilmcraftApp::new(s).with_control(rx);
        let mut b = egui_kittest::Harness::builder().with_size(egui::vec2(1920.0, 1080.0)).with_max_steps(100_000);
        if gpu {
            b = b.wgpu();
        }
        let harness = b.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let mut ui = Ui { harness, tx };
        for _ in 0..8 {
            ui.frame();
        }
        ui.call("ui.set", json!({"timeline": {"videoTrackHeight": 34, "audioTrackHeight": 30}}));
        for (view, setup) in
            [("fit: all 1000 clips", json!({"timeline": {"fit": true}})), ("zoomed, scrolling", json!({"timeline": {"pps": 120.0, "scroll": 0.0}}))]
        {
            ui.call("ui.set", setup);
            // settle the zoom animation, let thumbnails and waveforms arrive
            let t_settle = Instant::now();
            while t_settle.elapsed() < Duration::from_millis(if o.quick { 800 } else { 2500 }) {
                ui.frame();
                std::thread::sleep(Duration::from_millis(5));
            }
            let (mut upd, mut tess, mut rend, mut total) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let mut vertices = 0usize;
            let mut shapes = 0usize;
            let scrolling = view.starts_with("zoomed");
            for i in 0..frames {
                // Pointer moving over the timeline (hover feedback), and a scroll step when zoomed.
                let x = 300.0 + (i as f32 * 13.0) % 1500.0;
                ui.harness.hover_at(egui::pos2(x, 820.0));
                if scrolling {
                    let tl = &mut ui.harness.state_mut().ui.timeline;
                    tl.target_scroll += 0.2;
                    tl.scroll = tl.target_scroll;
                }
                let t0 = Instant::now();
                ui.frame();
                let u = ms(t0.elapsed());
                let out = ui.harness.output();
                shapes = out.shapes.len();
                let t1 = Instant::now();
                let prims = ui.harness.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                let te = ms(t1.elapsed());
                vertices = prims
                    .iter()
                    .map(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                        _ => 0,
                    })
                    .sum();
                let r = if gpu {
                    let t2 = Instant::now();
                    let _ = ui.harness.render();
                    Some(ms(t2.elapsed()))
                } else {
                    None
                };
                upd.push(u);
                tess.push(te);
                total.push(u + r.unwrap_or(te));
                if let Some(r) = r {
                    rend.push(r);
                }
            }
            eprintln!("timeline {view}: update p50 {:.2} ms, p95 {:.2} ms", pct(&upd, 0.5), pct(&upd, 0.95));
            rows.push(json!({
                "view": view, "clips": clips, "frames": frames, "gpu": gpu,
                "update_p50_ms": pct(&upd, 0.5), "update_p95_ms": pct(&upd, 0.95),
                "tess_p50_ms": pct(&tess, 0.5), "tess_p95_ms": pct(&tess, 0.95),
                "render_p50_ms": pct(&rend, 0.5), "render_p95_ms": pct(&rend, 0.95),
                "total_p50_ms": pct(&total, 0.5), "total_p95_ms": pct(&total, 0.95),
                "shapes": shapes, "vertices": vertices, "load": load_avg(),
            }));
        }
    }
    rows
}

/// VixL: the whole app while its Program monitor plays a `vixl-1440` / `vixl-shorts` edit at
/// 1/2 and 1/8 resolution with the title clip selected (Effect Controls lists its effects and
/// keyframe lanes): the UI pass (update: layout and painting, monitor compositing included) and
/// tessellation per frame at a 60 Hz pace, and the frames the monitor showed and dropped.
pub fn ui_play(o: &Opts) -> Vec<Value> {
    let gpu = o.gpu && Display::new(true).gpu_available();
    let mut rows = Vec::new();
    for name in ["vixl-1440", "vixl-shorts"] {
        for res in ["1/2", "1/8"] {
            let Some((mut s, seq)) = playback::scenario_session(name) else {
                eprintln!("ui-play: {name} skipped (fixtures unavailable)");
                continue;
            };
            let title = s.project.sequence(seq).and_then(|q| q.video_tracks.get(2)).and_then(|t| t.items.first()).map(|c| c.id.0);
            if let Some(c) = title {
                let _ = s.execute("timeline.select", json!({"clips": [c]}));
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let mut app = filmcraft_ui_egui::FilmcraftApp::new(s).with_control(rx);
            // timing only: the accessibility checks have their own tests
            let mut b = egui_kittest::Harness::builder().with_size(egui::vec2(1920.0, 1080.0)).with_max_steps(100_000).with_accessibility_check(false);
            if gpu {
                b = b.wgpu();
            }
            let harness = b.build_eframe(move |cc| {
                filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
                // the Program monitor composites on the GPU, as in the app
                if let Some(rs) = cc.wgpu_render_state.clone() {
                    app.set_wgpu(rs);
                }
                app
            });
            let mut ui = Ui { harness, tx };
            for _ in 0..8 {
                ui.frame();
            }
            ui.call("ui.set", json!({"playbackRes": res}));
            // let the paused frame, thumbnails and waveforms arrive
            let settle = Instant::now();
            while settle.elapsed() < Duration::from_millis(1500) {
                ui.frame();
                std::thread::sleep(Duration::from_millis(5));
            }
            ui.call("ui.playback", json!({"action": "play"}));
            let (mut upd, mut tess) = (Vec::new(), Vec::new());
            let period = Duration::from_secs_f64(1.0 / 60.0);
            let start = Instant::now();
            let mut next = start;
            while start.elapsed() < Duration::from_secs(if o.quick { 3 } else { 6 }) {
                let t0 = Instant::now();
                ui.frame();
                upd.push(ms(t0.elapsed()));
                let out = ui.harness.output();
                let t1 = Instant::now();
                let _ = ui.harness.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                tess.push(ms(t1.elapsed()));
                next += period;
                if let Some(wait) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            let stats = ui.call("perf.stats", json!({}));
            let st = &stats["result"];
            let pb = &st["playback"];
            let fr = &st["frames"];
            eprintln!(
                "ui-play {name} {res}: update p50 {:.2} ms, p95 {:.2} ms; tess p50 {:.2}; shown {} dropped {}; render cost {:.1} ms",
                pct(&upd, 0.5),
                pct(&upd, 0.95),
                pct(&tess, 0.5),
                pb["shown"],
                pb["dropped"],
                fr["renderCostMs"].as_f64().unwrap_or(0.0)
            );
            ui.call("ui.playback", json!({"action": "stop"}));
            rows.push(json!({
                "scenario": name, "res": res, "gpu": gpu, "frames": upd.len(),
                "update_p50_ms": pct(&upd, 0.5), "update_p95_ms": pct(&upd, 0.95),
                "tess_p50_ms": pct(&tess, 0.5),
                "shown": pb["shown"], "dropped": pb["dropped"], "slowest": pb["slowest"],
                "render_cost_ms": fr["renderCostMs"], "load": load_avg(),
            }));
        }
    }
    rows
}

/// VixL: the pictures [`ui_trim`]'s drag asks for as GPU frame plans, which the app makes on a
/// machine with a GPU: the same moves of the same edge, asked for as the Program monitor asks for
/// them (`ui_trim` itself composites on the CPU where there is no GPU).
fn trim_plans(s: &Session, seq: filmcraft_project::ItemId, clip: filmcraft_project::ClipId, secs: f64) -> Value {
    use filmcraft_engine::trim_preview::{EdgeDrag, preview};
    use filmcraft_ui_egui::frames::{FrameKey, FrameServer, Target};
    let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), FrameServer::default_workers());
    let rate = s.sequence_rate();
    let drag = EdgeDrag::Trim { clip, edge: filmcraft_edit::Edge::Out, mode: filmcraft_edit::TrimMode::Regular, linked: true };
    let scale = 0.4;
    let target = Target::SequencePlan(seq, filmcraft_render::plan::DeviceCaps::ALL);
    let mut revisions: std::collections::HashMap<i64, u64> = Default::default();
    let mut asked: Vec<FrameKey> = Vec::new();
    let (mut off, mut cost, mut shown, mut gaps) = (Vec::new(), Vec::new(), None, Vec::new());
    let (start, mut next) = (Instant::now(), Instant::now());
    let (mut pictures, mut near, mut last) = (0usize, 0usize, Instant::now());
    let gop0 = filmcraft_codecs::gop_stats();
    while start.elapsed().as_secs_f64() < secs {
        let phase = (start.elapsed().as_secs_f64() / 1.5) % 2.0;
        let frames = -((1.0 - (phase - 1.0).abs()) * 120.0) as i64;
        let t0 = Instant::now();
        let Ok(p) = preview(s, drag, rate.tick_of(frames)) else { break };
        cost.push(ms(t0.elapsed()));
        let revision = *revisions.entry(frames).or_insert_with(|| filmcraft_engine::next_stamp(s.revision));
        let key = FrameKey { target, frame: rate.frame_at(p.time), size: 400, revision, draft: true };
        server.request_following(key, p.time, scale, &p.project);
        // half a second on, as the edge moves
        let to = frames + if phase < 1.0 { -40 } else { 40 };
        if let Ok(p) = preview(s, drag, rate.tick_of(to)) {
            let revision = *revisions.entry(to).or_insert_with(|| filmcraft_engine::next_stamp(s.revision));
            server.request_ahead(FrameKey { frame: rate.frame_at(p.time), revision, ..key }, p.time, scale, &p.project);
        }
        asked.retain(|k| *k != key);
        asked.push(key);
        if let Some(k) = asked.iter().rev().take(64).find(|k| server.get_plan(k).is_some()) {
            if shown != Some(*k) {
                (shown, pictures) = (Some(*k), pictures + 1);
                near += usize::from(server.is_near(k));
                gaps.push(ms(last.elapsed()));
                last = Instant::now();
            }
            off.push((k.frame - key.frame).abs() as f64);
        }
        next += Duration::from_secs_f64(1.0 / 60.0);
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    let st = server.stats();
    let rate_shown = pictures as f64 / start.elapsed().as_secs_f64();
    let gop = filmcraft_codecs::gop_stats() - gop0;
    let near_off = gop.near_off as f64 / gop.near.max(1) as f64;
    eprintln!(
        "  as GPU plans: {rate_shown:.1} pictures/s ({near} of {pictures} from frames nearby, {near_off:.1} away); decoded {} seeks {} in {:.0} ms; gap p95 {:.0} max {:.0} ms; off by p50 {:.0} p95 {:.0} frames; preview p50 {:.2} p95 {:.2} ms; jobs {} cancelled {}",
        gop.decoded,
        gop.seeks,
        gop.decode_ns as f64 / 1e6,
        pct(&gaps, 0.95),
        pct(&gaps, 1.0),
        pct(&off, 0.5),
        pct(&off, 0.95),
        pct(&cost, 0.5),
        pct(&cost, 0.95),
        st.jobs,
        st.cancelled
    );
    json!({
        "pictures_per_s": rate_shown, "pictures": pictures, "near": near, "near_off_frames": near_off, "decoded": gop.decoded, "seeks": gop.seeks, "decode_ms": gop.decode_ns as f64 / 1e6, "gap_p95_ms": pct(&gaps, 0.95), "gap_max_ms": pct(&gaps, 1.0),
        "off_p50_frames": pct(&off, 0.5), "off_p95_frames": pct(&off, 0.95), "preview_p50_ms": pct(&cost, 0.5), "preview_p95_ms": pct(&cost, 0.95),
    })
}

/// VixL: the whole app while the end of a clip on V1 is dragged in the Timeline, back and forth
/// over about two seconds of a `vixl-1440` / `vixl-ffa` edit, the pointer moving on every pass of a
/// 60 Hz UI: how many pictures a second the Program monitor shows of the edge, how far (frames of
/// the sequence) they are from where it is, and what a UI pass costs.
pub fn ui_trim(o: &Opts) -> Vec<Value> {
    let gpu = o.gpu && Display::new(true).gpu_available();
    let mut rows = Vec::new();
    for name in ["vixl-1440", "vixl-ffa"].into_iter().filter(|n| o.wants(n)) {
        let Some((s, seq)) = playback::scenario_session(name) else {
            eprintln!("ui-trim: {name} skipped (fixtures unavailable)");
            continue;
        };
        let Some((clip, secs_long)) =
            s.project.sequence(seq).and_then(|q| q.video_tracks.first()).and_then(|t| t.items.first()).map(|c| (c.id.0, c.duration.seconds()))
        else {
            continue;
        };
        let rate = s.sequence_rate();
        let secs = if o.quick { 3.0 } else { 6.0 };
        let plans = trim_plans(&s, seq, filmcraft_project::ClipId(clip), secs);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = filmcraft_ui_egui::FilmcraftApp::new(s).with_control(rx);
        let mut b = egui_kittest::Harness::builder().with_size(egui::vec2(1920.0, 1080.0)).with_max_steps(100_000).with_accessibility_check(false);
        if gpu {
            b = b.wgpu();
        }
        let harness = b.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            if let Some(rs) = cc.wgpu_render_state.clone() {
                app.set_wgpu(rs);
            }
            app
        });
        let mut ui = Ui { harness, tx };
        let settle = |ui: &mut Ui, millis: u64| {
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(millis) {
                ui.frame();
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        settle(&mut ui, 1500);
        let at = ui.call("ui.timeline.locate", json!({"clip": clip, "edge": "out"}));
        let top = ui.call("ui.elements", json!({"prefix": format!("timeline.clip.{clip}")}));
        let y = top["result"][0]["rect"][1].as_f64().unwrap_or(0.0) as f32 + 8.0;
        let edge = egui::pos2(at["result"]["x"].as_f64().unwrap_or(0.0) as f32 - 1.0, y);
        let left = ui.call("ui.timeline.locate", json!({"clip": clip, "edge": "in"}));
        // points a second
        let zoom = (edge.x - left["result"]["x"].as_f64().unwrap_or(0.0) as f32) / secs_long as f32;
        let send = |ui: &mut Ui, e: egui::Event| ui.harness.input_mut().events.push(e);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        send(&mut ui, egui::Event::PointerMoved(edge));
        ui.frame();
        send(&mut ui, button(edge, true));
        ui.frame();
        let (mut upd, mut off, mut shown) = (Vec::new(), Vec::new(), Vec::new());
        let period = Duration::from_secs_f64(1.0 / 60.0);
        let (start, mut next) = (Instant::now(), Instant::now());
        let mut last = edge;
        while start.elapsed().as_secs_f64() < secs {
            // two seconds of the edit to the left and back, in 1.5 s each way
            let phase = (start.elapsed().as_secs_f64() / 1.5) % 2.0;
            last = edge - egui::vec2((1.0 - (phase - 1.0).abs()) as f32 * 2.0 * zoom, 0.0);
            send(&mut ui, egui::Event::PointerMoved(last));
            let t0 = Instant::now();
            ui.frame();
            upd.push(ms(t0.elapsed()));
            let app = ui.harness.state();
            if let (Some(t), Some(k)) = (app.tl.trim.as_ref(), app.program_picture()) {
                off.push((k.frame - rate.frame_at(t.time)).abs() as f64);
                if shown.last() != Some(&(k.frame, k.revision)) {
                    shown.push((k.frame, k.revision));
                }
            }
            next += period;
            if let Some(wait) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        let rate_shown = shown.len() as f64 / start.elapsed().as_secs_f64();
        // the edge at rest: how long until its exact picture shows
        let rest = Instant::now();
        while rest.elapsed() < Duration::from_secs(8) {
            ui.frame();
            let app = ui.harness.state();
            if app.tl.trim.as_ref().is_some_and(|t| app.program_picture().is_some_and(|k| (k.frame, k.revision) == (rate.frame_at(t.time), t.revision))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        let rest = ms(rest.elapsed());
        send(&mut ui, button(last, false));
        ui.frame();
        let stats = ui.call("perf.stats", json!({}));
        eprintln!(
            "ui-trim {name}: {rate_shown:.1} pictures/s; off by p50 {:.0} p95 {:.0} frames; at rest exact after {rest:.0} ms; update p50 {:.2} p95 {:.2} ms; frames {}",
            pct(&off, 0.5),
            pct(&off, 0.95),
            pct(&upd, 0.5),
            pct(&upd, 0.95),
            stats["result"]["frames"],
        );
        rows.push(json!({
            "scenario": name, "gpu": gpu, "pictures_per_s": rate_shown,
            "off_p50_frames": pct(&off, 0.5), "off_p95_frames": pct(&off, 0.95), "rest_ms": rest,
            "update_p50_ms": pct(&upd, 0.5), "update_p95_ms": pct(&upd, 0.95), "plans": plans, "load": load_avg(),
        }));
    }
    rows
}

// ------------------------------------------------------------------------------------ export

/// Export throughput of a 1080p H.264 sequence (clip with AAC audio) to H.264 + AAC and ProRes.
pub fn export(o: &Opts) -> Vec<Value> {
    let Some(path) = fixture("a1080.mp4") else {
        eprintln!("export: skipped (fixture unavailable)");
        return Vec::new();
    };
    let secs = if o.quick { 3.0 } else { 8.0 };
    let dir = tempfile::Builder::new().prefix("filmcraft-bench-export-").tempdir().expect("tmp dir");
    let mut rows = Vec::new();
    // Scenes: (id, format, label, extension, effects-heavy). `--only` matches the id exactly here,
    // so `--only h264` runs the plain scene and `--only h264_fx` only the layered one.
    let scenes = [
        ("h264", "h264", "H.264 + AAC (MP4)", "mp4", false),
        ("h264_fx", "h264", "H.264 + AAC, 3 layers + effects", "mp4", true),
        ("prores", "prores", "ProRes 422 (MOV)", "mov", false),
    ];
    for (id, format, label, ext, fx) in scenes.into_iter().filter(|f| o.only.as_deref().is_none_or(|x| x == f.0)) {
        let mut runs = Vec::new();
        let mut cpu = Vec::new();
        let mut bytes = 0u64;
        let mut frames = 0i64;
        let hw0 = filmcraft_engine::export::hw_encode_stats();
        let gpu0 = filmcraft_engine::export::gpu_render_stats();
        // The engine's headless session does not register the app's GPU export renderer; the bench
        // does it here so `--gpu-rendering auto` measures the GPU path (and the row reports the
        // frames it actually rendered on the GPU).
        filmcraft_engine::export::register_frame_renderer(gpu_export_frame_renderer_factory);
        for _ in 0..o.repeat {
            let mut s = Session::default();
            let a = playback::import(&mut s, &path);
            let seq = if fx {
                // PiP layers: (scale %, position, rotation, opacity %); effects per layer, GPU-capable only
                let layers = [(a, 100.0, None, 0.0, 100.0), (a, 50.0, Some((480.0, -270.0)), 0.0, 100.0), (a, 33.0, Some((-560.0, 300.0)), 0.0, 70.0)];
                let per_layer: [&[&str]; 3] = [&["proc_amp", "gaussian_blur", "vignette"], &["brightness_contrast"], &["sharpen"]];
                playback::build_sequence_fx(&mut s, 1920, 1080, &layers, &per_layer, secs)
            } else {
                playback::build_sequence(&mut s, 1920, 1080, &[(a, 100.0, None, 0.0, 100.0)], &[], secs)
            };
            // build_sequence adds video only: add the clip's audio on A1 for the AAC encode
            s.edit("audio", |p, _| {
                let rate = FrameRate::FPS_23_976;
                let it = p
                    .make_track_item(a, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.snap(Tick::from_seconds_f64(secs))), rate)
                    .expect("audio item");
                p.sequence_mut(seq).expect("seq").audio_tracks[0].items.push(it);
                Ok(())
            })
            .expect("audio");
            frames = s.project.sequence(seq).map(|q| q.settings.frame_rate.frame_at(q.duration())).unwrap_or(0);
            let out = dir.path().join(format!("out.{ext}"));
            filmcraft_export::reset_export_lock_wait();
            filmcraft_gpu::export_renderer::timing::reset();
            let stages0 = filmcraft_export::stage_times();
            let (t0, c0) = (Instant::now(), cpu_now());
            // `--hw auto`: the hardware encoder too (NVENC H.264 on Windows); `--hw off`: ours
            let hardware = if o.hw == "off" { "off" } else { "auto" };
            let r = s.execute("file.exportMedia", json!({"path": out.to_string_lossy(), "format": format, "hardwareEncoding": hardware, "gpuRendering": if o.hw == "off" { "off" } else { "auto" }, "wait": true}));
            let dt = t0.elapsed().as_secs_f64();
            if let Err(e) = r {
                eprintln!("export {format}: {e}");
                break;
            }
            if let Some(e) = s.jobs.last().and_then(|j| j.progress.error.lock().ok().and_then(|g| g.clone())) {
                eprintln!("export {format}: {e}");
                break;
            }
            // where this export's wall time went (render overlaps encode + audio + mux; `wait` is the
            // encoding side waiting for the render)
            let stages: Vec<String> = filmcraft_export::stage_times()
                .iter()
                .zip(&stages0)
                .map(|((s, after), (_, before))| format!("{} {:.0}", s.name(), after.saturating_sub(*before) as f64 / 1e6))
                .collect();
            eprintln!("  [stages for {id}, ms] {}", stages.join(", "));
            let lock_wait = filmcraft_export::export_lock_wait();
            let gpu_timings = filmcraft_gpu::export_renderer::timing::get();
            if gpu_timings.frames > 0 {
                let f = gpu_timings.frames as f64;
                eprintln!(
                    "  [GPU timings for {id}] lock_wait: {:.1} ms ({:.2} ms/f), submit: {:.1} ms ({:.2} ms/f), map_wait: {:.1} ms ({:.2} ms/f), convert: {:.1} ms ({:.2} ms/f)",
                    lock_wait.as_secs_f64() * 1000.0,
                    lock_wait.as_secs_f64() * 1000.0 / f,
                    gpu_timings.submit.as_secs_f64() * 1000.0,
                    gpu_timings.submit.as_secs_f64() * 1000.0 / f,
                    gpu_timings.map_wait.as_secs_f64() * 1000.0,
                    gpu_timings.map_wait.as_secs_f64() * 1000.0 / f,
                    gpu_timings.convert.as_secs_f64() * 1000.0,
                    gpu_timings.convert.as_secs_f64() * 1000.0 / f,
                );
            }
            runs.push(dt);
            cpu.push(ms(cpu_now() - c0) / frames.max(1) as f64);
            bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        }
        if runs.is_empty() {
            continue;
        }
        let best = runs.iter().cloned().fold(f64::MAX, f64::min);
        eprintln!("export {id}: {frames} frames in {best:.1} s");
        rows.push(json!({
            "scene": id, "format": label, "frames": frames, "seconds": best, "fps": frames as f64 / best,
            "realtime": frames as f64 / best / FrameRate::FPS_23_976.as_f64(), "cpu_ms_per_frame": median(&cpu),
            "mbytes": bytes as f64 / 1e6, "runs_s": runs, "load": load_avg(),
            // pictures encoded by a hardware encoder during this row (zero with --hw off or where there is none)
            "hw_frames": filmcraft_engine::export::hw_encode_stats().frames.saturating_sub(hw0.frames),
            // frames composited by the GPU export renderer (zero with --gpu-rendering off or where there is no adapter)
            "gpu_frames": filmcraft_engine::export::gpu_render_stats().frames.saturating_sub(gpu0.frames),
            "gpu_fallbacks": filmcraft_engine::export::gpu_render_stats().fallbacks.saturating_sub(gpu0.fallbacks),
        }));
    }
    rows
}

// ------------------------------------------------------------------------------------ project

/// Save and open a large project: 5 sequences × 1000 clips (20 tracks each).
pub fn project(o: &Opts) -> Vec<Value> {
    let Some(path) = fixture("clip360.mp4") else {
        eprintln!("project: skipped (fixture unavailable)");
        return Vec::new();
    };
    let mut s = Session::default();
    let item = playback::import(&mut s, &path);
    let mut clips = 0;
    for k in 0..5 {
        clips += big_sequence(&mut s, item, &format!("Sequence {}", k + 1), 11 + k as u64).1;
    }
    let dir = tempfile::Builder::new().prefix("filmcraft-bench-project-").tempdir().expect("tmp dir");
    let file = dir.path().join("big.fcproj");
    let n = o.repeat.max(3);
    let (mut save, mut open) = (Vec::new(), Vec::new());
    for _ in 0..n {
        let t0 = Instant::now();
        s.execute("file.saveAs", json!({"path": file.to_string_lossy()})).expect("save");
        save.push(ms(t0.elapsed()));
        let mut s2 = Session::default();
        let t1 = Instant::now();
        s2.execute("file.open", json!({"path": file.to_string_lossy()})).expect("open");
        open.push(ms(t1.elapsed()));
        assert_eq!(s2.project.items.len(), s.project.items.len());
    }
    let mbytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
    eprintln!("project: save {:.0} ms, open {:.0} ms ({clips} clips, {mbytes:.1} MB)", median(&save), median(&open));
    let row = |what: &str, v: &[f64]| json!({"what": what, "clips": clips, "mbytes": mbytes, "p50_ms": median(v), "min_ms": v.iter().cloned().fold(f64::MAX, f64::min), "runs_ms": v, "load": load_avg()});
    vec![row("save (file.saveAs)", &save), row("open (file.open)", &open)]
}
