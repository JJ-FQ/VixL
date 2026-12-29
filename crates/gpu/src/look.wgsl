// VixL: glows, shadows, gradients, grain, keys and warps (`filmcraft_render::look::Shade`) and the blur
// behind them (`filmcraft_render::soft_blur`). Follows `fx_common.wgsl` in its module. The numbers of a
// shade are laid out by `Shade::pack`; each function here is the twin of one there.

// ---- the blur: cells of the picture, a line pass per axis, back up

const LK_DOWN: u32 = 1u;
const LK_LINE: u32 = 2u;
const LK_UP: u32 = 3u;

// Cells past each end of an axis (`soft_blur::PAD`).
const PAD: i32 = 2;

// Where the pixel `i` of `n` is read from: edge 0 transparent (-1), 1 repeated, 2 wrapped around.
fn edge_place(i: i32, n: i32, edge: u32) -> i32 {
    if i >= 0 && i < n {
        return i;
    }
    if edge == 1u {
        return clamp(i, 0, n - 1);
    }
    if edge == 2u {
        return ((i % n) + n) % n;
    }
    return -1;
}

fn premul_rgb(p: vec4<f32>) -> vec3<f32> {
    if p.a <= 1e-6 {
        return vec3(0.0);
    }
    return p.rgb / p.a;
}

fn max3(v: vec3<f32>) -> f32 {
    return max(max(v.x, v.y), v.z);
}

// `look::glow`
fn glow_of(c: vec3<f32>, sat: f32, tinted: bool, tint: vec3<f32>) -> vec3<f32> {
    let l = luma709(c);
    if tinted {
        return tint * l;
    }
    if abs(sat - 1.0) < 1e-4 {
        return c;
    }
    return max(vec3(l) + (c - vec3(l)) * sat, vec3(0.0));
}

fn ld_clamped(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(src, clamp(p, vec2(0), size() - 1), 0);
}

fn display_luma(p: vec2<i32>) -> f32 {
    let c = ld_clamped(p);
    return linear_to_srgb1(clamp(luma709(c.rgb), 0.0, 1.0)) * min(c.a, 1.0);
}

fn linear_luma(p: vec2<i32>) -> f32 {
    return luma709(ld_clamped(p).rgb);
}

fn sobel(a: vec3<f32>, b: vec2<f32>, c: vec3<f32>) -> f32 {
    // a: the row above, b: left and right, c: the row below
    let gx = a.z + 2.0 * b.y + c.z - a.x - 2.0 * b.x - c.x;
    let gy = c.x + 2.0 * c.y + c.z - a.x - 2.0 * a.y - a.z;
    return sqrt(gx * gx + gy * gy);
}

// What is blurred, made from the pixel `p` of the picture.
fn pre_shade(code: u32, p: vec2<i32>) -> vec4<f32> {
    switch code {
        case 3u: {
            let o = ld(p);
            if o.a <= 1e-6 {
                return vec4(0.0);
            }
            let h = o * smoothstep_fx(u.p0.x, u.p0.y, luma709(enc(o.rgb / o.a)));
            return vec4(glow_of(h.rgb, u.p0.z, u.i1.x != 0u, u.p1.xyz), h.a);
        }
        case 4u: {
            if u.i1.x == 0u {
                return vec4(ld(p).a * u.p0.z);
            }
            let pc = vec2<f32>(p) + 0.5 - u.p0.xy;
            return vec4(sample_bilinear(pc.x, pc.y).a * u.p0.z);
        }
        case 5u: {
            let e = sobel(
                vec3(display_luma(p + vec2(-1, -1)), display_luma(p + vec2(0, -1)), display_luma(p + vec2(1, -1))),
                vec2(display_luma(p + vec2(-1, 0)), display_luma(p + vec2(1, 0))),
                vec3(display_luma(p + vec2(-1, 1)), display_luma(p + vec2(0, 1)), display_luma(p + vec2(1, 1))),
            );
            return vec4(smoothstep_fx(u.p0.x, u.p0.x + 0.1, e / 4.0));
        }
        default: {
            return ld(p);
        }
    }
}

// One cell: the mean of `pre` (i0.w) over its block. i2 = (nx | ny << 16, pads the same way, edges).
fn blur_down(p: vec2<i32>) -> vec4<f32> {
    let s = size();
    let n = vec2<i32>(i32(u.i2.x & 0xffffu), i32(u.i2.x >> 16u));
    let first = (p - vec2<i32>(i32(u.i2.y & 0xffffu), i32(u.i2.y >> 16u))) * n;
    var acc = vec4(0.0);
    for (var j = 0; j < n.y; j++) {
        let y = edge_place(first.y + j, s.y, u.i2.w);
        if y < 0 {
            continue;
        }
        var row = vec4(0.0);
        for (var i = 0; i < n.x; i++) {
            let x = edge_place(first.x + i, s.x, u.i2.z);
            if x >= 0 {
                row += pre_shade(u.i0.w, vec2(x, y));
            }
        }
        acc += row;
    }
    return acc * (1.0 / f32(n.x * n.y));
}

// `soft_blur::weight`
fn line_weight(k: i32, s: f32) -> f32 {
    let t = f32(abs(k)) / (2.0 * s);
    if t < 0.5 {
        return 0.75 - t * t;
    }
    if t < 1.5 {
        return 0.5 * (1.5 - t) * (1.5 - t);
    }
    return 0.0;
}

// A line pass along x (i2.x = 0) or y (1) with sigma q.x cells, or the one of the row in `aux`
// (i2.w = 1); i2.y: edge, i2.z: cells past each end.
fn blur_line(p: vec2<i32>) -> vec4<f32> {
    let cells = size();
    let vertical = u.i2.x != 0u;
    let n = select(cells.x, cells.y, vertical);
    let at = select(p.x, p.y, vertical);
    let pad = i32(u.i2.z);
    let turn = max(n - 2 * pad, 1);
    var s = u.q.x;
    if u.i2.w != 0u {
        s = textureLoad(aux, vec2(p.y % 64, p.y / 64), 0).x;
    }
    let r = max(i32(ceil(3.0 * s)) - 1, 0);
    var acc = vec4(0.0);
    var total = 0.0;
    for (var k = -r; k <= r; k++) {
        let w = line_weight(k, s);
        total += w;
        var j = at + k;
        if u.i2.y == 1u {
            j = clamp(j, 0, n - 1);
        } else if u.i2.y == 2u {
            j = (((j - pad) % turn) + turn) % turn + pad;
        }
        if j >= 0 && j < n {
            acc += textureLoad(src, select(vec2(j, p.y), vec2(p.x, j), vertical), 0) * w;
        }
    }
    return acc / total;
}

// `soft_blur::spline`
fn spline(f: f32) -> vec4<f32> {
    let g = 1.0 - f;
    return vec4(
        g * g * g / 6.0,
        (3.0 * f * f * f - 6.0 * f * f + 4.0) / 6.0,
        (-3.0 * f * f * f + 3.0 * f * f + 3.0 * f + 1.0) / 6.0,
        f * f * f / 6.0,
    );
}

// Cells to pixels along y (i2.x pixels per cell); along x whoever reads the result does it (`up_x`).
fn blur_up(p: vec2<i32>) -> vec4<f32> {
    let c = (f32(p.y) + 0.5) / f32(u.i2.x) - 0.5 + f32(PAD);
    let j = floor(c);
    let w = spline(c - j);
    let i = i32(j);
    return ld(vec2(p.x, i - 1)) * w.x + ld(vec2(p.x, i)) * w.y + ld(vec2(p.x, i + 1)) * w.z + ld(vec2(p.x, i + 2)) * w.w;
}

@compute @workgroup_size(8, 8)
fn lk_blur(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(dst)) {
        return;
    }
    let p = vec2<i32>(id.xy);
    var o: vec4<f32>;
    if u.i0.x == LK_DOWN {
        o = blur_down(p);
    } else if u.i0.x == LK_LINE {
        o = blur_line(p);
    } else {
        o = blur_up(p);
    }
    put(p, o);
}

// ---- put together with the blurred light

fn up_aux(n: u32, p: vec2<i32>) -> vec4<f32> {
    if n <= 1u {
        return textureLoad(aux, p, 0);
    }
    let c = (f32(p.x) + 0.5) / f32(n) - 0.5 + f32(PAD);
    let j = floor(c);
    let w = spline(c - j);
    let i = i32(j);
    return textureLoad(aux, vec2(i - 1, p.y), 0) * w.x + textureLoad(aux, vec2(i, p.y), 0) * w.y
        + textureLoad(aux, vec2(i + 1, p.y), 0) * w.z + textureLoad(aux, vec2(i + 2, p.y), 0) * w.w;
}

fn up_aux1(n: u32, p: vec2<i32>) -> vec4<f32> {
    if n <= 1u {
        return textureLoad(aux1, p, 0);
    }
    let c = (f32(p.x) + 0.5) / f32(n) - 0.5 + f32(PAD);
    let j = floor(c);
    let w = spline(c - j);
    let i = i32(j);
    return textureLoad(aux1, vec2(i - 1, p.y), 0) * w.x + textureLoad(aux1, vec2(i, p.y), 0) * w.y
        + textureLoad(aux1, vec2(i + 1, p.y), 0) * w.z + textureLoad(aux1, vec2(i + 2, p.y), 0) * w.w;
}

fn up_aux2(n: u32, p: vec2<i32>) -> vec4<f32> {
    if n <= 1u {
        return textureLoad(aux2, p, 0);
    }
    let c = (f32(p.x) + 0.5) / f32(n) - 0.5 + f32(PAD);
    let j = floor(c);
    let w = spline(c - j);
    let i = i32(j);
    return textureLoad(aux2, vec2(i - 1, p.y), 0) * w.x + textureLoad(aux2, vec2(i, p.y), 0) * w.y
        + textureLoad(aux2, vec2(i + 1, p.y), 0) * w.z + textureLoad(aux2, vec2(i + 2, p.y), 0) * w.w;
}

// The sum of up to three blurs: i2 = (their cells' widths, how many), q = their weights.
fn blurred(p: vec2<i32>) -> vec4<f32> {
    var sum = up_aux(u.i2.x, p) * u.q.x;
    if u.i2.w > 1u {
        sum += up_aux1(u.i2.y, p) * u.q.y;
    }
    if u.i2.w > 2u {
        sum += up_aux2(u.i2.z, p) * u.q.z;
    }
    return sum;
}

fn over(top: vec4<f32>, under: vec4<f32>) -> vec4<f32> {
    return top + under * (1.0 - top.a);
}

fn glow_shade(code: u32, p: vec2<i32>) -> vec4<f32> {
    let q = blurred(p);
    if code == 2u {
        return q;
    }
    let o = ld(p);
    switch code {
        case 6u: {
            let add = glow_of(q.rgb, u.p0.w, u.i1.x != 0u, u.p1.xyz) * u.p0.xyz;
            let b = select(o, vec4(0.0), u.i1.z != 0u);
            if u.i1.y != 0u {
                let a = min(add, vec3(1.0));
                return vec4(b.rgb + a - min(b.rgb, vec3(1.0)) * a, b.a + (1.0 - b.a) * max3(a));
            }
            return vec4(b.rgb + add, b.a + (1.0 - b.a) * clamp(max3(add), 0.0, 1.0));
        }
        case 7u: {
            let v = min(q.a * 2.0, 1.0);
            var k = 0.0;
            if u.i1.y != 0u {
                k = v * u.p0.w;
            } else if v > 0.02 {
                k = u.p0.w;
            }
            if k <= 0.0 || o.a >= 1.0 {
                return o;
            }
            var c = u.p0.xyz;
            if u.i1.x != 0u {
                c = u.p1.xyz + (u.p0.xyz - u.p1.xyz) * v;
            }
            return over(o, vec4(c * k, k));
        }
        case 8u: {
            let shadow = vec4(u.p0.xyz * q.a, q.a);
            if u.i1.x != 0u || o.a <= 0.0 {
                return shadow;
            }
            return over(o, shadow);
        }
        case 9u: {
            let d = o.rgb - q.rgb;
            let sharpened = max(o.rgb + d * u.p0.x, vec3(0.0));
            return vec4(select(o.rgb, sharpened, abs(d) >= vec3(u.p0.y * o.a)), o.a);
        }
        case 10u: {
            let m = u.i1.x;
            return select(o, q, vec4<bool>((m & 1u) != 0u, (m & 2u) != 0u, (m & 4u) != 0u, (m & 8u) != 0u));
        }
        case 11u: {
            return vec4(min(q.x * 3.0, 1.0));
        }
        case 12u: {
            let v = (o.x * 0.6 + q.x * 1.6) * u.p0.w;
            return vec4(u.p0.xyz * v, min(v, 1.0));
        }
        default: {
            return o + (q - o) * u.p0.x;
        }
    }
}

// 14: the picture effects leave (`aux`), weighed by a mask (`aux1`) and an opacity against the picture
// before them, or against nothing.
fn weigh(p: vec2<i32>) -> vec4<f32> {
    let q = textureLoad(aux, p, 0);
    var c = u.p0.x;
    if u.i1.y != 0u {
        c *= textureLoad(aux1, p, 0).x;
    }
    if u.i1.x == 0u {
        return q * c;
    }
    let o = ld(p);
    return o + (q - o) * c;
}

@compute @workgroup_size(8, 8)
fn lk_glow(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(dst)) {
        return;
    }
    let p = vec2<i32>(id.xy);
    var o: vec4<f32>;
    if u.i0.x == 14u {
        o = weigh(p);
    } else {
        o = glow_shade(u.i0.x, p);
    }
    put(p, o);
}

// ---- functions of the picture alone

// 64-bit integers as (low, high) halves, for `effects::hash3` and `vfx::hash01`.
fn mul32(a: u32, b: u32) -> vec2<u32> {
    let al = a & 0xffffu;
    let ah = a >> 16u;
    let bl = b & 0xffffu;
    let bh = b >> 16u;
    let p0 = al * bl;
    let p1 = al * bh;
    let p2 = ah * bl;
    let mid = (p0 >> 16u) + (p1 & 0xffffu) + (p2 & 0xffffu);
    return vec2((p0 & 0xffffu) | (mid << 16u), ah * bh + (p1 >> 16u) + (p2 >> 16u) + (mid >> 16u));
}

fn mul64(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    let m = mul32(a.x, b.x);
    return vec2(m.x, m.y + a.x * b.y + a.y * b.x);
}

fn add64(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    let lo = a.x + b.x;
    return vec2(lo, a.y + b.y + select(0u, 1u, lo < a.x));
}

// h ^ (h >> 31), × K, h ^ (h >> 29)
fn stir(h0: vec2<u32>) -> vec2<u32> {
    let h1 = h0 ^ vec2((h0.x >> 31u) | (h0.y << 1u), h0.y >> 31u);
    let h2 = mul64(h1, vec2(0x1ce4e5b9u, 0xbf58476du));
    return h2 ^ vec2((h2.x >> 29u) | (h2.y << 3u), h2.y >> 29u);
}

fn hash_xy(x: u32, y: u32) -> vec2<u32> {
    return mul64(vec2(x, 0u), vec2(0x7f4a7c15u, 0x9e3779b9u)) ^ mul64(vec2(y, 0u), vec2(0x27d4eb4fu, 0xc2b2ae3du));
}

// The top 24 bits as 0..1.
fn unit(h: vec2<u32>) -> f32 {
    return f32(h.y >> 8u) / 16777216.0;
}

fn mix_px(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    return a + (b - a) * t;
}

// `look::within`
fn within(p: vec4<f32>, c: vec3<f32>, opacity: f32) -> vec4<f32> {
    return vec4(c * p.a * opacity + p.rgb * (1.0 - opacity), p.a);
}

// `look::cover`
fn cover(p: vec4<f32>, c: vec3<f32>, a: f32) -> vec4<f32> {
    if a <= 0.0 {
        return p;
    }
    return vec4(c * a, a) + p * (1.0 - a);
}

fn inverse_power(at: vec2<f32>, pc: vec2<f32>, e: f32) -> f32 {
    let v = pc - at;
    return 1.0 / pow(max(sqrt(v.x * v.x + v.y * v.y), 1.0), e);
}

fn ycc(c: vec3<f32>) -> vec3<f32> {
    let y = luma709(c);
    return vec3(y, (c.z - y) / 1.8556, (c.x - y) / 1.5748);
}

fn to_grid_line(v: f32, n: f32) -> f32 {
    let r = v - n * floor(v / n);
    return min(r, n - r);
}

fn mosaic_tile(i: vec2<i32>) -> vec4<f32> {
    let t = (vec2<f32>(min(i, vec2<i32>(u.i1.xy) - 1)) + 0.5) * u.p0.xy;
    return sample_clamped(t.x, t.y);
}

// `vfx::blend_simple`
fn blend_simple(mode: u32, b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {
    let screen = vec3(1.0) - (vec3(1.0) - min(b, vec3(1.0))) * (vec3(1.0) - min(s, vec3(1.0)));
    switch mode {
        case 1u: {
            return b + s;
        }
        case 2u: {
            return screen;
        }
        case 3u: {
            return b * s;
        }
        case 4u: {
            let high = vec3(1.0) - 2.0 * (vec3(1.0) - min(b, vec3(1.0))) * (vec3(1.0) - min(s, vec3(1.0)));
            return select(high, 2.0 * b * s, b < vec3(0.5));
        }
        default: {
            return s;
        }
    }
}

// `vfx::distort::round_rect_sdf`
fn round_rect(pc: vec2<f32>, r: vec4<f32>, radius: f32) -> f32 {
    let c = (r.xy + r.zw) / 2.0;
    let ext = (r.zw - r.xy) / 2.0 - vec2(radius);
    let q = abs(pc - c) - ext;
    let outside = max(q, vec2(0.0));
    return sqrt(outside.x * outside.x + outside.y * outside.y) + min(max(q.x, q.y), 0.0) - radius;
}

fn draw_shade(code: u32, p: vec2<i32>) -> vec4<f32> {
    let o = ld(p);
    let pc = vec2<f32>(p) + 0.5;
    switch code {
        case 20u: {
            if o.a <= 0.0 {
                return o;
            }
            let e = u.p2.w;
            let w = vec4(inverse_power(u.p0.xy, pc, e), inverse_power(u.p0.zw, pc, e), inverse_power(u.p1.xy, pc, e), inverse_power(u.p1.zw, pc, e));
            let c = (u.p2.xyz * w.x + u.p3.xyz * w.y + u.p4.xyz * w.z + u.p5.xyz * w.w) / (w.x + w.y + w.z + w.w);
            return within(o, dec(c), u.p3.w);
        }
        case 21u: {
            if o.a <= 0.0 {
                return o;
            }
            let d = pc - u.p0.xy;
            let v = u.p0.zw;
            let l2 = max(v.x * v.x + v.y * v.y, 1e-9);
            var t = (d.x * v.x + d.y * v.y) / l2;
            if u.i1.x != 0u {
                t = sqrt((d.x * d.x + d.y * d.y) / l2);
            }
            return within(o, dec(u.p1.xyz + (u.p2.xyz - u.p1.xyz) * clamp(t, 0.0, 1.0)), u.p1.w);
        }
        case 22u: {
            let d = pc - u.p0.xy;
            let v = u.p0.zw;
            let l2 = max(v.x * v.x + v.y * v.y, 1e-6);
            let along = (d.x * v.x + d.y * v.y) / l2;
            let across = (d.y * v.x - d.x * v.y) / l2;
            var t = along;
            if u.i1.x == 1u {
                t = sqrt((d.x * d.x + d.y * d.y) / l2);
            } else if u.i1.x == 2u {
                t = abs(along);
            } else if u.i1.x == 3u {
                t = abs(along) + abs(across);
            }
            if u.p3.x > 0.0 {
                // seed 13 × 0x27d4eb2f165667c5
                let h = stir(hash_xy(u32(p.x), u32(p.y)) ^ mul64(vec2(13u, 0u), vec2(0x165667c5u, 0x27d4eb2fu)));
                let g = mul64(h, vec2(0x133111ebu, 0x94d049bbu));
                t += (unit(g) - 0.5) * u.p3.x * 0.1;
            }
            t = powf(clamp(t, 0.0, 1.0), u.p3.y);
            let c = u.p1 + (u.p2 - u.p1) * t;
            return mix_px(vec4(dec(c.rgb) * c.a, c.a), o, u.p3.z);
        }
        case 23u: {
            var d = u.p0.xy;
            if u.i1.x != 0u {
                d = (pc - u.p1.xy) * u.p1.z;
            }
            let r = sample_bilinear(pc.x - d.x, pc.y - d.y);
            let b = sample_bilinear(pc.x + d.x, pc.y + d.y);
            return mix_px(vec4(r.x, o.y, b.z, max(max(r.a, o.a), b.a)), o, u.p0.z);
        }
        case 24u: {
            if o.a <= 0.0 {
                return o;
            }
            let g = vec2<u32>((vec2<f32>(p) + 0.01) / u.p0.y);
            let xy = hash_xy(g.x, g.y);
            let k = vec2(0x9e3779f9u, 0x165667b1u);
            var n = vec3(unit(stir(xy ^ u.i1.xy)));
            if u.i1.z != 0u {
                n.y = unit(stir(xy ^ add64(u.i1.xy, mul64(vec2(7777u, 0u), k))));
                n.z = unit(stir(xy ^ add64(u.i1.xy, mul64(vec2(99991u, 0u), k))));
            }
            // (`dec` clamps to 0..1 whether Clip is on or not)
            return vec4(dec(enc(premul_rgb(o)) + (n - 0.5) * u.p0.x) * o.a, o.a);
        }
        case 25u: {
            if o.a <= 0.0 {
                return o;
            }
            return vec4((u.p0.xyz + (premul_rgb(o) - u.p0.xyz) * u.p0.w) * o.a, o.a);
        }
        case 26u: {
            let d = pc - u.p1.xy;
            return cover(o, u.p0.xyz, clamp(u.p1.z - sqrt(d.x * d.x + d.y * d.y) + 0.5, 0.0, 1.0) * u.p0.w);
        }
        case 27u: {
            let v = vec2<f32>(p) - u.p1.xy;
            let d = min(to_grid_line(v.x, u.p1.z), to_grid_line(v.y, u.p1.z));
            return cover(o, u.p0.xyz, clamp(u.p1.w * 0.5 - d + 0.5, 0.0, 1.0) * u.p0.w);
        }
        case 28u: {
            if o.a <= 0.0 {
                return o;
            }
            var l = linear_to_srgb1(max(luma709(o.rgb / o.a), 0.0));
            if u.i1.x != 0u {
                l = 1.0 - l;
            }
            let th = u.p0.x;
            let cut = u.p0.y;
            if l <= cut {
                return vec4(0.0);
            }
            if l >= max(th, cut + 1e-3) {
                return o;
            }
            return o * ((l - cut) / max(th - cut, 1e-3));
        }
        case 29u: {
            if o.a <= 0.0 {
                return o;
            }
            let c = enc(o.rgb / o.a);
            let d = ycc(c) - u.p0.xyz;
            let a = o.a * clamp((sqrt(d.y * d.y + d.z * d.z) + abs(d.x) * 0.15 - u.p1.x) / u.p1.y, 0.0, 1.0);
            return vec4(dec(c) * a, a);
        }
        case 30u: {
            let t = u.p0.x;
            let gx = sample_clamped(pc.x + t, pc.y).a - sample_clamped(pc.x - t, pc.y).a;
            let gy = sample_clamped(pc.x, pc.y + t).a - sample_clamped(pc.x, pc.y - t).a;
            let s = -(gx * u.p0.y + gy * u.p0.z) * u.p0.w * o.a;
            return vec4(min(max(o.rgb + vec3(s), vec3(0.0)), vec3(o.a)), o.a);
        }
        case 31u: {
            let a = luma709(sample_clamped(pc.x + u.p0.x, pc.y + u.p0.y).rgb);
            let b = luma709(sample_clamped(pc.x - u.p0.x, pc.y - u.p0.y).rgb);
            let v = vec3(srgb_to_linear1(clamp(0.5 + (a - b) * u.p0.z * 2.0, 0.0, 1.0)) * o.a);
            return vec4(v + (o.rgb - v) * u.p0.w, o.a);
        }
        case 32u: {
            var m = min(sobel(
                vec3(linear_luma(p + vec2(-1, -1)), linear_luma(p + vec2(0, -1)), linear_luma(p + vec2(1, -1))),
                vec2(linear_luma(p + vec2(-1, 0)), linear_luma(p + vec2(1, 0))),
                vec3(linear_luma(p + vec2(-1, 1)), linear_luma(p + vec2(0, 1)), linear_luma(p + vec2(1, 1))),
            ), 1.0);
            if u.i1.x == 0u {
                m = 1.0 - m;
            }
            let v = vec3(m * o.a);
            return vec4(v + (o.rgb - v) * u.p0.x, o.a);
        }
        case 33u: {
            let q = vec2<f32>((p * i32(u.i1.x)) % size()) + 0.5;
            return sample_clamped(q.x + u.p0.x, q.y);
        }
        case 34u: {
            let sharp = mosaic_tile(vec2<i32>((vec2<f32>(p) + 0.01) / u.p0.xy));
            if u.p0.z <= 0.0 {
                return sharp;
            }
            let v = clamp(pc / u.p0.xy - 0.5, vec2(0.0), vec2<f32>(u.i1.xy) - 1.0);
            let i = vec2<i32>(v);
            let t = v - vec2<f32>(i);
            let top = mix_px(mosaic_tile(i), mosaic_tile(i + vec2(1, 0)), t.x);
            let low = mix_px(mosaic_tile(i + vec2(0, 1)), mosaic_tile(i + vec2(1, 1)), t.x);
            return mix_px(sharp, mix_px(top, low, t.y), u.p0.z);
        }
        case 35u: {
            let g = (pc.x * u.p0.x + pc.y * u.p0.y - u.p0.z) / u.p0.w;
            let c = u.p1.x;
            let soft = u.p1.y;
            if soft <= 1e-4 {
                return select(vec4(0.0), o, c <= 0.0 || g >= c);
            }
            return o * clamp((g - c * (1.0 + soft) + soft) / soft, 0.0, 1.0);
        }
        case 36u: {
            let d = round_rect(pc, u.p0, u.p1.x);
            var v = o;
            if u.p1.z > 0.0 {
                v = cover(v, u.p2.xyz, clamp(0.5 - d, 0.0, 1.0) - clamp(0.5 - d - u.p1.z, 0.0, 1.0));
            }
            if u.p1.y > 0.0 {
                v *= clamp(-d / u.p1.y, 0.0, 1.0);
            } else {
                v *= clamp(0.5 - d, 0.0, 1.0);
            }
            if u.i1.x != 0u {
                v = over(v, vec4(u.p3.xyz, 1.0));
            }
            return v;
        }
        case 37u: {
            let v = pc - u.p0.xy;
            var d = sqrt(v.x * v.x + v.y * v.y);
            if u.i1.x != 0u {
                d = max(abs(v.x), abs(v.y));
            }
            var k = clamp(u.p0.w - d + 0.5, 0.0, 1.0);
            if u.p1.x > 0.0 {
                k = clamp((u.p0.w - d) / u.p1.x, 0.0, 1.0);
            }
            k *= u.p1.y;
            if k <= 0.0 {
                return o;
            }
            let s = sample_bilinear(u.p0.x + v.x / u.p0.z, u.p0.y + v.y / u.p0.z);
            return mix_px(o, vec4(blend_simple(u.i1.y, premul_rgb(o), premul_rgb(s)) * s.a, s.a), k);
        }
        case 38u: {
            let v = pc - u.p0.xy;
            let d = sqrt(v.x * v.x + v.y * v.y);
            if d >= u.p0.w {
                return o;
            }
            let k = 1.0 - d / u.p0.w;
            let a = u.p0.z * k * k;
            return sample_bilinear(u.p0.x + v.x * cos(a) - v.y * sin(a), u.p0.y + v.x * sin(a) + v.y * cos(a));
        }
        case 39u: {
            let turns = (pc.x * u.p0.x + pc.y * u.p0.y) / u.p0.w - u.p1.x;
            let off = u.p0.z * sin((turns - floor(turns)) * 6.283185307179586);
            return sample_bilinear(pc.x - u.p0.y * off, pc.y + u.p0.x * off);
        }
        case 40u: {
            let v = (pc - u.p0.xy) / u.p0.w;
            let q = u.p0.xy + (pc - u.p0.xy) * (1.0 - u.p0.z * (v.x * v.x + v.y * v.y));
            return sample_bilinear(q.x, q.y);
        }
        case 41u: {
            let v = pc - u.p0.xy;
            let n = sqrt(v.x * v.x + v.y * v.y) / u.p0.z;
            if n >= 1.0 {
                return o;
            }
            let q = u.p0.xy + v * (1.0 - 0.5 * sqrt(1.0 - n * n));
            return sample_bilinear(q.x, q.y);
        }
        default: {
            // 42: a projective map
            let d = pc - u.p3.xy;
            let w = u.p1.z * d.x + u.p1.w * d.y + u.p2.x;
            if abs(w) < 1e-9 || (u.i1.x != 0u && w < 0.0) {
                return vec4(0.0);
            }
            let q = vec2(u.p0.x * d.x + u.p0.y * d.y + u.p0.z, u.p0.w * d.x + u.p1.x * d.y + u.p1.y) / w;
            if any(q < -u.p3.zw) || any(q > vec2<f32>(size()) + u.p3.zw) {
                return vec4(0.0);
            }
            return sample_bilinear(q.x, q.y);
        }
    }
}

@compute @workgroup_size(8, 8)
fn lk_draw(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(dst)) {
        return;
    }
    let p = vec2<i32>(id.xy);
    put(p, draw_shade(u.i0.x, p));
}
