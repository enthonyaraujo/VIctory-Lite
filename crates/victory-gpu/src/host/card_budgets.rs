//! Private indirect-budget buffers. Only list::recycle can return one,
//! after its last execution and card_budget_out's transition to COMMON.
use super::*;

const LIMIT: usize = 32;
const IDLE_MS: u64 = 2_000;
static IDLE: Mutex<Vec<(ID3D12Resource, u64)>> = Mutex::new(Vec::new());
static REUSES: AtomicU64 = AtomicU64::new(0);
static CREATED: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicU64 = AtomicU64::new(0);
static BACKING: OnceLock<u64> = OnceLock::new();
static LIMITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BUDGET_POOL").is_some_and(|v| v == "1"))
}

pub(super) fn acquire(host: &Host) -> Option<ID3D12Resource> {
    if enabled()
        && let Some((buffer, _)) = IDLE.lock().unwrap_or_else(|e| e.into_inner()).pop()
    {
        REUSES.fetch_add(1, Ordering::Relaxed);
        return Some(buffer);
    }
    let buffer = host.uav_buffer(BUDGET_SLOT)?;
    BACKING.get_or_init(|| {
        // SAFETY: all budgets on the process's single host use this description.
        unsafe {
            host.device
                .GetResourceAllocationInfo(0, &[buffer.GetDesc()])
                .SizeInBytes
        }
    });
    CREATED.fetch_add(1, Ordering::Relaxed);
    LIVE.fetch_add(1, Ordering::Relaxed);
    name(&buffer, || "indirect budget".to_owned());
    Some(buffer)
}

impl HostList {
    pub(super) fn drop_budget_accounting(&mut self) {
        if matches!(self.card_budget.get(), Some(Some(_))) {
            LIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn recycle_completed_budget(&mut self) {
        if !enabled()
            || LIMITED.load(Ordering::Relaxed)
            || !matches!(self.card_budget.get(), Some(Some(_)))
        {
            return;
        }
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < LIMIT
            && !LIMITED.load(Ordering::Relaxed)
            && let Some(Some(buffer)) = self.card_budget.take()
        {
            idle.push((buffer, now_ms()));
        }
    }
}

pub(super) fn trim(now: u64, video: Option<[u64; 4]>) {
    if !enabled() {
        return;
    }
    let was_limited = LIMITED.load(Ordering::Relaxed);
    let limited = crate::residency::pressured()
        || video.is_none_or(|[budget, used, ..]| {
            used >= budget / 100 * if was_limited { 75 } else { 85 }
        });
    LIMITED.store(limited, Ordering::Relaxed);
    let expired: Vec<_> = {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let count =
            idle.partition_point(|(_, since)| limited || now.saturating_sub(*since) >= IDLE_MS);
        idle.drain(..count).collect()
    };
    LIVE.fetch_sub(expired.len() as u64, Ordering::Relaxed);
    drop(expired);
}

pub(super) fn metrics() -> (u64, u64, Option<[u64; 2]>) {
    (
        CREATED.load(Ordering::Relaxed),
        REUSES.load(Ordering::Relaxed),
        IDLE.try_lock().ok().and_then(|idle| {
            let bytes = BACKING.get().copied().unwrap_or(0);
            let available = idle.len() as u64;
            let held = LIVE.load(Ordering::Relaxed).saturating_sub(available);
            Some([held.checked_mul(bytes)?, available.checked_mul(bytes)?])
        }),
    )
}
