//! Releases host-owned references after their submission and the safety lag.
use super::{FINISHED, RETIREMENTS, STARTED, bury_lag, coarse_ms};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const BATCH: usize = 1024;
static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static READY: Condvar = Condvar::new();

#[allow(dead_code)] // These references are held for their destructors.
pub(super) enum Object {
    Any(Box<dyn std::any::Any>),
    Resource(ID3D12Resource),
    Staging(std::sync::Arc<crate::texture::Staging>, u64),
}

// SAFETY: callers supply free-threaded D3D12 objects and wrappers whose
// destructors may run on the retirement thread, as in the previous queue.
unsafe impl Send for Object {}

impl Object {
    fn staging_bytes(&self) -> u64 {
        match self {
            Self::Staging(_, bytes) => *bytes,
            _ => 0,
        }
    }
}

#[derive(Default)]
struct Bucket {
    since_ms: u64,
    objects: VecDeque<Object>,
    staging_bytes: u64,
}

struct Queue {
    epochs: BTreeMap<u64, Bucket>,
    // None until a submission has published a completed watermark.
    cutoff: Option<u64>,
    stats: Stats,
}

#[derive(Debug, Default)]
struct Stats {
    dropping: usize,
    dropping_staging_bytes: u64,
    dropped: u64,
    dropped_staging_bytes: u64,
    drop_us: u64,
}

impl Queue {
    const fn new() -> Self {
        Self {
            epochs: BTreeMap::new(),
            cutoff: None,
            stats: Stats {
                dropping: 0,
                dropping_staging_bytes: 0,
                dropped: 0,
                dropped_staging_bytes: 0,
                drop_us: 0,
            },
        }
    }

    fn push(&mut self, submission: u64, object: Object) -> bool {
        let bucket = self.epochs.entry(submission).or_insert_with(|| Bucket {
            since_ms: coarse_ms(),
            ..Bucket::default()
        });
        bucket.staging_bytes += object.staging_bytes();
        bucket.objects.push_back(object);
        self.cutoff.is_some_and(|cutoff| submission <= cutoff)
    }

    fn ready(&self) -> bool {
        self.epochs
            .first_key_value()
            .is_some_and(|(first, _)| self.cutoff.is_some_and(|cutoff| *first <= cutoff))
    }

    fn take(&mut self, batch: &mut Vec<Object>) -> u64 {
        let mut bytes = 0;
        while batch.len() < BATCH && self.ready() {
            let mut first = self.epochs.first_entry().unwrap();
            let bucket = first.get_mut();
            let count = (BATCH - batch.len()).min(bucket.objects.len());
            for object in bucket.objects.drain(..count) {
                let staging = object.staging_bytes();
                bucket.staging_bytes -= staging;
                bytes += staging;
                batch.push(object);
            }
            if bucket.objects.is_empty() {
                first.remove();
            }
        }
        self.stats.dropping += batch.len();
        self.stats.dropping_staging_bytes += bytes;
        bytes
    }
}

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn retire(object: Object) {
    let queued = crate::queue::queued();
    let submission = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && submission <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    if queue().push(submission, object) {
        READY.notify_one();
    }
}

pub(super) fn completed(finished: u64) {
    static WORKER: OnceLock<bool> = OnceLock::new();
    let worker = *WORKER.get_or_init(|| {
        std::thread::Builder::new()
            .name("victory-retirement".into())
            .spawn(clean)
            .inspect_err(|error| tracing::warn!(%error, "retirement worker unavailable; completed references are released by the caller"))
            .is_ok()
    });
    let mut state = queue();
    let cutoff = finished.saturating_sub(bury_lag());
    state.cutoff = Some(state.cutoff.map_or(cutoff, |previous| previous.max(cutoff)));
    let ready = state.ready();
    drop(state);
    if ready {
        if worker {
            READY.notify_one();
        } else {
            let mut batch = Vec::new();
            while release_batch(queue(), &mut batch) {}
        }
    }
}

fn release_batch(mut state: MutexGuard<'_, Queue>, batch: &mut Vec<Object>) -> bool {
    let bytes = state.take(batch);
    let count = batch.len();
    drop(state);
    if count == 0 {
        return false;
    }
    let started = Instant::now();
    batch.clear();
    let elapsed = started.elapsed().as_micros() as u64;
    let mut state = queue();
    state.stats.dropping -= count;
    state.stats.dropping_staging_bytes -= bytes;
    state.stats.dropped += count as u64;
    state.stats.dropped_staging_bytes += bytes;
    state.stats.drop_us += elapsed;
    true
}

fn clean() {
    let mut batch = Vec::with_capacity(BATCH);
    loop {
        let state = READY
            .wait_while(queue(), |state| !state.ready())
            .unwrap_or_else(|e| e.into_inner());
        release_batch(state, &mut batch);
        std::thread::yield_now();
    }
}

pub(super) fn log_inventory() {
    let Ok(state) = QUEUE.try_lock() else { return };
    let finished = FINISHED.load(Ordering::Acquire);
    // [eligible, held by lag or publication, protected by submission]
    let mut counts = [0usize; 3];
    let mut staging = [0u64; 3];
    let mut oldest = [0u64; 3];
    let now = coarse_ms();
    for (&at, bucket) in &state.epochs {
        let class = if at > finished {
            2
        } else {
            usize::from(state.cutoff.is_none_or(|cutoff| at > cutoff))
        };
        counts[class] += bucket.objects.len();
        staging[class] += bucket.staging_bytes;
        oldest[class] = oldest[class].max(now.saturating_sub(bucket.since_ms));
    }
    let Stats {
        dropping,
        dropping_staging_bytes,
        dropped,
        dropped_staging_bytes,
        drop_us,
    } = state.stats;
    drop(state);
    tracing::info!(?counts, staging_bytes = ?staging, oldest_bucket_ms = ?oldest, dropping, dropping_staging_bytes,
        dropped_total = dropped, dropped_staging_bytes_total = dropped_staging_bytes, drop_us_total = drop_us,
        "retirement telemetry (5s)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_batch_bypasses_a_newer_submission_without_releasing_it() {
        let mut queue = Queue::new();
        queue.push(51, Object::Any(Box::new(51)));
        for _ in 0..(BATCH * 2 + 1) {
            queue.push(23, Object::Any(Box::new(23)));
        }
        let mut batch = Vec::new();
        assert!(!queue.ready());
        queue.cutoff = Some(23);
        for count in [BATCH, BATCH, 1] {
            queue.take(&mut batch);
            assert_eq!(batch.len(), count);
            batch.clear();
        }
        assert!(!queue.ready());
        assert_eq!(queue.epochs[&51].objects.len(), 1);
        queue.cutoff = Some(51);
        queue.take(&mut batch);
        assert_eq!(batch.len(), 1);
    }

    #[test]
    fn late_insertion_can_wake_the_worker_without_another_completion() {
        let mut queue = Queue::new();
        queue.cutoff = Some(9);
        assert!(!queue.push(10, Object::Any(Box::new(()))));
        assert!(queue.push(9, Object::Any(Box::new(()))));
        assert!(queue.ready());
    }

    #[test]
    fn a_burst_drains_at_the_same_watermark_in_bounded_batches() {
        const ELIGIBLE: usize = 228_009;
        let mut queue = Queue::new();
        let mut legacy = VecDeque::new();
        for at in std::iter::once(52).chain(std::iter::repeat_n(35, ELIGIBLE)) {
            legacy.push_back(at);
            queue.push(at, Object::Any(Box::new(())));
        }
        queue.cutoff = Some(35);
        assert_eq!(legacy.iter().take_while(|&&at| at <= 35).count(), 0);
        let mut batch = Vec::with_capacity(BATCH);
        let mut dropped = 0;
        while queue.ready() {
            queue.take(&mut batch);
            assert!(batch.len() <= BATCH);
            dropped += batch.len();
            batch.clear();
        }
        assert_eq!(dropped, ELIGIBLE);
        assert_eq!(queue.epochs[&52].objects.len(), 1);
    }
}
