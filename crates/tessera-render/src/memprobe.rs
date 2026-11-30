//! Counters that attribute memory growth in a live run, printed on the `tessera-mem:` line. They change no behaviour.
//!
//! - Process video and system memory from the kernel's per-client DRM statistics (`/proc/self/fdinfo`), which separates what this
//!   process holds from what the whole card holds (`mem_info_vram_used` counts every process on the card).
//! - Host buffers (`RenderDevice::host_buffer`) alive and made, bytes alive.
//! - Command buffers allocated for recordings (`lists::translate_recording`); the engine's own two or three per submission are
//!   counted from the submission number by the caller.
//! - Pipelines made and destroyed, and the shader modules the build memo keeps (count and SPIR-V bytes).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static HOST_BUFS_MADE: AtomicU64 = AtomicU64::new(0);
static HOST_BUFS_FREED: AtomicU64 = AtomicU64::new(0);
static HOST_BUF_BYTES_MADE: AtomicU64 = AtomicU64::new(0);
static HOST_BUF_BYTES_FREED: AtomicU64 = AtomicU64::new(0);
static RECORDING_CBS: AtomicU64 = AtomicU64::new(0);
static PIPES_MADE: AtomicU64 = AtomicU64::new(0);
static PIPES_DESTROYED: AtomicU64 = AtomicU64::new(0);
static SHADERS_KEPT: AtomicU64 = AtomicU64::new(0);
static SPIRV_KEPT_BYTES: AtomicU64 = AtomicU64::new(0);

/// A host buffer of `bytes` was made.
pub fn host_buf_made(bytes: u64) {
    HOST_BUFS_MADE.fetch_add(1, Relaxed);
    HOST_BUF_BYTES_MADE.fetch_add(bytes, Relaxed);
}

/// A host buffer of `bytes` was freed.
pub fn host_buf_freed(bytes: u64) {
    HOST_BUFS_FREED.fetch_add(1, Relaxed);
    HOST_BUF_BYTES_FREED.fetch_add(bytes, Relaxed);
}

/// One command buffer was allocated for a recording.
pub fn recording_cb_made() {
    RECORDING_CBS.fetch_add(1, Relaxed);
}

static CBS_FREED: AtomicU64 = AtomicU64::new(0);

/// Command buffers of a finished submission were returned to their pool.
pub fn cbs_freed(n: u64) {
    CBS_FREED.fetch_add(n, Relaxed);
}

/// Command buffers returned to their pool since the start.
pub fn cbs_freed_total() -> u64 {
    CBS_FREED.load(Relaxed)
}

/// A Vulkan pipeline was made.
pub fn pipeline_made() {
    PIPES_MADE.fetch_add(1, Relaxed);
}

/// A Vulkan pipeline was destroyed.
pub fn pipeline_destroyed() {
    PIPES_DESTROYED.fetch_add(1, Relaxed);
}

/// The build memo now keeps one more translated shader whose SPIR-V is `spirv_bytes` long.
pub fn shader_kept(spirv_bytes: u64) {
    SHADERS_KEPT.fetch_add(1, Relaxed);
    SPIRV_KEPT_BYTES.fetch_add(spirv_bytes, Relaxed);
}

/// A snapshot of the counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Host buffers alive, and their bytes.
    pub host_bufs: (u64, u64),
    /// Host buffers made since the start, and their bytes.
    pub host_bufs_made: (u64, u64),
    /// Command buffers allocated for recordings.
    pub recording_cbs: u64,
    /// Pipelines alive.
    pub pipelines_live: u64,
    /// Pipelines made since the start.
    pub pipelines_made: u64,
    /// Shaders the memo keeps and the SPIR-V bytes they hold.
    pub shaders_kept: (u64, u64),
}

/// Reads the counters.
pub fn snapshot() -> Snapshot {
    let (made, freed) = (HOST_BUFS_MADE.load(Relaxed), HOST_BUFS_FREED.load(Relaxed));
    let (bm, bf) = (HOST_BUF_BYTES_MADE.load(Relaxed), HOST_BUF_BYTES_FREED.load(Relaxed));
    let (pm, pd) = (PIPES_MADE.load(Relaxed), PIPES_DESTROYED.load(Relaxed));
    Snapshot {
        host_bufs: (made.saturating_sub(freed), bm.saturating_sub(bf)),
        host_bufs_made: (made, bm),
        recording_cbs: RECORDING_CBS.load(Relaxed),
        pipelines_live: pm.saturating_sub(pd),
        pipelines_made: pm,
        shaders_kept: (SHADERS_KEPT.load(Relaxed), SPIRV_KEPT_BYTES.load(Relaxed)),
    }
}

/// What one open DRM file says about its client: (client id, video memory KiB, system memory KiB).
pub fn parse_fdinfo(text: &str) -> Option<(u64, u64, u64)> {
    let (mut client, mut vram, mut gtt, mut amd) = (None, 0u64, 0u64, false);
    let kib = |v: &str| v.split_whitespace().next().and_then(|n| n.parse::<u64>().ok());
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        match k.trim() {
            "drm-driver" => amd = v.trim() == "amdgpu",
            "drm-client-id" => client = v.trim().parse::<u64>().ok(),
            "drm-memory-vram" => vram = kib(v)?,
            "drm-memory-gtt" => gtt = kib(v)?,
            _ => {}
        }
    }
    (amd).then_some((client?, vram, gtt))
}

/// This process's video and system memory in MiB, from the amdgpu clients among its open files (each client once), or
/// `None` when it has none or the kernel does not report them.
pub fn process_gpu_mib() -> Option<(u64, u64)> {
    let mut seen = std::collections::BTreeMap::new();
    for e in std::fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        if let Some((id, v, g)) = parse_fdinfo(&text) {
            seen.insert(id, (v, g));
        }
    }
    if seen.is_empty() {
        return None;
    }
    let (v, g) = seen.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    Some((v >> 10, g >> 10))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fdinfo_of_an_amdgpu_client_is_read() {
        let t = "pos:\t0\nflags:\t02\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-memory-vram:\t2048 KiB\ndrm-memory-gtt:\t 1024 KiB\ndrm-memory-cpu:\t0 KiB\n";
        assert_eq!(parse_fdinfo(t), Some((42, 2048, 1024)));
    }

    #[test]
    fn fdinfo_of_another_driver_or_without_a_client_is_ignored() {
        assert_eq!(parse_fdinfo("drm-driver:\ti915\ndrm-client-id:\t1\ndrm-memory-vram:\t1 KiB\n"), None);
        assert_eq!(parse_fdinfo("drm-driver:\tamdgpu\ndrm-memory-vram:\t1 KiB\n"), None);
        assert_eq!(parse_fdinfo("pos:\t0\n"), None);
    }

    #[test]
    fn counters_track_alive_and_made() {
        let a = snapshot();
        host_buf_made(100);
        host_buf_made(50);
        host_buf_freed(100);
        pipeline_made();
        let b = snapshot();
        // Other tests may touch the same statics: compare differences only.
        assert!(b.host_bufs_made.0 >= a.host_bufs_made.0 + 2);
        assert!(b.pipelines_made > a.pipelines_made);
    }
}
