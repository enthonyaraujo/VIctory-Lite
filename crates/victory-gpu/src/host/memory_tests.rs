use super::*;

#[test]
fn a_postponed_upload_is_eligible_for_required_use_in_the_same_list() {
    let Some(host) = host() else { return };
    let list = host.new_list().unwrap();
    for prior_use in [false, true] {
        let resource = if prior_use { 101 } else { 102 };
        let mip = resource + 1000;
        if prior_use {
            assert!(list.first_use(resource));
        }
        assert!(list.first_use(mip));
        let inserted = list.first_use(resource);
        list.retry_texture_use(mip, inserted.then_some(resource));
        assert!(list.first_use(mip));
        assert_eq!(list.used(resource), prior_use);
    }
}

#[test]
fn required_failure_is_reported_once_per_recording_across_concurrent_lists() {
    let Some(host) = host() else { return };
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let list = host.new_list().unwrap();
                let mut calls = 0;
                let oom = windows::Win32::Foundation::E_OUTOFMEMORY;
                for _ in 0..126 {
                    assert!(
                        list.required::<()>(|| {
                            calls += 1;
                            Err(windows::core::Error::from_hresult(oom))
                        })
                        .is_none()
                    );
                }
                assert_eq!(calls, 1);
                assert_eq!(list.recording_status(), oom.0);
                list.close();
                list.reset();
                assert_eq!(list.required(|| Ok(42)), Some(42));
            });
        }
    });
}

#[test]
fn pressured_scratch_survives_a_delayed_gpu_copy() {
    let Some(host) = host() else { return };
    let list = host.new_list().unwrap();
    let bytes = 160 << 10;
    let (first, a, src) = list.scratch_at_pressure(bytes, 3).unwrap();
    let (second, b, other) = list.scratch_at_pressure(bytes, 3).unwrap();
    let back = list.required_readback(host, bytes * 2).unwrap();
    // SAFETY: the list owns both non-overlapping mapped ranges. All
    // resources and both fences stay live until the completion signal.
    unsafe {
        src.write_bytes(0xa5, bytes as usize);
        other.write_bytes(0x5a, bytes as usize);
        list.list.CopyBufferRegion(&back, 0, &first, a, bytes);
        list.list.CopyBufferRegion(&back, bytes, &second, b, bytes);
        list.list.Close().unwrap();
        let queue: ID3D12CommandQueue = host
            .device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap();
        let gate: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let done: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Wait(&gate, 1).unwrap();
        queue.ExecuteCommandLists(&[Some(list.list.cast().unwrap())]);
        queue.Signal(&done, 1).unwrap();
        let pending = done.GetCompletedValue();
        gate.Signal(1).unwrap();
        done.SetEventOnCompletion(1, HANDLE::default()).unwrap();
        assert_eq!(pending, 0);
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).unwrap();
        let data = std::slice::from_raw_parts(mapped.cast::<u8>(), 2 * bytes as usize);
        let correct = data[..bytes as usize].iter().all(|&b| b == 0xa5)
            && data[bytes as usize..].iter().all(|&b| b == 0x5a);
        back.Unmap(0, None);
        assert!(correct);
    }
}

#[test]
#[ignore = "D3D12 scratch allocation comparison on the selected local adapter"]
fn scratch_allocation_comparison() {
    run_scratch_comparison(36, false, false);
}

#[test]
#[ignore = "sustained D3D12 validation through changing pressure"]
fn scratch_pressure_cycles() {
    run_scratch_comparison(2400, true, false);
}

fn run_scratch_comparison(rounds: u64, cycling: bool, mixed: bool) {
    let host = host().expect("D3D12 adapter required");
    // Keep every list live through the sample. Both requests are used
    // in full and neither fits the tail after the other.
    let adaptive = crate::residency::adaptive();
    const BYTES: u64 = 160 << 10;
    const SLICES: u64 = 64;
    assert!(scratch_pool(), "comparison requires the scratch pool");
    let back = host.read_back_buffer(BYTES * SLICES).unwrap();
    if let Some(adapter) = &host.adapter {
        // SAFETY: queries the live adapter used to create this device.
        let desc = unsafe { adapter.GetDesc1() }.unwrap();
        let name = String::from_utf16_lossy(&desc.Description);
        eprintln!("adapter={}", name.trim_end_matches(char::from(0)));
    }
    // SAFETY: a new, initially unsignalled fence for this benchmark alone.
    let done: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    for round in 0..rounds {
        let pressure = match (adaptive, cycling) {
            (false, _) => 0,
            (true, false) => 2,
            (true, true) => [0, 1, 2, 3, 2, 1][(round / 20 % 6) as usize],
        };
        if mixed && round % 120 == 60 { trim_spare_chunks(); }
        let began = std::time::Instant::now();
        let allocations = MADE[0].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        let mut commands = Vec::new();
        for i in 0..32 {
            let list = host.new_list().unwrap();
            for j in 0..2 {
                let index = 2 * i + j;
                let requested = if mixed { BYTES << ((index + round) % 4) } else { BYTES };
                let (source, offset, data) = list.scratch_at_pressure(requested, pressure).unwrap();
                assert!(offset.is_multiple_of(256));
                // SAFETY: this mapped source range is unique to the list and
                // the destination range is disjoint from all other copies.
                unsafe {
                    data.write_bytes((index + round) as u8, BYTES as usize);
                    list.list
                        .CopyBufferRegion(&back, index * BYTES, &source, offset, BYTES);
                }
            }
            list.close();
            commands.push(Some(list.list.cast().unwrap()));
            lists.push(list);
        }
        let submit = std::time::Instant::now();
        // SAFETY: every list is closed. The CPU keeps all recording
        // owners through the fence and reads back only after it signals.
        unsafe {
            host.queue.ExecuteCommandLists(&commands);
            host.queue.Signal(&done, round + 1).unwrap();
        }
        let wait = std::time::Instant::now();
        // SAFETY: null event requests a synchronous wait for this value.
        unsafe { done.SetEventOnCompletion(round + 1, HANDLE::default()) }.unwrap();
        let finished = std::time::Instant::now();
        let bytes: u64 = lists.iter().map(HostList::scratch_kept).sum();
        let (ws, private) = panel::process_memory();
        let mem = crate::residency::host_memory_snapshot().unwrap();
        eprintln!(
            "scratch round={round} pressure={pressure} bytes={bytes} elapsed_us={} submit_us={} wait_us={} allocations={} private={private} ws={ws} physical={} commit={} dxgi={:?}",
            (finished - began).as_micros(),
            (wait - submit).as_micros(),
            (finished - wait).as_micros(),
            MADE[0].load(Ordering::Relaxed) - allocations,
            mem.phys_free,
            mem.commit_free,
            host.video_memory()
        );
        if !mixed {
            let small = 32 * (SCRATCH_FIRST + SCRATCH_FIRST);
            let conventional = 32 * (SCRATCH_FIRST + SCRATCH_CHUNK);
            if adaptive && cycling && pressure < 2 {
                // Normal pressure can borrow a smaller idle chunk that fits
                // the actual request when its preferred 4 MiB class is empty.
                assert!((small..=conventional).contains(&bytes));
            } else {
                assert_eq!(bytes, if pressure < 2 { conventional } else { small });
            }
        }
        if round + 1 == rounds || (cycling && round % 20 == 19) {
            // SAFETY: the last submission has completed. The mapped range
            // covers exactly the SLICES destinations allocated above.
            unsafe {
                let mut mapped = std::ptr::null_mut();
                back.Map(0, None, Some(&mut mapped)).unwrap();
                let data =
                    std::slice::from_raw_parts(mapped.cast::<u8>(), (BYTES * SLICES) as usize);
                let correct = data
                    .chunks_exact(BYTES as usize)
                    .enumerate()
                    .all(|(i, part)| part.iter().all(|&b| b == (i as u64 + round) as u8));
                back.Unmap(0, None);
                assert!(correct);
            }
        }
    }
    eprintln!("scratch counters {:?}", SCRATCH_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed)));
}

#[test]
fn recovered_transfer_keeps_the_recording_submittable() {
    let Some(host) = host() else { return };
    let list = host.new_list().unwrap();
    let mut calls = 0;
    let mut reports = 0;
    let transfer = list.required(|| crate::residency::recover_transfer(
        || {
            calls += 1;
            if calls == 1 {
                Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY))
            } else {
                host.try_read_back_buffer(4096)
            }
        },
        || 4096, // Inject a successful reclaim without exhausting the machine.
        |_| reports += 1,
    ));
    assert!(transfer.is_some());
    assert_eq!((calls, reports, list.recording_status()), (2, 1, 0));
    list.close();
    host.execute_sync_internal(&list);
}

#[test]
fn invalid_submission_stops_before_queue_execution() {
    const CHILD: &str = "VICTORY_TEST_INVALID_SUBMISSION";
    if std::env::var_os(CHILD).is_some() {
        let host = host().expect("D3D12 adapter required");
        let list = host.new_list().unwrap();
        let oom = windows::Win32::Foundation::E_OUTOFMEMORY;
        assert!(list.required::<()>(|| Err(windows::core::Error::from_hresult(oom))).is_none());
        list.close();
        on_failure(|reason| {
            assert!(reason.contains("incomplete recording after allocation error 0x8007000e"));
            std::process::exit(86);
        });
        host.execute_sync_internal(&list);
        panic!("invalid submission returned");
    }
    if host().is_none() {
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "host::adaptive_memory_tests::invalid_submission_stops_before_queue_execution", "--nocapture"])
        .env(CHILD, "1")
        .env("VICTORY_ADAPTIVE_MEMORY", "1")
        .output().unwrap();
    assert_eq!(output.status.code(), Some(86), "{}", String::from_utf8_lossy(&output.stderr));
}


#[test]
fn adaptive_memory_is_explicitly_opt_in() {
    const CHILD: &str = "VICTORY_TEST_ADAPTIVE_DEFAULT";
    if let Ok(expected) = std::env::var(CHILD) {
        assert_eq!(crate::residency::adaptive(), expected == "1");
        return;
    }
    for mode in [None, Some("0"), Some("1")] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "host::adaptive_memory_tests::adaptive_memory_is_explicitly_opt_in"])
            .env_remove("VICTORY_ADAPTIVE_MEMORY").env(CHILD, mode.unwrap_or("0"));
        if let Some(value) = mode { command.env("VICTORY_ADAPTIVE_MEMORY", value); }
        assert!(command.status().unwrap().success());
    }
}

#[test]
#[ignore = "D3D12 mixed scratch sizes with periodic stock recovery"]
fn scratch_mixed_recovery() {
    run_scratch_comparison(720, true, true);
}
