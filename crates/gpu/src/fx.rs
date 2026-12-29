//! The GPU effect stage: standard effects of a plan layer ([`LayerFx`]) run in WGSL (`fx.wgsl`).
//!
//! A layer with effects is first drawn from its source (YUV planes or RGBA, through the
//! compositor's own `fs` shader, so decoding is the same as for a plain layer) into a working
//! texture of the size the CPU decodes it at; each [`FxOp`] then runs as compute passes that
//! ping-pong between two working textures (three for Unsharp Mask, which keeps the original);
//! the last one is drawn into the accumulator with the layer's matrix, opacity and blend mode
//! like any RGBA layer. Working textures are `Rgba32Float` (the CPU reference's precision) and
//! pooled per size; layers without effects never touch any of this.
//!
//! The box blur of Sharpen and a fine Unsharp Mask runs per pixel for radii up to [`BOX_PER_PIXEL_MAX`] and as a running sum per row / column above, so a huge
//! radius costs O(1) per pixel like on the CPU (radii are capped by `gaussian_boxes`).
//!
//! VixL: a Transform with other effects after it, or with motion blur, may write a canvas of another
//! size than the image it reads (the picture placed past its own frame, as far as the output shows
//! it); the passes after it work on textures of that size.
//!
//! VixL: glows, shadows, wide blurs, gradients, grain, keys and warps (`filmcraft_render::look`) run in
//! `look.wgsl`: a blur on cells of the picture (`filmcraft_render::soft_blur`), so that a wide glow at
//! 1440p reads each pixel once instead of a few hundred times. Passes write numbered images
//! ([`Program`]); an image's texture is free for the next one as soon as nothing reads it any more.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use filmcraft_render::gpufx::FxOp;
use filmcraft_render::look::{Look, Shade};
use filmcraft_render::mask::Cover;
use filmcraft_render::plan::LayerFx;
use filmcraft_render::soft_blur::{Axis, Blur, Edge};

/// Working texture format.
pub(crate) const FX_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
/// VixL: half the memory to read and write in every pass, for a preview: 11 bits of each value, far
/// finer than what a monitor shows.
pub(crate) const PREVIEW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The source of `module` for working textures of `format`.
fn wgsl(module: &str, format: wgpu::TextureFormat) -> wgpu::ShaderSource<'static> {
    let mut common = include_str!("fx_common.wgsl").to_owned();
    if format == PREVIEW_FORMAT {
        common =
            common.replace("rgba32float", "rgba16float").replace("textureStore(dst, p, v)", "textureStore(dst, p, clamp(v, vec4(-65504.0), vec4(65504.0)))");
    }
    wgpu::ShaderSource::Wgsl((common + module).into())
}
/// Box radii up to this many pixels are summed per output pixel; larger ones as a running sum.
pub const BOX_PER_PIXEL_MAX: u32 = 32;

const OP_BRIGHTNESS_CONTRAST: u32 = 1;
const OP_PROC_AMP: u32 = 2;
const OP_TINT: u32 = 3;
const OP_BLACK_WHITE: u32 = 4;
const OP_COLOR_BALANCE: u32 = 5;
const OP_LEAVE_COLOR: u32 = 6;
const OP_CHANGE_TO_COLOR: u32 = 7;
const OP_COLOR_PASS: u32 = 8;
const OP_GAMMA: u32 = 9;
const OP_LEVELS: u32 = 10;
const OP_EXTRACT: u32 = 11;
const OP_INVERT: u32 = 12;
const OP_INVERT_ALPHA: u32 = 13;
const OP_POSTERIZE: u32 = 14;
const OP_ASC_CDL: u32 = 15;
const OP_CHANNEL_MIX: u32 = 16;
const OP_COLOR_REPLACE: u32 = 17;
const OP_ALPHA_ADJUST: u32 = 18;
const OP_VIGNETTE: u32 = 19;
const OP_BOX: u32 = 20;
const OP_DIRECTIONAL: u32 = 22;
const OP_UNSHARP: u32 = 23;
const OP_CROP: u32 = 24;
const OP_RESAMPLE: u32 = 25;
const OP_HFLIP: u32 = 26;
const OP_VFLIP: u32 = 27;
const OP_MIRROR: u32 = 28;
const OP_OFFSET: u32 = 29;
const OP_VIDEO_LIMITER: u32 = 30;
const OP_LUMETRI: u32 = 31;
const OP_BOKEH_DOWN: u32 = 32;
const OP_BOKEH_BOOST: u32 = 33;
const OP_BOKEH: u32 = 34;
const OP_BOKEH_UP: u32 = 35;
const OP_THREE_WAY: u32 = 36;
const OP_RESAMPLE_SUM: u32 = 37;

type Target = (wgpu::Texture, wgpu::TextureView);

// `look.wgsl`: the passes of a blur
const LK_DOWN: u32 = 1;
const LK_LINE: u32 = 2;
const LK_UP: u32 = 3;
/// The picture effects leave, as far as a mask and an opacity let it through (`FxOp::Masked`).
const LK_WEIGH: u32 = 14;
/// Codes of `Shade::pack` below this one need a blurred light (`lk_glow`); the others draw from the
/// picture alone (`lk_draw`).
const LK_DRAW: u32 = 20;
/// Blurred lights a pass of `look.wgsl` adds up.
const LIGHTS: usize = 3;

/// Bytes of a pass's parameters (`struct U`).
const PARAMS: usize = 160;

pub(crate) struct FxStage {
    px: wgpu::ComputePipeline,
    run: wgpu::ComputePipeline,
    /// `look.wgsl`'s pipelines; none when the device does not take them.
    /// Of the working textures.
    pub(crate) format: wgpu::TextureFormat,
    look: Option<LookPipelines>,
    /// The masks on the device, as long as the renderer keeps them.
    covers: Vec<(Weak<Cover>, wgpu::TextureView)>,
    bgl: wgpu::BindGroupLayout,
    /// Draws a layer's source into a working texture (`composite.wgsl` `fs`, no blending).
    source: wgpu::RenderPipeline,
    pool: HashMap<(u32, u32), Vec<Target>>,
    used: HashSet<(u32, u32)>,
    /// Open [`begin_frame`](Self::begin_frame)s.
    frames: u32,
    /// Working textures created so far (a steady stream of frames creates none).
    created: u64,
}

/// What the pipelines of [`FxStage`] and [`LookPipelines`] take.
#[derive(Clone)]
pub(crate) struct Layouts {
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::PipelineLayout,
    /// Of the working textures.
    format: wgpu::TextureFormat,
}

impl Layouts {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                tex(3),
                tex(4),
                tex(5),
            ],
        });
        let pipeline =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("fx"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        Self { bgl, pipeline, format }
    }
}

/// VixL: the pipelines of `look.wgsl`. Apart from the rest of the stage, which a device that does not take
/// them keeps.
pub(crate) struct LookPipelines {
    blur: wgpu::ComputePipeline,
    glow: wgpu::ComputePipeline,
    draw: wgpu::ComputePipeline,
}

impl LookPipelines {
    pub(crate) fn new(device: &wgpu::Device, layouts: &Layouts) -> Self {
        let source = wgsl(include_str!("look.wgsl"), layouts.format);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("filmcraft-look"), source });
        let compute = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("look"),
                layout: Some(&layouts.pipeline),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self { blur: compute("lk_blur"), glow: compute("lk_glow"), draw: compute("lk_draw") }
    }
}

/// The entry point a pass runs.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Entry {
    /// `fx.wgsl` per pixel, and per row or column.
    Px,
    Run,
    /// `look.wgsl`.
    Blur,
    Glow,
    Draw,
}

/// One compute pass of a job.
struct Dispatch {
    entry: Entry,
    bg: wgpu::BindGroup,
    groups: (u32, u32),
}

/// The recorded work of one layer's effects (bind groups made; recorded into the frame's encoder
/// right before the layer is drawn, so layers can share pooled textures).
pub(crate) struct FxJob {
    source_bg: wgpu::BindGroup,
    source_target: wgpu::TextureView,
    dispatches: Vec<Dispatch>,
    /// The texture holding the result.
    pub(crate) result: wgpu::TextureView,
    pub(crate) result_texture: wgpu::Texture,
}

/// An image of a [`Program`]: its index in [`Program::sizes`].
type Reg = usize;

/// One pass: entry point, op code, parameters, and the images it reads and writes.
struct Step {
    entry: Entry,
    code: u32,
    /// `look.wgsl`: what a blur's first pass makes of a pixel.
    pre: u32,
    i1: [u32; 4],
    p: [f32; 24],
    i2: [u32; 4],
    q: [f32; 4],
    /// The image it reads (none: the last one written).
    src: Option<Reg>,
    /// Others it reads.
    aux: [Option<Reg>; LIGHTS],
    /// A mask read as `aux[1]`.
    cover: Option<Arc<Cover>>,
    /// A table read as `aux[0]`: Bokeh Blur's kernel (`filmcraft_render::vfx::bokeh_kernel`), the sigma of
    /// each row of a blur.
    table: Vec<[f32; 4]>,
}

/// A [`Step`] in a program.
struct Pass {
    step: Step,
    src: Reg,
    dst: Reg,
}

fn step(code: u32, i1: [u32; 4], p: &[f32]) -> Step {
    let mut q = [0.0; 24];
    for (d, s) in q.iter_mut().zip(p) {
        *d = *s;
    }
    Step { entry: Entry::Px, code, pre: 0, i1, p: q, i2: [0; 4], q: [0.0; 4], src: None, aux: [None; LIGHTS], cover: None, table: Vec::new() }
}

/// A blurred image to add up: `n` pixels per cell along x (its rows are the picture's).
#[derive(Clone, Copy)]
struct Light {
    image: Reg,
    n: u32,
    weight: f32,
}

/// The passes of a layer's effects, on numbered images: number 0 is the source, `cur` the result so far.
struct Program {
    sizes: Vec<(u32, u32)>,
    passes: Vec<Pass>,
    cur: Reg,
}

/// Texels a row of a kernel texture holds.
const KERNEL_ROW: usize = 64;

/// A table a pass reads as its second image (Bokeh Blur's kernel, the sigma of each row): entry `k` at
/// (`k` % [`KERNEL_ROW`], `k` / [`KERNEL_ROW`]). A few thousand entries at most.
fn table_texture(device: &wgpu::Device, queue: &wgpu::Queue, kernel: &[[f32; 4]]) -> wgpu::TextureView {
    let rows = kernel.len().div_ceil(KERNEL_ROW).max(1);
    let mut texels = vec![0f32; rows * KERNEL_ROW * 4];
    for (t, entry) in texels.as_chunks_mut::<4>().0.iter_mut().zip(kernel) {
        *t = *entry;
    }
    let size = wgpu::Extent3d { width: KERNEL_ROW as u32, height: rows as u32, depth_or_array_layers: 1 };
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("filmcraft-fx-kernel"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bytes: Vec<u8> = texels.iter().flat_map(|v| v.to_le_bytes()).collect();
    queue.write_texture(
        t.as_image_copy(),
        &bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((KERNEL_ROW * 16) as u32), rows_per_image: Some(rows as u32) },
        size,
    );
    t.create_view(&Default::default())
}

/// `cover` as a texture: uploaded when it is first used, and kept while the renderer keeps it.
fn cover_texture(kept: &mut Vec<(Weak<Cover>, wgpu::TextureView)>, (device, queue): (&wgpu::Device, &wgpu::Queue), cover: &Arc<Cover>) -> wgpu::TextureView {
    kept.retain(|(c, _)| c.strong_count() > 0);
    if let Some((_, view)) = kept.iter().find(|(c, _)| std::ptr::eq(c.as_ptr(), Arc::as_ptr(cover))) {
        return view.clone();
    }
    let size = wgpu::Extent3d { width: (cover.w as u32).max(1), height: (cover.h as u32).max(1), depth_or_array_layers: 1 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("fx-mask"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    if cover.cov.len() == cover.w * cover.h && !cover.cov.is_empty() {
        let bytes: Vec<u8> = cover.cov.iter().flat_map(|v| v.to_le_bytes()).collect();
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * 4), rows_per_image: None };
        queue.write_texture(texture.as_image_copy(), &bytes, layout, size);
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    kept.push((Arc::downgrade(cover), view.clone()));
    view
}

impl Program {
    fn new(size: (u32, u32), ops: &[FxOp]) -> Program {
        let mut g = Program { sizes: vec![size], passes: Vec::new(), cur: 0 };
        for op in ops {
            add(&mut g, op);
        }
        g
    }

    fn size(&self, r: Reg) -> (u32, u32) {
        self.sizes.get(r).copied().unwrap_or((1, 1))
    }

    /// A pass whose result has the size of the image it reads.
    fn px(&mut self, s: Step) {
        let size = self.size(s.src.unwrap_or(self.cur));
        self.resized(s, size);
    }

    /// A pass that writes an image of another size.
    fn resized(&mut self, step: Step, size: (u32, u32)) {
        let (src, dst) = (step.src.unwrap_or(self.cur), self.sizes.len());
        self.sizes.push((size.0.max(1), size.1.max(1)));
        self.passes.push(Pass { step, src, dst });
        self.cur = dst;
    }

    /// Box passes along x (vertical = false) or y for the radii (radius 0 is a no-op on the CPU).
    fn boxes(&mut self, radii: &[u32], vertical: bool, repeat: bool) {
        for &r in radii.iter().filter(|r| **r > 0) {
            let mut s = step(OP_BOX, [r, repeat as u32, vertical as u32, 0], &[]);
            if r > BOX_PER_PIXEL_MAX {
                s.entry = Entry::Run;
            }
            self.px(s);
        }
    }

    /// The image so far halved `n` times (`Image::downsample2`).
    fn halve(&mut self, n: u32) {
        for _ in 0..n {
            let (w, h) = self.size(self.cur);
            self.resized(step(OP_BOKEH_DOWN, [w, h, 0, 0], &[]), ((w / 2).max(1), (h / 2).max(1)));
        }
    }

    /// `filmcraft_render::look::Look`.
    fn look(&mut self, l: &Look) {
        if l.post == Shade::Keep {
            return;
        }
        let picture = self.cur;
        // what a blur starts from is drawn by its first pass, also when nothing is blurred
        if l.blurs.is_empty() && matches!(l.post, Shade::Highlights { .. } | Shade::Alpha { .. } | Shade::Edges { .. }) {
            self.px(down(&l.post, [1, 1], [0, 0], [0, 0]));
            return;
        }
        let mut lights: Vec<Light> = Vec::with_capacity(LIGHTS);
        for (k, (blur, weight)) in l.blurs.iter().enumerate() {
            lights.push(self.light(picture, &l.pre, blur, *weight));
            // more than a pass adds up: their sum in place of those so far
            if lights.len() == LIGHTS && k + 1 < l.blurs.len() {
                let sum = Shade::Blurred;
                self.put_together(&sum, picture, &lights);
                lights = vec![Light { image: self.cur, n: 1, weight: 1.0 }];
            }
        }
        self.put_together(&l.post, picture, &lights);
    }

    /// What `pre` makes of the image `picture`, blurred: cells along x, the picture's rows.
    fn light(&mut self, picture: Reg, pre: &Shade, b: &Blur, weight: f32) -> Light {
        let edge = |e: Edge| match e {
            Edge::Clear => 0,
            Edge::Repeat => 1,
            Edge::Wrap => 2,
        };
        let (w, h) = self.size(picture);
        let cells = (b.x.cells(w), b.y.cells(h));
        self.cur = picture;
        if b.x.n > 1 || b.y.n > 1 || *pre != Shade::Keep {
            self.resized(down(pre, [b.x.n, b.y.n], [b.x.pad(), b.y.pad()], [edge(b.edge_x), edge(b.edge_y)]), cells);
        }
        let line = |axis: &Axis, vertical: u32, e: Edge| {
            let mut s = step(LK_LINE, [0; 4], &[]);
            (s.entry, s.i2, s.q[0]) = (Entry::Blur, [vertical, edge(e), axis.pad(), 0], axis.s);
            s
        };
        if b.x.s > 0.0 {
            let mut s = line(&b.x, 0, b.edge_x);
            if !b.rows.is_empty() {
                s.i2[3] = 1;
                s.table = b.rows.iter().map(|v| [*v, 0.0, 0.0, 0.0]).collect();
            }
            self.px(s);
        }
        if b.y.s > 0.0 {
            self.px(line(&b.y, 1, b.edge_y));
        }
        if b.y.n > 1 {
            let mut s = step(LK_UP, [0; 4], &[]);
            (s.entry, s.i2) = (Entry::Blur, [b.y.n, 0, 0, 0]);
            self.resized(s, (cells.0, h));
        }
        Light { image: self.cur, n: b.x.n, weight }
    }

    /// `post` of the image `picture` and the sum of `lights` (at most [`LIGHTS`]).
    fn put_together(&mut self, post: &Shade, picture: Reg, lights: &[Light]) {
        let packed = post.pack();
        let mut s = step(packed.code, packed.i, &packed.p);
        s.src = Some(picture);
        s.entry = if packed.code < LK_DRAW { Entry::Glow } else { Entry::Draw };
        s.i2[LIGHTS] = lights.len() as u32;
        for (k, l) in lights.iter().enumerate().take(LIGHTS) {
            (s.aux[k], s.i2[k], s.q[k]) = (Some(l.image), l.n, l.weight);
        }
        self.px(s);
    }

    /// Whether a pass runs `look.wgsl`.
    fn needs_look(&self) -> bool {
        self.passes.iter().any(|p| matches!(p.step.entry, Entry::Blur | Entry::Glow | Entry::Draw))
    }

    /// The texture of each image, as an index among those of its size, and how many of each size there
    /// are: a texture is written again once the last pass that reads it is done.
    fn textures(&self) -> (Vec<usize>, HashMap<(u32, u32), usize>) {
        let mut last = vec![0usize; self.sizes.len()];
        for (k, p) in self.passes.iter().enumerate() {
            for r in p.reads() {
                last[r] = k;
            }
        }
        // (the result is read after them all)
        last[self.cur] = usize::MAX;
        let mut count: HashMap<(u32, u32), usize> = HashMap::new();
        let mut free: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
        let mut take = |size: (u32, u32), free: &mut HashMap<(u32, u32), Vec<usize>>| {
            free.get_mut(&size).and_then(Vec::pop).unwrap_or_else(|| {
                let n = count.entry(size).or_default();
                *n += 1;
                *n - 1
            })
        };
        let mut at = vec![0usize; self.sizes.len()];
        at[0] = take(self.size(0), &mut free);
        for (k, p) in self.passes.iter().enumerate() {
            at[p.dst] = take(self.size(p.dst), &mut free);
            let mut done: Vec<Reg> = p.reads().filter(|r| last[*r] == k).collect();
            done.sort_unstable();
            done.dedup();
            for r in done {
                free.entry(self.size(r)).or_default().push(at[r]);
            }
        }
        (at, count)
    }
}

/// A blur's first pass: cells of `n` pixels of what `pre` makes of the picture, with `pad` more cells
/// past each end, where the picture's edge goes on as `edge` says.
fn down(pre: &Shade, n: [u32; 2], pad: [u32; 2], edge: [u32; 2]) -> Step {
    let packed = pre.pack();
    let mut s = step(LK_DOWN, packed.i, &packed.p);
    (s.entry, s.pre, s.i2) = (Entry::Blur, packed.code, [n[0] | n[1] << 16, pad[0] | pad[1] << 16, edge[0], edge[1]]);
    s
}

impl Pass {
    fn reads(&self) -> impl Iterator<Item = Reg> + '_ {
        std::iter::once(self.src).chain(self.step.aux.iter().flatten().copied())
    }

    /// `struct U` of the pass, reading a `w`×`h` image.
    fn params(&self, (w, h): (u32, u32)) -> Vec<u8> {
        let s = &self.step;
        let mut bytes = Vec::with_capacity(PARAMS);
        for v in [s.code, w, h, s.pre].iter().chain(&s.i1) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in &s.p {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in &s.i2 {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in &s.q {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes
    }
}

/// Add the passes of an op to `g` (none: no-op).
fn add(g: &mut Program, op: &FxOp) {
    let (w, h) = g.size(g.cur);
    match op {
        FxOp::BrightnessContrast { br, co } => g.px(step(OP_BRIGHTNESS_CONTRAST, [0; 4], &[*br, *co])),
        FxOp::ProcAmp { br, co, hue, sat } => g.px(step(OP_PROC_AMP, [0; 4], &[*br, *co, *hue, *sat])),
        FxOp::Tint { black, white, amount } => {
            g.px(step(OP_TINT, [0; 4], &[black[0], black[1], black[2], *amount, white[0], white[1], white[2]]));
        }
        FxOp::BlackWhite => g.px(step(OP_BLACK_WHITE, [0; 4], &[])),
        FxOp::ColorBalance { sh, md, hi, preserve } => {
            g.px(step(OP_COLOR_BALANCE, [*preserve as u32, 0, 0, 0], &[sh[0], sh[1], sh[2], 0.0, md[0], md[1], md[2], 0.0, hi[0], hi[1], hi[2]]))
        }
        FxOp::ThreeWay { sh, md, hi, range, sat } => g.px(step(
            OP_THREE_WAY,
            [op.is_identity_three_way() as u32, 0, 0, 0],
            &[sh[0], sh[1], sh[2], sh[3], md[0], md[1], md[2], md[3], hi[0], hi[1], hi[2], hi[3], range[0], range[1], range[2], range[3], *sat],
        )),
        FxOp::LeaveColor { amount, key_hue, tol, soft } => g.px(step(OP_LEAVE_COLOR, [0; 4], &[*amount, *key_hue, *tol, *soft])),
        FxOp::ChangeToColor { from_hue, to_hue, tol, soft } => g.px(step(OP_CHANGE_TO_COLOR, [0; 4], &[*from_hue, *to_hue, *tol, *soft])),
        FxOp::ColorPass { key, sim, reverse } => g.px(step(OP_COLOR_PASS, [*reverse as u32, 0, 0, 0], &[key[0], key[1], key[2], *sim])),
        FxOp::Gamma { g: gamma } => g.px(step(OP_GAMMA, [0; 4], &[*gamma])),
        FxOp::Levels { ib, iw, ob, ow, g: gamma } => g.px(step(OP_LEVELS, [0; 4], &[*ib, *iw, *ob, *ow, *gamma])),
        FxOp::Extract { lo, hi, soft, invert } => g.px(step(OP_EXTRACT, [*invert as u32, 0, 0, 0], &[*lo, *hi, *soft])),
        FxOp::Invert { channel: 4, blend } => g.px(step(OP_INVERT_ALPHA, [0; 4], &[*blend])),
        FxOp::Invert { channel, blend } => g.px(step(OP_INVERT, [*channel, 0, 0, 0], &[*blend])),
        FxOp::Posterize { n } => g.px(step(OP_POSTERIZE, [0; 4], &[*n])),
        FxOp::DirectionalBlur { dx, dy, steps } => {
            if *steps >= 2 {
                g.px(step(OP_DIRECTIONAL, [*steps, 0, 0, 0], &[*dx, *dy]));
            }
        }
        FxOp::Bokeh { levels, boost, threshold, sides, rot, rr, rings } => {
            if *rings > 0 {
                // `vfx::bokeh` on the top-left part of the working textures: each halving writes
                // the half-size image there, the boost and the gather work in place, and the
                // last pass scales it back up to the whole image.
                let (mut ww, mut wh) = (w, h);
                for _ in 0..*levels {
                    g.px(step(OP_BOKEH_DOWN, [ww, wh, 0, 0], &[]));
                    (ww, wh) = ((ww / 2).max(1), (wh / 2).max(1));
                }
                if *boost > 0.0 {
                    g.px(step(OP_BOKEH_BOOST, [ww, wh, 0, 0], &[*boost, *threshold]));
                }
                let kernel = filmcraft_render::vfx::bokeh_kernel(*sides, *rot, *rr, *rings);
                let mut gather = step(OP_BOKEH, [ww, wh, kernel.len() as u32, 0], &[]);
                gather.table = kernel.iter().map(|&(dx, dy, weight)| [dx as f32, dy as f32, weight, 0.0]).collect();
                g.px(gather);
                if *levels > 0 {
                    // `Image::transformed` by scale(w / ww, h / wh): its inverse, in f64 as there
                    let m = filmcraft_geom::Affine::scale(w as f64 / ww as f64, h as f64 / wh as f64);
                    if let Some(inv) = m.inverse() {
                        g.px(step(OP_BOKEH_UP, [ww, wh, 0, 0], &[inv.a as f32, inv.d as f32, inv.e as f32, inv.f as f32]));
                    }
                }
            }
        }
        FxOp::Unsharp { rx, ry, amount, threshold } => {
            // (radius 0: the image combined with itself)
            let original = g.cur;
            g.boxes(rx, false, true);
            g.boxes(ry, true, true);
            let mut s = step(OP_UNSHARP, [0; 4], &[*amount, *threshold]);
            s.aux[0] = Some(original);
            g.px(s);
        }
        FxOp::Crop { x0, x1, y0, y1, feather } => g.px(step(OP_CROP, [0; 4], &[*x0, *x1, *y0, *y1, *feather])),
        FxOp::Resample(r) => {
            let op = if (r.opacity - 1.0).abs() < 1e-6 { 1.0 } else { r.opacity };
            let s = match &r.inv {
                Some(m) => step(OP_RESAMPLE, r.rect, &[m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32, op, 1.0]),
                None => step(OP_RESAMPLE, [0; 4], &[0.0; 8]),
            };
            g.halve(r.halvings);
            g.resized(s, r.size);
        }
        FxOp::MotionResample(v) => {
            // the mean, as running sums: each sample reads the image before the blur and adds its
            // share to the sum of those before it
            let share = 1.0 / v.len().max(1) as f32;
            // (the image before the blur, then its halves for the samples that show it that small)
            let mut before = vec![g.cur];
            for _ in 0..v.iter().map(|r| r.halvings).max().unwrap_or(0) {
                g.halve(1);
                before.push(g.cur);
            }
            for (k, r) in v.iter().enumerate() {
                let first = if k == 0 { 1.0 } else { 0.0 };
                let mut s = match &r.inv {
                    Some(m) => {
                        step(OP_RESAMPLE_SUM, r.rect, &[m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32, r.opacity * share, 1.0, first])
                    }
                    None => step(OP_RESAMPLE_SUM, [0; 4], &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, first]),
                };
                s.src = before.get(r.halvings as usize).copied();
                s.aux[0] = (k > 0).then_some(g.cur);
                g.resized(s, r.size);
            }
        }
        FxOp::HFlip => g.px(step(OP_HFLIP, [0; 4], &[])),
        FxOp::VFlip => g.px(step(OP_VFLIP, [0; 4], &[])),
        FxOp::Mirror { cx, cy, nx, ny } => g.px(step(OP_MIRROR, [0; 4], &[*cx, *cy, *nx, *ny])),
        FxOp::Offset { dx, dy, blend } => g.px(step(OP_OFFSET, [0; 4], &[*dx, *dy, *blend])),
        FxOp::AscCdl { slope: s, offset: o, power: p, sat } => {
            g.px(step(OP_ASC_CDL, [0; 4], &[s[0], s[1], s[2], *sat, o[0], o[1], o[2], 0.0, p[0], p[1], p[2]]));
        }
        FxOp::ChannelMix { m } => {
            let p: Vec<f32> = m.iter().flatten().copied().collect();
            g.px(step(OP_CHANNEL_MIX, [0; 4], &p));
        }
        FxOp::ColorReplace { sim, solid, target: t, replace: r, replace_hsl: h } => {
            g.px(step(OP_COLOR_REPLACE, [*solid as u32, 0, 0, 0], &[t[0], t[1], t[2], *sim, r[0], r[1], r[2], 0.0, h[0], h[1], h[2]]))
        }
        FxOp::AlphaAdjust { opacity, ignore, invert, mask_only } => {
            g.px(step(OP_ALPHA_ADJUST, [*ignore as u32, *invert as u32, *mask_only as u32, 0], &[*opacity]));
        }
        FxOp::Vignette { amount, midpoint, roundness, feather, target } => {
            if amount.abs() >= 1e-5 {
                g.px(step(OP_VIGNETTE, [0; 4], &[*amount, *midpoint, *roundness, *feather, target[0], target[1], target[2]]));
            }
        }
        FxOp::VideoLimiter { max, comp, axis, warn, warning_color } => {
            g.px(step(OP_VIDEO_LIMITER, [*axis, *warn as u32, 0, 0], &[*max, *comp, warning_color[0], warning_color[1], warning_color[2]]));
        }
        FxOp::Lumetri {
            gains,
            exposure,
            contrast,
            hl,
            sh,
            wh,
            bl,
            sat,
            creative_on,
            faded,
            vib,
            st,
            ht,
            vignette_on,
            va,
            vmid,
            vround,
            vfeather,
            aspect,
            ..
        } => {
            let ge = [gains[0] * exposure, gains[1] * exposure, gains[2] * exposure];
            let b0 = -bl * 0.15;
            let w0 = 1.0 - wh * 0.15;
            let sh_k = sh * 0.35;
            let hl_k = hl * 0.35;
            let vround_aspect = filmcraft_render::gpufx::lumetri_vignette_aspect(*aspect, *vround);
            let st_k = [(st[0] - 0.5) * 0.3, (st[1] - 0.5) * 0.3, (st[2] - 0.5) * 0.3];
            let ht_k = [(ht[0] - 0.5) * 0.3, (ht[1] - 0.5) * 0.3, (ht[2] - 0.5) * 0.3];

            let p = [
                ge[0],
                ge[1],
                ge[2],
                b0,
                w0,
                sh_k,
                hl_k,
                *contrast,
                *faded,
                *sat,
                *vib,
                *va,
                *vmid,
                *vfeather,
                vround_aspect,
                0.0,
                st_k[0],
                st_k[1],
                st_k[2],
                0.0,
                ht_k[0],
                ht_k[1],
                ht_k[2],
                0.0,
            ];
            g.px(step(OP_LUMETRI, [*creative_on as u32, *vignette_on as u32, 0, 0], &p));
        }
        FxOp::Look(l) => g.look(l),
        FxOp::Over(o) => {
            let picture = g.cur;
            for op in &o.ops {
                add(g, op);
            }
            let top = Light { image: g.cur, n: 1, weight: 1.0 };
            g.put_together(&o.post, picture, &[top]);
        }
        FxOp::Masked(m) => {
            let picture = g.cur;
            for op in &m.ops {
                add(g, op);
            }
            let mut s = step(LK_WEIGH, [m.keep as u32, m.cover.is_some() as u32, 0, 0], &[m.opacity]);
            (s.entry, s.src, s.aux[0], s.cover) = (Entry::Glow, Some(picture), Some(g.cur), m.cover.clone());
            g.px(s);
        }
        FxOp::Chain(v) => {
            for op in v {
                add(g, op);
            }
        }
    }
}

impl FxStage {
    /// Whether `device` can run the stage: compute shaders with 16×16 workgroups and a storage
    /// texture (WebGL2-class devices can't; they render effects on the CPU).
    pub(crate) fn supported(device: &wgpu::Device) -> bool {
        let l = device.limits();
        l.max_storage_textures_per_shader_stage >= 1
            && l.max_compute_invocations_per_workgroup >= 256
            && l.max_compute_workgroup_size_x >= 64
            && l.max_compute_workgroup_size_y >= 16
            && l.max_compute_workgroups_per_dimension >= 1
    }

    pub(crate) fn new(device: &wgpu::Device, composite: &wgpu::ShaderModule, layer_bgl: &wgpu::BindGroupLayout, layouts: &Layouts) -> Self {
        let Layouts { bgl, pipeline, format } = layouts.clone();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("filmcraft-fx"), source: wgsl(include_str!("fx.wgsl"), format) });
        let compute = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("fx"),
                layout: Some(&pipeline),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let spl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx-source"),
            bind_group_layouts: &[Some(layer_bgl)],
            immediate_size: 0,
        });
        let source = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fx-source"),
            layout: Some(&spl),
            vertex: wgpu::VertexState { module: composite, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: composite,
                entry_point: Some("fs_fx_source"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            px: compute("fx_px"),
            run: compute("fx_run"),
            format,
            look: None,
            covers: Vec::new(),
            bgl,
            source,
            pool: HashMap::new(),
            used: HashSet::new(),
            frames: 0,
            created: 0,
        }
    }

    /// VixL: the stage with `look.wgsl`'s pipelines.
    pub(crate) fn with_look(self, look: LookPipelines) -> Self {
        Self { look: Some(look), ..self }
    }

    /// Whether the stage has a pipeline for each of `fx`'s passes, on images that fit in a texture.
    pub(crate) fn runs(&self, fx: &LayerFx, max_side: u32) -> bool {
        fx.longest_side() <= max_side && (self.look.is_some() || !Program::new((1, 1), &fx.ops).needs_look())
    }

    /// Start a frame: pooled textures of sizes no layer uses by [`end_frame`](Self::end_frame)
    /// are released then. Frames nest (a composite of several steps is one frame around the
    /// layers of each step): the pool is trimmed when the outermost one ends.
    pub(crate) fn begin_frame(&mut self) {
        if self.frames == 0 {
            self.used.clear();
        }
        self.frames = self.frames.saturating_add(1);
    }

    pub(crate) fn end_frame(&mut self) {
        self.frames = self.frames.saturating_sub(1);
        if self.frames == 0 {
            let used = &self.used;
            self.pool.retain(|k, _| used.contains(k));
        }
    }

    #[cfg(test)]
    pub(crate) fn created(&self) -> u64 {
        self.created
    }

    /// No working textures held.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.pool.is_empty()
    }

    fn targets(&mut self, device: &wgpu::Device, size: (u32, u32), n: usize) -> Vec<Target> {
        self.used.insert(size);
        let v = self.pool.entry(size).or_default();
        while v.len() < n {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("filmcraft-fx"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = t.create_view(&Default::default());
            v.push((t, view));
            self.created = self.created.saturating_add(1);
        }
        v.iter().take(n).cloned().collect()
    }

    /// Prepare the passes of `fx`, whose source draw uses `source_bg` (a layer bind group whose
    /// uniforms map the frame onto the working image). None when the working image does not fit
    /// in a texture (the layer is then drawn without its effects — never larger than the source
    /// frame, which would not have uploaded either).
    pub(crate) fn job(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        fx: &LayerFx,
        source_bg: wgpu::BindGroup,
        dummy: &wgpu::TextureView,
    ) -> Option<FxJob> {
        if !self.runs(fx, device.limits().max_texture_dimension_2d) {
            return None;
        }
        let program = Program::new((fx.size.0.max(1), fx.size.1.max(1)), &fx.ops);
        let (at, counts) = program.textures();
        let targets: HashMap<(u32, u32), Vec<Target>> = counts.into_iter().map(|(size, n)| (size, self.targets(device, size, n))).collect();
        let image = |r: Reg| targets.get(&program.size(r)).and_then(|t| t.get(*at.get(r)?));
        // the parameters of all passes in one buffer
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1) as usize;
        let stride = PARAMS.next_multiple_of(align);
        let mut bytes = vec![0u8; stride * program.passes.len()];
        for (chunk, p) in bytes.chunks_exact_mut(stride).zip(&program.passes) {
            for (d, s) in chunk.iter_mut().zip(p.params(program.size(p.src))) {
                *d = s;
            }
        }
        let params = (!bytes.is_empty()).then(|| {
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("fx-u"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, &bytes);
            buf
        });
        let mut dispatches = Vec::with_capacity(program.passes.len());
        for (k, p) in program.passes.iter().enumerate() {
            let s = &p.step;
            let table = (!s.table.is_empty()).then(|| table_texture(device, queue, &s.table));
            let cover = s.cover.as_ref().map(|c| cover_texture(&mut self.covers, (device, queue), c));
            let mut aux = [dummy; LIGHTS];
            for (view, r) in aux.iter_mut().zip(s.aux) {
                if let Some(r) = r {
                    *view = &image(r)?.1;
                }
            }
            if let Some(t) = &table {
                aux[0] = t;
            }
            if let Some(c) = &cover {
                aux[1] = c;
            }
            let texture = |binding: u32, view| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(view) };
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fx"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: params.as_ref()?,
                            offset: (k * stride) as u64,
                            size: std::num::NonZeroU64::new(PARAMS as u64),
                        }),
                    },
                    texture(1, &image(p.src)?.1),
                    texture(2, &image(p.dst)?.1),
                    texture(3, aux[0]),
                    texture(4, aux[1]),
                    texture(5, aux[2]),
                ],
            });
            let (dw, dh) = program.size(p.dst);
            let groups = match s.entry {
                Entry::Run => ((if s.i1[2] != 0 { dw } else { dh }).div_ceil(64), 1),
                Entry::Px => (dw.div_ceil(16), dh.div_ceil(16)),
                Entry::Blur | Entry::Glow | Entry::Draw => (dw.div_ceil(8), dh.div_ceil(8)),
            };
            dispatches.push(Dispatch { entry: s.entry, bg, groups });
        }
        let result = image(program.cur)?;
        Some(FxJob { source_bg, source_target: image(0)?.1.clone(), dispatches, result: result.1.clone(), result_texture: result.0.clone() })
    }

    /// Record a job (source draw, then its compute passes) into `enc`.
    pub(crate) fn record(&self, enc: &mut wgpu::CommandEncoder, job: &FxJob) {
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fx-source"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &job.source_target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.source);
            pass.set_bind_group(0, &job.source_bg, &[]);
            pass.draw(0..6, 0..1);
        }
        if job.dispatches.is_empty() {
            return;
        }
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("fx"), timestamp_writes: None });
        for d in &job.dispatches {
            let pipeline = match (d.entry, &self.look) {
                (Entry::Run, _) => &self.run,
                (Entry::Blur, Some(l)) => &l.blur,
                (Entry::Glow, Some(l)) => &l.glow,
                (Entry::Draw, Some(l)) => &l.draw,
                // (`job` makes no look passes without their pipelines)
                (Entry::Px, _) | (_, None) => &self.px,
            };
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &d.bg, &[]);
            pass.dispatch_workgroups(d.groups.0, d.groups.1, 1);
        }
    }
}
