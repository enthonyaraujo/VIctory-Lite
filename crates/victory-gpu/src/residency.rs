//! Host-memory admission for speculative texture work and reusable upload storage.
use std::sync::OnceLock;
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
