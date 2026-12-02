//! Startup presets for victory play. Individual runtime switches override the preset.
use std::collections::BTreeMap;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
};
use windows::core::Interface;

const GIB: u64 = 1 << 30;
// Compare nominal adapter tiers with bounded firmware/driver reservations.
// The actual DXGI budget and available headroom are checked independently.
const VRAM_TIER_MARGIN: u64 = 256 << 20;

#[derive(Clone, Copy, Debug)]
struct Hardware {
    ram: u64,
    free: u64,
    commit: u64,
    dedicated: u64,
    budget: u64,
    used: u64,
    physical: usize,
    logical: usize,
    fast: usize,
}

fn detect(named: Option<&str>) -> Option<Hardware> {
    let ([free, ram], [commit, _]) = crate::residency::system_memory()?;
    let topo = crate::cores::topology();
    if topo.fallback_used {
        return None;
    }
    let (adapter, _, dedicated) = victory_shader::emit::host::hardware_adapter_named(named)?;
    let adapter: IDXGIAdapter3 = adapter.cast().ok()?;
    let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: capability-only check and budget query on the actual selected adapter.
    unsafe {
        D3D12CreateDevice(
            &adapter,
            D3D_FEATURE_LEVEL_12_0,
            std::ptr::null_mut::<Option<ID3D12Device>>(),
        )
        .ok()?;
        adapter
            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
            .ok()?;
    }
    Some(Hardware {
        ram,
        free,
        commit,
        dedicated,
        budget: local.Budget,
        used: local.CurrentUsage,
        physical: topo.physical_cores,
        logical: topo.logical_cores,
        fast: topo.p_physical,
    })
}

fn choose(hw: Option<Hardware>) -> &'static str {
    let Some(h) = hw else { return "conventional" };
    if h.budget == 0
        || h.dedicated < 2 * GIB
        || h.free < 4 * GIB
        || h.commit < 6 * GIB
        || h.used >= h.budget
        || h.physical == 0
        || h.logical < h.physical
    {
        return "conventional";
    }
    if h.ram >= 30 * GIB
        && h.dedicated >= 8 * GIB - VRAM_TIER_MARGIN
        && h.budget >= 7 * GIB
        && h.budget - h.used >= 4 * GIB
        && h.fast >= 6
        && h.free >= 8 * GIB
    {
        "performance"
    } else if h.ram >= 15 * GIB
        && h.dedicated >= 6 * GIB - VRAM_TIER_MARGIN
        && h.budget >= 4 * GIB
        && h.budget - h.used >= 2 * GIB
        && h.physical >= 4
    {
        "balanced"
    } else {
        "low"
    }
}

/// Fill defaults before applying menu choices and explicit command-line overrides.
pub fn apply(request: &str, adapter: Option<&str>, settings: &mut BTreeMap<String, String>) {
    let request = request.to_ascii_lowercase();
    let selected = if request == "auto" {
        let sample = detect(adapter);
        let chosen = choose(sample);
        println!("Performance profile auto -> {chosen}, hardware in bytes: {sample:?}");
        chosen
    } else {
        request.as_str()
    };
    let switches: &[(&str, &str)] = match selected {
        "low" => &[("VICTORY_RESIDENCY", "1")],
        "balanced" => &[
            ("VICTORY_RESIDENCY", "1"),
            ("VICTORY_SCHEDULING_POLICY", "auto"),
        ],
        "performance" => &[("VICTORY_SCHEDULING_POLICY", "auto")],
        _ => &[],
    };
    if request != "conventional" {
        settings.insert("VICTORY_PROFILE_SELECTED".into(), selected.into());
    }
    for &(key, value) in switches {
        settings.insert(key.into(), value.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MID: Hardware = Hardware {
        ram: 16 * GIB,
        free: 8 * GIB,
        commit: 8 * GIB,
        dedicated: 6 * GIB,
        budget: 5 * GIB,
        used: GIB,
        physical: 8,
        logical: 12,
        fast: 4,
    };

    #[test]
    fn classify_using_available_resources_and_topology() {
        assert_eq!(choose(Some(MID)), "balanced");
        assert_eq!(choose(Some(Hardware { dedicated: 6001 << 20, ..MID })), "balanced");
        assert_eq!(choose(Some(Hardware { dedicated: 5 * GIB, ..MID })), "low");
        assert_eq!(
            choose(Some(Hardware {
                dedicated: 4 * GIB,
                ..MID
            })),
            "low"
        );
        assert_eq!(
            choose(Some(Hardware {
                budget: 3 * GIB,
                ..MID
            })),
            "low"
        );
        assert_eq!(
            choose(Some(Hardware {
                ram: 32 * GIB,
                dedicated: 12 * GIB,
                budget: 10 * GIB,
                fast: 8,
                ..MID
            })),
            "performance"
        );
        for sample in [
            None,
            Some(Hardware { free: GIB, ..MID }),
            Some(Hardware { commit: GIB, ..MID }),
            Some(Hardware {
                dedicated: 0,
                ..MID
            }),
            Some(Hardware { budget: 0, ..MID }),
        ] {
            assert_eq!(choose(sample), "conventional");
        }
    }

    #[test]
    fn explicit_presets_set_only_the_selected_policies() {
        for (profile, residency, schedule) in [
            ("CONVENTIONAL", None, None),
            ("LOW", Some("1"), None),
            ("BALANCED", Some("1"), Some("auto")),
            ("PERFORMANCE", None, Some("auto")),
        ] {
            let mut map = BTreeMap::new();
            apply(profile, None, &mut map);
            assert_eq!(map.get("VICTORY_RESIDENCY").map(String::as_str), residency);
            assert_eq!(
                map.get("VICTORY_SCHEDULING_POLICY").map(String::as_str),
                schedule
            );
            assert!(!map.contains_key("VICTORY_ADAPTIVE_MEMORY"));
        }
    }

    #[test]
    fn detection_returns_consistent_units_when_available() {
        if let Some(h) = detect(None) {
            assert!(h.ram >= h.free && h.physical > 0 && h.logical >= h.physical);
        }
    }
}
