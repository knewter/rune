// Backdrop blur pyramid (dual filter, or the four-pass chain below): a 13-tap downsample chain (Jimenez) from the backdrop
// copy at half resolution, over the region being blurred (`u.map` places level 0 in the copy),
// then a 9-tap tent upsample chain back to half resolution. The level the up chain starts from
// sets the blur width; `u.w.x` crossfades it with the next finer level so the width is
// continuous. Every tap is clamped to the copied region, so texels outside it never leak in and
// edges repeat instead of darkening.
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var fine: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

struct Level {
    // x: share of the coarser level in an up pass.
    w: vec4<f32>,
    // The region's bounds in the source's uv: min xy, max xy.
    region: vec4<f32>,
    // Source uv from target uv: uv * xy + zw.
    map: vec4<f32>,
    place: vec4<f32>,
    // The composite's folded fill (`Level::tint`); unread here.
    tint: vec4<f32>,
};
@group(0) @binding(3) var<uniform> u: Level;

struct V {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> V {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    var o: V;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}

fn s(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(src, smp, clamp(uv, u.region.xy, u.region.zw), 0.0);
}

@fragment
fn fs_down(in: V) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(src, 0));
    let uv = in.uv * u.map.xy + u.map.zw;
    let a = s(uv + t * vec2<f32>(-2.0, -2.0));
    let b = s(uv + t * vec2<f32>(0.0, -2.0));
    let c = s(uv + t * vec2<f32>(2.0, -2.0));
    let d = s(uv + t * vec2<f32>(-1.0, -1.0));
    let e = s(uv + t * vec2<f32>(1.0, -1.0));
    let f = s(uv + t * vec2<f32>(-2.0, 0.0));
    let g = s(uv);
    let h = s(uv + t * vec2<f32>(2.0, 0.0));
    let i = s(uv + t * vec2<f32>(-1.0, 1.0));
    let j = s(uv + t * vec2<f32>(1.0, 1.0));
    let k = s(uv + t * vec2<f32>(-2.0, 2.0));
    let l = s(uv + t * vec2<f32>(0.0, 2.0));
    let m = s(uv + t * vec2<f32>(2.0, 2.0));
    return (d + e + i + j) * 0.125 + (a + b + g + f) * 0.03125 + (b + c + h + g) * 0.03125
         + (f + g + l + k) * 0.03125 + (g + h + m + l) * 0.03125;
}

@fragment
fn fs_up(in: V) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(src, 0));
    let uv = in.uv * u.map.xy + u.map.zw;
    var c = s(uv) * 4.0;
    c += (s(uv + vec2<f32>(t.x, 0.0)) + s(uv - vec2<f32>(t.x, 0.0)) + s(uv + vec2<f32>(0.0, t.y)) + s(uv - vec2<f32>(0.0, t.y))) * 2.0;
    c += s(uv + t) + s(uv - t) + s(uv + vec2<f32>(t.x, -t.y)) + s(uv + vec2<f32>(-t.x, t.y));
    c /= 16.0;
    let f = textureSampleLevel(fine, smp, clamp(uv, u.region.xy, u.region.zw), 0.0);
    return mix(f, c, u.w.x);
}

// The four-pass chain (`Renderer::set_backdrop_gauss`): the two down passes above to quarter
// resolution, then one separable Gaussian there, across (`fs_gauss_h`, into up level 1) and down
// (`fs_gauss_v`, back into down level 1), which the composite samples. `u.w.y` is the Gaussian's
// standard deviation in quarter-resolution texels. Taps go in pairs, each pair one bilinear tap at
// the pair's weighted middle, so a sigma of s takes about 1.5 s taps a side.
fn gauss(in: V, dir: vec2<f32>) -> vec4<f32> {
    let t = dir / vec2<f32>(textureDimensions(src, 0));
    let uv = in.uv * u.map.xy + u.map.zw;
    let sigma = u.w.y;
    if sigma < 0.05 {
        return s(uv);
    }
    let reach = min(i32(ceil(3.0 * sigma)), 96);
    let k2 = -0.5 / (sigma * sigma);
    var sum = s(uv);
    var total = 1.0;
    for (var k = 1; k <= reach; k = k + 2) {
        let a = f32(k);
        let b = a + 1.0;
        let wa = exp(a * a * k2);
        let wb = exp(b * b * k2);
        let w = wa + wb;
        let o = (a * wa + b * wb) / w;
        sum = sum + (s(uv + t * o) + s(uv - t * o)) * w;
        total = total + 2.0 * w;
    }
    return sum / total;
}

@fragment
fn fs_gauss_h(in: V) -> @location(0) vec4<f32> {
    return gauss(in, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_gauss_v(in: V) -> @location(0) vec4<f32> {
    return gauss(in, vec2<f32>(0.0, 1.0));
}
