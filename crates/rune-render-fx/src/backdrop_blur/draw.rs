use std::hash::{Hash, Hasher};

use super::*;
use super::prefix::BackdropBlurPrefixFxExt as _;
#[cfg(not(target_arch = "wasm32"))]
use crate::effect_warm::hooks::EffectWarmHooks2FxExt as _;
#[cfg(target_arch = "wasm32")]
use crate::effect_warm::worker::EffectWarmWorkerFxExt as _;
use crate::layers::LayersFxSlotExt as _;

impl BackdropBlurDrawFxExt for crate::Renderer {
    fn set_backdrop_filters(&mut self, filters: &[BackdropFilterDraw]) {
        self.layers.pending_backdrop_filters.clear();
        self.layers.pending_backdrop_filters.extend_from_slice(filters);
        if !self.layers.pending_backdrop_filters.is_sorted_by_key(|f| f.instance) {
            rune_core::sort::small_sort_unstable_by(
                &mut self.layers.pending_backdrop_filters,
                |a, b| a.instance < b.instance,
            );
        }
    }

    /// Whether root-pass occlusion culling may skip a `Kind::BackdropBlur` at `at`.
    #[inline]
    fn root_blur_occluded(&self, at: u32, cull_root_blurs: bool) -> bool {
        cull_root_blurs
            && !self.layer_has_shader(None)
            && self.layer_blend(None) != Blend::PlusLighter
            && self.uploads.occlusion.is_occluded_within(at, self.count)
    }

    fn has_backdrop_blur(&self) -> bool {
        self.backdrop_blur.blur_ref().is_some_and(|b| !b.records.is_empty())
    }

    fn has_backdrop_blur_at(&self, at: u32) -> bool {
        self.backdrop_blur.blur_ref().is_some_and(|b| b.records.binary_search_by_key(&at, |r| r.at).is_ok())
    }

    fn is_backdrop_blur_single_batch(&self) -> bool {
        self.backdrop_blur.blur_ref().is_some_and(|b| b.batches.len() == 1)
    }

    fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> {
        let pyr = self.backdrop_blur.blur_ref()?.pyramid.as_ref()?;
        pyr.encoded.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|e| e.epoch)
    }

    fn has_cached_backdrop_blur(&self, at: u32, format: rune_gpu::TextureFormat, expected_epoch: u64) -> bool {
        let Some(blur) = self.backdrop_blur.blur_ref() else { return false };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else { return false };
        blur.record_matches_pyramid(&blur.records[k], format, expected_epoch, self.partial_blur_residency_ctx())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn backdrop_blur_encoded_passes(&self) -> u64 {
        self.backdrop_blur.blur_ref().map_or(0, |b| b.encoded_passes.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Builds what this frame's backdrop blur records need, batches independent sibling blurs
    /// within each pass, packs their pyramid tiles, and writes their dynamic uniforms.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn prepare_backdrop_blur(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
        unsubmitted_flush: bool,
        cull_root_blurs: bool,
    ) {
        if let Some(h) = super::hooks::get() {
            (h.prepare_backdrop_blur)(
                self,
                device,
                queue,
                instances,
                viewport,
                byte_source,
                unsubmitted_flush,
                cull_root_blurs,
            );
        } else {
            debug_assert!(
                !self.effects.iter().any(|(_, i)| i.kind() == Some(Kind::BackdropBlur)),
                "Kind::BackdropBlur prepared without BACKDROP_BLUR_HOOK registered"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_backdrop_blur_impl(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        (vw, vh): (u32, u32),
        byte_source: bool,
        unsubmitted_flush: bool,
        cull_root_blurs: bool,
    ) {
        self.layers.encode_tracker.prune_finished();
        let cur_prepare_seq = self.uploads.prepare_seq;
        let mut inputs = if let Some(b) = self.backdrop_blur.blur_mut() {
            b.records.clear(); b.batches.clear(); b.batch_members.clear(); b.batch_regions.clear();
            b.prepared_prefix_sig = None; b.prev_unsubmitted_flush = unsubmitted_flush;
            b.shared_now = None; b.shared_plan = None; b.own_now = None;
            std::mem::take(&mut b.inputs)
        } else {
            Vec::new()
        };
        inputs.clear();
        if vw > 0 && vh > 0 {
            for (at, i) in &self.effects {
                if i.kind() != Some(Kind::BackdropBlur) { continue; }
                let Some((target, _)) = self.effect_target(*at) else { continue };
                // An occluded blur is culled like any other; a shared one culled draws no glass, and
                // the shared tile is planned and captured over the shared records still drawn.
                if target.is_none() && self.root_blur_occluded(*at, cull_root_blurs) { continue; }
                // A shared blur shares only in the window's frame pass; in a layer it is its own.
                let shared = target.is_none() && super::is_shared(i);
                let planned = if shared { plan::shared_plan(i, (vw, vh)) } else { plan_region(i, (vw, vh)) };
                let Some(mut plan) = planned else { continue };
                if let Some(cap) = self.backdrop_max_levels
                    && plan.levels > cap
                {
                    (plan.levels, plan.share) = (cap.max(1), 1.0);
                }
                let batchable = target.is_none() || {
                    let (origin, size) = self.target_frame(target);
                    plan::composite_within_viewport(i, origin, size, (vw, vh))
                };
                inputs.push(plan::PreparedInput { at: *at, target, batchable, shared, plan });
            }
        }
        if inputs.is_empty() {
            if let Some(blur) = self.backdrop_blur.blur_mut() {
                blur.inputs = inputs;
                blur.prefix_sig_cache = None; blur.prefix_sig_prepare_seq = cur_prepare_seq;
                if unsubmitted_flush || blur_pyramid_in_flight(blur) {
                    blur.white_uploaded = false;
                }
                if blur.pyramid.is_some()
                    && blur.pyramid_retention.step(pass::BackdropRetentionEvent::Unused)
                        == pass::BackdropRetentionEffect::Release
                {
                    blur.drop_pyramid();
                } else {
                    blur.sync_cpu_gauge();
                }
            }
            return;
        }
        // The shared records blur one tile over all their regions.
        if let Some(union) = plan::union_plan(inputs.iter().filter(|inp| inp.shared).map(|inp| inp.plan)) {
            for inp in inputs.iter_mut().filter(|inp| inp.shared) { inp.plan = union; }
        }
        let mut surface_positions = self
            .backdrop_blur
            .blur_mut()
            .map_or_else(Vec::new, |b| std::mem::take(&mut b.surface_positions));
        surface_positions.clear();
        #[cfg(feature = "media")]
        if let Some(s) = &self.surfaces {
            surface_positions.extend((0..s.len()).map(|i| s.before_instance(i)));
        }
        let shared_key = shared_backdrop_key(self, &inputs, instances, &surface_positions, (vw, vh));
        // The one own blur of a frame whose blurs are all in the frame pass (a composer's glass
        // over the cards): the key of what is drawn under it, so a frame at rest keeps its tile.
        let own_prefix = {
            let mut own = inputs.iter().filter(|inp| !inp.shared);
            match (own.next(), own.next()) {
                (Some(inp), None) if inputs.iter().all(|i| i.target.is_none()) => {
                    backdrop_prefix_key(self, inp.at, instances, &surface_positions, (vw, vh), shared_key)
                }
                _ => None,
            }
        };
        let staging = self.uploads.staging(device, queue);
        let layer_fmt = self.layer_format();
        let created_blur = self.backdrop_blur.is_none();
        if created_blur {
            let mut blur = match self.harvest_warmed_backdrop_blur() {
                Some(warmed) if warmed.format == layer_fmt => BackdropBlur::from_warmed(device, warmed),
                _ => BackdropBlur::new(device, &self.bind_layout, self.uber_key, layer_fmt),
            };
            for bd in &self.backdrops { blur.bind_backdrop(device, bd.format, &bd.view); }
            self.backdrop_blur = Some(Box::new(blur));
        } else if let Some(blur) = self.backdrop_blur.blur_mut() {
            for bd in &self.backdrops {
                if !blur.first.iter().any(|(f, _)| *f == bd.format) {
                    blur.bind_backdrop(device, bd.format, &bd.view);
                }
            }
        }
        let allow_batching = true;
        let max_tex_dim = device.limits().max_texture_dimension_2d;
        let (max_dim, max_area) = plan::pack_area_limit(vw, vh, max_tex_dim);
        let layers = &self.layers;
        let bind_layout = &self.bind_layout;
        let extra = &self.extra;
        let main_format = self.format;
        // A blur reading the target itself maps the whole target; the pooled copies (an effect's,
        // a layer's blur) then hold the whole target too (`backdrop_frame`).
        let (corner, held) = if self.backdrop_reads_target {
            ([0.0; 2], [vw as f32, vh as f32])
        } else {
            self.backdrops
            .iter()
            .find(|b| b.format == main_format && b.retention == pass::BackdropRetention::Active)
            .or_else(|| self.backdrops.iter().find(|b| b.retention == pass::BackdropRetention::Active))
            .or_else(|| self.backdrops.first())
            .map_or(([0.0; 2], [vw as f32, vh as f32]), |b| {
                ([b.origin[0] as f32, b.origin[1] as f32], [b.texture.width() as f32, b.texture.height() as f32])
            })
        };
        let Some(blur) = self.backdrop_blur.blur_mut() else { return };
        blur.prev_unsubmitted_flush = unsubmitted_flush;
        blur.prepared_prefix_sig = None;
        let prev_pyramid_size = blur.pyramid.as_ref().map(|p| p.size);
        let rotate_in_flight = !created_blur && (unsubmitted_flush || blur_pyramid_in_flight(blur));
        if blur.gauss != self.backdrop_gauss {
            // The composite's source changes level: rebuild the pyramid and its result binds.
            blur.gauss = self.backdrop_gauss;
            blur.drop_pyramid();
        }
        if blur.gauss {
            blur.warmed.ensure_gauss(device);
        }
        if !blur.white_uploaded || rotate_in_flight {
            staging.write_texture_rect(&blur.white, 0, 0, 1, 1, &[255, 255, 255, 255]);
            blur.white_uploaded = true;
        }
        blur.ensure_composite(device, main_format);
        for (format, _) in extra { blur.ensure_composite(device, *format); }
        // `layers` is a shared borrow for the whole pass, so one scan serves both composite sets.
        let any_layer_target = layers.fx.layers_ref().is_some_and(|fx| fx.targets.iter().any(Option::is_some));
        if any_layer_target { blur.ensure_composite(device, layer_fmt); }
        let slots = if rotate_in_flight {
            recreate_uniforms_cold(blur, device, inputs.len(), &self.backdrops)
        } else {
            blur.ensure_capacity(device, inputs.len(), &self.backdrops)
        };
        inputs.truncate(slots);
        if inputs.is_empty() {
            blur.inputs = inputs; blur.surface_positions = surface_positions;
            blur.prefix_sig_cache = None; blur.prefix_sig_prepare_seq = cur_prepare_seq;
            blur.sync_cpu_gauge(); return;
        }
        // A shared backdrop an earlier frame blurred, with the same picture under it and room for
        // every shared record this frame: lay them out on its plan and sample it again.
        let union = inputs.iter().find(|inp| inp.shared).map(|inp| inp.plan);
        let kept = shared_key.zip(union).and_then(|(key, now)| {
            let cache = (*blur.shared_cache.get_mut().unwrap_or_else(|e| e.into_inner()))?;
            let (was, r) = (cache.plan, now.region);
            (cache.key == key
                && was.levels == now.levels
                && was.share.to_bits() == now.share.to_bits()
                && was.region[0] <= r[0]
                && was.region[1] <= r[1]
                && was.region[2] >= r[2]
                && was.region[3] >= r[3])
                .then_some(was)
        });
        if let Some(plan) = kept {
            for inp in inputs.iter_mut().filter(|inp| inp.shared) { inp.plan = plan; }
        }
        blur.shared_now = shared_key.map(|key| (key, kept.is_some()));
        blur.shared_plan = kept.or(union);
        let element_bounds_only = layers.backdrop_blur_batching.uses_element_bounds(layers.mobile_tbdr);
        let mut groups = plan::plan_batches_with_bounds(
            &inputs,
            instances,
            &surface_positions,
            allow_batching,
            max_dim,
            max_area,
            element_bounds_only,
            |begin| layers.layer_step_at(begin),
        );
        // The shared tile is kept from frame to frame, so no other batch may blur over it. Every
        // other batch is blurred into a pyramid of its own, sized to it and cleared by its passes
        // (`BackdropBlur::side`): a page bar's own glass, blurred every frame it scrolls, would
        // otherwise overwrite the tile, and laid below it in one pyramid its passes would load and
        // store the tile's levels. One whose composite is filtered reads the main pyramid's result
        // (`BackdropFilterGpu::ensure_result`), so with one the others are laid below the tile in
        // the main pyramid instead. A layer's batch keeps its tiles at the origin
        // (`composite_within_viewport`), so with one the shared backdrop is not kept that frame.
        let shared_group = groups.iter().position(|g| inputs[g.members[0]].shared);
        let mut shifted = false;
        let mut on_side = false;
        // Whether every batch's tiles lie apart from every other's in the pyramid.
        let mut laid_apart = groups.len() <= 1;
        if let Some(si) = shared_group {
            let shift = groups[si].total_size[1] + STEP;
            let unlaid = groups.iter().enumerate().all(|(gi, g)| gi == si || inputs[g.members[0]].target.is_none());
            let filtered = groups.iter().enumerate().any(|(gi, g)| {
                gi != si
                    && g.members.iter().any(|&m| {
                        instances.get(inputs[m].at as usize).is_some_and(|i| i.params[2] == BACKDROP_FILTER_PARAM)
                    })
            });
            let fits = groups.iter().enumerate().all(|(gi, g)| {
                gi == si || (inputs[g.members[0]].target.is_none() && g.total_size[1] + shift <= max_dim)
            });
            if unlaid && !filtered && groups.len() > 1 {
                on_side = true;
                laid_apart = groups.len() <= 2;
            } else if fits {
                for (gi, g) in groups.iter_mut().enumerate() {
                    if gi == si { continue; }
                    for t in &mut g.tiles { t.tile_origin[1] += shift; }
                    g.total_size[1] += shift;
                }
                shifted = groups.len() > 1;
                laid_apart = groups.len() <= 2;
            } else {
                blur.shared_now = None;
            }
        }
        let side_of = |gi: usize| on_side && Some(gi) != shared_group;
        let (mut need, mut side_need) = ([STEP; 2], [STEP; 2]);
        for (gi, g) in groups.iter().enumerate() {
            let n = if side_of(gi) { &mut side_need } else { &mut need };
            n[0] = n[0].max(g.total_size[0]);
            n[1] = n[1].max(g.total_size[1]);
        }
        let cap = plan::pyramid_cap(need, max_dim);
        let _retention = blur.pyramid_retention.step(pass::BackdropRetentionEvent::Used);
        if rotate_in_flight {
            let size = plan::pyramid_target_size(prev_pyramid_size, need, cap);
            blur.rebuild_pyramid_cold(device, size);
        } else {
            blur.ensure_pyramid(device, need, cap);
        }
        if on_side {
            blur.ensure_side(device, side_need, plan::pyramid_cap(side_need, max_dim));
        }
        let (Some(pyramid_size), Some(side_size)) = (
            blur.pyramid.as_ref().map(|p| p.size),
            if on_side { blur.side.as_ref().map(|p| p.size) } else { Some([0; 2]) },
        ) else {
            blur.inputs = inputs;
            blur.surface_positions = surface_positions;
            blur.prefix_sig_cache = None; blur.prefix_sig_prepare_seq = cur_prepare_seq;
            blur.sync_cpu_gauge();
            return;
        };
        blur.records.resize(
            inputs.len(),
            Record {
                at: 0,
                slot: 0,
                batch: 0,
                batch_pos: 0,
                levels: 1,
                share: 0.0,
                region: [0.0; 4],
                origin: [0.0; 2],
                tile_origin: [0; 2],
                tile_size: [STEP; 2],
                batched: false,
                filter_slot: None,
                filter_preserves_alpha: true,
                shared: false,
                side: false,
                tinted: false,
            },
        );
        blur.levels.clear();
        blur.levels.resize(inputs.len() * SLOTS * SLOT as usize, 0);
        let pending_filters = &layers.pending_backdrop_filters;
        let mut filtered = blur
            .filter
            .as_mut()
            .map_or_else(Vec::new, |f| std::mem::take(&mut f.pending_records));
        filtered.clear();
        for (batch_idx, group) in groups.iter().enumerate() {
            // A shared batch's members are one tile, laid out as a single record's.
            // Laid below the shared tile, a batch of one honours its tile's place too.
            let batched = !inputs[group.members[0]].shared && (group.members.len() > 1 || shifted);
            let side = side_of(batch_idx);
            for (&input_idx, &tile) in group.members.iter().zip(&group.tiles) {
                let inp = inputs[input_idx];
                let batch_pos = blur.batch_members.len() as u32;
                blur.batch_members.push(input_idx as u32);
                blur.batch_regions.push(inp.plan.region);
                let rec = Record {
                    at: inp.at,
                    slot: input_idx,
                    batch: batch_idx as u32,
                    batch_pos,
                    levels: inp.plan.levels,
                    share: inp.plan.share,
                    region: inp.plan.region,
                    origin: tile.origin,
                    tile_origin: tile.tile_origin,
                    tile_size: tile.tile_size,
                    batched,
                    filter_slot: None,
                    filter_preserves_alpha: true,
                    shared: inp.shared,
                    side,
                    tinted: false,
                };
                let tint = inp
                    .shared
                    .then(|| folded_tint(instances.get(inp.at as usize)?, instances.get(inp.at as usize + 1)?))
                    .flatten();
                let rec = Record { tinted: tint.is_some(), ..rec };
                blur.records[input_idx] = rec;
                let size = if side { side_size } else { pyramid_size };
                let place = write_record_uniforms(&mut blur.levels, &rec, inp.plan.share, size, corner, held);
                if let Some(tint) = tint {
                    let at = rec.slot * SLOTS * SLOT as usize + std::mem::offset_of!(Level, tint);
                    blur.levels[at..at + 16].copy_from_slice(bytemuck::bytes_of(&tint));
                }
                if !pending_filters.is_empty()
                    && instances.get(inp.at as usize).is_some_and(|inst| inst.params[2] == BACKDROP_FILTER_PARAM)
                    && let Ok(fi) = pending_filters.binary_search_by_key(&inp.at, |f| f.instance)
                {
                    let draw = pending_filters[fi];
                    if draw.matrix.is_finite() && !draw.matrix.is_identity() {
                        let uniform = BackdropCompositeUniform::from_matrix(place, draw.matrix);
                        filtered.push((input_idx, BackdropCompositeUniform { tint: tint.unwrap_or_default(), ..uniform }));
                    }
                }
            }
            blur.batches.push(Batch { end: blur.batch_members.len() as u32 });
        }
        // The own blur's tile is kept only while no other batch's tile can overlap it: alone, or
        // laid below the shared one. Its key holds what is drawn under it and where it lies.
        blur.own_now = own_prefix.filter(|_| laid_apart).and_then(|prefix| {
            let rec = blur.records.iter().find(|r| !r.shared)?;
            let mut h = rune_motion::Fx::default();
            prefix.hash(&mut h);
            let place = (rec.region.map(f32::to_bits), rec.origin.map(f32::to_bits), rec.tile_origin, rec.tile_size);
            (rec.levels, rec.share.to_bits(), rec.batched, place).hash(&mut h);
            if let Some(p) = blur.shared_plan {
                (p.levels, p.share.to_bits(), p.region.map(f32::to_bits), p.origin.map(f32::to_bits), p.size).hash(&mut h);
            }
            let key = h.finish();
            let generation = blur.pyramid_for(rec.side).map(|p| p.generation);
            let held = (*blur.own_cache.get_mut().unwrap_or_else(|e| e.into_inner()))
                .is_some_and(|c| c.key == key && Some(c.generation) == generation);
            Some((rec.batch, key, held))
        });
        if blur.shared_now.is_none() {
            // No shared tile is kept this frame, so its batches may be laid over the one an
            // earlier frame kept (a fading page's glass, blurred in its layer at the origin).
            *blur.shared_cache.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
        }
        if !matches!(blur.own_now, Some((_, _, true))) {
            // What the pyramid held for an own blur may be blurred over this frame.
            *blur.own_cache.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let filter_existed = blur.filter.is_some();
        if !filtered.is_empty() {
            let gauss = blur.gauss;
            let filter_gpu = blur.filter.get_or_insert_with(|| {
                filter::BackdropFilterGpu::new(device, bind_layout, blur.warmed.uber_key)
            });
            let force_recreate = (rotate_in_flight && filter_existed) || filter_gpu.rotate_pending;
            let cap = filter_gpu.ensure_capacity_or_recreate(device, filtered.len(), force_recreate);
            filtered.truncate(cap);
            filter_gpu.ensure_composite(device, main_format);
            for (format, _) in extra { filter_gpu.ensure_composite(device, *format); }
            if any_layer_target { filter_gpu.ensure_composite(device, layer_fmt); }
            if let Some(pyr) = &blur.pyramid {
                filter_gpu.ensure_result(device, pyr.generation, if gauss { &pyr.down[1] } else { &pyr.up[0] }, &blur.warmed.sampler);
            }
            filter_gpu.scratch.clear();
            filter_gpu.scratch.resize(filtered.len() * SLOT as usize, 0);
            for (slot_idx, (rec_idx, uniform)) in filtered.drain(..).enumerate() {
                let rec = &mut blur.records[rec_idx];
                rec.filter_slot = Some(slot_idx);
                rec.filter_preserves_alpha = uniform.preserves_alpha();
                let at = slot_idx * SLOT as usize;
                filter_gpu.scratch[at..at + std::mem::size_of::<BackdropCompositeUniform>()]
                    .copy_from_slice(bytemuck::bytes_of(&uniform));
            }
            staging.write_buffer(&filter_gpu.uniforms, 0, &filter_gpu.scratch);
        } else if rotate_in_flight
            && let Some(filter_gpu) = &mut blur.filter
        {
            filter_gpu.rotate_pending = true;
        }
        if let Some(filter_gpu) = &mut blur.filter {
            filter_gpu.pending_records = filtered;
        }
        blur.inputs = inputs;
        blur.surface_positions = surface_positions;
        staging.write_buffer(&blur.uniforms, 0, &blur.levels);
        #[cfg(any(test, feature = "test-hooks"))]
        let (prefix_sig, prefix_sig_cache, prefix_sig_hit) = self.resolve_backdrop_prefix_sig_inner(instances, (vw, vh), byte_source, true);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let (prefix_sig, prefix_sig_cache) = self.resolve_backdrop_prefix_sig(instances, (vw, vh), byte_source);
        let image_gen = self.layers.page_bindings.image_mutation_gen();
        if let Some(blur) = self.backdrop_blur.blur_mut() {
            blur.prepared_prefix_sig = prefix_sig; blur.prepared_image_gen = image_gen;
            blur.prefix_sig_cache = prefix_sig_cache; blur.prefix_sig_prepare_seq = cur_prepare_seq;
            #[cfg(any(test, feature = "test-hooks"))]
            match prefix_sig_hit {
                prefix::PrefixSigHit::Full => blur.prefix_sig_hits.0 += 1,
                prefix::PrefixSigHit::InstancePrefix => blur.prefix_sig_hits.1 += 1,
                prefix::PrefixSigHit::Miss => {}
            }
            blur.sync_cpu_gauge();
        }
    }

    /// Draws the backdrop blur record at `at`: if its batch has not been encoded in this pass yet,
    /// splits the pass once to copy and blur the remaining members of its batch, then composites
    /// this record inside its rounded rect and clip. Draws nothing (the element shows only its
    /// fill) when the pass can't be split, the record is fully occluded in this pass, or the record
    /// wasn't prepared. Returns whether it drew the plain fill right after the record as well
    /// (`Record::tinted`), which the caller then skips; `fold_room` says that fill lies inside the
    /// range being drawn.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn draw_backdrop_blur(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        at: u32,
        instance: &Instance,
        target: Option<usize>,
        cull_end: u32,
        fold_room: bool,
    ) -> bool {
        if let Some(h) = super::hooks::get() {
            (h.draw_backdrop_blur)(self, pass, format, at, instance, target, cull_end, fold_room)
        } else {
            debug_assert!(
                false,
                "Kind::BackdropBlur drawn without BACKDROP_BLUR_HOOK registered"
            );
            false
        }
    }

    fn draw_backdrop_blur_impl(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        at: u32,
        instance: &Instance,
        target: Option<usize>,
        cull_end: u32,
        fold_room: bool,
    ) -> bool {
        if target.is_none()
            && !self.layer_has_shader(None)
            && self.layer_blend(None) != Blend::PlusLighter
            && self.uploads.occlusion.is_occluded_within(at, cull_end)
        {
            // Culled: the record's fill, folded or not, is drawn by the caller as a plain fill.
            return false;
        }
        let Some(blur) = self.backdrop_blur.blur_ref() else {
            if crate::gpu_log_enabled()
                && self.effect_target(at).is_some()
                && plan_region(instance, self.layers.viewport).is_some()
            {
                log_draw_fallback("backdrop_blur state missing", at, format, target.is_some());
            }
            return false;
        };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else {
            if crate::gpu_log_enabled()
                && self.effect_target(at).is_some()
                && plan_region(instance, self.layers.viewport).is_some()
            {
                log_draw_record_missing(at, format, target.is_some(), blur.records.len());
            }
            return false;
        };
        let record = &blur.records[k];
        if record.tinted && !fold_room {
            // The fill it folds in lies past this range: drawing it would lay its tint twice.
            if crate::gpu_log_enabled() {
                log_draw_fallback("folded fill outside the drawn range", at, format, target.is_some());
            }
            return false;
        }
        let Some((_, composite)) = blur.warmed.composites.iter().find(|(f, _)| *f == format) else {
            if crate::gpu_log_enabled() {
                log_draw_missing_composite(at, format, target.is_some(), &blur.warmed.composites);
            }
            return false;
        };
        let Some(pyramid) = blur.pyramid_for(record.side) else {
            if crate::gpu_log_enabled() {
                log_draw_fallback("missing blur pyramid", at, format, target.is_some());
            }
            return false;
        };
        let (origin, size) = self.target_frame(target);
        let pass_size = active_pass_size(pass, size);
        if pass_size[0] == 0 || pass_size[1] == 0 {
            return false;
        }
        let Some(([sx, sy, sw, sh], restore_scope)) = clamp_blur_scissor(
            instance.rect,
            instance.clip,
            origin,
            pass_size,
            pass.scissor(),
            pass.bound(),
        ) else {
            return false;
        };
        let mut reuse_cached = false;
        // A detached renderer, a lost device or a moved loss or error generation fails every
        // reuse below closed: the whole-frame pyramid and the kept shared and own tiles alike.
        let residency = if pass.is_owned() {
            let c = self.live_descriptor_ctx();
            (c.lost_gen, c.error_gen, c.device_lost)
        } else {
            self.partial_blur_residency_ctx()
        };
        if let Some(epoch) = pass.cached_blur_epoch() {
            if target.is_none() && blur.record_matches_pyramid(record, format, epoch, residency) {
                reuse_cached = true;
                pass.mark_reused_blur();
            } else if !pass.is_owned() {
                if crate::gpu_log_enabled() {
                    log_draw_epoch_mismatch(at, format, target.is_some(), epoch, blur);
                }
                return false;
            }
        }
        if !reuse_cached
            && pass.blur_batch() != Some(record.batch)
            && record.shared
            && target.is_none()
            && pass.bound().is_none()
            && blur.shared_pyramid_current(format, residency)
        {
            // The shared backdrop under this frame is the one the pyramid holds: no split.
            #[cfg(any(test, feature = "test-hooks"))]
            blur.reused_shared.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Sampled again, not encoded: the frame's encoder reads the pyramid, as a reused
            // whole-frame pyramid is read (`Renderer::record_backdrop_blur_read`).
            pass.mark_reused_blur();
            pass.set_blur_batch(Some(record.batch));
        } else if !reuse_cached
            && pass.blur_batch() != Some(record.batch)
            && target.is_none()
            && pass.bound().is_none()
            && blur.own_pyramid_current(record.batch, format, residency)
        {
            // What is drawn under this own blur is what the pyramid holds: no split.
            #[cfg(any(test, feature = "test-hooks"))]
            blur.reused_own.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Sampled again, not encoded: the frame's encoder reads the pyramid, as a reused
            // whole-frame pyramid is read (`Renderer::record_backdrop_blur_read`).
            pass.mark_reused_blur();
            pass.set_blur_batch(Some(record.batch));
        } else if !reuse_cached && pass.blur_batch() != Some(record.batch) {
            let batch_end = blur.batches[record.batch as usize].end as usize;
            let start = record.batch_pos as usize;
            let members = &blur.batch_members[start..batch_end];
            let regions = &blur.batch_regions[start..batch_end];
            let clear_bits = if target.is_none() { pass.root_clear_bits() } else { None };
            let prefix_sig = if target.is_none() && clear_bits.is_some() {
                blur.prepared_prefix_sig
            } else {
                None
            };
            let ctx = self.live_descriptor_ctx();
            // `split_raw` re-opens with `owned.scissor` before our clamped restore runs;
            // clamp the stored scope first so the re-opened pass stays inside `pass_size`.
            if let ActivePass::Owned(owned) = &mut *pass {
                owned.scissor = restore_scope;
            }
            let mut encoded = false;
            // This frame's shared tile may be kept for the next: another batch keeps it.
            // So may this frame's own tile, when this batch is another.
            let keep = (!record.shared && blur.shared_now.is_some())
                || blur.own_now.is_some_and(|(b, _, _)| b != record.batch);
            // A target the blur can read itself: the pass ends and the chain reads it, no copy.
            let (vw, vh) = self.layers.viewport;
            let direct = self.backdrop_reads_target
                && target.is_none()
                && pass
                    .split_direct(self, [vw, vh], |encoder, texture| {
                        let source = blur.target_bind(texture, format);
                        // Read in place, the pyramid is not keyed for whole-frame reuse (no prefix
                        // signature): it is encoded again whenever this batch splits.
                        encoded = blur.encode_batch(
                            encoder,
                            &self.layers.encode_tracker,
                            format,
                            false,
                            members,
                            clear_bits,
                            None,
                            ctx,
                            keep,
                            Some(&source),
                        );
                    })
                    .is_some();
            if !direct && pass
                .split_raw(
                    self,
                    format,
                    origin,
                    size,
                    target.is_some(),
                    Some(regions),
                    |encoder, backdrop| {
                        encoded = blur.encode_batch(
                            encoder,
                            &self.layers.encode_tracker,
                            backdrop.format,
                            target.is_some(),
                            members,
                            clear_bits,
                            prefix_sig,
                            ctx,
                            keep,
                            None,
                        );
                    },
                )
                .is_none()
            {
                let err = pass.diagnose_split_failure(
                    self,
                    format,
                    origin,
                    size,
                    Some(regions),
                );
                if err.is_missing_target_copy_usage() {
                    pass::report_missing_backdrop_copy_usage(
                        "backdrop_blur",
                        err,
                        format,
                        target.is_some(),
                        &self.backdrops,
                    );
                } else if crate::gpu_log_enabled() {
                    log_draw_split_fallback(
                        err,
                        at,
                        format,
                        target.is_some(),
                        pass.is_opaque(),
                        record.batch,
                        record.filter_slot,
                        &self.backdrops,
                    );
                }
                return false;
            }
            if !encoded {
                return false;
            }
            if record.shared {
                blur.note_shared_encoded(target.is_none() && pass.bound().is_none(), format, residency);
            }
            if blur.own_now.is_some_and(|(b, _, _)| b == record.batch) {
                blur.note_own_encoded(target.is_none() && pass.bound().is_none(), format, residency);
            }
            pass.set_blur_batch(Some(record.batch));
        }
        let bind = match target {
            Some(index) => &self.layers.fx.layers_ref().unwrap().targets[index].as_ref().unwrap().base,
            None => &self.bind_group,
        };
        let offset = [((record.slot * SLOTS) as u64 * SLOT) as u32];
        pass.set_scissor_rect(sx, sy, sw, sh);
        pass.set_bind_group(0, bind, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        if let Some(fslot) = record.filter_slot {
            let Some(filter_gpu) = &blur.filter else {
                if crate::gpu_log_enabled() {
                    log_draw_filter_fallback("missing filter gpu state", at, format, target.is_some(), fslot);
                }
                pass.set_scissor(restore_scope, pass_size);
                return false;
            };
            let Some((_, fcomp)) = filter_gpu.composites.iter().find(|(f, _)| *f == format) else {
                if crate::gpu_log_enabled() {
                    log_draw_filter_fallback("missing filter composite pipeline", at, format, target.is_some(), fslot);
                }
                pass.set_scissor(restore_scope, pass_size);
                return false;
            };
            let Some(fresult) = &filter_gpu.result else {
                if crate::gpu_log_enabled() {
                    log_draw_filter_fallback("missing filter result bind", at, format, target.is_some(), fslot);
                }
                pass.set_scissor(restore_scope, pass_size);
                return false;
            };
            let foffset = [(fslot as u64 * SLOT) as u32];
            if target.is_none() && pass.is_opaque() && record.filter_preserves_alpha {
                pass.set_pipeline(&fcomp.source_over);
                pass.set_bind_group(1, fresult, &foffset);
                pass.draw(0..4, at..at + 1);
            } else {
                pass.set_pipeline(&composite.erase);
                pass.set_bind_group(1, &pyramid.mask, &offset);
                pass.draw(0..4, at..at + 1);
                pass.set_pipeline(&fcomp.add);
                pass.set_bind_group(1, fresult, &foffset);
                pass.draw(0..4, at..at + 1);
            }
        } else if target.is_none() && pass.is_opaque() {
            pass.set_pipeline(&composite.source_over);
            pass.set_bind_group(1, blur.result_bind(pyramid), &offset);
            pass.draw(0..4, at..at + 1);
        } else {
            // Translucent targets (transparent windows, isolated layers, loaded surfaces):
            // SourceOver leaves `(1 - col.a * cov) * dst`, leaking sharp underlying pixels
            // and inflating alpha when `dst.a < 1`. Attenuate destination RGBA by `1 - cov`
            // first, then add premultiplied `col * cov` for exact `mix(dst, col, cov)`.
            pass.set_pipeline(&composite.erase);
            pass.set_bind_group(1, &pyramid.mask, &offset);
            pass.draw(0..4, at..at + 1);
            pass.set_pipeline(&composite.add);
            pass.set_bind_group(1, blur.result_bind(pyramid), &offset);
            pass.draw(0..4, at..at + 1);
        }
        pass.set_scissor(restore_scope, pass_size);
        #[cfg(any(test, feature = "test-hooks"))]
        if record.tinted {
            blur.folded_fills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        record.tinted
    }
}

/// The plain fill drawn right after a shared record over exactly its rounded rect, clip and
/// fade, which the record's composite lays over its glass in the same draw (`Level::tint`): an
/// upright, unsoftened, borderless rect of one premultiplied colour, returned; `None` for
/// anything else, which keeps its own draw.
pub(crate) fn folded_tint(record: &Instance, next: &Instance) -> Option<[f32; 4]> {
    let fill = next.fill;
    (next.kind() == Some(Kind::Rect)
        && next.params[0] == 0.0
        && next.params[2] == 0.0
        && next.border == [0.0; 4]
        && next.uv == [0.0; 4]
        && next.rect == record.rect
        && next.radii == record.radii
        && next.clip == record.clip
        && next.fade == record.fade
        && fill.iter().all(|v| (0.0..=1.0).contains(v))
        && fill[3] > 0.0
        && fill[..3].iter().all(|&c| c <= fill[3]))
    .then_some(fill)
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait BackdropBlurDrawFxExt {
    fn set_backdrop_filters(&mut self, p0: &[BackdropFilterDraw]);
    fn root_blur_occluded(&self, p0: u32, p1: bool) -> bool;
    fn has_backdrop_blur(&self) -> bool;
    fn has_backdrop_blur_at(&self, p0: u32) -> bool;
    fn is_backdrop_blur_single_batch(&self) -> bool;
    fn backdrop_blur_pyramid_epoch(&self) -> Option<u64>;
    fn has_cached_backdrop_blur(&self, p0: u32, p1: rune_gpu::TextureFormat, p2: u64) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn backdrop_blur_encoded_passes(&self) -> u64;
    fn prepare_backdrop_blur(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool);
    fn prepare_backdrop_blur_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool);
    fn draw_backdrop_blur(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32, p6: bool) -> bool;
    fn draw_backdrop_blur_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32, p6: bool) -> bool;
}

#[inline]
fn blur_pyramid_in_flight(blur: &BackdropBlur) -> bool {
    blur.pyramid.iter().chain(&blur.side).any(|p| {
        p.encode_sync.has_unsubmitted() || p.encode_sync.has_unsubmitted_readers()
    })
}

#[cold]
#[inline(never)]
pub(super) fn recreate_uniforms_cold(
    blur: &mut BackdropBlur,
    device: &rune_gpu::Device,
    count: usize,
    backdrops: &[pass::Backdrop],
) -> usize {
    let target = blur.resolve_target_capacity(device, count);
    if target == 0 {
        blur.pyramid = None;
        blur.side = None;
        return 0;
    }
    blur.replace_uniforms(device, target);
    for bd in backdrops { blur.bind_backdrop(device, bd.format, &bd.view); }
    blur.capacity
}

#[inline]
pub(super) fn active_pass_size(pass: &ActivePass<'_, '_>, size: [u32; 2]) -> [u32; 2] {
    match pass {
        ActivePass::Owned(owned) => {
            let t = owned.view.texture();
            [size[0].min(t.width()), size[1].min(t.height())]
        }
        ActivePass::Borrowed { .. } | ActivePass::Parked => size,
    }
}

#[inline]
pub(super) fn clamp_blur_scissor(
    rect: [f32; 4],
    clip: [f32; 4],
    origin: [f32; 2],
    pass_size: [u32; 2],
    scope: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<([u32; 4], Option<[u32; 4]>)> {
    if pass_size[0] == 0 || pass_size[1] == 0 {
        return None;
    }
    let (rx0, ry0) = (rect[0].max(clip[0]), rect[1].max(clip[1]));
    let (rx1, ry1) = ((rect[0] + rect[2]).min(clip[2]), (rect[1] + rect[3]).min(clip[3]));
    if !(rx1 > rx0 && ry1 > ry0) {
        return None;
    }
    let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
    let (mut x0, mut y0) = (edge(rx0.floor(), origin[0], pass_size[0]), edge(ry0.floor(), origin[1], pass_size[1]));
    let (mut x1, mut y1) = (edge(rx1.ceil(), origin[0], pass_size[0]), edge(ry1.ceil(), origin[1], pass_size[1]));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    for [sx, sy, sw, sh] in [scope, bound].into_iter().flatten() {
        (x0, y0, x1, y1) = (
            x0.max(sx),
            y0.max(sy),
            x1.min(sx.saturating_add(sw)),
            y1.min(sy.saturating_add(sh)),
        );
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let restore_scope = scope.map(|s| pass::clamp_scissor(s, Some([0, 0, pass_size[0], pass_size[1]])));
    Some(([x0, y0, x1 - x0, y1 - y0], restore_scope))
}

#[cold]
#[inline(never)]
fn log_draw_fallback(reason: &'static str, at: u32, format: rune_gpu::TextureFormat, in_layer: bool) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw", reason, format, in_layer), || {
        format!(
            "rune: backdrop_blur degraded to fill-only ({reason}: at={at}, format={format:?}, in_layer={in_layer})"
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_record_missing(at: u32, format: rune_gpu::TextureFormat, in_layer: bool, prepared: usize) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::record_missing", format, in_layer), || {
        format!(
            "rune: backdrop_blur degraded to fill-only (record not prepared: at={at}, format={format:?}, in_layer={in_layer}, prepared_records={prepared})"
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_missing_composite(
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    composites: &[(rune_gpu::TextureFormat, crate::pipelines::cache::BackdropCompositePipelines)],
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::missing_composite", format, in_layer), || {
        let available: Vec<rune_gpu::TextureFormat> = composites.iter().map(|(f, _)| *f).collect();
        format!(
            "rune: backdrop_blur degraded to fill-only (missing composite pipeline: at={at}, format={format:?}, in_layer={in_layer}, composites={available:?})"
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_epoch_mismatch(
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    expected_epoch: u64,
    blur: &BackdropBlur,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::epoch_mismatch", format, in_layer), || {
        let encoded = blur.pyramid.as_ref().and_then(|p| {
            let g = p.encoded.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref().map(|e| (e.epoch, e.format, e.in_layer, e.records.len()))
        });
        format!(
            "rune: backdrop_blur degraded to fill-only (cached pyramid epoch mismatch: at={at}, format={format:?}, in_layer={in_layer}, expected_epoch={expected_epoch}, batches={}, encoded={encoded:?})",
            blur.batches.len(),
        )
    });
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn log_draw_split_fallback(
    err: pass::SplitFailure,
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    opaque: bool,
    batch: u32,
    filter_slot: Option<usize>,
    backdrops: &[pass::Backdrop],
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::split", err, format, in_layer, opaque), || {
        let pool: Vec<rune_gpu::TextureFormat> = backdrops.iter().map(|b| b.format).collect();
        format!(
            "rune: backdrop_blur degraded to fill-only (split failed: {}; at={at}, opaque={opaque}, batch={batch}, filter_slot={filter_slot:?})",
            err.describe(format, in_layer, &pool),
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_filter_fallback(
    reason: &'static str,
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    filter_slot: usize,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::filter", reason, format, in_layer), || {
        format!(
            "rune: backdrop_blur degraded to fill-only ({reason}: at={at}, format={format:?}, in_layer={in_layer}, filter_slot={filter_slot})"
        )
    });
}

/// The key of what is drawn under this frame's shared backdrop blurs: every instance before
/// the first of them, byte for byte, with the image and glyph atlases' generations and the
/// viewport. `None` when it cannot stand for the picture: something before the first shared
/// record draws what its bytes do not hold (an effect slot, a layer, another backdrop blur,
/// a media surface), so that frame copies and blurs as it always did.
fn shared_backdrop_key(
    renderer: &Renderer,
    inputs: &[plan::PreparedInput],
    instances: &[Instance],
    surface_positions: &[u32],
    viewport: (u32, u32),
) -> Option<u64> {
    let first = inputs.iter().filter(|inp| inp.shared).map(|inp| inp.at).min()?;
    backdrop_prefix_key(renderer, first, instances, surface_positions, viewport, None)
}

/// The key of every instance before `first`, as [`shared_backdrop_key`] keys the
/// shared backdrop's. With `shared`, the key of this frame's shared backdrop, the shared
/// blurs drawn before `first` are drawn from it and keyed by it; without, one is a blur the
/// bytes do not hold and the prefix has no key.
fn backdrop_prefix_key(
    renderer: &Renderer,
    first: u32,
    instances: &[Instance],
    surface_positions: &[u32],
    (vw, vh): (u32, u32),
    shared: Option<u64>,
) -> Option<u64> {
    let prefix = instances.get(..first as usize)?;
    let still = |i: &Instance| {
        matches!(
            i.kind(),
            Some(
                Kind::Rect
                    | Kind::Shadow
                    | Kind::Glyph
                    | Kind::Inset
                    | Kind::Gradient
                    | Kind::Segment
                    | Kind::Triangle
                    | Kind::Image
                    | Kind::Dashed
                    | Kind::Radial
            )
        ) || (i.kind() == Some(Kind::Effect) && renderer.effect_generation.is_some())
            || (i.kind() == Some(Kind::BackdropBlur) && super::is_shared(i) && shared.is_some())
    };
    if !prefix.iter().all(still) || surface_positions.iter().any(|&p| p <= first) {
        return None;
    }
    let mut h = rune_motion::Fx::default();
    // Eight bytes a step ([`prefix_bytes_into`]): keyed byte by byte through `Fx::write` it
    // cost a quarter of a millisecond a frame on the Pixel 10 (simpleperf, 15 December 2026),
    // and four bytes a step through the damage hash (`damaged::hash_instances`, two
    // multiplies a word) about a tenth (16 December 2026).
    let bytes: &[u8] = bytemuck::cast_slice(prefix);
    prefix_bytes_into(bytes, &mut h);
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(blur) = renderer.backdrop_blur.blur_ref() {
        let steps = 1 + bytes.len() as u64 / 8 + bytes.len() as u64 % 8;
        blur.key_steps.fetch_add(steps, std::sync::atomic::Ordering::Relaxed);
    }
    (vw, vh, renderer.layers.image_content_gen, renderer.uploads.atlas_resets, renderer.layers.binding_generation()).hash(&mut h);
    // An effect in the prefix is the same pixels only while its compositor's generation
    // holds (`Renderer::set_effect_generation`).
    if prefix.iter().any(|i| i.kind() == Some(Kind::Effect)) {
        renderer.effect_generation.hash(&mut h);
    }
    if prefix.iter().any(|i| i.kind() == Some(Kind::BackdropBlur)) {
        shared.hash(&mut h);
    }
    Some(h.finish())
}
/// The prefix's bytes into a backdrop key, eight at a time: `rune_motion::Fx` takes a byte a
/// step through `write`, and one per `write_u64`.
fn prefix_bytes_into(bytes: &[u8], h: &mut impl Hasher) {
    h.write_usize(bytes.len());
    let mut words = bytes.chunks_exact(8);
    for word in &mut words {
        h.write_u64(u64::from_ne_bytes(word.try_into().expect("chunks_exact gives eight bytes")));
    }
    for &byte in words.remainder() {
        h.write_u64(u64::from(byte));
    }
}

#[cfg(test)]
mod prefix_key_tests {
    use super::*;

    #[test]
    fn every_word_of_a_prefix_moves_its_key() {
        let base: Vec<Instance> = (0..9u32)
            .map(|i| {
                let mut inst: Instance = bytemuck::Zeroable::zeroed();
                inst.rect = [i as f32, 2.0 * i as f32, 30.0, 40.0];
                inst.fill = [0.1 * i as f32, 0.2, 0.3, 1.0];
                inst
            })
            .collect();
        let key = |p: &[Instance]| {
            let mut h = rune_motion::Fx::default();
            prefix_bytes_into(bytemuck::cast_slice(p), &mut h);
            h.finish()
        };
        let k = key(&base);
        assert_eq!(k, key(&base.clone()));
        let words = bytemuck::cast_slice::<Instance, u32>(&base).len();
        for at in 0..words {
            let mut p = base.clone();
            bytemuck::cast_slice_mut::<Instance, u32>(&mut p)[at] ^= 1;
            assert_ne!(key(&p), k, "a change in word {at} kept the key");
        }
        assert_ne!(key(&base[..8]), k, "a shorter prefix kept the key");
    }
}
