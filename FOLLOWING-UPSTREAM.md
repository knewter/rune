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
8. Record any failure that also happens on the pin before the merge as such, by running it there.
9. Build Dozer on the candidate: its shell tests, desktop, web and phone builds, and the phone's speed against the pin.
10. Move the fork's `dev` to the candidate.

## Which renderer draws

| Where | Order |
| --- | --- |
| Web | WebGPU, then WebGL2 on a real GPU, then the CPU. The WebGL2 renderer is a second wasm module: a browser with WebGPU never downloads it |
| Android, 32-bit | OpenGL ES, then the CPU |
| Android, 64-bit | Vulkan, then the CPU. **For now:** a phone whose Vulkan does not work draws on the CPU, with solid glass, and OpenGL ES may come later. Keep the window surface free of anything that would stop a host choosing its GPU API as it runs |
| Elsewhere | As upstream |

While the CPU draws, spatial nodes stay off, as they are on the web: the CPU painter moves last
frame's pixels when a page scrolls, and cannot with them.

## Open

Upstream ships its shaders compiled for each GPU API, so a fork that edits one has to compile them
again. The merge of 22 December 2026 edited the glass shaders (`backdrop_blur.wgsl`,
`backdrop_composite.wgsl` and the filtered composite).

- [ ] **Metal.** On a Mac, run `scripts/precompile-metal-shaders.sh --builtin-only`, put the values
  the test prints into `METAL` (`crates/rune-render-fx/src/shader_archives.rs`), and rerun
  `precompiled_builtin_and_windfoil_metallibs_match_rune_wgsl` and
  `the_recorded_shaders_are_the_ones_in_the_archives`. Until then an Apple build has to
  enable `metal-wgsl-compiler`, and the build refuses to go on without it. **No macOS or iOS app
  ships on this fork before this is done.**
- [ ] **DX12.** On Windows, run `scripts/precompile-dxbc-shaders.ps1`, then
  `cargo run -p rune --example regen_dxbc`, put the values into `DX12` in the same file, and rerun
  `checked_in_fx_tree_has_zero_stale_shaders_and_archives_are_fresh`. Until then a Windows build has
  to enable `wgsl-compiler`, and the build refuses to go on without it. **No Windows app ships on
  this fork before this is done.**

Vulkan's are compiled anywhere, by `scripts/precompile-spv-shaders.sh`; run it with any shader edit.

## Merges so far

| Date | Upstream | Notes |
| --- | --- | --- |
| 28 November 2026 | `15041b21` | `rune` split into crates; upstream's own Android host |
| 12 December 2026 | `770052b78` | Many fork features became upstream's |
| 14 December 2026 | `51ec9b68f` | |
| 22 December 2026 | `c0af9d08e` | Candidate. Upstream dropped wgpu, winit, Parley and AccessKit for its own code, and with wgpu every OpenGL and WebGL2 renderer. The fork keeps its own; see "Which renderer draws" |

Each merge commit's message is its ledger.
