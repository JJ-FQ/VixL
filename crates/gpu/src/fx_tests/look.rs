//! VixL: glows, shadows, gradients, grain, keys and warps (`filmcraft_render::look`) and the wide blurs
//! (`filmcraft_render::soft_blur`) on the GPU against the CPU.

use super::*;
use filmcraft_project::{EffectDef, ParamKind};
use filmcraft_render::gpufx::on_gpu;
use filmcraft_render::look::EFFECTS;

/// The parameters of `def`, each number set at `at` of its slider (0..1).
fn sliders(def: &EffectDef, at: f64) -> Vec<(&'static str, ParamValue)> {
    let number = |p: &filmcraft_project::ParamDef| match p.kind {
        ParamKind::Float { soft_min, soft_max, .. } => Some(soft_min + (soft_max - soft_min) * at),
        ParamKind::Angle => Some(-180.0 + 360.0 * at),
        _ => None,
    };
    def.params.iter().filter_map(|p| Some((p.id, fl(number(p)?)))).collect()
}

/// Every effect as it is applied, with its numbers low, in the middle and high, with each check box
/// turned, with each choice of each menu, in other colours, and with its points moved.
pub(super) fn cases() -> Vec<(&'static str, Vec<(&'static str, ParamValue)>, bool)> {
    let mut v = Vec::new();
    for id in EFFECTS.iter().copied().chain(["gaussian_blur", "camera_blur", "unsharp_mask"]) {
        assert!(on_gpu(id), "{id}");
        let def = find_effect(id).unwrap_or_else(|| panic!("{id}"));
        // the edge of a key, a mask or a block falls on one pixel or the next
        let steps = true;
        v.push((id, vec![], steps));
        for at in [0.04, 0.37, 0.61, 0.93] {
            v.push((id, sliders(def, at), steps));
        }
        for p in &def.params {
            match (&p.kind, &p.default) {
                (ParamKind::Bool, ParamValue::Bool(b)) => v.push((id, vec![(p.id, ParamValue::Bool(!b))], steps)),
                (ParamKind::Choice(names), _) if p.id != "frame_layout" => {
                    v.extend((0..names.len() as u32).map(|c| (id, vec![(p.id, ch(c))], steps)));
                }
                (ParamKind::Color, _) => v.push((id, vec![(p.id, col(0.9, 0.2, 0.05))], steps)),
                _ => {}
            }
        }
        // its points off their places, which are the middle, a side or a corner of the picture
        let points: Vec<_> = def.params.iter().filter(|p| matches!(p.kind, ParamKind::Point)).map(|p| p.id).collect();
        if !points.is_empty() {
            let place = |i: usize| pt(8.0 + 17.5 * (i % 3) as f64, 30.0 - 11.25 * (i / 2) as f64);
            v.push((id, points.into_iter().enumerate().map(|(i, p)| (p, place(i))).collect(), steps));
        }
    }
    v
}

/// The effects on top of one another as on a title: each one reads what the last one wrote, and the
/// working textures are used again.
#[test]
fn stacked_looks_match_the_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let (w, h) = (160u32, 90u32);
    let px = picture(w, h);
    let stack: Vec<FxOp> = [
        effect("four_color_gradient", &[]),
        effect("drop_shadow", &[]),
        effect("alpha_glow", &[]),
        effect("wonder_glow", &[]),
        effect("rgb_split", &[]),
        effect("echo_glow", &[]),
        effect("gaussian_blur", &[("blurriness", fl(12.0))]),
        effect("camera_shake", &[]),
        effect("noise", &[("amount", fl(20.0))]),
        effect("rounded_crop", &[]),
    ]
    .iter()
    .map(|e| FxOp::eval(e, &cx(Tick(7_000_000), 1.0), w as usize, h as usize).unwrap_or_else(|| panic!("{}", e.effect)))
    .collect();
    let mut cpu = filmcraft_render::Image { w: w as usize, h: h as usize, px: px.clone() };
    for op in &stack {
        op.apply(&mut cpu);
    }
    let frame = VideoFrame::rgba_f32(w, h, px);
    let fx = LayerFx { size: (w, h), decimation: 1, turns: 0, ops: stack };
    let (_, _, gpu) = c.effect_image(&frame, &fx).expect("effect image");
    let (worst, flips) = compare(&cpu.px, &gpu);
    assert!(worst <= 2e-3 && flips <= FLIPS, "stack: {worst:.2e}, flips {flips:.4}");
    // a stream of such frames makes its working textures once
    let created = c.fx.as_ref().expect("stage").created();
    for _ in 0..3 {
        c.effect_image(&frame, &fx).expect("effect image");
    }
    let after = c.fx.as_ref().expect("stage").created();
    assert!(created <= 14, "{created} working textures for one stack");
    assert!(after <= created * 4, "{created} then {after}");
}
