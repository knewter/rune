//! The GPU pipeline cache an app keeps on disk between runs, under the names an embedding shell
//! already calls (`rune::pipeline_cache`).
//!
//! Rune keeps the cache itself now: every Vulkan device it makes on Android and Linux asks for
//! `PIPELINE_CACHE`, loads `vk-*.bin` from the cache directory and flushes what the driver
//! compiled after presents and at rest (`rune_render_core::pipelines::vulkan_cache`). These functions
//! are thin names over that cache: [`set_dir`] names the Android directory, [`for_device`] is
//! the `cache` a shell's own pipelines pass, [`save`] flushes the device's cache now, and
//! [`adopted_device`] hands out the device Rune last made, for a diagnostic.
use std::path::PathBuf;

/// The device feature a persistent cache needs; a device made without it keeps none.
pub const FEATURE: rune_gpu::Features = rune_gpu::Features::PIPELINE_CACHE;

/// The device Rune last made (`Gpu::device_on`). Web devices are not `Send`; none is kept there.
#[cfg(not(target_arch = "wasm32"))]
static ADOPTED: std::sync::Mutex<Option<rune_gpu::Device>> = std::sync::Mutex::new(None);

/// Where caches are kept on Android (the app's cache directory, or a folder in it). Set once,
/// before the first device; the first directory named wins. Linux desktop keeps its cache under
/// `$XDG_CACHE_HOME/rune/pipeline-cache` and other platforms keep none, so there it does nothing.
pub fn set_dir(dir: impl Into<PathBuf>) {
    let dir = dir.into();
    #[cfg(target_os = "android")]
    rune_render_core::set_android_vulkan_cache_dir(dir);
    #[cfg(not(target_os = "android"))]
    let _ = dir;
}

/// Records `device` as the one Rune made last, replacing any other.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn adopt(device: &rune_gpu::Device) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(mut slot) = ADOPTED.lock() {
        *slot = Some(device.clone());
    }
    #[cfg(target_arch = "wasm32")]
    let _ = device;
}

/// The cache for a pipeline made on `device`: `None` when the device keeps none.
#[must_use]
pub fn for_device(device: &rune_gpu::Device) -> Option<rune_gpu::PipelineCache> {
    rune_render_core::wgpu_pipeline_cache(device)
}

/// The device Rune made last, for a diagnostic that asks it about itself (its allocator report,
/// say); `None` before one was made.
#[must_use]
pub fn adopted_device() -> Option<rune_gpu::Device> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ADOPTED.lock().ok()?.clone()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// Marks the last device's cache as holding new pipelines and flushes it to disk off this
/// thread (a temporary file renamed over the old one). Whether there was a cache to flush.
pub fn save() -> bool {
    let Some(device) = adopted_device() else {
        return false;
    };
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        if !device.features().contains(FEATURE) {
            return false;
        }
        rune_render_core::note_pipeline_compiled(&device);
        rune_render_core::flush_pipeline_cache_async(&device);
        true
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let _ = device;
        false
    }
}

#[cfg(test)]
mod tests {
    /// With no device made, nothing is cached and nothing is saved.
    #[test]
    fn with_no_device_there_is_nothing_to_save() {
        if super::adopted_device().is_none() {
            assert!(!super::save());
        }
    }
}
