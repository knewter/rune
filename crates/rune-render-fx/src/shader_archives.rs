//! Whether the committed Metal and DX12 shader archives still hold this crate's glass shaders. They
//! are compiled on a Mac (`scripts/precompile-metal-shaders.sh`) and on Windows
//! (`scripts/precompile-dxbc-shaders.ps1`), so a shader edited elsewhere leaves them behind. With
//! the runtime WGSL compiler a build then compiles the shader when it is first used; without it,
//! glass has no shader to draw with and fails only once somebody looks at it. So such a build is
//! refused here instead. Vulkan's archive is compiled anywhere, and its own test keeps it current.

use crate::uber_wgsl::fnv1a_64_lf;

/// `backdrop_blur.wgsl` and `backdrop_composite.wgsl` as the committed Metal archives were compiled
/// from. Whoever regenerates them writes the new values, which
/// `the_recorded_shaders_are_the_ones_in_the_archives` prints.
#[cfg(any(test, target_vendor = "apple"))]
const METAL: [u64; 2] = [0xa00c_3c21_b842_c82f, 0xf454_5040_7518_2106];

/// The same, for the DX12 archive.
#[cfg(any(test, target_os = "windows"))]
const DX12: [u64; 2] = [0xa00c_3c21_b842_c82f, 0xf454_5040_7518_2106];

/// The same two files as they are now.
const CURRENT: [u64; 2] = [
    fnv1a_64_lf(include_bytes!("shaders/backdrop_blur.wgsl")),
    fnv1a_64_lf(include_bytes!("shaders/backdrop_composite.wgsl")),
];

const fn stale(archived: [u64; 2]) -> bool {
    CURRENT[0] != archived[0] || CURRENT[1] != archived[1]
}

#[cfg(all(target_vendor = "apple", not(feature = "metal-wgsl-compiler"), not(test)))]
const _: () = assert!(
    !stale(METAL),
    "the committed Metal archives do not hold Rune's current glass shaders: enable Rune's \
     `metal-backend` and `metal-wgsl-compiler` features for this Apple build, or run \
     `scripts/precompile-metal-shaders.sh --builtin-only` on a Mac"
);

#[cfg(all(target_os = "windows", not(feature = "wgsl-compiler"), not(test)))]
const _: () = assert!(
    !stale(DX12),
    "the committed DX12 archive does not hold Rune's current glass shaders: enable Rune's \
     `wgsl-compiler` feature for this Windows build, or run \
     `scripts/precompile-dxbc-shaders.ps1` on Windows"
);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::precompiled_check::blake3_hex;

    /// The refusals above are only as good as the values recorded here: each must say stale exactly
    /// while its table lacks one of the glass shaders, the filtered composite among them.
    #[test]
    fn the_recorded_shaders_are_the_ones_in_the_archives() {
        let lf = |s: &str| s.replace("\r\n", "\n");
        let clip = lf(include_str!("../../rune-render-core/src/shaders/clip.wgsl"));
        let sources = [
            lf(include_str!("shaders/backdrop_blur.wgsl")),
            format!("{clip}\n{}", lf(include_str!("shaders/backdrop_composite.wgsl"))),
            format!("{clip}\n{}", lf(crate::backdrop_blur::filter::FILTER_COMPOSITE_WGSL)),
        ];
        for (api, archived, table) in [
            ("METAL", METAL, include_str!("../../rune-gpu/src/metal/effects_table.rs")),
            ("DX12", DX12, include_str!("../../rune-gpu/src/builtin_dxbc/table.rs")),
        ] {
            let missing = sources
                .iter()
                .any(|wgsl| !table.contains(&blake3_hex(wgsl.as_bytes())[..32]));
            assert_eq!(
                stale(archived),
                missing,
                "{api} should be {CURRENT:#018x?} once its archive has been regenerated"
            );
        }
    }
}
