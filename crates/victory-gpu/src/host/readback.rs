//! Consecutive copies within a single fence-protected readback list.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static TOTAL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static RELAY_WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_READBACK_BATCH"))
}

fn runs<K: Copy>(
    ranges: impl Iterator<Item = (K, u64, u64, u64)>,
    batch: bool,
    same: impl Fn(K, K) -> bool,
    mut emit: impl FnMut(K, u64, u64, u64),
) -> [u64; 3] {
    let mut pending: Option<(K, u64, u64, u64)> = None;
    let mut stats = [0; 3];
    for (resource, src, dst, bytes) in ranges {
        stats[0] += 1;
        stats[2] += bytes;
        if batch
            && let Some((key, from, to, size)) = &mut pending
            && same(resource, *key)
            && from.checked_add(*size) == Some(src)
            && to.checked_add(*size) == Some(dst)
            && let Some(joined) = size.checked_add(bytes)
        {
            *size = joined;
            continue;
        }
        if let Some((key, from, to, size)) = pending.replace((resource, src, dst, bytes)) {
            emit(key, from, to, size);
            stats[1] += 1;
        }
    }
    if let Some((key, from, to, size)) = pending {
        emit(key, from, to, size);
        stats[1] += 1;
    }
    stats
}

/// Caller owns the open list, has validated every original range and keeps
/// source and destination buffers live until the same submission completes.
pub(super) unsafe fn record<'a>(
    list: &ID3D12GraphicsCommandList,
    dest: &ID3D12Resource,
    ranges: impl Iterator<Item = (&'a ID3D12Resource, u64, u64, u64)>,
) {
    let stats = runs(
        ranges,
        enabled(),
        |a, b| a.as_raw() == b.as_raw(),
        |resource, src, dst, bytes| {
            // SAFETY: only adjacent ranges of the same live source and destination
            // can be joined. No gap, alias switch, barrier or list boundary is crossed.
            unsafe { list.CopyBufferRegion(dest, dst, resource, src, bytes) };
        },
    );
    for (counter, value) in TOTAL.iter().zip(stats) {
        counter.fetch_add(value, Relaxed);
    }
}

pub(super) fn metrics() -> [u64; 3] {
    TOTAL.each_ref().map(|a| a.load(Relaxed))
}

pub(super) fn waits() -> [u64; 3] {
    RELAY_WAITS.each_ref().map(|a| a.load(Relaxed))
}

/// Called after independent CPU landing work. This relay owns its event.
pub(super) unsafe fn wait(fence: &ID3D12Fence, value: u64, event: HANDLE) {
    // SAFETY: queries the actual producer's live fence. Device removal cannot
    // count as completion. The fallback validates both wait and final value.
    let completed = unsafe { fence.GetCompletedValue() };
    if completed == u64::MAX {
        fail(format_args!(
            "device removed before relay readback fence {value}"
        ));
    }
    if enabled() && fence_reached(completed, value) {
        RELAY_WAITS[0].fetch_add(1, Relaxed);
        return;
    }
    let start = std::time::Instant::now();
    unsafe { wait_host_fence(fence, value, event, "relay readback") };
    RELAY_WAITS[1].fetch_add(1, Relaxed);
    RELAY_WAITS[2].fetch_add(start.elapsed().as_micros() as u64, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_consumer_waits_for_its_producer_and_can_observe_it_twice() {
        let Some(host) = host() else { return };
        // SAFETY: the test owns the event. Both COM references remain live
        // until the signalling thread and both waits have completed.
        unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            let producer = fence.clone();
            let handle = std::thread::spawn(move || {
                producer.Signal(1).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(3));
                producer.Signal(2).unwrap();
            });
            wait(&fence, 2, event);
            assert_eq!(fence.GetCompletedValue(), 2);
            wait(&fence, 2, event);
            handle.join().unwrap();
            windows::Win32::Foundation::CloseHandle(event).unwrap();
        }
    }

    #[test]
    fn reused_address_is_read_again_in_the_next_submission() {
        let source = std::cell::Cell::new([3, 4]);
        let mut outputs = Vec::new();
        for generation in [[3, 4], [9, 8]] {
            source.set(generation);
            let mut out = [0; 2];
            let stats = runs(
                [(0, 0, 0, 1), (0, 1, 1, 1)].into_iter(),
                true,
                |a, b| a == b,
                |_, start, dst, size| {
                    let range = start as usize..(start + size) as usize;
                    out[dst as usize..(dst + size) as usize].copy_from_slice(&source.get()[range]);
                },
            );
            assert_eq!(stats, [2, 1, 2]);
            outputs.push(out);
        }
        assert_eq!(outputs, [[3, 4], [9, 8]]);
    }

    #[test]
    fn contiguous_copies_preserve_alias_order_holes_and_later_overwrites() {
        let requests = [
            (0usize, 0, 0, 2),
            (0, 2, 2, 3),
            (1, 5, 5, 2),
            (1, 8, 7, 2),
            (1, 10, 10, 2),
            (0, 0, 1, 2),
        ];
        let copy = |batch| {
            let mut dst = [255; 12];
            let stats = runs(
                requests.into_iter(),
                batch,
                |a, b| a == b,
                |key, src, at, n| {
                    for i in 0..n {
                        dst[(at + i) as usize] = (key * 64 + (src + i) as usize) as u8;
                    }
                },
            );
            (dst, stats)
        };
        let (reference, _) = copy(false);
        let (actual, stats) = copy(true);
        assert_eq!(actual, reference);
        assert_eq!(actual[9], 255);
        assert_eq!(stats, [6, 5, 13]);
    }
}
