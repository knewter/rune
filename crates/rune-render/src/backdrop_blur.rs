//! In-window backdrop blur (`El::backdrop_blur`, `KIND_BACKDROP_BLUR` records). Independent
//! records in the same render pass share a single pass split (`ActivePass::split`), backdrop copy,
//! and packed dual-filter pyramid (one render pass per mip level across the batch, scissored to
//! each tile). Records separated by an overlapping draw stay in distinct splits to preserve exact
//! painter order. Each record composites at its own place inside its rounded rect and clip. The
//! pyramid covers only the active packed batch, grows to fit, shrinks past 4× area hysteresis,
//! and releases after idle frames. Built on the first record; frames without one never touch it.
use bytemuck::{Pod, Zeroable};

use super::*;

mod draw;
pub mod filter;
pub mod pipelines;
pub mod plan;
mod prefix;
#[cfg(test)]
#[path = "backdrop_blur/levels_apart_tests.rs"]
mod levels_apart_tests;

pub use filter::{BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, FILTER_COMPOSITE_WGSL, filter_composite_wgsl};
pub use pipelines::WarmedBackdropBlur;
pub use plan::{LayerStep, Plan, level_scissor, plan_region};
#[cfg(any(test, feature = "test-hooks"))]
pub use plan::{levels, pyramid_target_size, target_capacity};

/// Rust-heap breakdown gauge tracking CPU-side [`BackdropBlur`] vectors (records, batches,
/// packed inputs, uniform staging bytes, and filter scratch).
pub static BACKDROP_BLUR_CPU_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.render.backdrop_blur_cpu");
/// `Instance::fill[0]` of a backdrop blur record that samples its pass's shared backdrop
/// (`BackdropBlur::shared`): the composite reads only `fill.a`, so the red channel is free.
/// Every shared record of the window's frame pass is one batch with one tile over the union of
/// their regions, copied where the first is drawn and blurred once ([`plan::plan_batches`]).
pub const BACKDROP_SHARED_FILL: f32 = 1.0;

/// Whether `instance`, a backdrop blur record, samples its pass's shared backdrop.
#[inline]
pub fn is_shared(instance: &Instance) -> bool {
    instance.fill[0] == BACKDROP_SHARED_FILL
}

/// Initial uniform-slot capacity for backdrop blurs in a frame. Frames with more blurred
/// elements grow the buffer so every blurred element blurs, matching CSS `backdrop-filter`.
pub const MAX_BACKDROP_BLURS: usize = 4;

/// Pyramid levels below the backdrop, the first at half resolution.
pub const MIPS: u32 = 7;

/// Whether the blur pyramid's levels are textures of their own rather than mips of one texture
/// a chain. Each pass reads one level and draws into the next: as mips of one texture, a pass
/// samples the texture it draws into, at another level. GL allows that, but Chrome's GLES command
/// validator (Android Chrome's WebGL2) refuses any draw sampling a texture its framebuffer has
/// attached, whatever the level ("Source and destination textures of the draw are the same"):
/// every pass after the first was dropped, the pyramid stayed empty, and the glass drew a flat
/// tint. On GL, levels apart; elsewhere mips, one allocation a chain.
pub fn levels_apart(backend: wgpu::Backend) -> bool {
    backend == wgpu::Backend::Gl
}
/// Uniform slot stride: the largest `min_uniform_buffer_offset_alignment` WebGPU allows.
pub const SLOT: u64 = 256;
/// Uniform slots per record: one per level for passes that read the pyramid, then the first
/// down pass, which reads the backdrop.
pub const SLOTS: usize = MIPS as usize + 1;
/// Pyramid sizes are multiples of this many half-resolution texels, so every level halves
/// exactly and small changes in a region's size don't reallocate.
pub const STEP: u32 = 1 << (MIPS - 1);
/// Standard deviation in device pixels of the pyramid's blur when its up chain starts at level
/// `n` at full weight (`n = 0`: the half-resolution downsample alone). Measured from the
/// filters' line spread; each level doubles it, and a crossfade mixes variances linearly.
pub const SIGMAS: [f32; MIPS as usize] = [1.58, 4.53, 9.62, 19.51, 39.15, 78.36, 156.2];

/// Jimenez 13-tap downsample kernel (`backdrop_blur.wgsl::fs_down`), summing with the canonical
/// weights derived into `rune_paint::shader_consts` and preserving negative wide-gamut and
/// `> 1.0` extended-range float channels without clamping.
///
/// Tap order `[a, b, c, d, e, f, g, h, i, j, k, l, m]`:
/// - Row `-2`: `a (-2,-2)`, `b (0,-2)`, `c (+2,-2)`
/// - Row `-1`: `d (-1,-1)`, `e (+1,-1)`
/// - Row `0`:  `f (-2, 0)`, `g (0, 0)`, `h (+2, 0)`
/// - Row `+1`: `i (-1,+1)`, `j (+1,+1)`
/// - Row `+2`: `k (-2,+2)`, `l (0,+2)`, `m (+2,+2)`
#[inline]
pub fn jimenez_down13(taps: [[f32; 4]; 13]) -> [f32; 4] {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m] = taps;
    let inner = shader_consts::BACKDROP_DOWN_INNER_WEIGHT;
    let outer = shader_consts::BACKDROP_DOWN_OUTER_WEIGHT;
    std::array::from_fn(|ch| {
        (d[ch] + e[ch] + i[ch] + j[ch]) * inner
            + (a[ch] + b[ch] + g[ch] + f[ch]) * outer
            + (b[ch] + c[ch] + h[ch] + g[ch]) * outer
            + (f[ch] + g[ch] + l[ch] + k[ch]) * outer
            + (g[ch] + h[ch] + m[ch] + l[ch]) * outer
    })
}

/// The down and up passes' shader (`backdrop_blur.wgsl`).
pub const BLUR_WGSL: &str = super::uber_wgsl::BACKDROP_BLUR;

/// The composite's shader: the clip helpers, then `backdrop_composite.wgsl`.
pub fn composite_wgsl() -> String { [CLIP_WGSL, "\n", super::uber_wgsl::BACKDROP_COMPOSITE].concat() }

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Level {
    /// x: share of the coarser level in an up pass.
    pub w: [f32; 4],
    /// The region's bounds in the source's uv, clamping every tap.
    pub region: [f32; 4],
    /// Source uv from target uv: `uv * xy + zw`.
    pub map: [f32; 4],
    /// Where the pyramid sits, in window device pixels: origin xy, extent zw. Level 0 of each
    /// slot carries it for the composite.
    pub place: [f32; 4],
    /// The premultiplied tint a shared record's composite lays over its glass in the same draw
    /// (level 0 only; zero draws the glass alone): the plain fill drawn right after it, folded
    /// in by `prepare_backdrop_blur` (`folded_tint`) so the card is one draw, not two.
    pub tint: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Level>() == 80);
    assert!(std::mem::offset_of!(Level, w) == 0);
    assert!(std::mem::offset_of!(Level, region) == 16);
    assert!(std::mem::offset_of!(Level, map) == 32);
    assert!(std::mem::offset_of!(Level, place) == 48);
    assert!(std::mem::offset_of!(Level, tint) == 64);
};

static NEXT_PYRAMID_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static NEXT_PYRAMID_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One record's pyramid run, prepared with its uniforms and batch placement.
#[derive(Clone, Copy)]
pub struct Record {
    pub at: u32,
    pub slot: usize,
    pub batch: u32,
    /// Index of this record inside `BackdropBlur::batch_members` / `batch_regions`.
    pub batch_pos: u32,
    /// The up chain starts at this level (at least 1).
    pub levels: usize,
    /// Blend share of the coarsest level `levels`.
    pub share: f32,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    pub region: [f32; 4],
    /// The tile's window origin, aligned to a texel of level `levels` (shifted left/up by
    /// `2 << levels` for interior packed tiles so bilinear taps never cross tile boundaries).
    pub origin: [f32; 2],
    /// Level-0 offset inside the shared pyramid texture (multiples of `STEP`).
    pub tile_origin: [u32; 2],
    /// Level-0 dimensions of this tile (positive multiples of `STEP`).
    pub tile_size: [u32; 2],
    /// Whether this record shares its pyramid with at least one sibling in its batch.
    pub batched: bool,
    /// Optional dynamic uniform slot inside `BackdropFilterGpu::uniforms` for non-identity filters.
    pub filter_slot: Option<usize>,
    /// Whether the active colour matrix leaves alpha unchanged (`a' == a`).
    pub filter_preserves_alpha: bool,
    /// A shared record (`BackdropBlur::shared`) of the frame pass.
    pub shared: bool,
    /// Blurred into the side pyramid ([`BackdropBlur::side`]): an own record drawn in a frame
    /// whose shared tile is kept, so its passes never touch the levels holding that tile.
    pub side: bool,
    /// Its composite also draws the plain fill right after it (`Level::tint`), so drawing it
    /// skips that fill.
    pub tinted: bool,
}

impl Record {
    pub(crate) fn cache_key(&self) -> plan::CachedRecord {
        plan::CachedRecord {
            at: self.at,
            levels: self.levels as u8,
            batched: self.batched,
            share_bits: damaged::f32_bits(self.share),
            region_bits: damaged::f32x4_bits(self.region),
            origin_bits: [damaged::f32_bits(self.origin[0]), damaged::f32_bits(self.origin[1])],
            tile_origin: self.tile_origin,
            tile_size: self.tile_size,
        }
    }
}

/// Fail-closed signature of everything rendered into the root pass up to the final
/// `KIND_BACKDROP_BLUR` record of a single root-pass batch, used to reuse a confirmed GPU
/// pyramid across whole-frame `ActivePass::Owned` redraws when only foreground content after
/// the blur changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackdropPrefixSig {
    pub viewport: (u32, u32),
    pub pyramid_size: [u32; 2],
    pub pyramid_gen: u64,
    pub srgb_blend: bool,
    pub byte_source: bool,
    pub fade_stops: [u32; 2],
    pub uber_key: super::pipelines::cache::UberKey,
    pub atlas_gen: u64,
    pub prefix_len: u32,
    pub hash: (u64, u64),
}

#[derive(Clone, Copy)]
pub struct Batch {
    /// Exclusive end index inside `BackdropBlur::batch_members` / `batch_regions`.
    pub end: u32,
}

pub struct EncodedBatch {
    pub epoch: u64,
    pub format: wgpu::TextureFormat,
    pub in_layer: bool,
    pub clear_bits: Option<[u64; 4]>,
    pub prefix_sig: Option<BackdropPrefixSig>,
    pub lost_gen: u64,
    pub error_gen: u64,
    pub records: Vec<plan::CachedRecord>,
}

pub struct Pyramid {
    /// Monotonic rebuild generation so lazy filter bind groups track `up[0]` lifetime.
    pub generation: u64,
    /// Level 0 in texels; level m is `size >> m`.
    pub size: [u32; 2],
    /// Backing multi-mip textures kept so `wasm32` destroys them immediately when rebuilt/dropped.
    /// Where the levels are textures of their own ([`levels_apart`]), these hold level 0.
    pub _down_texture: rune_staging::OwnedTexture,
    pub _up_texture: rune_staging::OwnedTexture,
    /// Levels 1 and on of each chain where they are textures of their own ([`levels_apart`]);
    /// empty where they are mips of `_down_texture` and `_up_texture`.
    pub _levels: Box<[rune_staging::OwnedTexture]>,
    /// Frozen at build: `MIPS` down views and `(MIPS - 1).max(1)` up views.
    pub down: Box<[wgpu::TextureView]>,
    pub up: Box<[wgpu::TextureView]>,
    /// The down pass into level m + 1 reads level m.
    pub down_binds: Box<[wgpu::BindGroup]>,
    /// The up pass into level m reads down level m + 1 (where the chain starts) or up level m + 1.
    pub up_binds: Box<[(wgpu::BindGroup, Option<wgpu::BindGroup>)]>,
    /// Up level 0, what the composite samples.
    pub result: wgpu::BindGroup,
    /// Down level 1, what the composite samples after the four-pass chain (`BackdropBlur::gauss`).
    pub result_quarter: wgpu::BindGroup,
    /// 1x1 opaque white texture bound with `result_layout` so the composite shader emits
    /// `vec4(cov)` when attenuating translucent destinations before adding the blurred sample.
    pub mask: wgpu::BindGroup,
    /// Lock-free encode/submission synchronization confirming `up[0]` residency on the GPU.
    pub encode_sync: std::sync::Arc<crate::layers::encode::TargetEncodeSync>,
    /// Exact single-batch contents currently resident in `up[0]` (`None` until encoded).
    pub encoded: std::sync::Mutex<Option<EncodedBatch>>,
}

/// The shared backdrop last blurred whole into the pyramid: what was drawn under it
/// ([`BackdropBlur::shared_now`]'s key), the plan it was laid out on, and the pyramid (its
/// generation) and format that hold it. No other batch blurs over the shared tile (they are laid
/// below it), so it holds until the pyramid is rebuilt. A later frame whose key matches and whose shared records fit inside `plan` samples
/// it again with no copy and no pyramid: a transcript scrolling over a still wallpaper.
#[derive(Clone, Copy, Debug)]
pub struct SharedCache {
    pub key: u64,
    pub plan: plan::Plan,
    pub generation: u64,
    pub format: wgpu::TextureFormat,
    /// The staging-loss and uncaptured-error generations it was blurred under: either moving
    /// fails it closed, as the whole-frame reuse does.
    pub residency: (u64, u64),
}

/// One encoded batch, for tests ([`BackdropBlur::encode_log`]).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeNote {
    /// The generation and level-0 size of the pyramid the batch was blurred into.
    pub generation: u64,
    pub size: [u32; 2],
    /// Whether its passes loaded the levels they drew into (`LoadOp::Load`), not cleared them.
    pub loaded: bool,
    /// Whether the batch was the shared one.
    pub shared: bool,
}

/// An own (unshared) blur last blurred whole into the pyramid: the key of what was drawn under
/// it and of its place in the pyramid ([`BackdropBlur::own_now`]), and the pyramid (its
/// generation) and format that hold it. A later frame drawing the same picture under it, with
/// the same layout, samples it again with no split and no pyramid: a composer's glass over a
/// transcript at rest. A shader frame under it changes the key (`Renderer::set_effect_generation`),
/// so what moved is blurred again.
#[derive(Clone, Copy, Debug)]
pub struct OwnCache {
    pub key: u64,
    pub generation: u64,
    pub format: wgpu::TextureFormat,
    /// As [`SharedCache::residency`].
    pub residency: (u64, u64),
}

pub struct BackdropBlur {
    pub warmed: WarmedBackdropBlur,
    pub _dummy_texture: rune_staging::OwnedTexture,
    pub dummy: wgpu::TextureView,
    pub white: rune_staging::OwnedTexture,
    pub white_view: wgpu::TextureView,
    pub white_uploaded: bool,
    pub uniforms: rune_staging::OwnedBuffer,
    pub capacity: usize,
    pub pyramid: Option<Pyramid>,
    /// The pyramid an own blur is blurred into while the shared tile is kept in [`Self::pyramid`]
    /// (`Record::side`): sized to the own batches and cleared by their passes. Laid below the
    /// shared tile in one pyramid, a page bar blurred every scrolled frame loaded and stored all
    /// of its levels, the tile's included: on the Pixel 10 a 576 by 2496 level eleven times a
    /// frame, against 576 by 256 cleared without glass cards (16 December 2026).
    pub side: Option<Pyramid>,
    /// Releases `pyramid` after `BACKDROP_IDLE_FRAMES` consecutive prepared frames with no blur.
    pub pyramid_retention: pass::BackdropRetention,
    /// The down pass into level 0, reading the pooled backdrop of each format.
    pub first: Vec<(wgpu::TextureFormat, wgpu::BindGroup)>,
    /// The down pass into level 0 reading a frame target itself (`Renderer::backdrop_reads_target`),
    /// by target texture: a swapchain's few images, or an offscreen target.
    pub target_binds: std::sync::Mutex<Vec<(wgpu::Texture, wgpu::TextureFormat, wgpu::BindGroup)>>,
    /// Makes [`Self::target_binds`] while a frame draws.
    pub device: wgpu::Device,
    pub records: Vec<Record>,
    pub batches: Vec<Batch>,
    /// Indices into `records`, grouped contiguously by batch in ascending `at` order.
    pub batch_members: Vec<u32>,
    /// Window device-pixel blur regions parallel to `batch_members` (for zero-alloc `split` copies).
    pub batch_regions: Vec<[f32; 4]>,
    pub inputs: Vec<plan::PreparedInput>,
    pub surface_positions: Vec<u32>,
    pub levels: Vec<u8>,
    /// Fail-closed signature of the prepared single-batch root prefix (`None` when ineligible).
    pub prepared_prefix_sig: Option<BackdropPrefixSig>,
    /// `PageBindings::image_mutation_gen()` captured when `prepared_prefix_sig` was computed.
    pub prepared_image_gen: u64,
    /// Whether an earlier `flush_uploads` remained unsubmitted when this frame prepared.
    pub prev_unsubmitted_flush: bool,
    /// Lazily allocated colour-matrix composite pipelines and uniforms (none on plain blurs).
    pub filter: Option<filter::BackdropFilterGpu>,
    pub cpu_gauge: procwatch::Lease,
    /// This frame's shared backdrop: the key of what is drawn under it (`None` when it cannot be
    /// keyed, e.g. an effect, layer or media surface is drawn before it) and whether
    /// [`Self::shared_cache`] already holds it.
    pub shared_now: Option<(u64, bool)>,
    /// The plan this frame's shared records are laid out on.
    pub shared_plan: Option<plan::Plan>,
    /// The shared backdrop the pyramid holds, if any (set by the draw that blurred it).
    pub shared_cache: std::sync::Mutex<Option<SharedCache>>,
    /// This frame's one own blur in the frame pass whose tile may be kept: its batch, the key of
    /// what is drawn under it and where its tile lies, and whether [`Self::own_cache`] already
    /// holds it. `None` when it cannot be keyed, or another batch's tile could overlap its tile
    /// (two own blurs, or a layer's blur, which keeps its tiles at the origin).
    pub own_now: Option<(u32, u64, bool)>,
    /// The own blur the pyramid holds, if any (set by the draw that blurred it).
    pub own_cache: std::sync::Mutex<Option<OwnCache>>,
    /// Own batches drawn from the pyramid as it was, with no split and no blur, for tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub reused_own: std::sync::atomic::AtomicU64,
    /// Shared batches drawn from the pyramid as it was, with no copy and no blur, for tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub reused_shared: std::sync::atomic::AtomicU64,
    /// Shared records drawn with the fill after them folded in, one draw a card, for tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub folded_fills: std::sync::atomic::AtomicU64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_passes: std::sync::atomic::AtomicU64,
    /// Tiles blurred by encoded batches, for tests: a shared batch blurs one.
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_tiles: std::sync::atomic::AtomicU64,
    /// Steps the shared and own keys took hashing what lies under their blurs, for tests: one
    /// per word the hash mixes.
    #[cfg(any(test, feature = "test-hooks"))]
    pub key_steps: std::sync::atomic::AtomicU64,
    /// Every batch encoded, for tests: the pyramid it was blurred into and whether its passes
    /// loaded that pyramid's levels.
    #[cfg(any(test, feature = "test-hooks"))]
    pub encode_log: std::sync::Mutex<Vec<EncodeNote>>,
    /// The encoder that last recorded a blur into the pyramid and the sequence it holds, so a
    /// later batch in the same encoder joins its token (`encode_batch`).
    pub tracked: std::sync::Mutex<Option<(crate::layers::encode::EncoderKey, u64)>>,
    /// Blur with the four-pass chain (`Renderer::set_backdrop_gauss`): two down passes to quarter
    /// resolution and one separable Gaussian there, in place of the dual filter's down and up
    /// chain. The composite then samples down level 1 (`Pyramid::result_quarter`).
    pub gauss: bool,
}

impl BackdropBlur {
    /// The composite's source: up level 0, or down level 1 after the four-pass chain.
    #[inline]
    pub fn result_bind<'p>(&self, pyramid: &'p Pyramid) -> &'p wgpu::BindGroup {
        if self.gauss { &pyramid.result_quarter } else { &pyramid.result }
    }

    pub fn from_warmed(device: &wgpu::Device, warmed: WarmedBackdropBlur) -> Self {
        let _dummy_texture = rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop blur stand-in"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: warmed.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let dummy = _dummy_texture.create_view(&Default::default());
        let white = rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop blur mask white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }));
        let white_view = white.create_view(&Default::default());
        let capacity = MAX_BACKDROP_BLURS;
        let uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: (capacity * SLOTS) as u64 * SLOT,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let mut out = BackdropBlur {
            warmed, _dummy_texture, dummy, white, white_view, white_uploaded: false, uniforms, capacity,
            pyramid: None, side: None, pyramid_retention: pass::BackdropRetention::Active,
            first: Vec::new(), target_binds: std::sync::Mutex::new(Vec::new()), device: device.clone(),
            records: Vec::new(), batches: Vec::new(), batch_members: Vec::new(),
            batch_regions: Vec::new(), inputs: Vec::new(), surface_positions: Vec::new(), levels: Vec::new(),
            prepared_prefix_sig: None, prepared_image_gen: 0, prev_unsubmitted_flush: false, filter: None,
            cpu_gauge: procwatch::Lease::empty(&BACKDROP_BLUR_CPU_GAUGE),
            shared_now: None, shared_plan: None, shared_cache: std::sync::Mutex::new(None),
            own_now: None, own_cache: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "test-hooks"))]
            reused_own: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            reused_shared: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            folded_fills: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            encoded_passes: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            encoded_tiles: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            key_steps: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            encode_log: std::sync::Mutex::new(Vec::new()),
            tracked: std::sync::Mutex::new(None),
            gauss: false,
        };
        out.sync_cpu_gauge();
        out
    }

    pub fn new(device: &wgpu::Device, uber: &wgpu::BindGroupLayout, uber_key: super::pipelines::cache::UberKey, format: wgpu::TextureFormat) -> Self {
        Self::from_warmed(device, WarmedBackdropBlur::new(device, uber, uber_key, format))
    }

    fn levels_binding(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &self.uniforms,
            offset: 0,
            size: wgpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
        })
    }

    fn level_bind(&self, device: &wgpu::Device, src: &wgpu::TextureView, fine: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop blur level"),
            layout: &self.warmed.level_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(fine) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.warmed.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: self.levels_binding() },
            ],
        })
    }

    /// Drops the blur pyramid and its per-frame scratch buffers while leaving live backdrop source
    /// bindings intact.
    pub fn drop_pyramid(&mut self) {
        self.pyramid = None;
        self.side = None;
        *self.shared_cache.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
        *self.own_cache.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(f) = &mut self.filter { f.drop_result(); }
        self.pyramid_retention = pass::BackdropRetention::Active;
        self.records = Vec::new();
        self.inputs = Vec::new();
        self.surface_positions = Vec::new();
        self.batches = Vec::new();
        self.batch_members = Vec::new();
        self.batch_regions = Vec::new();
        self.levels = Vec::new();
        self.prepared_prefix_sig = None;
        self.prepared_image_gen = 0;
        self.prev_unsubmitted_flush = false;
        self.sync_cpu_gauge();
    }

    /// Drops the cached source bind group for `format` when its pooled backdrop texture is freed,
    /// so `wgpu` does not keep the dropped texture alive through `first`.
    pub fn unbind_backdrop(&mut self, format: wgpu::TextureFormat) {
        self.first.retain(|(f, _)| *f != format);
    }

    #[inline]
    pub fn has_backdrop_binding(&self, format: wgpu::TextureFormat) -> bool {
        self.first.iter().any(|(f, _)| *f == format)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn pyramid_size(&self) -> Option<[u32; 2]> {
        self.pyramid.as_ref().map(|p| p.size)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn batch_count(&self) -> usize {
        self.batches.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn planned_pyramid_passes(&self) -> usize {
        let mut start = 0usize;
        let mut total = 0usize;
        for b in &self.batches {
            let end = b.end as usize;
            if let Some(max_n) = self.batch_members[start..end].iter().map(|&i| self.records[i as usize].levels).max() {
                total += plan::batch_pyramid_passes(max_n);
            }
            start = end;
        }
        total
    }

    /// Whether this `BackdropBlur` holds no active records and no live blur pyramid, so idle
    /// rest (`Renderer::give_back`) or active trim (`Renderer::trim_unused`) may drop its
    /// persistent GPU handles (`white`, `dummy`, `uniforms`) while compiled pipelines stay warm
    /// in the device pipeline cache.
    #[inline]
    pub fn is_idle(&self) -> bool {
        self.records.is_empty() && self.pyramid.is_none()
    }

    /// Drops the pyramid and the bindings of the pooled backdrops, which `Renderer::give_back`
    /// drops; the next blurred frame makes them again.
    pub fn give_back(&mut self) {
        self.drop_pyramid();
        self.first = Vec::new();
        self.target_binds.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        self.sync_cpu_gauge();
    }

    /// Estimated retained Rust-heap capacity of CPU-side vectors on this `BackdropBlur`.
    pub fn cpu_heap_bytes(&self) -> usize {
        let filter_bytes = self.filter.as_ref().map_or(0, |f| {
            f.composites.capacity()
                * std::mem::size_of::<(wgpu::TextureFormat, filter::FilterPipelines)>()
                + f.scratch.capacity()
        });
        self.warmed.composites.capacity()
            * std::mem::size_of::<(wgpu::TextureFormat, crate::pipelines::cache::BackdropCompositePipelines)>()
            + self.first.capacity() * std::mem::size_of::<(wgpu::TextureFormat, wgpu::BindGroup)>()
            + self.records.capacity() * std::mem::size_of::<Record>()
            + self.batches.capacity() * std::mem::size_of::<Batch>()
            + self.batch_members.capacity() * std::mem::size_of::<u32>()
            + self.batch_regions.capacity() * std::mem::size_of::<[f32; 4]>()
            + self.inputs.capacity() * std::mem::size_of::<plan::PreparedInput>()
            + self.surface_positions.capacity() * std::mem::size_of::<u32>()
            + self.levels.capacity()
            + filter_bytes
    }

    /// Syncs the `rune.render.backdrop_blur_cpu` heap lease when `procwatch::gauges_enabled()`.
    pub fn sync_cpu_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.cpu_heap_bytes();
            self.cpu_gauge.set(bytes);
        }
    }

    /// Returns `(pyramid_bytes, pyramid_allocs, persistent_bytes, persistent_used_bytes, persistent_allocs)`.
    pub fn residency_bytes(&self) -> (u64, u32, u64, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms, filter_allocs) = self.gpu_parts();
        let filter_used = (self.records.iter().filter(|r| r.filter_slot.is_some()).count() as u64).saturating_mul(SLOT);
        let uniforms_used = ((self.records.len().saturating_mul(SLOTS)) as u64).saturating_mul(SLOT).saturating_add(filter_used).min(uniforms);
        (pyr_bytes, pyr_allocs, uniforms.saturating_add(stand_ins), uniforms_used.saturating_add(stand_ins), 3 + filter_allocs)
    }

    /// Returns `(texture_bytes, texture_count, uniform_buffer_bytes, uniform_buffer_count)`.
    pub fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms, filter_allocs) = self.gpu_parts();
        (pyr_bytes.saturating_add(stand_ins), pyr_allocs.saturating_add(2), uniforms, 1 + filter_allocs)
    }

    fn gpu_parts(&self) -> (u64, u32, u64, u64, u32) {
        let bpp = u64::from(self.warmed.format.block_copy_size(None).unwrap_or(4));
        let (pyr_bytes, pyr_allocs) = self.pyramid.iter().chain(&self.side).fold((0u64, 0u32), |(bytes, allocs), p| {
            let down = super::residency::mip_chain_bytes(p.size[0], p.size[1], p.down.len() as u32, 1, bpp);
            let up = super::residency::mip_chain_bytes(p.size[0], p.size[1], p.up.len() as u32, 1, bpp);
            (bytes.saturating_add(down).saturating_add(up), allocs + 2 + p._levels.len() as u32)
        });
        let (filter_bytes, filter_allocs) = self.filter.as_ref().map_or((0, 0), |f| (f.uniforms.size(), 1));
        (pyr_bytes, pyr_allocs, super::residency::texture_logical_bytes(&self.white).saturating_add(bpp), self.uniforms.size().saturating_add(filter_bytes), filter_allocs)
    }

    /// Drops the retained composite `ShaderModule` while keeping compiled composite pipelines.
    pub fn drop_shader_module(&mut self) {
        self.warmed.drop_shader_module();
        if let Some(f) = &mut self.filter { f.drop_shader_module(); }
    }

    /// The down pass into level 0 reading `target`, a frame target the blur samples in place of a
    /// copy, viewed in `format`.
    pub(crate) fn target_bind(&self, target: &wgpu::Texture, format: wgpu::TextureFormat) -> wgpu::BindGroup {
        let mut binds = self.target_binds.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, bind)) = binds.iter().find(|(t, f, _)| t == target && *f == format) {
            return bind.clone();
        }
        let view = target.create_view(&wgpu::TextureViewDescriptor {
            label: Some("backdrop blur frame target"),
            format: Some(format),
            dimension: Some(wgpu::TextureViewDimension::D2),
            usage: Some(wgpu::TextureUsages::TEXTURE_BINDING),
            aspect: wgpu::TextureAspect::All,
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(1),
        });
        let bind = self.level_bind(&self.device, &view, &self.dummy);
        // A swapchain has a few images; a resize makes new ones, and the old are let go.
        if binds.len() >= 4 { binds.remove(0); }
        binds.push((target.clone(), format, bind.clone()));
        bind
    }

    /// Points the first down pass at the pooled backdrop of `format` (new or resized).
    pub fn bind_backdrop(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, view: &wgpu::TextureView) {
        let bind = self.level_bind(device, view, &self.dummy);
        match self.first.iter_mut().find(|(f, _)| *f == format) {
            Some(slot) => slot.1 = bind,
            None => { self.first.push((format, bind)); self.sync_cpu_gauge(); }
        }
    }

    pub fn ensure_composite(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        let before = self.warmed.composites.capacity() + self.filter.as_ref().map_or(0, |f| f.composites.capacity());
        self.warmed.ensure_composite(device, format);
        if let Some(f) = &mut self.filter { f.ensure_composite(device, format); }
        let after = self.warmed.composites.capacity() + self.filter.as_ref().map_or(0, |f| f.composites.capacity());
        if after != before { self.sync_cpu_gauge(); }
    }

    /// Grows the level uniform buffer when a frame holds more than `self.capacity` blur records,
    /// rebuilding the bind groups that reference it. Returns the usable slot capacity.
    #[inline]
    fn ensure_capacity(&mut self, device: &wgpu::Device, count: usize, backdrops: &[pass::Backdrop]) -> usize {
        if count <= self.capacity {
            return self.capacity;
        }
        self.grow_capacity_cold(device, count, backdrops)
    }

    #[cold]
    #[inline(never)]
    fn grow_capacity_cold(&mut self, device: &wgpu::Device, count: usize, backdrops: &[pass::Backdrop]) -> usize {
        let target = plan::target_capacity(self.capacity, count, device.limits().max_buffer_size);
        if target <= self.capacity {
            return self.capacity;
        }
        let stride = SLOTS as u64 * SLOT;
        self.uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: target as u64 * stride,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }).into();
        self.capacity = target;
        // Pyramid and backdrop bind groups reference `self.uniforms`; drop the pyramid so
        // `ensure_pyramid` recreates it, and rebind every pooled backdrop against the new buffer.
        self.pyramid = None;
        self.side = None;
        self.first.clear();
        self.target_binds.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        for bd in backdrops {
            self.bind_backdrop(device, bd.format, &bd.view);
        }
        self.capacity
    }

    /// Makes the pyramid's level 0 fit `need` texels (in `STEP`s), shrinking back to `need` when
    /// `have` exceeds four times `need`'s area (matching `Renderer::backdrop_frame`).
    #[inline]
    fn ensure_pyramid(&mut self, device: &wgpu::Device, need: [u32; 2], cap: [u32; 2]) {
        let have = self.pyramid.as_ref().map(|p| p.size);
        let size = plan::pyramid_target_size(have, need, cap);
        if have == Some(size) {
            return;
        }
        self.rebuild_pyramid_cold(device, size);
    }

    #[cold]
    #[inline(never)]
    fn rebuild_pyramid_cold(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        let pyramid = self.build_pyramid(device, size);
        if let Some(f) = &mut self.filter { f.drop_result(); }
        self.pyramid = Some(pyramid);
    }

    /// Makes the side pyramid ([`Self::side`]) fit `need`, as [`Self::ensure_pyramid`] fits
    /// the main one; a side pyramid an unsubmitted encoder still reads is not blurred over.
    pub(crate) fn ensure_side(&mut self, device: &wgpu::Device, need: [u32; 2], cap: [u32; 2]) {
        let have = self.side.as_ref().map(|p| p.size);
        let busy = self.side.as_ref().is_some_and(|p| p.encode_sync.has_unsubmitted_readers());
        let size = plan::pyramid_target_size(have, need, cap);
        if have == Some(size) && !busy {
            return;
        }
        self.side = Some(self.build_pyramid(device, size));
    }

    /// The pyramid a record is blurred into and composited from: the side one for a
    /// [`Record::side`] record, else the main one.
    pub(crate) fn pyramid_for(&self, side: bool) -> Option<&Pyramid> {
        if side { self.side.as_ref() } else { self.pyramid.as_ref() }
    }

    /// Whether batch `batch` is blurred into the side pyramid.
    fn batch_on_side(&self, batch: u32) -> bool {
        self.records.iter().any(|r| r.batch == batch && r.side)
    }

    #[cold]
    #[inline(never)]
    fn build_pyramid(&self, device: &wgpu::Device, size: [u32; 2]) -> Pyramid {
        self.build_pyramid_with(device, size, levels_apart(device.adapter_info().backend))
    }

    /// The pyramid at `size`, its levels textures of their own when `apart` ([`levels_apart`]),
    /// else mips of one texture a chain.
    pub(crate) fn build_pyramid_with(&self, device: &wgpu::Device, size: [u32; 2], apart: bool) -> Pyramid {
        let texture = |label, [width, height]: [u32; 2], mips: u32| {
            rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.warmed.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            }))
        };
        let mut kept = Vec::new();
        let mut chain = |label, mips: u32| {
            if apart {
                let mut levels = (0..mips).map(|m| texture(label, size.map(|s| (s >> m).max(1)), 1));
                let first = levels.next().expect("a chain has a level");
                let mut views = vec![first.create_view(&wgpu::TextureViewDescriptor::default())];
                for level in levels {
                    views.push(level.create_view(&wgpu::TextureViewDescriptor::default()));
                    kept.push(level);
                }
                return (first, views.into_boxed_slice());
            }
            let t = texture(label, size, mips);
            let views = (0..mips)
                .map(|m| t.create_view(&wgpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() }))
                .collect::<Box<[_]>>();
            (t, views)
        };
        let (_down_texture, down) = chain("backdrop blur down", MIPS);
        let (_up_texture, up) = chain("backdrop blur up", (MIPS - 1).max(1));
        let _levels = kept.into_boxed_slice();
        let m = down.len();
        let down_binds = (1..m).map(|k| self.level_bind(device, &down[k - 1], &self.dummy)).collect();
        let up_binds = (0..m.saturating_sub(1))
            .map(|k| (self.level_bind(device, &down[k + 1], &down[k]), (k + 2 < m).then(|| self.level_bind(device, &up[k + 1], &down[k]))))
            .collect();
        let result_bind = |label, view| device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.warmed.result_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.warmed.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: self.levels_binding() },
            ],
        });
        let result = result_bind("backdrop blur result", &up[0]);
        let result_quarter = result_bind("backdrop blur quarter result", &down[1]);
        let mask = result_bind("backdrop blur mask", &self.white_view);
        let generation = NEXT_PYRAMID_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Pyramid {
            generation,
            size,
            _down_texture,
            _up_texture,
            _levels,
            down,
            up,
            down_binds,
            up_binds,
            result,
            result_quarter,
            mask,
            encode_sync: std::sync::Arc::new(crate::layers::encode::TargetEncodeSync::default()),
            encoded: std::sync::Mutex::new(None),
        }
    }

    fn record_matches_pyramid(
        &self,
        record: &Record,
        format: wgpu::TextureFormat,
        expected_epoch: u64,
        (lost_gen, error_gen, device_lost): (u64, u64, bool),
    ) -> bool {
        if self.batches.len() != 1
            || self.prev_unsubmitted_flush
            || device_lost
            || !self.has_backdrop_binding(format)
        {
            return false;
        }
        let Some(pyramid) = &self.pyramid else { return false };
        if !pyramid.encode_sync.is_confirmed() {
            return false;
        }
        let guard = pyramid.encoded.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_ref() else { return false };
        if enc.in_layer
            || enc.format != format
            || enc.epoch != expected_epoch
            || enc.lost_gen != lost_gen
            || enc.error_gen != error_gen
        {
            return false;
        }
        let key = record.cache_key();
        enc.records.binary_search_by_key(&key.at, |r| r.at).ok().is_some_and(|i| enc.records[i] == key)
    }

    /// Whether the pyramid still holds this frame's shared backdrop, blurred by an earlier frame
    /// in `format` in the frame pass: then the shared batch is drawn from it with no split.
    fn shared_pyramid_current(&self, format: wgpu::TextureFormat, (lost_gen, error_gen, device_lost): (u64, u64, bool)) -> bool {
        let Some((_, true)) = self.shared_now else { return false };
        if device_lost { return false; }
        let Some(pyramid) = &self.pyramid else { return false };
        // Only a blur whose encoder was submitted is held: a dropped or held-back encoder, an
        // unsubmitted flush or a detached renderer fails closed, as the whole-frame reuse does.
        if self.prev_unsubmitted_flush || !pyramid.encode_sync.is_confirmed() { return false; }
        let Some(cache) = *self.shared_cache.lock().unwrap_or_else(|e| e.into_inner()) else { return false };
        cache.generation == pyramid.generation && cache.format == format && cache.residency == (lost_gen, error_gen)
    }

    /// After a shared batch was blurred whole into the pyramid: remember what it holds, so a
    /// frame with the same backdrop draws from it again ([`SharedCache`]). A batch blurred for
    /// part of the window (a damaged frame) or without a key is not kept.
    fn note_shared_encoded(&self, whole: bool, format: wgpu::TextureFormat, (lost_gen, error_gen, device_lost): (u64, u64, bool)) {
        let generation = self.pyramid.as_ref().map(|p| p.generation);
        let cache = match (whole && !device_lost, self.shared_now, self.shared_plan, generation) {
            (true, Some((key, _)), Some(plan), Some(generation)) => {
                Some(SharedCache { key, plan, generation, format, residency: (lost_gen, error_gen) })
            }
            _ => None,
        };
        *self.shared_cache.lock().unwrap_or_else(|e| e.into_inner()) = cache;
    }

    /// Whether the pyramid still holds this frame's own blur of `batch`, blurred by an earlier
    /// frame in `format` in the frame pass: then it is drawn from it with no split.
    fn own_pyramid_current(&self, batch: u32, format: wgpu::TextureFormat, (lost_gen, error_gen, device_lost): (u64, u64, bool)) -> bool {
        let Some((b, key, true)) = self.own_now else { return false };
        if device_lost { return false; }
        let Some(pyramid) = self.pyramid_for(self.batch_on_side(b)) else { return false };
        if self.prev_unsubmitted_flush || !pyramid.encode_sync.is_confirmed() { return false; }
        let Some(cache) = *self.own_cache.lock().unwrap_or_else(|e| e.into_inner()) else { return false };
        b == batch
            && cache.key == key
            && cache.generation == pyramid.generation
            && cache.format == format
            && cache.residency == (lost_gen, error_gen)
    }

    /// After this frame's keyed own batch was blurred into the pyramid: remember what it holds,
    /// so a frame drawing the same picture under it draws from it again ([`OwnCache`]). A batch
    /// blurred for part of the window (a damaged frame) is not kept.
    fn note_own_encoded(&self, whole: bool, format: wgpu::TextureFormat, (lost_gen, error_gen, device_lost): (u64, u64, bool)) {
        let side = self.own_now.is_some_and(|(b, _, _)| self.batch_on_side(b));
        let generation = self.pyramid_for(side).map(|p| p.generation);
        let cache = match (whole && !device_lost, self.own_now, generation) {
            (true, Some((_, key, _)), Some(generation)) => {
                Some(OwnCache { key, generation, format, residency: (lost_gen, error_gen) })
            }
            _ => None,
        };
        *self.own_cache.lock().unwrap_or_else(|e| e.into_inner()) = cache;
    }

    /// Records one down pass and one up pass per mip level across all `members` of a batch,
    /// scissoring each member to its disjoint tile inside the shared pyramid texture.
    /// Returns `true` when the batch was encoded, or `false` when encoding was skipped.
    /// `keep` loads what the pyramid holds instead of clearing it, so a shared tile kept for the
    /// next frame survives another batch's blur (laid below it).
    #[allow(clippy::too_many_arguments)]
    fn encode_batch(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        encode_tracker: &crate::layers::encode::EncodeTracker,
        format: wgpu::TextureFormat,
        in_layer: bool,
        members: &[u32],
        clear_bits: Option<[u64; 4]>,
        prefix_sig: Option<BackdropPrefixSig>,
        ctx: crate::layers::descriptor::DescriptorCtx,
        keep: bool,
        source: Option<&wgpu::BindGroup>,
    ) -> bool {
        // An own batch beside a kept shared tile has a pyramid of its own, which it clears.
        let side = members.first().is_some_and(|&i| self.records[i as usize].side);
        let keep = keep && !side;
        let Some(pyramid) = self.pyramid_for(side) else {
            if crate::gpu_log_enabled() {
                log_encode_batch_fallback("missing pyramid", format, in_layer, &self.first, members.len());
            }
            return false;
        };
        let Some(first) = source.or_else(|| self.first.iter().find(|(f, _)| *f == format).map(|(_, b)| b)) else {
            if crate::gpu_log_enabled() {
                log_encode_batch_fallback("missing first backdrop bind", format, in_layer, &self.first, members.len());
            }
            return false;
        };
        let Some(max_n) = members.iter().map(|&idx| self.records[idx as usize].levels).max() else {
            if crate::gpu_log_enabled() {
                log_encode_batch_fallback("empty batch members", format, in_layer, &self.first, 0);
            }
            return false;
        };
        let load = if keep { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) };
        #[cfg(any(test, feature = "test-hooks"))]
        self.encode_log.lock().unwrap_or_else(|e| e.into_inner()).push(EncodeNote {
            generation: pyramid.generation,
            size: pyramid.size,
            loaded: keep,
            shared: members.iter().any(|&i| self.records[i as usize].shared),
        });
        fn open_pass<'e>(
            encoder: &'e mut wgpu::CommandEncoder,
            dst: &wgpu::TextureView,
            load: wgpu::LoadOp<wgpu::Color>,
        ) -> wgpu::RenderPass<'e> {
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    // Taps never read past each tile's scissor, so nothing outside needs loading,
                    // unless another tile in the pyramid is kept (`keep`).
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
        }
        // A shared batch's members are one tile: it is blurred once, not once a member.
        let mut tiles: Vec<u32> = Vec::with_capacity(members.len());
        for &idx in members {
            let r = &self.records[idx as usize];
            let same = |&k: &u32| {
                let o = &self.records[k as usize];
                (o.tile_origin, o.tile_size, o.levels) == (r.tile_origin, r.tile_size, r.levels)
                    && o.region == r.region && o.origin == r.origin
            };
            if !tiles.iter().any(same) { tiles.push(idx); }
        }
        let members_all = members;
        let members = &tiles[..];
        // The four-pass chain: down into levels 0 and 1, then the Gaussian at level 1, across into
        // up level 1 and down back into down level 1, each scissored to the tile at level 1.
        if self.gauss && let Some((across, down_pass)) = &self.warmed.gauss {
            for m in 0..=1usize {
                let mut pass = open_pass(encoder, &pyramid.down[m], load);
                pass.set_pipeline(&self.warmed.down);
                let bind = if m == 0 { first } else { &pyramid.down_binds[m - 1] };
                let uniform = if m == 0 { MIPS as usize } else { m };
                for &idx in members {
                    let record = &self.records[idx as usize];
                    let (x, y, w, h) = plan::tile_level_scissor(
                        record.region, record.origin, record.tile_origin, record.tile_size,
                        pyramid.size, record.batched, m,
                    );
                    pass.set_scissor_rect(x, y, w, h);
                    pass.set_bind_group(0, bind, &[((record.slot * SLOTS + uniform) as u64 * SLOT) as u32]);
                    pass.draw(0..3, 0..1);
                }
            }
            // Down level 1 into up level 1, then up level 1 back into down level 1: same-size
            // levels, so slot 0's identity map and its level-1 region serve both.
            let passes: [(&wgpu::TextureView, &wgpu::RenderPipeline, &wgpu::BindGroup); 2] = [
                (&pyramid.up[1], across, &pyramid.down_binds[1]),
                (&pyramid.down[1], down_pass, pyramid.up_binds[0].1.as_ref().expect("up level 1 bind")),
            ];
            for (dst, pipeline, bind) in passes {
                let mut pass = open_pass(encoder, dst, load);
                pass.set_pipeline(pipeline);
                for &idx in members {
                    let record = &self.records[idx as usize];
                    let (x, y, w, h) = plan::tile_level_scissor(
                        record.region, record.origin, record.tile_origin, record.tile_size,
                        pyramid.size, record.batched, 1,
                    );
                    pass.set_scissor_rect(x, y, w, h);
                    pass.set_bind_group(0, bind, &[((record.slot * SLOTS) as u64 * SLOT) as u32]);
                    pass.draw(0..3, 0..1);
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            self.encoded_passes.fetch_add(4, std::sync::atomic::Ordering::Relaxed);
        } else {
        for m in 0..=max_n {
            let mut pass = open_pass(encoder, &pyramid.down[m], load);
            pass.set_pipeline(&self.warmed.down);
            let bind = if m == 0 { first } else { &pyramid.down_binds[m - 1] };
            let uniform = if m == 0 { MIPS as usize } else { m };
            for &idx in members {
                let record = &self.records[idx as usize];
                if record.levels < m { continue; }
                let (x, y, w, h) = plan::tile_level_scissor(
                    record.region, record.origin, record.tile_origin, record.tile_size,
                    pyramid.size, record.batched, m,
                );
                pass.set_scissor_rect(x, y, w, h);
                pass.set_bind_group(0, bind, &[((record.slot * SLOTS + uniform) as u64 * SLOT) as u32]);
                pass.draw(0..3, 0..1);
            }
        }
        for m in (0..max_n).rev() {
            let (from_down, from_up) = &pyramid.up_binds[m];
            let mut pass = open_pass(encoder, &pyramid.up[m], load);
            pass.set_pipeline(&self.warmed.up);
            for &idx in members {
                let record = &self.records[idx as usize];
                if m >= record.levels { continue; }
                let bind = if m + 1 == record.levels { from_down } else { from_up.as_ref().unwrap() };
                let (x, y, w, h) = plan::tile_level_scissor(
                    record.region, record.origin, record.tile_origin, record.tile_size,
                    pyramid.size, record.batched, m,
                );
                pass.set_scissor_rect(x, y, w, h);
                pass.set_bind_group(0, bind, &[((record.slot * SLOTS + m) as u64 * SLOT) as u32]);
                pass.draw(0..3, 0..1);
            }
        }
        #[cfg(any(test, feature = "test-hooks"))]
        self.encoded_passes.fetch_add(plan::batch_pyramid_passes(max_n) as u64, std::sync::atomic::Ordering::Relaxed);
        }
        let prefix_sig = (!pyramid.encode_sync.has_unsubmitted_readers()).then_some(prefix_sig).flatten();
        // A second batch blurred into the pyramid by the same encoder (the shared cards' tile and
        // an own blur in one frame) joins the first batch's token. Two tokens would submit in
        // order, and the older one, no longer the pyramid's latest write, would read as an
        // out-of-order submit and leave the pyramid unconfirmed, so nothing could be kept.
        let key = crate::layers::encode::EncoderKey::from_encoder(encoder);
        let mut tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        let joined = tracked.as_ref().is_some_and(|(k, seq)| {
            *k == key && pyramid.encode_sync.has_unsubmitted() && pyramid.encode_sync.latest_seq() == *seq
        });
        if !joined {
            let seq = encode_tracker.alloc_seq();
            pyramid.encode_sync.on_record(seq);
            encode_tracker.record_encoder(encoder, vec![(std::sync::Arc::clone(&pyramid.encode_sync), seq)]);
            *tracked = Some((key, seq));
        }
        drop(tracked);
        let epoch = NEXT_PYRAMID_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(any(test, feature = "test-hooks"))]
        self.encoded_tiles.fetch_add(members.len() as u64, std::sync::atomic::Ordering::Relaxed);
        let keys = members_all
            .iter()
            .map(|&idx| self.records[idx as usize].cache_key());
        let mut encoded = pyramid.encoded.lock().unwrap_or_else(|e| e.into_inner());
        // Reuse the previous batch's record buffer: a blurred frame re-encodes every frame.
        match encoded.as_mut() {
            Some(enc) => {
                enc.epoch = epoch;
                enc.format = format;
                enc.in_layer = in_layer;
                enc.clear_bits = clear_bits;
                enc.prefix_sig = prefix_sig;
                enc.lost_gen = ctx.lost_gen;
                enc.error_gen = ctx.error_gen;
                enc.records.clear();
                enc.records.extend(keys);
            }
            None => {
                *encoded = Some(EncodedBatch {
                    epoch,
                    format,
                    in_layer,
                    clear_bits,
                    prefix_sig,
                    lost_gen: ctx.lost_gen,
                    error_gen: ctx.error_gen,
                    records: keys.collect(),
                })
            }
        }
        true
    }
}

#[cold]
#[inline(never)]
fn log_encode_batch_fallback(
    reason: &'static str,
    format: wgpu::TextureFormat,
    in_layer: bool,
    first: &[(wgpu::TextureFormat, wgpu::BindGroup)],
    members: usize,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::encode_batch", reason, format, in_layer), || {
        let bound: Vec<wgpu::TextureFormat> = first.iter().map(|(f, _)| *f).collect();
        format!(
            "rune: backdrop_blur encode_batch skipped ({reason}: format={format:?}, in_layer={in_layer}, members={members}, bound_formats={bound:?})"
        )
    });
}

/// Writes the `SLOTS` dynamic uniform entries for `record` into `dst` and returns the record's
/// `place` vector (`[virt_origin.x, virt_origin.y, extent.x, extent.y]`).
/// The four-pass chain's Gaussian standard deviation in quarter-resolution texels for a blur the
/// dual filter draws from level `levels` at `share`: the dual filter's own width (its variance
/// mixed as its up chain crossfades, [`SIGMAS`]) less what the two down passes and the
/// composite's upsample already spread (about [`SIGMAS`]`[1]`), in device pixels, over 4.
pub fn gauss_sigma(levels: usize, share: f32) -> f32 {
    let at = |n: usize| SIGMAS[n.min(SIGMAS.len() - 1)];
    let (fine, coarse) = (at(levels.saturating_sub(1)), at(levels));
    let variance = fine * fine * (1.0 - share) + coarse * coarse * share;
    (variance - SIGMAS[1] * SIGMAS[1]).max(0.0).sqrt() / 4.0
}

pub(crate) fn write_record_uniforms(dst: &mut [u8], record: &Record, share: f32, pyramid_size: [u32; 2], corner: [f32; 2], held: [f32; 2]) -> [f32; 4] {
    let extent = [pyramid_size[0] as f32 * 2.0, pyramid_size[1] as f32 * 2.0];
    let virt_origin = [
        record.origin[0] - record.tile_origin[0] as f32 * 2.0,
        record.origin[1] - record.tile_origin[1] as f32 * 2.0,
    ];
    let inside = [
        (record.region[0] - virt_origin[0]) / extent[0],
        (record.region[1] - virt_origin[1]) / extent[1],
        (record.region[2] - virt_origin[0]) / extent[0],
        (record.region[3] - virt_origin[1]) / extent[1],
    ];
    let place = [virt_origin[0], virt_origin[1], extent[0], extent[1]];
    let inset = |lo: f32, hi: f32, c: f32, h: f32| {
        let a = (lo.floor() - c + 0.5).max(0.5);
        let b = (hi.ceil() - c - 0.5).min(h - 0.5);
        if a <= b { (a / h, b / h) } else { let mid = (a + b) * 0.5 / h; (mid, mid) }
    };
    for m in 0..SLOTS {
        // The first down pass reads the pooled backdrop, which holds the window from
        // `corner` for `held` pixels; the rest read the pyramid.
        let (region, map) = if m == MIPS as usize {
            let (rx0, rx1) = inset(record.region[0], record.region[2], corner[0], held[0]);
            let (ry0, ry1) = inset(record.region[1], record.region[3], corner[1], held[1]);
            (
                [rx0, ry0, rx1, ry1],
                [
                    extent[0] / held[0],
                    extent[1] / held[1],
                    (virt_origin[0] - corner[0]) / held[0],
                    (virt_origin[1] - corner[1]) / held[1],
                ],
            )
        } else {
            (inside, [1.0, 1.0, 0.0, 0.0])
        };
        let level = Level {
            w: [if m + 1 == record.levels { share } else { 1.0 }, gauss_sigma(record.levels, share), 0.0, 0.0],
            region,
            map,
            place,
            tint: [0.0; 4],
        };
        let at = (record.slot * SLOTS + m) * SLOT as usize;
        dst[at..at + std::mem::size_of::<Level>()].copy_from_slice(bytemuck::bytes_of(&level));
    }
    place
}
