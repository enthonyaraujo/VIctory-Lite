use super::*;
use crate::host::Host;
use crate::residency::{Profile, staging_spares, system_memory};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

#[test]
fn stage06_staging_packs_a_compatible_range_and_respects_quarantine() {
    let mut pool = Pool::new(8);
    pool.pack = true;
    pool.add(10, 0);
    let occupied = pool.add(20, 0);
    pool.blocks[occupied]
        .as_mut()
        .unwrap()
        .free
        .take(BLOCK / 2, 512)
        .unwrap();
    let make = || panic!("existing space fits");
    let (piece, value, _) = pool.take(BLOCK / 2, 512, 0, make).unwrap();
    assert_eq!((piece.block, piece.start, value), (occupied, BLOCK / 2, 20));
    pool.give(piece, 0);
    pool.reclaim(REST - 1, 0, true);
    assert_eq!((pool.blocks(), pool.resting_bytes), (1, BLOCK / 2));
    pool.reclaim(REST, 0, true);
    assert_eq!((pool.blocks(), pool.resting_bytes), (1, 0));
    assert_eq!(pool.take(BLOCK / 2, 512, REST, make).unwrap().0, piece);
}

#[test]
fn stage06_budget_deferral_leaves_required_paths_and_aging_available() {
    let mut pool = Pool::new(1);
    pool.pack = true;
    let (first, ..) = pool.take(BLOCK / 2, 512, 0, || Some(1)).unwrap();
    let (second, ..) = pool.take(BLOCK / 2, 512, 0, || Some(1)).unwrap();
    let no_growth = None::<fn() -> Option<u32>>;
    for key in [(1, 1), (2, 1)] {
        assert!(
            pool.admit_staging(key, BLOCK / 2, 10, 1, true, no_growth)
                .is_err()
        );
    }
    // When a slot is rewritten the stale generation loses its reservation.
    assert!(
        pool.admit_staging((1, 2), BLOCK / 2, 20, 1, true, no_growth)
            .is_err()
    );
    assert_eq!(pool.waiting.front().unwrap().key, (2, 1));
    pool.give(first, 20);
    assert!(
        pool.admit_staging((3, 1), BLOCK / 2, 20 + REST, 1, true, no_growth)
            .is_err()
    );
    assert!(
        pool.admit_staging((2, 1), BLOCK / 2, 20 + REST, 1, true, no_growth)
            .unwrap()
            .is_some()
    );
    assert!(
        pool.admit_staging((4, 1), BLOCK / 2, 20 + REST, 1, false, Some(|| Some(2)))
            .unwrap()
            .is_some()
    );
    pool.give(second, 20 + REST);
}

fn memory_ok(host: &Host) -> Option<([u64; 2], u64)> {
    let ([physical, _], [commit, _]) = system_memory()?;
    let [_, [budget, shared, ..]] = host.video_memory_groups()?;
    if commit < 1536 * MIB || (budget > 0 && u128::from(shared) * 10 >= u128::from(budget) * 9) {
        return None;
    }
    // SAFETY: pure query on the device being monitored.
    unsafe { host.device.GetDeviceRemovedReason() }.ok()?;
    Some(([physical, commit], shared))
}

/// Run in a fresh process on an idle adapter with VICTORY_ADAPTER=RTX (or
/// another explicitly selected adapter). Pressure samples and REST's clock
/// are injected. Allocation, residency, copies and readback use D3D12.
#[test]
#[ignore = "release benchmark with an idle D3D12 adapter and system memory watchdog"]
fn stage06_release_residency_audit() {
    let packed = crate::residency::experimental();
    assert!(!crate::residency::adaptive());
    let ([physical, _], [commit, _]) = system_memory().expect("system memory");
    assert!(
        physical >= 4 * GIB && commit >= 6 * GIB,
        "benchmark preconditions"
    );
    let done = AtomicBool::new(false);
    let progress = AtomicU64::new(0);
    let started = Instant::now();
    std::thread::scope(|scope| {
        struct Finish<'a>(&'a AtomicBool);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _finish = Finish(&done);
        // Cover host/device initialization as well as all submitted work.
        scope.spawn(|| {
            let mut low_since = None;
            while !done.load(Ordering::Acquire) {
                let memory = crate::host::host_made().map_or_else(
                    || {
                        system_memory().and_then(|([ram, _], [commit, _])| {
                            (commit >= 1536 * MIB).then_some(([ram, commit], 0))
                        })
                    },
                    memory_ok,
                );
                let now = Instant::now();
                if let Some(([physical, _], _)) = memory {
                    if physical < 768 * MIB {
                        low_since.get_or_insert(now);
                    } else {
                        low_since = None;
                    }
                }
                if memory.is_none()
                    || low_since
                        .is_some_and(|then| now.duration_since(then) >= Duration::from_secs(3))
                    || (started.elapsed().as_millis() as u64)
                        .saturating_sub(progress.load(Ordering::Relaxed))
                        > 10_000
                {
                    eprintln!(
                        "stage06 watchdog stop: memory/device health or 10 s without completed work"
                    );
                    std::process::exit(86);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let host = crate::host::host().expect("D3D12 adapter");
        let before = memory_ok(host).expect("initial DXGI/system sample");
        eprintln!(
            "stage06 packed={packed} before={before:?} dxgi={:?}",
            host.video_memory_groups()
        );
        for kind in ["low", "moderate", "high", "variable"] {
            run_case(host, kind, packed, &|| {
                progress.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            });
        }
    });
}

fn run_case(host: &Host, kind: &str, packed: bool, progress: &impl Fn()) {
    let mut pool = Pool::new(8);
    pool.pack = packed;
    let mut profile = Profile::default();
    let make = || {
        let (buffer, ptr) = host.upload_buffer(BLOCK).unwrap_or_else(|| {
            eprintln!("stage06 benchmark stopped at an upload allocation failure");
            std::process::exit(87);
        });
        Some(Upload(buffer, ptr))
    };
    for index in 0..4 {
        let block = pool.add(make().unwrap(), 0);
        if index == 1 || index == 3 {
            pool.blocks[block]
                .as_mut()
                .unwrap()
                .free
                .take(BLOCK / 4, 512)
                .unwrap();
        }
    }
    let rb = host.read_back_buffer(4096).expect("small readback");
    let mut latencies = Vec::new();
    let mut max_shared = 0;
    let mut max_blocks = 0;
    let mut max_idle = 0;
    let mut last = None;
    let mut transitions = 0;
    let mut previous_pressure = 0;
    for round in 0..176 {
        let use_percent = match kind {
            "low" => 50,
            "moderate" => 83,
            "high" => 91,
            _ if round % 32 < 16 => 91,
            _ => 50,
        };
        let video = Some([4 * GIB, 2 * GIB, 6 * GIB, 6 * GIB * use_percent / 100]);
        let pressure = profile.update(8 * GIB, 9 * GIB, video, false);
        transitions += usize::from(pressure != previous_pressure);
        previous_pressure = pressure;
        let spare = if !packed {
            8
        } else if pressure & 2 != 0 {
            1
        } else {
            staging_spares(16 * GIB, 6 * GIB) as usize
        };
        let now = round * (REST + 1);
        // The previous slice is still owned until its copy is complete.
        // Advance the pool clock independently of GPU work.
        let began = Instant::now();
        let (piece, upload, _) = pool
            .take_ripe(BLOCK / 8, 512, now, Ripe::ALL, spare, Some(make))
            .unwrap();
        pool.reclaim(now, spare, true);
        let elapsed = began.elapsed().as_nanos() as u64;
        if let Some(last) = last.replace(piece) {
            pool.give(last, now);
        }
        let stamp = (round % 251 + 1) as u8;
        let list = host.new_list().expect("copy list");
        // SAFETY: this slice is ours until it is returned. D3D12 readback
        // is in COPY_DEST, the upload heap is in GENERIC_READ.
        unsafe {
            std::ptr::write_bytes(upload.1.add(piece.start as usize), stamp, 4096);
            list.list
                .CopyBufferRegion(&rb, 0, &upload.0, piece.start, 4096);
            list.list.Close().unwrap();
        }
        host.execute(&[&list]);
        progress();
        // SAFETY: execute waits for the GPU. Read back the full copied range.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut ptr)).unwrap();
            assert!(
                std::slice::from_raw_parts(ptr.cast::<u8>(), 4096)
                    .iter()
                    .all(|&x| x == stamp)
            );
            rb.Unmap(0, None);
        }
        if round >= 16 {
            let (_, shared) = memory_ok(host).expect("DXGI/system sample without a stop condition");
            let census = pool.census();
            max_shared = max_shared.max(shared / MIB);
            max_blocks = max_blocks.max(census.blocks);
            max_idle = max_idle.max(census.empty * BLOCK / MIB);
            latencies.push(elapsed);
        }
    }
    latencies.sort_unstable();
    let pct = |p: usize| latencies[(latencies.len() * p).div_ceil(100) - 1];
    eprintln!(
        "stage06 case={kind} samples={} alloc_trim_ns={:?} peak_blocks={max_blocks} peak_idle_mib={max_idle} peak_dxgi_nonlocal_mib={max_shared} simulated_transitions={transitions} blocks_released={} byte_mismatches=0",
        latencies.len(),
        [pct(50), pct(95), pct(99)],
        pool.released_blocks
    );
}
