//! `perf.stats` in the app: the engine's counters (decoder / GOP cache, jobs) plus playback
//! (shown / dropped frames), the frame workers (decode and render ms per job, request hit rate,
//! cache use), UI frame rate and process CPU time. Readable over the control channel
//! (`perf.stats`, or `engine.execute {"command": "perf.stats"}`) and MCP `command_run`.

use serde_json::{Value, json};

use crate::FilmcraftApp;

/// VixL: the step of Program playback that cannot keep up with the sequence's frame rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slowest {
    /// One decoder takes longer than a frame's time for a picture of the footage.
    Decoding,
    /// A frame's effects and compositing take longer than the frame workers can share.
    Effects,
    /// The window is drawn fewer times a second than the sequence has frames.
    Window,
}

/// VixL: the Program monitor's playback details: the frames the current (or last) play showed and
/// dropped, and what a frame cost while it played against the time a frame has.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlaybackDetails {
    pub shown: u64,
    pub dropped: u64,
    /// The sequence's frames per second.
    pub fps: f64,
    /// Decoding one picture of the footage being played (ms; one decoder works on it at a time).
    pub decode_ms: f64,
    /// Effects and compositing of one frame (ms), shared by `workers` frame workers.
    pub effects_ms: f64,
    pub workers: usize,
    /// How many times a second the window is drawn.
    pub window_fps: f64,
    pub slowest: Option<Slowest>,
    /// The pictures decoded since the play started, and by what.
    pub decoding: DecodeCounts,
}

/// VixL: the decoders' process-wide counters ([`filmcraft_codecs::gop_stats`],
/// [`filmcraft_codecs::hw::hw_stats`]); two snapshots subtract to what a play decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeCounts {
    /// Pictures output by any decoder.
    pub pictures: u64,
    /// Of those, the hardware decoders' pictures.
    pub hardware: u64,
    /// Streams the hardware decoder declined (they decode in software).
    pub declined: u64,
    /// Hardware decoders that failed and went on in software.
    pub fallbacks: u64,
}

impl DecodeCounts {
    pub fn now() -> Self {
        let hw = filmcraft_codecs::hw::hw_stats();
        Self { pictures: filmcraft_codecs::gop_stats().frames, hardware: hw.frames, declined: hw.declined, fallbacks: hw.fallbacks }
    }

    /// What was decoded between `start` and `self`.
    pub fn since(self, start: Self) -> Self {
        Self {
            pictures: self.pictures.saturating_sub(start.pictures),
            hardware: self.hardware.saturating_sub(start.hardware),
            declined: self.declined.saturating_sub(start.declined),
            fallbacks: self.fallbacks.saturating_sub(start.fallbacks),
        }
    }

    /// Pictures the software decoders output.
    pub fn software(self) -> u64 {
        self.pictures.saturating_sub(self.hardware)
    }
}

/// How much of a frame's time a step may take before it counts as too slow: the frame workers'
/// share is the planner's ([`crate::frames::playback_plan`]), and a window drawn at 95% of the
/// frame rate already drops a frame now and then.
const EFFECTS_MARGIN: f64 = 1.15;
const WINDOW_MARGIN: f64 = 0.95;

/// The step that cannot keep up at `fps`: decoding (`decode_s` per picture, one at a time, as
/// [`crate::frames::source_cannot_keep_up`] judges it), effects (`effects_s` per frame, shared by
/// `workers`) or the window (drawn `window_fps` times a second). When several cannot, the one
/// furthest over a frame's time.
pub fn slowest_step(fps: f64, decode_s: f64, effects_s: f64, workers: usize, window_fps: f64) -> Option<Slowest> {
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    let window = if window_fps > 0.0 { fps * WINDOW_MARGIN / window_fps } else { 0.0 };
    let loads = [(Slowest::Decoding, decode_s * fps), (Slowest::Effects, effects_s * fps * EFFECTS_MARGIN / workers.max(1) as f64), (Slowest::Window, window)];
    loads.into_iter().filter(|(_, load)| load.is_finite() && *load > 1.0).max_by(|a, b| a.1.total_cmp(&b.1)).map(|(step, _)| step)
}

/// VixL: the Program monitor's playback details now: its meter's counts, and the costs measured
/// for the picture it shows (`target`, None before it showed one).
pub fn playback_details(app: &FilmcraftApp, target: Option<crate::frames::Target>) -> PlaybackDetails {
    let (shown, dropped) = app.playback.meter.counts();
    let fps = app.session.active_sequence().map_or(0.0, |q| q.settings.frame_rate.as_f64());
    let decode = target.map_or(0.0, |t| app.frames.source_cost(t));
    let effects = app.frames.render_cost();
    let workers = app.frames.workers();
    let window_fps = f64::from(app.fps);
    PlaybackDetails {
        shown,
        dropped,
        fps,
        decode_ms: decode * 1e3,
        effects_ms: effects * 1e3,
        workers,
        window_fps,
        slowest: slowest_step(fps, decode, effects, workers, window_fps),
        decoding: DecodeCounts::now().since(app.playback.decode_start),
    }
}

pub fn stats(app: &FilmcraftApp) -> Value {
    let mut v = filmcraft_engine::perf::stats(&app.session);
    let (shown, dropped) = app.playback.meter.counts();
    let (images, image_bytes, plans, plan_bytes) = app.frames.cache_entries();
    v["playback"] = json!({
        "playing": app.playback.playing,
        "speed": app.playback.speed,
        "shown": shown,
        "dropped": dropped,
        "dropRate": if shown + dropped == 0 { 0.0 } else { dropped as f64 / (shown + dropped) as f64 },
        "resolution": app.ui.program.res.label(),
        "draftDecode": app.session.prefs.playback.draft_decode,
        // VixL: the step the Program monitor's playback details name as too slow (last play)
        "slowest": app.playback.details.and_then(|d| d.slowest).map(|s| format!("{s:?}").to_lowercase()),
        // VixL: the pictures the last play decoded, in hardware (which backend) and in software
        "decoding": app.playback.details.map(|d| json!({
            "hardware": d.decoding.hardware,
            "software": d.decoding.software(),
            "declined": d.decoding.declined,
            "fallbacks": d.decoding.fallbacks,
            "backend": filmcraft_codecs::hw::hw_backend(),
            "hardwareDecoding": filmcraft_codecs::hw::hardware_decoding(),
        })),
    });
    #[cfg(not(target_arch = "wasm32"))]
    {
        let sr = app.audio.as_ref().map_or(0, |a| a.sample_rate());
        v["playback"]["audio"] = app.playback.audio_stats.to_json(sr);
    }
    let mut frames = app.frames.stats().to_json();
    frames["workers"] = json!(app.frames.workers());
    frames["queued"] = json!(app.frames.queue_len());
    frames["renderCostMs"] = json!(app.frames.render_cost() * 1e3);
    frames["cache"] = json!({"images": images, "imageMB": image_bytes as f64 / 1e6, "plans": plans, "planMB": plan_bytes as f64 / 1e6});
    v["frames"] = frames;
    v["gpu"] = app.gpu.as_ref().map_or(Value::Null, |g| {
        json!({
            "uploadedBytes": g.compositor.uploaded_bytes,
            "transitions": g.compositor.gpu_transitions,
            "cpuTransitions": g.compositor.cpu_transitions,
            "adjustments": g.compositor.gpu_adjustments,
            "cpuAdjustments": g.compositor.cpu_adjustments,
            "submitMs": g.last_ms,
        })
    });
    // the Program monitor's picture against what is due: how far a drag or a scrub is ahead of it
    v["monitor"] = json!({
        "frame": app.program_picture().map(|k| k.frame),
        "revision": app.program_picture().map(|k| k.revision),
        "projectRevision": app.session.revision,
        "playheadFrame": app.session.active_sequence().map(|q| q.settings.frame_rate.frame_at(app.session.playhead())),
    });
    v["ui"] = json!({"fps": app.fps, "frameMs": if app.fps > 0.0 { 1000.0 / app.fps as f64 } else { 0.0 }});
    v["process"] = json!({"cpuS": crate::frames::process_cpu_time().map(|d| d.as_secs_f64())});
    v
}

#[cfg(test)]
mod tests {
    use super::{Slowest, slowest_step};

    /// The playback details name the step over a frame's time, the one furthest over when several
    /// are, and none while every step keeps up.
    #[test]
    fn the_slowest_step_is_the_one_over_a_frames_time() {
        let fps = 30.0;
        let frame = 1.0 / fps;
        assert_eq!(slowest_step(fps, frame * 0.5, frame * 2.0, 8, 60.0), None, "effects shared by enough workers keep up");
        assert_eq!(slowest_step(fps, frame * 1.5, frame * 0.5, 8, 60.0), Some(Slowest::Decoding));
        assert_eq!(slowest_step(fps, frame * 0.5, frame * 4.0, 2, 60.0), Some(Slowest::Effects));
        assert_eq!(slowest_step(fps, frame * 0.5, frame * 0.5, 8, fps * 0.6), Some(Slowest::Window));
        assert_eq!(slowest_step(fps, frame * 3.0, frame * 4.0, 2, fps * 0.9), Some(Slowest::Decoding), "the one furthest over");
        assert_eq!(slowest_step(0.0, 1.0, 1.0, 1, 1.0), None, "no frame rate, no verdict");
    }
}
