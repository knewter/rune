//! A GPU pipeline cache kept on disk between runs.
//!
//! Most desktop drivers keep their own shader cache, but on Android the
//! driver leaves it to the app (wgpu's `PipelineCache` docs say as much):
//! without one, every cold start compiles every pipeline again. On the
//! Pixel 10 (PowerVR) that was about a second of the UI thread at each
//! launch, in `compiling fragment shader` slices, before the first frame.
//!
//! The app names a directory with [`set_dir`] before its first device;
//! [`adopt`] loads the cache for that adapter when a device is made (keyed
//! by `wgpu::util::pipeline_cache_key`, so another GPU or driver never reads
//! it), every pipeline Rune makes passes [`for_device`] as its `cache`, and
//! [`save`] writes what the driver compiled back, atomically. With no
//! directory, a backend without `PIPELINE_CACHE` (anything but Vulkan), or a
//! file the driver rejects (`fallback: true` starts it empty), nothing changes.
use std::path::PathBuf;
use std::sync::Mutex;

/// The device feature [`adopt`] needs; a device made without it keeps no cache.
pub const FEATURE: wgpu::Features = wgpu::Features::PIPELINE_CACHE;

struct Held {
    device: wgpu::Device,
    cache: wgpu::PipelineCache,
    file: PathBuf,
    /// Bytes on disk as of the last load or save, so an unchanged cache is not rewritten.
    saved: usize,
}

static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static HELD: Mutex<Option<Held>> = Mutex::new(None);

/// Where caches are kept. Set once, before the first device; never set, none is kept.
pub fn set_dir(dir: impl Into<PathBuf>) {
    if let Ok(mut slot) = DIR.lock() {
        *slot = Some(dir.into());
    }
}

/// A device was made on an adapter described by `info`: its cache, loaded from disk when one was
/// saved for this adapter, replaces any other device's.
// The one unsafe call: loading driver bytes back into a pipeline cache (see SAFETY below).
#[allow(unsafe_code)]
pub fn adopt(info: &wgpu::AdapterInfo, device: &wgpu::Device) {
    let Ok(mut held) = HELD.lock() else { return };
    *held = None;
    if !device.features().contains(FEATURE) {
        return;
    }
    let Some(dir) = DIR.lock().ok().and_then(|dir| dir.clone()) else {
        return;
    };
    let Some(key) = wgpu::util::pipeline_cache_key(info) else {
        return;
    };
    let file = dir.join(key);
    let data = std::fs::read(&file).ok();
    // SAFETY: the data, when there is any, is what `save` wrote from `get_data` of a cache made
    // for an adapter with this same key; `fallback` makes an empty cache of anything the driver
    // or wgpu rejects (another driver version, a damaged file) instead of failing.
    let cache = unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("rune pipeline cache"),
            data: data.as_deref(),
            fallback: true,
        })
    };
    *held = Some(Held {
        device: device.clone(),
        cache,
        file,
        saved: data.map_or(0, |data| data.len()),
    });
}

/// The cache for a pipeline made on `device`: `None` when none is kept or it is another device's.
#[must_use]
pub fn for_device(device: &wgpu::Device) -> Option<wgpu::PipelineCache> {
    let held = HELD.lock().ok()?;
    held.as_ref()
        .filter(|held| &held.device == device)
        .map(|held| held.cache.clone())
}

/// The device the cache was adopted for, for a diagnostic that asks it about
/// itself (its allocator report, say); `None` before one was made.
#[must_use]
pub fn adopted_device() -> Option<wgpu::Device> {
    HELD.lock().ok()?.as_ref().map(|held| held.device.clone())
}

/// Writes the cache to disk if it changed since it was loaded or last saved: a temporary file
/// renamed over the old one, so a reader never sees half of it. Whether it wrote.
pub fn save() -> bool {
    let Ok(mut held) = HELD.lock() else {
        return false;
    };
    let Some(held) = held.as_mut() else {
        return false;
    };
    let Some(data) = held.cache.get_data() else {
        return false;
    };
    if data.len() == held.saved {
        return false;
    }
    if let Some(dir) = held.file.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return false;
    }
    let partial = held.file.with_extension("partial");
    if std::fs::write(&partial, &data).is_err() || std::fs::rename(&partial, &held.file).is_err() {
        return false;
    }
    held.saved = data.len();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a device adopted, nothing is cached and nothing is saved.
    #[test]
    fn with_no_device_there_is_no_cache_and_nothing_to_save() {
        assert!(!save());
    }
}
