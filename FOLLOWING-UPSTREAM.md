# Following upstream

This fork's `dev` is upstream `anomalyco/rune` `dev` plus the features Dozer needs and upstream does not have. It follows upstream by **merge**. It is never rebased and never force-pushed, because an app pins its revisions.

## Rules

- Merge, with judgement. Read what upstream landed in an area before resolving it: some of it is worth using, and some of it replaces a fork feature.
- Where upstream now does what a fork commit did, take upstream's and drop the fork's, and say so in the merge message with the upstream commit.
- Where both changed behaviour, start from upstream's structure and put the fork's behaviour back into it. Keep the fork's public names.
- Drop neither side silently. The merge message names every fork feature dropped or reworked.
- Push to this fork only. Nothing is filed upstream.
- The fork's `dev` moves only after Dozer has built and passed on the candidate branch.

## Steps

1. Fetch, then **fix the upstream commit** and write it down. Do not chase it.
2. Branch `dozer-dev-candidate-<mmdd>` from the revision Dozer pins. Check that the pin contains the fork's `dev`, and merge in whichever side lacks the other.
3. `git merge --no-commit` with `merge.conflictStyle=zdiff3` and a high `merge.renameLimit`.
4. Look past the conflict markers. When upstream moves a crate or a folder, git leaves two traps that it does not report:
   - a file the fork *added* stays at the old path, where no module declares it, so its code and its tests stop being built without an error;
   - a file upstream *split* shows as deleted on one side, with the fork's version left in the tree.
   So list the files the fork added (`git diff --diff-filter=A <base> <pin>`) and find each one's module declaration. Then check every line the fork added against the merged tree, not counting the stale files.
5. Take upstream's `Cargo.lock` and let Cargo add what the fork's dependencies need.
6. `cargo check` for the host, `wasm32-unknown-unknown`, `aarch64-linux-android` and `armv7-linux-androideabi`: each compiles code the others never see.
7. Tests with `--profile test-quick` and filters for the areas resolved. The default `test` profile takes about two hours and 40 GB of memory.
8. Give every failure a verdict by running the same suite on the unmodified upstream commit, in its own worktree **and its own target directory**: two Rune worktrees that share one run each other's code. Without a GPU, use a software Vulkan driver, and check that a watched test really ran, because a round without a driver skips or fails for that reason alone. Repeat an unstable suite several times on both trees and compare failure rates; do not retry until one passes. See "Tests that fail beside others".
9. Build Dozer on the candidate: its shell tests, desktop, web and phone builds, and the phone's speed against the pin.
10. Move the fork's `dev` to the candidate.

## Which compiler builds it

Upstream builds with Rust 1.99.1. On arm64 that compiler gets a derived `==` in `rune-media-av` wrong:
two equal values compare as different. Its own `Cargo.toml` works round it for its test builds only,
and an app's own profile is not covered. The test is `video::phases` in `rune-media-av`, built for
`aarch64-unknown-linux-gnu` and run under `qemu-aarch64`; the same test passes on x86-64.

| Rust (LLVM) | opt-level 1 | 2 | 3 | 3, release |
| --- | --- | --- | --- | --- |
| 1.97.1 (22.1.6) | pass | pass | pass | pass |
| 1.98.1 (22.1.8) | pass | pass | pass | pass |
| 1.99.0 (23.1.1) | 4 fail | pass | pass | 10 fail |
| 1.99.1 (23.1.1) | 4 fail | pass | pass | 10 fail |

So the fork also builds with Rust 1.97.1, and its app does. After a merge, check it with that compiler:
a library function stabilised later (`Option::map_or_default`) is the usual break, and Cargo before
1.99 refuses a member's `default-features = false` where the workspace entry leaves them on. The
workspace's `rust-version` stays at 1.97 here: Cargo refuses to build a crate that names a newer one.

## Which renderer draws

| Where | Order |
| --- | --- |
| Web | WebGPU, then WebGL2 on a real GPU, then the CPU. The WebGL2 renderer is a second wasm module: a browser with WebGPU never downloads it |
| Android, 32-bit | OpenGL ES, then the CPU |
| Android, 64-bit | Vulkan, then the CPU. **For now:** a phone whose Vulkan does not work draws on the CPU, with solid glass, and OpenGL ES may come later. Keep the window surface free of anything that would stop a host choosing its GPU API as it runs |
| Elsewhere | As upstream |

The WebGL2 renderer is `rune-gpu/src/webgl/`, feature `webgl`. The 32-bit order is still to do: until
then a 32-bit phone looks for Vulkan first.

While the CPU draws, spatial nodes stay off: the CPU painter moves last frame's pixels when a page
scrolls, and cannot with them. Upstream turned them on everywhere on 23 December 2026, browsers
included, and took away the variable that turned them off. They stay off for WebGL2 too until they
have been measured and looked at there.

Since 30 December 2026 upstream's CPU painter does move last frame's pixels with spatial nodes
(#13676, #13677, #13678). The rule above stands here until that has been measured on a slow phone
and in a browser; `draws_spatial_nodes` (`runtime/cx/blur_policy.rs`) is the one place to change.

## Reading the element tree

Since 23 December 2026 the nodes of `TreeState` lie in stable slots with gaps, not in tree order, and
a commit changes them in place. A fork feature that reads them goes through its helpers: `node(i)`,
`walk_nodes()` or `walk_present_nodes()` for tree order, `slot_cap()` for the length of an array
indexed by slot, `live_len()` for a count. Two slots next to each other say nothing about the tree:
find a parent's old slot, do not count back to it.

## Reading what was drawn

Code outside the renderer that reads `Runtime::instances` (an app's compositor, a test that looks for
a focus ring) must allow for spatial nodes:

- Compare `Instance::kind()`, never `params[1]`: a shape in a scroll scope carries the scope's id in
  the same number, so an equality with `KIND_RECT` silently misses it.
- Its `rect` and `clip` are the scope's own. Add `Runtime::spatial_nodes()[instance.spatial_id()]`'s
  `offset`, then cut by that node's `clip`; the node may also thin it (`opacity`) or soften its edge
  (`fade`, and the ancestor named in the second byte of `meta`).
- Layers, backdrop blurs and effect slots are never in a scope: a scope that holds one is painted the
  plain way.

## Tests that fail beside others

These read process-wide state that another test in the same run can change, or measure time on a
busy machine. The code and the tests are upstream's own. Run alone, they pass.

- `cross_runtime_scalar_measure_reuses_shared_cache_with_zero_shaping_allocs`: the measure cache's
  scope includes the shared font store's mutation epoch and the lazy fonts' epoch, so a test that
  loads a font empties the cache.
- `fast_clean_own_runs_with_sparse_spinner_and_excludes_spinner`, and others that assert
  `last_clean_span_fast`: the fast path needs the commit counter (`EPOCH` in `paint/state/scratch.rs`)
  unchanged between the commit and the paint. In an app with two windows this costs a slower scan,
  not a wrong picture.
- `give_back_false_retires_dropped_backdrop_blur_textures_without_retained_damage`: one timing sample
  decides whether a software driver works asynchronously, and the test then needs it still busy.

`fx_backed_selection_coalescing_and_dbus_encoded_maps_preserve_results` (`rune-a11y`, feature
`linux`) expects a menu's placeholder, which upstream's `NodeRef::placeholder` gives only for text
fields. It cannot pass on upstream either.

## WebGPU in a browser on Linux

Chrome on Linux needs flags for WebGPU, and some sets of them return SwiftShader, a software
adapter, without an error. Read `adapter.info` in every run and drop one whose `isFallbackAdapter`
is true. Run the browser on a private Xvfb, not headless: headless Chrome 131 and Chromium 157 may
give the real adapter, but the canvas never reaches the page, so a screenshot is white. On Xvfb both
gave the real NVIDIA adapter and a right picture with `--use-angle=gl-egl --enable-features=Vulkan
--enable-unsafe-webgpu --ignore-gpu-blocklist`. Headless with `--use-angle=vulkan` and those flags,
Chrome 131's GPU process crashes in the driver on a blank page.

## Fork behaviour with no upstream counterpart yet

- On Linux a text field that is empty and unfocused still answers the AT-SPI `Text` interface as text
  of no length, so a tool can read that it is empty and fill it (`rune-a11y/src/linux/node_text.rs`).
- A rollback keeps parked slots when the tree has grown past the word `parked_bits` ends in
  (`mask_tail_bits`). Upstream clears them there, and a debug build stops on "dead slot has non-empty
  topo".

## Open

Upstream ships its shaders compiled for each GPU API, so a fork that edits one has to compile them
again. The merge of 22 December 2026 edited the glass shaders (`backdrop_blur.wgsl`,
`backdrop_composite.wgsl` and the filtered composite).

- [x] **Metal**. Done 28 December 2026 on Xcode 26.6, for the merge of that day. After any later change to a built-in shader: on a
  Mac, run `scripts/precompile-metal-shaders.sh --builtin-only`, put the values the test prints into
  `METAL` (`crates/rune-render-fx/src/shader_archives.rs`), and rerun
  `precompiled_builtin_and_windfoil_metallibs_match_rune_wgsl` and
  `the_recorded_shaders_are_the_ones_in_the_archives`. While they are stale an Apple build has to
  enable `metal-wgsl-compiler`, and the build refuses to go on without it. **No macOS or iOS app
  ships on this fork while they are stale.**
- [ ] **DX12.** On Windows, run `scripts/precompile-dxbc-shaders.ps1`, then
  `cargo run -p rune --example regen_dxbc`, put the values into `DX12` in the same file, and rerun
  `checked_in_fx_tree_has_zero_stale_shaders_and_archives_are_fresh`. Until then a Windows build has
  to enable `wgsl-compiler`, and the build refuses to go on without it. Dozer ships no Windows app,
  so the stale copies stay until someone needs one. **No Windows app ships on this fork before this
  is done.**

Vulkan's are compiled anywhere, by `scripts/precompile-spv-shaders.sh`; run it with any shader edit.

## Merges so far

| Date | Upstream | Notes |
| --- | --- | --- |
| 28 November 2026 | `15041b21` | `rune` split into crates; upstream's own Android host |
| 12 December 2026 | `770052b78` | Many fork features became upstream's |
| 14 December 2026 | `51ec9b68f` | |
| 22 December 2026 | `c0af9d08e` | Candidate. Upstream dropped wgpu, winit, Parley and AccessKit for its own code, and with wgpu every OpenGL and WebGL2 renderer. The fork keeps its own; see "Which renderer draws" |
| 25 December 2026 | `fe9b5cfd5` | Candidate, 376 commits. The element tree in stable slots, spatial nodes on everywhere, `El::retained_layer` gone. The fork's own reads of the tree use the new helpers |
| 28 December 2026 | `e4a7f1e4c` | Candidate, 656 commits. Upstream now scrolls every viewport around a focused element, and rests focus on a modal's `autofocus` heading; the fork's own two are gone |
| 29 December 2026 | `ff968c9ec` | Candidate, 226 commits, no fork feature dropped. Upstream re-uploads an evicted image in the same frame when there is no budget; the fork's rule for an image under a budget stands beside it. Upstream may blur neighbouring glass in one batch on a phone, laid out around the fork's shared backdrop |
| 30 December 2026 | `10a7c6727` | Candidate, 69 commits, no fork feature dropped. No built-in shader changed, so the compiled copies stand |
| 31 December 2026 | `164382c54` | Candidate, 35 commits, no conflict and no fork feature dropped. Upstream's shadow shader changed, with its own compiled copies; the fork's glass copies stand beside them |
| 31 December 2026, later | `02b3b376d` | Candidate, 27 commits, no fork feature dropped. Upstream moved embedded partial redraw to `embed_frame/damage.rs`; the fork's backdrop read of the drawable moved with it. No built-in shader changed |
| 1 January 2027 | `c4c9ad0b5` | Candidate, 21 commits, no conflict and no fork feature dropped. Upstream builds Vulkan's pinned pipelines on demand; Android still builds none, by the fork's `should_build_vulkan_pinned`. Upstream's pruned `uber_vulkan.spv` stands beside the fork's glass archive |
| 1 January 2027, later | `d76f10546` | Candidate, 61 commits, no fork feature dropped. Five conflicts, all two additions in one place. Upstream's embedded Android and Apple layers keep a GPU the app brought (`App::with_gpu`); the fork's CPU layer stands aside for such an app, as `RuneView` does. No built-in shader changed |

Each merge commit's message is its ledger.
