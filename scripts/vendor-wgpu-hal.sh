#!/usr/bin/env bash
# Makes vendor/wgpu-hal again: the crate as published on crates.io at <version>, with
# vendor/wgpu-hal.patch applied. Rune uses it for WebGL2 only (`rune-gpu`'s `webgl` feature), and
# the patch touches only `src/gles`:
#   - programs linked beside the main thread through `KHR_parallel_shader_compile`, on request
#     (`Device::{supports_parallel_shader_compile, set_defer_program_links, pending_deferred_links,
#     poll_deferred_links}`), and compile status asked for only when a link fails;
#   - a transparent canvas (`{ alpha: true, premultipliedAlpha: true }`);
#   - the canvas's frame offered for sampling as well as drawing, so a backdrop blur reads it in
#     place;
#   - software drivers told from hardware ones, and `glFinish` after each submit on them.
# Run it when `wgpu` is bumped, then build. A patch that no longer applies fails here, and the
# change goes back in by hand. The crate's own licences stay in its directory.
# Usage: scripts/vendor-wgpu-hal.sh <version>     e.g. scripts/vendor-wgpu-hal.sh 30.0.1
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
version="${1:?usage: scripts/vendor-wgpu-hal.sh <version>}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "https://static.crates.io/crates/wgpu-hal/wgpu-hal-$version.crate" -o "$tmp/crate.tar.gz"
tar -xzf "$tmp/crate.tar.gz" -C "$tmp"
rm -rf vendor/wgpu-hal
mv "$tmp/wgpu-hal-$version" vendor/wgpu-hal
git apply --directory=vendor/wgpu-hal vendor/wgpu-hal.patch
echo "vendor/wgpu-hal: wgpu-hal $version + vendor/wgpu-hal.patch"
