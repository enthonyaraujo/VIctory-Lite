use super::*;
use crate::residency::{Profile, staging_spares};
use std::cell::{Cell, RefCell};
use std::time::Instant;

#[test]
fn stage062_recycle_leaves_unconfirmed_slices_in_quarantine() {
    let mut pool = Pool::new(1);
    let (done, ..) = pool.take(BLOCK / 2, 512, 0, || Some(1)).unwrap();
    let (unknown, ..) = pool.take(BLOCK / 2, 512, 0, || None).unwrap();
    pool.give(unknown, 0);
    pool.recycle_completed(done);
    let (again, _, used) = pool.take(BLOCK / 2, 512, 1, || None).unwrap();
    assert_eq!(again, done);
    assert!(used);
    assert!(pool.take(512, 512, REST - 1, || None).is_none());
    assert_eq!(pool.take(BLOCK / 2, 512, REST, || None).unwrap().0, unknown);
}

/// Release workload with synthetic pressure and clock. Real COPY queue,
/// backing allocations and fences. Run with the external system/DXGI guard.
#[test]
#[ignore = "requires idle D3D12 adapter and external system/DXGI watchdog"]
fn stage062_staging_release_benchmark() {
    use crate::residency::system_memory;
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    let ([ram, _], [commit, _]) = system_memory().expect("system memory");
    assert!(ram >= 4 * GIB && commit >= 6 * GIB);
    let host = crate::host::host().expect("D3D12 host");
    let adaptive = crate::residency::adaptive();
    let experimental = crate::residency::experimental();
    // SAFETY: regular COPY objects and a readback resource retained throughout.
    let (queue, allocator, list, fence) = unsafe {
        let queue: ID3D12CommandQueue = host
            .device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })
            .unwrap();
        let allocator: ID3D12CommandAllocator = host
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
            .unwrap();
        let list: ID3D12GraphicsCommandList = host
            .device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)
            .unwrap();
        list.Close().unwrap();
        (
            queue,
            allocator,
            list,
            host.device
                .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
                .unwrap(),
        )
    };
    let readback = host.read_back_buffer(4 * 4096).expect("readback");
    let mut value = 0;
    for case in ["fixed", "variable", "burst"] {
        let mut profile = Profile::default();
        let mut pool = Pool::new(8);
        pool.pack = experimental;
        let created = Cell::new(0);
        let creates_us = RefCell::new(Vec::new());
        let make = || {
            let started = Instant::now();
            let (buffer, data) = host.upload_buffer(BLOCK).unwrap_or_else(|| {
                eprintln!("upload allocation failure; stopping");
                std::process::exit(87);
            });
            created.set(created.get() + 1);
            creates_us
                .borrow_mut()
                .push(started.elapsed().as_micros() as u64);
            Some(Upload(buffer, data))
        };
        pool.add(make().unwrap(), 0);
        let mut pending = VecDeque::new();
        let (mut next, mut verified, mut denied) = (0usize, 0usize, 0usize);
        let mut max_wait = 0u64;
        let (mut max_rest, mut max_backing) = (0, 0);
        let mut latencies = Vec::new();
        for round in 0..145 {
            let now = round * 250;
            let high = round < 96 && (case == "fixed" || (case == "variable" && round % 24 < 12));
            let pressure = profile.update(
                8 * GIB,
                9 * GIB,
                Some([
                    4 * GIB,
                    2 * GIB,
                    6 * GIB,
                    if high { 6 * GIB * 91 / 100 } else { 3 * GIB },
                ]),
                false,
            );
            let blocked = experimental && pressure & 2 != 0;
            let spare = if !experimental {
                8
            } else if blocked {
                1
            } else {
                staging_spares(16 * GIB, 6 * GIB) as usize
            };
            let requests = if round >= 96 {
                0
            } else if case == "burst" && round % 12 < 3 {
                10
            } else {
                2
            };
            for _ in 0..requests {
                next += 1;
                pending.push_back((next, now));
            }
            let began = Instant::now();
            let mut jobs = Vec::new();
            while jobs.len() < 4
                && let Some(&(id, since)) = pending.front()
            {
                let bytes = (4 + id as u64 % 5) * MIB;
                let allocation = pool.admit_staging(
                    (id, 1),
                    bytes,
                    now,
                    spare,
                    adaptive && high,
                    (!blocked).then_some(make),
                );
                let Ok(Some((piece, upload, _))) = allocation else {
                    denied += 1;
                    break;
                };
                max_wait = max_wait.max(now - since);
                pending.pop_front();
                jobs.push((piece, upload, (id % 251 + 1) as u8));
            }
            if !jobs.is_empty() {
                value += 1;
                // SAFETY: each job exclusively owns an aligned slice. The
                // preceding batch completed before resetting either object.
                unsafe {
                    allocator.Reset().unwrap();
                    list.Reset(&allocator, None).unwrap();
                    for (i, (piece, upload, stamp)) in jobs.iter().enumerate() {
                        std::ptr::write_bytes(upload.1.add(piece.start as usize), *stamp, 4096);
                        list.CopyBufferRegion(
                            &readback,
                            i as u64 * 4096,
                            &upload.0,
                            piece.start,
                            4096,
                        );
                    }
                    list.Close().unwrap();
                    queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                    queue.Signal(&fence, value).unwrap();
                    fence
                        .SetEventOnCompletion(value, Default::default())
                        .unwrap();
                    let completed = fence.GetCompletedValue();
                    assert!(
                        completed != u64::MAX && completed >= value,
                        "copy fence lost"
                    );
                    let mut ptr = std::ptr::null_mut();
                    readback.Map(0, None, Some(&mut ptr)).unwrap();
                    for (i, (_, _, stamp)) in jobs.iter().enumerate() {
                        let bytes =
                            std::slice::from_raw_parts(ptr.cast::<u8>().add(i * 4096), 4096);
                        assert!(bytes.iter().all(|byte| byte == stamp));
                    }
                    readback.Unmap(0, None);
                }
                for (piece, _, _) in jobs {
                    if experimental {
                        pool.recycle_completed(piece);
                    } else {
                        pool.give(piece, now);
                    }
                    verified += 1;
                }
            }
            pool.reclaim(now, spare, true);
            if (16..96).contains(&round) {
                latencies.push(began.elapsed().as_micros() as u64);
            }
            max_rest = max_rest.max(pool.resting_bytes / MIB);
            max_backing = max_backing.max(pool.blocks() as u64 * (BLOCK / MIB));
            if round >= 96 && pending.is_empty() {
                break;
            }
        }
        assert!(
            pending.is_empty(),
            "{case}: failed to recover after pressure"
        );
        assert_eq!(next, verified);
        latencies.sort_unstable();
        let pct = |p: usize| latencies[(latencies.len() * p).div_ceil(100) - 1];
        let creates_us = creates_us.into_inner();
        println!(
            "stage062 case={case} adaptive={adaptive} residency={experimental} rounds={} round_us={:?} backing_mib={max_backing} resting_mib={max_rest} blocks_created={} alloc_us={} deferred_attempts={denied} max_queue_ms={max_wait} verified={verified}",
            latencies.len(),
            [pct(50), pct(95), pct(99)],
            created.get(),
            creates_us.iter().sum::<u64>()
        );
    }
}
