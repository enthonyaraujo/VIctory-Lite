//! CPU topology detection, scheduling policies, and thread placement across
//! hybrid (Intel P+E), conventional uniform, and multi-LLC (e.g., AMD dual-CCD)
//! processors.
//!
//! `cpu_sets` and `keep_on_fast_cores` originated from fxceless/victory-fork
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// One logical processor record as reported by `GetSystemCpuSetInformation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuSetRecord {
    pub(crate) id: u32,
    pub(crate) group: u16,
    pub(crate) logical_index: u8,
    pub(crate) core_index: u8,
    pub(crate) llc_index: u8,
    pub(crate) efficiency_class: u8,
}

/// Detected host CPU topology, cached once at startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Topology {
    pub(crate) logical_cores: usize,
    pub(crate) physical_cores: usize,
    pub(crate) p_logical: usize,
    pub(crate) p_physical: usize,
    pub(crate) e_logical: usize,
    pub(crate) e_physical: usize,
    pub(crate) llc_groups: usize,
    pub(crate) is_hybrid: bool,
    pub(crate) smt_enabled: bool,
    pub(crate) fallback_used: bool,
    /// Group-0 CPU set IDs of the highest efficiency class (non-empty only on hybrid CPUs).
    pub(crate) fast_sets: Vec<u32>,
    /// Group-0 CPU set IDs of lower efficiency classes (non-empty only on hybrid CPUs).
    pub(crate) efficiency_sets: Vec<u32>,
    /// Group-0 CPU set IDs of the largest LLC domain (non-empty only on multi-LLC non-hybrid CPUs).
    pub(crate) primary_llc_sets: Vec<u32>,
}

impl Topology {
    /// Parses OS CPU-set records into a portable topology summary.
    /// Falls back safely to [`Self::fallback`] when `records` is empty.
    pub(crate) fn from_records(records: &[CpuSetRecord]) -> Self {
        if records.is_empty() {
            let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
            return Self::fallback(logical);
        }

        let logical_cores = records.len();
        let mut all_phys = BTreeSet::new();
        let mut all_llcs = BTreeSet::new();
        let mut best_eff = 0u8;
        let mut worst_eff = u8::MAX;
        for r in records {
            all_phys.insert((r.group, r.core_index));
            all_llcs.insert((r.group, r.llc_index));
            best_eff = best_eff.max(r.efficiency_class);
            worst_eff = worst_eff.min(r.efficiency_class);
        }

        let physical_cores = all_phys.len().max(1);
        let llc_groups = all_llcs.len().max(1);
        let is_hybrid = best_eff > worst_eff;
        let smt_enabled = logical_cores > physical_cores;

        let (p_logical, p_physical, e_logical, e_physical, fast_sets, efficiency_sets) = if is_hybrid {
            let mut p_phys = BTreeSet::new();
            let mut e_phys = BTreeSet::new();
            let mut p_log = 0usize;
            let mut e_log = 0usize;
            let mut fast = Vec::new();
            let mut eff = Vec::new();
            for r in records {
                if r.efficiency_class == best_eff {
                    p_log += 1;
                    p_phys.insert((r.group, r.core_index));
                    if r.group == 0 {
                        fast.push(r.id);
                    }
                } else {
                    e_log += 1;
                    e_phys.insert((r.group, r.core_index));
                    if r.group == 0 {
                        eff.push(r.id);
                    }
                }
            }
            (p_log, p_phys.len(), e_log, e_phys.len(), fast, eff)
        } else {
            (logical_cores, physical_cores, 0, 0, Vec::new(), Vec::new())
        };

        // On multi-LLC non-hybrid CPUs (e.g. dual-CCD AMD Ryzen), identify the
        // primary group-0 LLC so opt-in `balanced`/`auto` policies can keep
        // tightly-coupled submission threads inside one L3 domain.
        let primary_llc_sets = if !is_hybrid && llc_groups > 1 {
            let mut by_llc: std::collections::BTreeMap<u8, Vec<u32>> = std::collections::BTreeMap::new();
            for r in records {
                if r.group == 0 {
                    by_llc.entry(r.llc_index).or_default().push(r.id);
                }
            }
            by_llc
                .into_values()
                .max_by_key(|v| v.len())
                .filter(|v| v.len() < records.iter().filter(|r| r.group == 0).count())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        Self {
            logical_cores,
            physical_cores,
            p_logical,
            p_physical,
            e_logical,
            e_physical,
            llc_groups,
            is_hybrid,
            smt_enabled,
            fallback_used: false,
            fast_sets,
            efficiency_sets,
            primary_llc_sets,
        }
    }

    /// Safe uniform fallback when OS topology queries are unavailable or empty.
    pub(crate) fn fallback(logical: usize) -> Self {
        let logical = logical.max(1);
        let physical = if logical >= 4 { logical / 2 } else { logical };
        Self {
            logical_cores: logical,
            physical_cores: physical,
            p_logical: logical,
            p_physical: physical,
            e_logical: 0,
            e_physical: 0,
            llc_groups: 1,
            is_hybrid: false,
            smt_enabled: logical > physical,
            fallback_used: true,
            fast_sets: Vec::new(),
            efficiency_sets: Vec::new(),
            primary_llc_sets: Vec::new(),
        }
    }

    pub(crate) fn kind_label(&self) -> &'static str {
        if self.fallback_used {
            "fallback"
        } else if self.is_hybrid {
            "hybrid"
        } else if self.llc_groups > 1 {
            "multi-llc"
        } else {
            "uniform"
        }
    }
}

/// Opt-in, reversible scheduling policy (`VICTORY_SCHEDULING_POLICY`):
/// - `conventional` (default): preserves existing behavior (fast-core hint on
///   hybrid for stages <= `VICTORY_FAST_CORES`, unpinned on conventional CPUs,
///   conventional worker pool sizes unless overridden via pool env vars).
/// - `balanced` (opt-in): steers latency-critical stages to P-cores (hybrid)
///   or primary LLC (multi-LLC uniform), and steers background pools to E-cores
///   on hybrid CPUs.
/// - `auto` (opt-in): `balanced` placement plus topology-aware worker sizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SchedulingPolicy {
    Conventional,
    Balanced,
    Auto,
}

impl SchedulingPolicy {
    pub(crate) fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("balanced") => Self::Balanced,
            Some("auto") => Self::Auto,
            _ => Self::Conventional,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Conventional => "conventional",
            Self::Balanced => "balanced",
            Self::Auto => "auto",
        }
    }
}

/// Worker pool categories for topology-aware sizing (`VICTORY_SCHEDULING_POLICY=auto`
/// or `VICTORY_THIN_THREADS=auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolKind {
    Thin,
    Wide,
    Land,
    Under,
    Records,
    Views,
    Pipelines,
}

/// Computes a conservative, non-oversubscribing worker count for `pool` given
/// host CPU `topo`, scaling smoothly across Intel hybrid (P+E), Intel/AMD
/// uniform CPUs, SMT/non-SMT, and high-core-count CPUs.
pub(crate) fn recommended_workers(pool: PoolKind, topo: &Topology) -> usize {
    let phys = topo.physical_cores.max(1);
    let log = topo.logical_cores.max(1);
    let p_phys = topo.p_physical.max(1);
    let e_phys = topo.e_physical;

    match pool {
        // Command-list translators run concurrently with title workers and submit/relay.
        // Sizing to P-core count (or half physical cores on large CPUs, capped 2..=8)
        // prevents 8+ workers from thrashing locks and preempting victory-submit.
        PoolKind::Thin => {
            if topo.is_hybrid {
                p_phys.clamp(2, 6)
            } else {
                (phys / 2).max(2).min(8)
            }
        }
        // Submission-time refresh workers share the critical path with victory-submit.
        PoolKind::Wide => {
            if topo.is_hybrid {
                p_phys.clamp(2, 6)
            } else {
                (log * 3 / 8).clamp(2, 8)
            }
        }
        // Landing workers run alongside victory-relay (total includes caller).
        PoolKind::Land => {
            if topo.is_hybrid {
                p_phys.min(4).clamp(2, 4)
            } else {
                (log / 4).clamp(2, 4)
            }
        }
        // Under-writes and descriptor-record pools (total includes caller).
        PoolKind::Under | PoolKind::Records => {
            if topo.is_hybrid {
                p_phys.clamp(2, 6)
            } else {
                (phys / 2).clamp(2, 6)
            }
        }
        // Descriptor-view pass helpers (total includes caller).
        PoolKind::Views => (phys / 3).clamp(2, 4),
        // Background shader compilation: fit inside E-cores on hybrid, or half physical cores.
        PoolKind::Pipelines => {
            if topo.is_hybrid && e_phys >= 2 {
                e_phys.clamp(2, 6)
            } else {
                (phys / 2).clamp(2, 8)
            }
        }
    }
}

/// Active scheduling policy, cached once from `VICTORY_SCHEDULING_POLICY`.
pub(crate) fn scheduling_policy() -> SchedulingPolicy {
    static POLICY: OnceLock<SchedulingPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let raw = std::env::var("VICTORY_SCHEDULING_POLICY").ok();
        let policy = SchedulingPolicy::parse(raw.as_deref());
        let topo = topology();
        tracing::info!(
            policy = policy.as_str(),
            kind = topo.kind_label(),
            physical = topo.physical_cores,
            logical = topo.logical_cores,
            p_physical = topo.p_physical,
            p_logical = topo.p_logical,
            e_physical = topo.e_physical,
            e_logical = topo.e_logical,
            llc_groups = topo.llc_groups,
            smt = topo.smt_enabled,
            "CPU topology and scheduling policy (VICTORY_SCHEDULING_POLICY=conventional|balanced|auto)"
        );
        policy
    })
}

/// Whether opt-in topology-aware worker sizing is enabled globally.
pub(crate) fn auto_sizing_enabled() -> bool {
    scheduling_policy() == SchedulingPolicy::Auto
}

/// Queries the OS for all CPU-set records across processor groups.
fn query_cpu_set_records() -> Vec<CpuSetRecord> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: size query, then read into an aligned buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    if bytes == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: `buffer` holds at least `bytes` bytes, 8-byte aligned for `SYSTEM_CPU_SET_INFORMATION`.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut records = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: record inside the buffer; each specifies its own `Size`.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: CpuSet is the only union variant defined for `SYSTEM_CPU_SET_INFORMATION`.
        let set = unsafe { &info.Anonymous.CpuSet };
        records.push(CpuSetRecord {
            id: set.Id,
            group: set.Group,
            logical_index: set.LogicalProcessorIndex,
            core_index: set.CoreIndex,
            llc_index: set.LastLevelCacheIndex,
            efficiency_class: set.EfficiencyClass,
        });
        at += info.Size as usize;
    }
    records
}

/// Returns the cached host CPU topology.
pub(crate) fn topology() -> &'static Topology {
    static TOPO: OnceLock<Topology> = OnceLock::new();
    TOPO.get_or_init(|| Topology::from_records(&query_cpu_set_records()))
}

/// The system's processor sets of group 0: each one's id and its efficiency
/// class (higher is faster). Kept for backwards-compatibility and tests.
#[cfg(test)]
fn cpu_sets() -> Vec<(u32, u8)> {
    query_cpu_set_records()
        .into_iter()
        .filter(|r| r.group == 0)
        .map(|r| (r.id, r.efficiency_class))
        .collect()
}

/// The sets of the fastest class, if there are slower ones too.
#[cfg(test)]
fn fast_of(sets: &[(u32, u8)]) -> Vec<u32> {
    let best = sets.iter().map(|c| c.1).max().unwrap_or(0);
    let fast: Vec<u32> = sets.iter().filter(|c| c.1 == best).map(|c| c.0).collect();
    if fast.len() == sets.len() { Vec::new() } else { fast }
}

/// `VICTORY_FAST_CORES`: 0: no thread asks; 1: the threads a frame waits for
/// one by one; 2 (the default): the threads they share their work with too;
/// 3: those that work beside the rest as well (lists translated, descriptors
/// made): more threads by then than the fast cores run at a time, while the
/// slow ones stood idle.
fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| std::env::var("VICTORY_FAST_CORES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// Asks the system to run the calling thread, which a frame waits for, on
/// the fast cores only, where the processor has two kinds.
pub(crate) fn keep_on_fast_cores(what: &str) {
    ask(what, 1);
}

/// [`keep_on_fast_cores`] for one of the threads a submission's preparing or
/// a landing shares its work with.
pub(crate) fn keep_helper_on_fast_cores(what: &str) {
    ask(what, 2);
}

/// [`keep_on_fast_cores`] for one of many threads whose work is ahead of what
/// a frame waits for.
pub(crate) fn keep_many_on_fast_cores(what: &str) {
    ask(what, 3);
}

/// Opt-in (`VICTORY_SCHEDULING_POLICY=balanced|auto`) placement hint for low-priority
/// background threads (e.g. buffer pre-allocation, shader compilation) onto efficiency
/// cores when the CPU is hybrid, keeping performance cores free for submission/relay.
/// Strictly a no-op under `conventional` or on uniform CPUs.
pub(crate) fn keep_background_on_efficiency_cores(what: &str) {
    if scheduling_policy() == SchedulingPolicy::Conventional || stage() == 0 {
        return;
    }
    let topo = topology();
    if !topo.is_hybrid || topo.efficiency_sets.is_empty() {
        return;
    }
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    // SAFETY: our own thread and OS-provided CPU set IDs.
    let ok = unsafe {
        SetThreadSelectedCpuSets(
            GetCurrentThread(),
            topo.efficiency_sets.as_ptr(),
            topo.efficiency_sets.len() as u32,
        )
    };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "background thread could not prefer efficiency cores");
    } else {
        tracing::info!(
            what,
            efficiency = topo.efficiency_sets.len(),
            of = topo.logical_cores,
            "background thread prefers efficiency cores (VICTORY_SCHEDULING_POLICY)"
        );
    }
}

/// The priority our own threads that a frame waits for, and those they share
/// their work with, run at (`VICTORY_HELPER_PRIORITY=<n>`, a thread priority
/// from -2 to 2; not given: as made, normal, the submitting thread above
/// normal).
fn helper_priority() -> Option<i32> {
    static PRIORITY: OnceLock<Option<i32>> = OnceLock::new();
    *PRIORITY.get_or_init(|| {
        std::env::var("VICTORY_HELPER_PRIORITY").ok().and_then(|v| v.trim().parse::<i32>().ok()).map(|p| p.clamp(-2, 2))
    })
}

fn ask(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, SetThreadSelectedCpuSets};
    // Stage 05 fix: only apply `VICTORY_HELPER_PRIORITY` to stage 1-2 latency-critical
    // threads (`from <= 2`). Stage 3 background translators (`victory-list-*`, etc.) must
    // stay at normal priority so they do not preempt `victory-submit`, `victory-relay`,
    // `victory-wide`, or `victory-land`.
    if from <= 2
        && let Some(priority) = helper_priority()
    {
        // SAFETY: this thread's own priority.
        let set = unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0;
        tracing::debug!(what, priority, set, "the thread's priority (VICTORY_HELPER_PRIORITY)");
    }
    if stage() < from {
        return;
    }
    let topo = topology();
    let policy = scheduling_policy();
    let target_sets: &[u32] = if !topo.fast_sets.is_empty() {
        &topo.fast_sets
    } else if policy != SchedulingPolicy::Conventional && from <= 2 && !topo.primary_llc_sets.is_empty() {
        &topo.primary_llc_sets
    } else {
        &[]
    };
    if target_sets.is_empty() {
        return;
    }
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), target_sets.as_ptr(), target_sets.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "the thread could not be kept on the preferred cores");
    } else {
        tracing::info!(
            what,
            selected = target_sets.len(),
            of = topo.logical_cores,
            kind = topo.kind_label(),
            policy = policy.as_str(),
            "the thread prefers the selected cores (VICTORY_FAST_CORES=0: not)"
        );
    }
}

/// Whether the threads the submitting thread waits for run at its priority
/// (`VICTORY_HELPER_PRIORITY`, on unless `0`; `VICTORY_AB` can flip it while
/// the title runs): above normal, ahead of the title's threads and of the
/// threads that translate lists.
fn helpers_raised() -> bool {
    crate::toggled!("VICTORY_HELPER_PRIORITY")
}

/// A helper's priority ([`helpers_raised`]). [`Self::keep`] is called before
/// each piece of work; it asks the system only when the switch has changed.
pub(crate) struct Priority {
    applied: Option<bool>,
}

impl Priority {
    pub(crate) fn new() -> Self {
        let mut priority = Self { applied: None };
        priority.keep();
        priority
    }

    pub(crate) fn keep(&mut self) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
        };
        let on = helpers_raised();
        if self.applied == Some(on) {
            return;
        }
        let priority = if on { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
        // SAFETY: our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
        self.applied = Some(on);
    }
}

/// Zero-syscall CPU migration counters by thread group:
/// `[0]` `victory-submit`, `[1]` `victory-relay`, `[2]` `victory-list-*`.
static MIGRATIONS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) const MIGRATE_SUBMIT: usize = 0;
pub(crate) const MIGRATE_RELAY: usize = 1;
pub(crate) const MIGRATE_THIN: usize = 2;

/// Tracks logical processor transitions on a hot thread using the fast
/// user-mode `GetCurrentProcessorNumber` read (~1-2 ns, no syscall).
pub(crate) struct MigrationTracker {
    bucket: usize,
    last_cpu: u32,
}

impl MigrationTracker {
    pub(crate) const fn new(bucket: usize) -> Self {
        Self { bucket, last_cpu: u32::MAX }
    }

    #[inline]
    pub(crate) fn sample(&mut self) {
        // SAFETY: reads the calling thread's current logical processor number.
        let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() };
        if self.last_cpu != u32::MAX && self.last_cpu != cpu {
            MIGRATIONS[self.bucket].fetch_add(1, Ordering::Relaxed);
        }
        self.last_cpu = cpu;
    }
}

/// Returns and resets `[submit, relay, thin]` CPU migration counts since the last call.
pub(crate) fn take_migrations() -> [u64; 3] {
    [
        MIGRATIONS[0].swap(0, Ordering::Relaxed),
        MIGRATIONS[1].swap(0, Ordering::Relaxed),
        MIGRATIONS[2].swap(0, Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: u32, core: u8, llc: u8, eff: u8) -> CpuSetRecord {
        CpuSetRecord {
            id,
            group: 0,
            logical_index: id as u8,
            core_index: core,
            llc_index: llc,
            efficiency_class: eff,
        }
    }

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
    }

    #[test]
    fn topology_detects_intel_hybrid_4p_4e() {
        // Reference hardware layout: 4 P-cores (8 SMT threads, eff=1) + 4 E-cores (4 threads, eff=0).
        let records = [
            rec(256, 0, 0, 1), rec(257, 0, 0, 1),
            rec(258, 2, 0, 1), rec(259, 2, 0, 1),
            rec(260, 4, 0, 1), rec(261, 4, 0, 1),
            rec(262, 6, 0, 1), rec(263, 6, 0, 1),
            rec(264, 8, 0, 0), rec(265, 9, 0, 0),
            rec(266, 10, 0, 0), rec(267, 11, 0, 0),
        ];
        let t = Topology::from_records(&records);
        assert!(t.is_hybrid);
        assert!(t.smt_enabled);
        assert!(!t.fallback_used);
        assert_eq!((t.logical_cores, t.physical_cores), (12, 8));
        assert_eq!((t.p_logical, t.p_physical, t.e_logical, t.e_physical), (8, 4, 4, 4));
        assert_eq!(t.llc_groups, 1);
        assert_eq!(t.fast_sets.len(), 8);
        assert_eq!(t.efficiency_sets.len(), 4);
        assert!(t.primary_llc_sets.is_empty());
        assert_eq!(recommended_workers(PoolKind::Thin, &t), 4);
        assert_eq!(recommended_workers(PoolKind::Wide, &t), 4);
        assert_eq!(recommended_workers(PoolKind::Land, &t), 4);
        assert_eq!(recommended_workers(PoolKind::Pipelines, &t), 4);
    }

    #[test]
    fn topology_detects_uniform_intel_and_amd_single_ccd() {
        // 6C/12T uniform (e.g. Ryzen 5 5600 / Core i5-12400F).
        let mut records = Vec::new();
        for c in 0..6u8 {
            records.push(rec(256 + u32::from(c) * 2, c * 2, 0, 0));
            records.push(rec(257 + u32::from(c) * 2, c * 2, 0, 0));
        }
        let t = Topology::from_records(&records);
        assert!(!t.is_hybrid);
        assert!(t.smt_enabled);
        assert_eq!((t.logical_cores, t.physical_cores, t.llc_groups), (12, 6, 1));
        assert!(t.fast_sets.is_empty());
        assert!(t.efficiency_sets.is_empty());
        assert!(t.primary_llc_sets.is_empty());
        assert_eq!(recommended_workers(PoolKind::Thin, &t), 3);
        assert_eq!(recommended_workers(PoolKind::Wide, &t), 4);
    }

    #[test]
    fn topology_detects_amd_dual_ccd_multi_llc() {
        // 16C/32T dual-CCD AMD Ryzen (2 LLC groups of 16 logical cores each).
        let mut records = Vec::new();
        for c in 0..16u8 {
            let llc = if c < 8 { 0 } else { 1 };
            records.push(rec(256 + u32::from(c) * 2, c * 2, llc, 0));
            records.push(rec(257 + u32::from(c) * 2, c * 2, llc, 0));
        }
        let t = Topology::from_records(&records);
        assert!(!t.is_hybrid);
        assert_eq!((t.logical_cores, t.physical_cores, t.llc_groups), (32, 16, 2));
        assert_eq!(t.kind_label(), "multi-llc");
        assert!(t.fast_sets.is_empty());
        assert_eq!(t.primary_llc_sets.len(), 16);
        assert_eq!(recommended_workers(PoolKind::Thin, &t), 8);
    }

    #[test]
    fn topology_handles_non_smt_and_empty_fallback() {
        let non_smt: Vec<CpuSetRecord> = (0..8u8).map(|c| rec(256 + u32::from(c), c, 0, 0)).collect();
        let t = Topology::from_records(&non_smt);
        assert!(!t.is_hybrid);
        assert!(!t.smt_enabled);
        assert_eq!((t.logical_cores, t.physical_cores), (8, 8));
        assert_eq!(recommended_workers(PoolKind::Thin, &t), 4);

        let fb = Topology::fallback(8);
        assert!(fb.fallback_used);
        assert!(!fb.is_hybrid);
        assert_eq!(fb.kind_label(), "fallback");
        assert_eq!((fb.logical_cores, fb.physical_cores), (8, 4));
    }

    #[test]
    fn scheduling_policy_parsing_defaults_to_conventional() {
        assert_eq!(SchedulingPolicy::parse(None), SchedulingPolicy::Conventional);
        assert_eq!(SchedulingPolicy::parse(Some("")), SchedulingPolicy::Conventional);
        assert_eq!(SchedulingPolicy::parse(Some("unknown")), SchedulingPolicy::Conventional);
        assert_eq!(SchedulingPolicy::parse(Some("balanced")), SchedulingPolicy::Balanced);
        assert_eq!(SchedulingPolicy::parse(Some("AUTO")), SchedulingPolicy::Auto);
    }

    #[test]
    fn host_topology_is_valid() {
        let t = topology();
        assert!(t.logical_cores >= 1);
        assert!(t.physical_cores >= 1);
        assert!(t.physical_cores <= t.logical_cores);
        let mut tracker = MigrationTracker::new(MIGRATE_SUBMIT);
        tracker.sample();
        tracker.sample();
    }
}
