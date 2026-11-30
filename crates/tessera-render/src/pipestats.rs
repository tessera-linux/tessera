//! `TESSERA_PIPE_STATS`: the driver's compiled-shader statistics (`VK_KHR_pipeline_executable_properties`) for chosen pipelines.
//!
//! Unset or `0` changes nothing. `all` or a comma list of hex pipeline ids (the ids the `TESSERA_GPU_BREAKDOWN` table prints in its
//! pipelines column, `c73ax1` being id `c73a`) enables the extension at device creation when the device has it, adds
//! `CAPTURE_STATISTICS_KHR` to the pipelines made from the title's definitions, and prints one stderr line per executable of each
//! selected pipeline. The renderer's own pipelines (`compose.rs`, `indirect.rs`) have no id and are not covered.

use ash::{khr, vk};
use std::sync::atomic::{AtomicBool, Ordering};

/// Which pipelines `TESSERA_PIPE_STATS` selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Nothing selected; the extension is not enabled.
    Off,
    /// Every pipeline.
    All,
    /// These pipeline ids.
    Ids(Vec<u32>),
}

/// Parses the value of `TESSERA_PIPE_STATS` (`None` when unset). An empty value and `0` mean off; a token that is not hex is an error.
pub fn parse(v: Option<&str>) -> Result<Selection, String> {
    let v = v.map_or("", str::trim);
    if v.is_empty() || v == "0" {
        return Ok(Selection::Off);
    }
    if v.eq_ignore_ascii_case("all") {
        return Ok(Selection::All);
    }
    let mut ids = Vec::new();
    for t in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        ids.push(u32::from_str_radix(t, 16).map_err(|_| format!("`{t}` is not a hex pipeline id"))?);
    }
    Ok(if ids.is_empty() { Selection::Off } else { Selection::Ids(ids) })
}

/// The selection of this process, read once from the environment. A bad value prints one line and counts as off.
pub fn selection() -> &'static Selection {
    static SEL: std::sync::OnceLock<Selection> = std::sync::OnceLock::new();
    SEL.get_or_init(|| match parse(std::env::var("TESSERA_PIPE_STATS").ok().as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("tessera-pipestats: TESSERA_PIPE_STATS ignored: {e}");
            Selection::Off
        }
    })
}

static DEVICE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Records whether the last device was made with the extension and its feature.
pub(crate) fn set_device_enabled(on: bool) {
    DEVICE_ENABLED.store(on, Ordering::Relaxed);
}

/// True when the device has the extension enabled (so `CAPTURE_STATISTICS_KHR` is valid).
pub fn device_enabled() -> bool {
    DEVICE_ENABLED.load(Ordering::Relaxed)
}

/// The pipeline creation flag to add: `CAPTURE_STATISTICS_KHR` when the device has the extension enabled, otherwise empty.
pub fn create_flags() -> vk::PipelineCreateFlags {
    if device_enabled() { vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR } else { vk::PipelineCreateFlags::empty() }
}

fn wanted(id: u32) -> bool {
    match selection() {
        Selection::Off => false,
        Selection::All => true,
        Selection::Ids(v) => v.contains(&id),
    }
}

fn text(raw: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = raw.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Prints the statistics of `pipeline` (the pipeline with id `id`) when `id` is selected and the extension loader exists.
pub fn report(ext: Option<&khr::pipeline_executable_properties::Device>, pipeline: vk::Pipeline, id: u32) {
    let Some(ext) = ext else { return };
    if !wanted(id) {
        return;
    }
    let info = vk::PipelineInfoKHR::default().pipeline(pipeline);
    // SAFETY: `pipeline` is a live pipeline made with CAPTURE_STATISTICS_KHR on the device `ext` was loaded from.
    let props = match unsafe { ext.get_pipeline_executable_properties(&info) } {
        Ok(p) => p,
        Err(e) => {
            eprintln!("tessera-pipestats: pipe={id:x} vkGetPipelineExecutablePropertiesKHR: {e}");
            return;
        }
    };
    for (i, p) in props.iter().enumerate() {
        let ei = vk::PipelineExecutableInfoKHR::default().pipeline(pipeline).executable_index(i as u32);
        // SAFETY: as above; `i` is below the executable count just returned.
        let stats = match unsafe { ext.get_pipeline_executable_statistics(&ei) } {
            Ok(s) => s,
            Err(e) => {
                eprintln!("tessera-pipestats: pipe={id:x} exec={i} vkGetPipelineExecutableStatisticsKHR: {e}");
                continue;
            }
        };
        let mut line = format!("tessera-pipestats: pipe={id:x} exec={i} stage={} subgroup={}", text(&p.name).replace(' ', "_"), p.subgroup_size);
        for s in &stats {
            // SAFETY: the union member read is the one `format` names.
            let v = unsafe {
                match s.format {
                    vk::PipelineExecutableStatisticFormatKHR::BOOL32 => (s.value.b32 != 0).to_string(),
                    vk::PipelineExecutableStatisticFormatKHR::INT64 => s.value.i64.to_string(),
                    vk::PipelineExecutableStatisticFormatKHR::UINT64 => s.value.u64.to_string(),
                    vk::PipelineExecutableStatisticFormatKHR::FLOAT64 => s.value.f64.to_string(),
                    _ => "?".to_string(),
                }
            };
            line.push_str(&format!(" {}={v}", text(&s.name).replace(' ', "_")));
        }
        eprintln!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_switch() {
        assert_eq!(parse(None), Ok(Selection::Off));
        assert_eq!(parse(Some("0")), Ok(Selection::Off));
        assert_eq!(parse(Some("")), Ok(Selection::Off));
        assert_eq!(parse(Some("all")), Ok(Selection::All));
        assert_eq!(parse(Some("ALL")), Ok(Selection::All));
        assert_eq!(parse(Some("c73a")), Ok(Selection::Ids(vec![0xc73a])));
        assert_eq!(parse(Some("c73a, C760,")), Ok(Selection::Ids(vec![0xc73a, 0xc760])));
        assert!(parse(Some("c73a,zz")).is_err());
        assert_eq!(parse(Some("1")), Ok(Selection::Ids(vec![1])));
    }
}
