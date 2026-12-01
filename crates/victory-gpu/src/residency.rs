//! Host-memory admission for speculative texture work and reusable upload storage.
use std::sync::OnceLock;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

fn memory_status() -> Option<MEMORYSTATUSEX> {
    // SAFETY: the API initializes the fields of a correctly sized structure.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
}

// The texture sweep may run for seconds inside a single submitted frame.
static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

// Cumulative since process start, separately from actual driver failures.
pub(crate) static STAGING_POSTPONED: AtomicU64 = AtomicU64::new(0);
pub(crate) static INVALID_RECORDING_REQUESTS: AtomicU64 = AtomicU64::new(0);
pub(crate) static OOM_SNAPSHOT_BYTES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
    }
}

/// Report every driver failure. Retry only when recovery released real idle
/// capacity; other HRESULTs (including device removal) go straight back.
pub(crate) fn recover_transfer<T>(
    mut allocate: impl FnMut() -> windows::core::Result<T>,
    release: impl FnOnce() -> usize,
    mut report: impl FnMut(&windows::core::Error),
) -> windows::core::Result<T> {
    match allocate() {
        Err(e) => {
            report(&e);
            if e.code() == windows::Win32::Foundation::E_OUTOFMEMORY && release() > 0 {
                allocate().inspect_err(report)
            } else {
                Err(e)
            }
        }
        success => success,
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

fn sample_commit(now: u64) -> u64 {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(status.ullAvailPageFile, Ordering::Relaxed);
    }
    AVAILABLE_COMMIT.load(Ordering::Relaxed)
}

fn has_upload_reserve(commit: u64, bake: bool) -> bool {
    // Keep a protective floor against Rust/game OOM aborts without starving
    // bindless world textures or one-shot ped decoration bakes when steady-state
    // commit headroom sits in the 1-4 GiB range on 32 GiB hosts.
    commit >= if bake { 256 * MIB } else { 512 * MIB }
}

fn has_growth_reserve(commit: u64, bake: bool) -> bool {
    // Growing a fresh 64 MiB upload block for speculative bindless prefetch
    // requires more headroom than reusing slices already committed inside the
    // staging pool.
    commit >= if bake { 256 * MIB } else { 1024 * MIB }
}

/// Leave commit for game allocations and submissions already in flight while
/// still letting bindless textures and one-shot material bakes upload.
pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_upload_reserve(sample_commit(now), bake)
}

/// Whether the staging allocator may commit a brand-new OS upload buffer
/// (reusing existing free ranges in already-committed pool blocks stays open
/// whenever `admit_texture_pass` is true).
pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_growth_reserve(sample_commit(now), bake)
}

pub(crate) fn limited_host_ram() -> bool {
    static LIMITED: OnceLock<bool> = OnceLock::new();
    *LIMITED.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys <= 32 * GIB))
}

pub(crate) fn adaptive() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ADAPTIVE_MEMORY").is_some_and(|v| v == "1"))
}

pub(crate) fn experimental() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RESIDENCY").is_some_and(|v| v == "1"))
}

/// Bit 0 is local pressure, bit 1 is pressure on GPU-accessible host memory.
/// A single atomic publishes both decisions to the background worker.
static SEGMENTS: AtomicU64 = AtomicU64::new(0);
static STAGING_LIMIT: AtomicU64 = AtomicU64::new(2);
static TRANSITIONS: AtomicU64 = AtomicU64::new(0);
pub(crate) static BUDGET_DEFERRALS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default)]
struct Band {
    pressured: bool,
    recovery: u8,
}

impl Band {
    fn update(&mut self, high: bool, low: bool) -> bool {
        if high {
            *self = Self { pressured: true, recovery: 0 };
        } else if self.pressured {
            self.recovery = if low { self.recovery + 1 } else { 0 };
            if self.recovery == 3 {
                *self = Self::default();
            }
        }
        self.pressured
    }
}

/// A zero budget has no usable ratio (e.g. non-local on UMA).
fn crosses(segment: [u64; 2], percent: u64) -> Option<bool> {
    let [budget, usage] = segment;
    (budget > 0).then(|| u128::from(usage) * 100 >= u128::from(budget) * u128::from(percent))
}

#[derive(Default)]
pub(super) struct Profile {
    local: Band,
    upload: Band,
}

impl Profile {
    pub(super) fn update(&mut self, physical: u64, commit: u64, video: Option<[u64; 4]>, uma: bool) -> u64 {
        let local = video.map(|[budget, usage, ..]| [budget, usage]);
        let upload = if uma { local } else { video.map(|[_, _, budget, usage]| [budget, usage]) };
        let local = self.local.update(
            local.and_then(|s| crosses(s, 90)).unwrap_or(false),
            local.and_then(|s| crosses(s, 83)) == Some(false),
        );
        let upload = self.upload.update(
            physical <= 2 * GIB || commit <= 3 * GIB || upload.and_then(|s| crosses(s, 90)) == Some(true),
            physical >= 4 * GIB && commit >= 5 * GIB && upload.and_then(|s| crosses(s, 82)) != Some(true),
        );
        u64::from(local) | (u64::from(upload) << 1)
    }
}

pub(super) fn staging_spares(physical_total: u64, upload_budget: u64) -> u64 {
    // This limits only empty 64 MiB blocks. In-use and quarantined ranges
    // retain their existing lifetime. Unknown GPU budgets use the RAM cap.
    let ram = (physical_total.div_ceil(GIB) / 8).clamp(1, 8);
    let video = if upload_budget == 0 { 8 } else { (upload_budget / (2 * GIB)).clamp(1, 8) };
    ram.min(video)
}

fn refresh_profile(status: MEMORYSTATUSEX, video: Option<[u64; 4]>, uma: bool) {
    static PROFILE: Mutex<Profile> = Mutex::new(Profile { local: Band { pressured: false, recovery: 0 }, upload: Band { pressured: false, recovery: 0 } });
    let mut profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    let next = profile.update(status.ullAvailPhys, status.ullAvailPageFile, video, uma);
    let previous = SEGMENTS.swap(next, Ordering::Relaxed);
    if previous != next {
        TRANSITIONS.fetch_add(1, Ordering::Relaxed);
    }
    if let Some([local, _, nonlocal, _]) = video {
        STAGING_LIMIT.store(staging_spares(status.ullTotalPhys, if uma { local } else { nonlocal }), Ordering::Relaxed);
    }
}

pub(crate) fn segment_pressure() -> u64 {
    SEGMENTS.load(Ordering::Relaxed)
}

pub(crate) fn profile_metrics() -> (u64, u64, u64) {
    (segment_pressure(), TRANSITIONS.load(Ordering::Relaxed), BUDGET_DEFERRALS.swap(0, Ordering::Relaxed))
}

pub(crate) fn staging_growth_blocked() -> bool {
    segment_pressure() & 2 != 0
}

pub(crate) fn experimental_staging_spares() -> usize {
    if segment_pressure() & 2 != 0 { 1 } else { STAGING_LIMIT.load(Ordering::Relaxed) as usize }
}

pub(crate) struct StallHistogram {
    buckets: [AtomicU64; 32],
}

impl StallHistogram {
    pub(crate) const fn new() -> Self {
        Self { buckets: [const { AtomicU64::new(0) }; 32] }
    }

    pub(crate) fn record(&self, us: u64) {
        let bucket = us.checked_ilog2().unwrap_or(0).min(31);
        self.buckets[bucket as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// Count and P50/P95/P99, in microseconds (inclusive bucket upper bounds).
    pub(crate) fn take(&self) -> [u64; 4] {
        let buckets = self.buckets.each_ref().map(|b| b.swap(0, Ordering::Relaxed));
        let count = buckets.iter().sum::<u64>();
        let percentile = |p: u64| {
            let rank = (count * p).div_ceil(100);
            let mut seen = 0;
            buckets.iter().position(|n| {
                seen += n;
                seen >= rank
            }).map_or(0, |i| (1u64 << (i + 1)) - 1)
        };
        if count == 0 { [0; 4] } else { [count, percentile(50), percentile(95), percentile(99)] }
    }
}

/// System-wide commit and physical memory from the same Windows snapshot.
pub(crate) fn system_memory() -> Option<([u64; 2], [u64; 2])> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut info = PERFORMANCE_INFORMATION::default();
    // SAFETY: supplies an output structure of the documented size.
    if unsafe { K32GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32) } == 0 {
        return None;
    }
    let bytes = |pages: usize| (pages as u64).saturating_mul(info.PageSize as u64);
    Some((
        [bytes(info.PhysicalAvailable), bytes(info.PhysicalTotal)],
        [bytes(info.CommitLimit.saturating_sub(info.CommitTotal)), bytes(info.CommitLimit)],
    ))
}

// Sampled by the submission sweep. Sizes idle storage, new scratch chunks
// and speculative pool growth; required allocations can use every level.
static IDLE_PRESSURE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn idle_pressure(previous: u8, physical: u64, commit: u64, video: Option<[u64; 4]>) -> u8 {
    let headroom = physical.min(commit);
    let [local, used, shared, nonlocal] = video.unwrap_or_default();
    let above = |usage: u64, budget: u64, percent: u32| {
        budget != 0 && u128::from(usage) * 100 >= u128::from(budget) * u128::from(percent)
    };
    if headroom <= GIB || (previous >= 3 && headroom < 1536 * MIB) {
        3
    } else if headroom <= 2 * GIB
        || (previous >= 2 && headroom < 3 * GIB)
        || above(nonlocal, shared, if previous >= 2 { 85 } else { 95 })
    {
        2
    } else if physical <= 3 * GIB
        || commit <= 4 * GIB
        || (previous >= 1 && (physical < 5 * GIB || commit < 6 * GIB))
        || above(used, local, if previous >= 1 { 80 } else { 90 })
        || above(nonlocal, shared, if previous >= 1 { 70 } else { 80 })
    {
        1
    } else {
        0
    }
}

pub(crate) fn idle_pressure_level() -> u8 {
    IDLE_PRESSURE.load(Ordering::Relaxed)
}

fn next_pressure(was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < 5 * GIB || commit < 6 * GIB
    } else {
        physical <= 3 * GIB || commit <= 4 * GIB
    }
}

/// Called by the once-per-second submission sweep. A failed sample keeps the last good state.
pub(crate) fn refresh(video: Option<[u64; 4]>) {
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, status.ullAvailPageFile);
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    if experimental() {
        let uma = crate::host::host_made().is_some_and(crate::host::Host::unified_memory);
        refresh_profile(status, video, uma);
    }
    if adaptive() {
        let previous = IDLE_PRESSURE.load(Ordering::Relaxed);
        let next = idle_pressure(previous, physical, commit, video);
        IDLE_PRESSURE.store(next, Ordering::Relaxed);
        if next != previous {
            tracing::info!(previous, next, "idle memory cache pressure changed");
        }
    }
    let was = pressured();
    let pressure = next_pressure(was, physical, commit);
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            tracing::warn!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                "host memory pressure: limiting texture prefetch and idle upload storage"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

/// System physical RAM and virtual commit snapshot for periodic telemetry.
pub(crate) struct HostMemorySnapshot {
    pub(crate) phys_free: u64,
    pub(crate) phys_total: u64,
    pub(crate) commit_free: u64,
    pub(crate) commit_total: u64,
    pub(crate) load_percent: u32,
    pub(crate) pressured: bool,
    pub(crate) critical: bool,
}

pub(crate) fn host_memory_snapshot() -> Option<HostMemorySnapshot> {
    let status = memory_status()?;
    Some(HostMemorySnapshot {
        phys_free: status.ullAvailPhys,
        phys_total: status.ullTotalPhys,
        commit_free: status.ullAvailPageFile,
        commit_total: status.ullTotalPageFile,
        load_percent: status.dwMemoryLoad,
        pressured: pressured(),
        critical: critical_commit(),
    })
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

/// True when OS commit headroom is critically low (< 1.5 GiB) or an allocation
/// just failed with `E_OUTOFMEMORY`, requiring emergency throttling.
pub(crate) fn critical_commit() -> bool {
    let now = crate::host::coarse_ms();
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || sample_commit(now) < 1536 * MIB
}

/// A soft per-frame admission limit. A single texture can cross it. The
/// queue retains unserved slots so they can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    if critical {
        bytes.min(16 << 20)
    } else if pressure || (limited && staging >= GIB) {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage06_budget_profiles_use_effective_budgets_and_consecutive_recovery_samples() {
        for ram in [16, 24, 32, 64] {
            assert_eq!(staging_spares(ram * GIB, 2 * GIB), 1);
            assert_eq!(staging_spares(ram * GIB, 32 * GIB), ram / 8);
            for vram in [4, 6, 8, 12] {
                let mut profile = Profile::default();
                let budget = vram * GIB * 3 / 4;
                let sample = |used, shared| Some([budget, used, 8 * GIB, shared]);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget / 2, 4 * GIB), false), 0);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget, 4 * GIB), false), 1);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget, 8 * GIB), false), 3);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget, 4 * GIB), false), 3);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget / 2, 4 * GIB), false), 3);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget / 2, 4 * GIB), false), 1);
                assert_eq!(profile.update(6 * GIB, 8 * GIB, sample(budget / 2, 4 * GIB), false), 0);
            }
        }
        let mut profile = Profile::default();
        assert_eq!(profile.update(8 * GIB, 8 * GIB, Some([GIB, GIB, 0, 0]), true), 3);
        assert_eq!(profile.update(8 * GIB, 8 * GIB, None, true), 3);
        assert_eq!(profile.update(8 * GIB, 8 * GIB, Some([GIB, GIB, 0, 0]), false), 3);
        assert_eq!(profile.update(8 * GIB, 8 * GIB, Some([GIB, GIB, 0, 0]), false), 1);
    }

    #[test]
    fn stage06_histogram_reports_window_counts_and_percentile_bounds() {
        let hist = StallHistogram::new();
        for us in 1..=100 {
            hist.record(us);
        }
        assert_eq!(hist.take(), [100, 63, 127, 127]);
        assert_eq!(hist.take(), [0; 4]);
    }

    #[test]
    fn falling_budget_and_host_headroom_have_separate_recovery_margins() {
        let state = |previous, shared| {
            idle_pressure(previous, 8 * GIB, 8 * GIB, Some([100, 50, shared, 80]))
        };
        assert_eq!(state(0, 120), 0);
        assert_eq!(state(0, 100), 1);
        assert_eq!(state(1, 80), 2);
        assert_eq!(state(2, 90), 2);
        assert_eq!(state(2, 100), 1);
        assert_eq!(state(1, 120), 0);
        assert_eq!(idle_pressure(0, GIB, 8 * GIB, None), 3);
        assert_eq!(idle_pressure(3, 1400 * MIB, 8 * GIB, None), 3);
        assert_eq!(idle_pressure(3, 2 * GIB, 8 * GIB, None), 2);
        assert_eq!(idle_pressure(0, 8 * GIB, 8 * GIB, Some([0, 20, 0, 20])), 0);
    }

    #[test]
    fn recovery_reports_every_failure_and_only_retries_after_reclaim() {
        use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};
        for (code, freed, recovers, expected) in [
            (E_OUTOFMEMORY, 0, false, 1),
            (E_OUTOFMEMORY, 4096, true, 2),
            (E_OUTOFMEMORY, 4096, false, 2),
            (E_FAIL, 4096, false, 1),
        ] {
            let mut calls = 0;
            let mut errors = 0;
            let result = recover_transfer(
                || {
                    calls += 1;
                    if recovers && calls == 2 {
                        Ok(42)
                    } else {
                        Err(windows::core::Error::from_hresult(code))
                    }
                },
                || {
                    assert_eq!(code, E_OUTOFMEMORY);
                    freed
                },
                |_| errors += 1,
            );
            assert_eq!(calls, expected);
            assert_eq!(errors, calls - i32::from(recovers));
            assert_eq!(result.ok(), recovers.then_some(42));
        }
    }

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(commit, true), bake);
            assert_eq!(has_upload_reserve(commit, false), lookahead);
            assert_eq!(has_growth_reserve(commit, false), growth);
        }
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        assert!(next_pressure(false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(false, 4 * GIB, 5 * GIB));
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB - 1), 512 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 2 * GIB), 512 << 20);
        assert_eq!(prefetch_limit(0, true, true, false, 0), 0);
        assert_eq!(prefetch_limit(8 << 20, true, true, false, 0), 8 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, false, 0), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0), 16 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, false, 0), 192 << 20);
    }
}
