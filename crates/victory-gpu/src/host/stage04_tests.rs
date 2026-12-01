//! Stage 04 CPU submission, refresh, comparison, lock-contention, overlap,
//! and D3D12 integrity tests & release benchmarks.

use super::*;
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

const MEM_WRITE_WATCH: u32 = 0x20_0000;

fn alloc_watched(len: usize) -> usize {
    // SAFETY: plain MEM_WRITE_WATCH allocation owned by caller and freed via `VirtualFree`.
    let p = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
    assert_ne!(p, 0, "VirtualAlloc(MEM_WRITE_WATCH, {len}) failed");
    p
}

fn make_shadow(ptr: usize, len: usize) -> Option<Arc<crate::shadow::Shadow>> {
    crate::shadow::register(ptr, ptr as u64, len as u64);
    crate::shadow::find(ptr as u64, len as u64)
}

fn map_readback(rb: &ID3D12Resource) -> *const u8 {
    let mut ptr = std::ptr::null_mut();
    // SAFETY: live readback buffer.
    unsafe { rb.Map(0, None, Some(&mut ptr)).expect("readback Map") };
    assert!(!ptr.is_null());
    ptr.cast::<u8>().cast_const()
}

#[test]
fn span_list_keeps_distant_ranges_disjoint_and_bounds_capacity() {
    let mut s = SpanList::default();
    // Two distant 4 KiB slices in a 174 MiB buffer: previously merged into one
    // 160 MiB bounding box!
    s.insert(0x0, 0x1000);
    s.insert(0x0A00_0000, 0x0A00_1000);
    assert_eq!(s.iter().len(), 2);
    assert!(s.contains(0x0, 0x1000));
    assert!(s.contains(0x0A00_0000, 0x0A00_1000));
    assert!(!s.contains(0x0500_0000, 0x0500_1000));
    assert_eq!(s.gap_bytes_saved(), (0x0A00_0000 - 0x1000) as u64);

    // Nearby range within `REFRESH_COALESCE_GAP` (128 KiB) merges cleanly.
    s.insert(0x2000, 0x4000);
    assert_eq!(s.iter().len(), 2);
    assert!(s.contains(0x0, 0x4000));

    // Stress > MAX_COPY_SPANS (8) distinct far ranges: stays bounded at 8 and
    // still contains every inserted interval.
    let mut wide = SpanList::default();
    let mut inserted = Vec::new();
    for i in 0..20usize {
        let from = i * (4 << 20);
        let to = from + 4096;
        wide.insert(from, to);
        inserted.push((from, to));
    }
    assert!(wide.iter().len() <= MAX_COPY_SPANS);
    for (from, to) in inserted {
        assert!(wide.contains(from, to), "bounded SpanList lost [{from:#x}, {to:#x})");
    }

    // `take_overlapping` removes only overlapping intervals.
    let taken = s.take_overlapping(0x0A00_0500, 0x0A00_0800);
    assert_eq!(taken.iter().collect::<Vec<_>>(), vec![&(0x0A00_0000, 0x0A00_1000)]);
    assert_eq!(s.iter().collect::<Vec<_>>(), vec![&(0x0, 0x4000)]);
}

#[test]
fn differs_ring_wraps_without_overlap_under_delayed_fences() {
    let mut ring = DiffersRing::default();
    const CAP: u32 = 262_144; // 1 MiB / 4 B
    let mut in_flight: std::collections::VecDeque<(u32, u32)> = std::collections::VecDeque::new();
    let mut wraps = 0u32;

    // Simulate 4,000 overlapping flights with delayed fences (up to 6 in flight at once).
    for step in 0..4_000u32 {
        let needed = 4_096 + (step % 7) * 512;
        assert!(!ring.is_low(CAP), "steady-state overlap should not trigger is_low at step {step}");
        let (start, wrapped) = ring.alloc(needed, CAP).expect("ring alloc must succeed");
        if wrapped {
            wraps += 1;
        }
        // Assert zero overlap with all live flights.
        for &(a, l) in &in_flight {
            assert!(a + l <= start || start + needed <= a, "overlap: [{a}, {}) vs [{start}, {})", a + l, start + needed);
        }
        in_flight.push_back((start, needed));
        // Delayed fence: release oldest once 6 are in flight, occasionally out-of-order.
        if in_flight.len() >= 6 {
            let released = if step % 13 == 0 {
                in_flight.remove(1).unwrap()
            } else {
                in_flight.pop_front().unwrap()
            };
            ring.free(released);
        }
    }
    assert!(wraps > 50, "expected many clean ring wraps without full drain, got {wraps}");
    while let Some(span) = in_flight.pop_front() {
        ring.free(span);
    }
    assert_eq!(ring.head, 0, "head resets cleanly when all flights land");
    assert!(!ring.is_low(CAP));

    // Filling > 50% live triggers `is_low`.
    let (a, _) = ring.alloc(CAP / 2 + 1024, CAP).unwrap();
    assert!(ring.is_low(CAP));
    ring.free((a, CAP / 2 + 1024));
    assert!(!ring.is_low(CAP));
}

#[test]
fn submit_latency_ring_computes_exact_percentiles() {
    let ring = SubmitLatencyRing::new();
    for v in 1..=100u64 {
        ring.record(v * 10);
    }
    let (n, avg, p50, p95, p99, max) = ring.take();
    assert_eq!(n, 100);
    assert_eq!(avg, 505);
    assert_eq!(p50, 500);
    assert_eq!(p95, 950);
    assert_eq!(p99, 990);
    assert_eq!(max, 1000);
    assert_eq!(ring.take(), (0, 0, 0, 0, 0, 0));
}

#[test]
fn join_ranges_inplace_matches_reference() {
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut input = Vec::new();
    for _ in 0..200 {
        let a = (next() % 4096) as usize;
        let len = (next() % 64) as usize;
        input.push((a, a + len));
    }
    let mut got = Vec::new();
    join_ranges(&mut got, input.iter().copied());
    // Reference merge.
    let mut expected: Vec<(usize, usize)> = input.into_iter().filter(|r| r.0 < r.1).collect();
    expected.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (from, to) in expected {
        match merged.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => merged.push((from, to)),
        }
    }
    assert_eq!(got, merged);
}

#[test]
fn narrow_title_written_range_preserves_unrelated_ahead_and_re_refreshes_written_bytes() {
    let Some(host) = host() else {
        return;
    };
    const LEN: usize = 2 * crate::watch::PAGE;
    let a_ptr = alloc_watched(LEN);
    let b_ptr = alloc_watched(LEN);
    let src_ptr = alloc_watched(LEN);
    // SAFETY: committed slices of LEN bytes.
    unsafe {
        std::slice::from_raw_parts_mut(a_ptr as *mut u8, LEN).fill(0xAA);
        std::slice::from_raw_parts_mut(b_ptr as *mut u8, LEN).fill(0xBB);
        std::slice::from_raw_parts_mut(src_ptr as *mut u8, LEN).fill(0xCC);
    }

    let Some(shadow_a) = make_shadow(a_ptr, LEN) else {
        unsafe {
            VirtualFree(a_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(b_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(src_ptr as *mut _, 0, MEM_RELEASE);
        }
        return;
    };
    let Some(shadow_b) = make_shadow(b_ptr, LEN) else {
        unsafe {
            VirtualFree(a_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(b_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(src_ptr as *mut _, 0, MEM_RELEASE);
        }
        return;
    };

    // Prime both buffers with `ask_once` and place both in `batch.ahead`.
    crate::watch::ask_once(&[(a_ptr, a_ptr + LEN), (b_ptr, b_ptr + LEN)]);
    let _ = shadow_a.update(a_ptr, LEN);
    let _ = shadow_b.update(b_ptr, LEN);

    let mut batch = Batch::default();
    let key_a = Arc::as_ptr(&shadow_a) as usize;
    let key_b = Arc::as_ptr(&shadow_b) as usize;
    batch.ahead.insert(key_a, SpanList::single(a_ptr, a_ptr + LEN));
    batch.ahead.insert(key_b, SpanList::single(b_ptr, b_ptr + LEN));

    // Narrow invalidation targeting only buffer A (`Step::Copy` into A).
    batch.title_written_range(a_ptr, LEN);
    assert!(!batch.ahead.contains_key(&key_a), "overlapping buffer A must be evicted from ahead");
    assert!(batch.ahead.contains_key(&key_b), "unrelated buffer B must remain cached in ahead");

    // Perform the copy into A and notify watch journal, then refresh A again.
    copy_mapped(a_ptr as *mut u8, src_ptr as *const u8, LEN, true);
    crate::watch::wrote(a_ptr, LEN);
    batch.add(&shadow_a, a_ptr, LEN);
    batch.add(&shadow_b, b_ptr, LEN); // should hit `ahead` and be skipped!
    assert_eq!(batch.refreshes.len(), 1, "only buffer A should be queued for refresh");
    batch.flush();
    crate::watch::ask_once_end();

    // Verify buffer A received every byte of 0xCC via host shadow GPU buffer readback.
    let Ok(list) = host.new_list() else {
        unsafe {
            VirtualFree(a_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(b_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(src_ptr as *mut _, 0, MEM_RELEASE);
        }
        return;
    };
    let Some(rb) = host.read_back_buffer(LEN as u64) else {
        unsafe {
            VirtualFree(a_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(b_ptr as *mut _, 0, MEM_RELEASE);
            VirtualFree(src_ptr as *mut _, 0, MEM_RELEASE);
        }
        return;
    };
    // SAFETY: closed copy command between live buffers of size LEN.
    unsafe {
        list.list.CopyBufferRegion(&rb, 0, &shadow_a.buffer, 0, LEN as u64);
    }
    list.close();
    host.execute_sync_internal(&list);
    let rb_ptr = map_readback(&rb);
    // SAFETY: `rb_ptr` maps `LEN` bytes after synchronous GPU completion.
    let gpu_bytes = unsafe { std::slice::from_raw_parts(rb_ptr, LEN) };
    assert!(gpu_bytes.iter().all(|&b| b == 0xCC), "GPU buffer A must hold newly copied 0xCC bytes");

    unsafe {
        VirtualFree(a_ptr as *mut _, 0, MEM_RELEASE);
        VirtualFree(b_ptr as *mut _, 0, MEM_RELEASE);
        VirtualFree(src_ptr as *mut _, 0, MEM_RELEASE);
    }
}

#[test]
fn deferred_reuse_and_step_flags_reset_cleanly() {
    let Some(host) = host() else {
        return;
    };
    let Ok(list) = host.new_list() else {
        return;
    };
    assert!(!list.has_step_flag(FLAG_COPY_OR_RUN));
    assert!(!list.has_step_flag(FLAG_GPU_WRITE));
    assert!(!list.has_step_flag(FLAG_WRITES));
    assert!(!list.has_step_flag(FLAG_PLACED));

    // Record several step types and verify flags set.
    let mut dst_word = 0u64;
    list.defer_write(&mut dst_word as *mut u64 as *mut u8, crate::queue::Written::Value(42), 8);
    list.defer(|| {});
    assert!(list.has_step_flag(FLAG_WRITES));
    assert!(list.has_step_flag(FLAG_COPY_OR_RUN));
    assert!(!list.has_step_flag(FLAG_GPU_WRITE));
    assert!(!list.has_step_flag(FLAG_PLACED));

    list.close();
    host.execute_sync_internal(&list);
    assert_eq!(dst_word, 42);

    // Reset must clear all step flags while reusing Deferred heap buffers.
    let reused_before = DEFERRED_REUSED.load(Ordering::Relaxed);
    list.reset();
    assert!(DEFERRED_REUSED.load(Ordering::Relaxed) > reused_before);
    assert_eq!(list.step_flags.load(Ordering::Relaxed), 0);
    assert!(list.deferred().copies.is_empty());
    assert!(list.deferred().writes.is_empty());

    // Second recording on the reused list must work cleanly.
    dst_word = 0;
    list.defer_write(&mut dst_word as *mut u64 as *mut u8, crate::queue::Written::Value(99), 8);
    assert!(list.has_step_flag(FLAG_WRITES));
    assert!(!list.has_step_flag(FLAG_COPY_OR_RUN));
    list.close();
    host.execute_sync_internal(&list);
    assert_eq!(dst_word, 99);
}

#[test]
fn gpu_write_readback_and_pixel_integrity_on_rtx() {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
    let Some(host) = host() else {
        return;
    };
    // 64x64 RGBA8 procedural pattern uploaded through a HostList and read back
    // from the GPU, checking every single pixel (4,096 pixels = 16,384 bytes).
    const W: u32 = 64;
    const H: u32 = 64;
    const ROW_PITCH: usize = (W as usize * 4).next_multiple_of(256);
    const TOTAL: usize = ROW_PITCH * H as usize;

    let Some((upload_buf, upload_ptr)) = host.upload_buffer(TOTAL as u64) else {
        return;
    };
    let Some(readback_buf) = host.read_back_buffer(TOTAL as u64) else {
        return;
    };
    let tex_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(W),
        Height: H,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut tex: Option<ID3D12Resource> = None;
    // SAFETY: valid D3D12 texture creation on live host device.
    let created = unsafe {
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &tex_desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut tex,
        )
    };
    assert!(created.is_ok(), "CreateCommittedResource failed: {created:?}");
    let tex = tex.unwrap();

    // Fill deterministic procedural RGBA8 pixels.
    let mut reference = vec![0u8; (W * H * 4) as usize];
    for y in 0..H {
        for x in 0..W {
            let r = ((x * 4 + y) & 0xFF) as u8;
            let g = ((y * 4 + x * 3) & 0xFF) as u8;
            let b = (((x ^ y) * 7) & 0xFF) as u8;
            let a = 0xFFu8;
            let px = [r, g, b, a];
            let ref_off = ((y * W + x) * 4) as usize;
            reference[ref_off..ref_off + 4].copy_from_slice(&px);
            let up_off = y as usize * ROW_PITCH + x as usize * 4;
            // SAFETY: within `TOTAL` upload mapping.
            unsafe {
                std::ptr::copy_nonoverlapping(px.as_ptr(), upload_ptr.add(up_off), 4);
            }
        }
    }

    let Ok(list) = host.new_list() else {
        return;
    };
    let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: 0,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Width: W,
            Height: H,
            Depth: 1,
            RowPitch: ROW_PITCH as u32,
        },
    };
    let dst_tex = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let src_up = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(upload_buf.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    };
    let dst_rb = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(readback_buf.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    };
    // SAFETY: live resources, valid states and footprints.
    unsafe {
        list.list.CopyTextureRegion(&dst_tex, 0, 0, 0, &src_up, None);
        list.list.ResourceBarrier(&[transition(&tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyTextureRegion(&dst_rb, 0, 0, 0, &dst_tex, None);
        let mut dst_tex = dst_tex;
        let mut src_up = src_up;
        let mut dst_rb = dst_rb;
        std::mem::ManuallyDrop::drop(&mut dst_tex.pResource);
        std::mem::ManuallyDrop::drop(&mut src_up.pResource);
        std::mem::ManuallyDrop::drop(&mut dst_rb.pResource);
    }
    list.close();
    host.execute_sync_internal(&list);

    let readback_ptr = map_readback(&readback_buf);
    // Pixel-for-pixel verification against procedural reference.
    let mut mismatches = 0usize;
    for y in 0..H {
        // SAFETY: `readback_ptr` maps `TOTAL` bytes after synchronous GPU completion.
        let rb_row = unsafe { std::slice::from_raw_parts(readback_ptr.add(y as usize * ROW_PITCH), (W * 4) as usize) };
        let ref_row = &reference[(y * W * 4) as usize..((y + 1) * W * 4) as usize];
        if rb_row != ref_row {
            mismatches += 1;
        }
    }
    assert_eq!(mismatches, 0, "pixel-by-pixel GPU readback mismatch on {mismatches} rows");
}

/// Stage 04 release A/B CPU benchmark: runs 10 alternating A-B-B-A rounds
/// comparing pre-Stage-04 baseline algorithms against Stage 04 optimizations
/// across unchanged refreshes, buffer diffs/scans, and ring overlap.
#[test]
#[ignore = "Stage 04 CPU A/B release benchmark: run with --release --ignored --nocapture"]
fn stage04_cpu_ab_benchmark() {
    const ROUNDS: usize = 10;

    fn pct(sorted: &[u64], num: usize, den: usize) -> u64 {
        let idx = (sorted.len() * num).div_ceil(den).saturating_sub(1).min(sorted.len() - 1);
        sorted[idx]
    }

    // -------------------------------------------------------------------------
    // Benchmark 1: 4,096 unchanged refreshes across 16 flushes/frame
    // Compares baseline (per-flush ask_ahead sort/filter + linear j.ahead scan +
    // bounding-box [min, max) gap scan) vs Stage 04 (KEPT short-circuit +
    // binary ahead_contains + SpanList disjoint intervals + lock-free pending).
    // -------------------------------------------------------------------------
    const BUF_COUNT: usize = 256;
    const BUF_LEN: usize = 2 * crate::watch::PAGE; // 128 KiB each = 32 MiB total
    assert!(host().is_some(), "no D3D12 host available");
    let mut mems = Vec::with_capacity(BUF_COUNT);
    let mut shadows = Vec::with_capacity(BUF_COUNT);
    let mut ranges = Vec::with_capacity(BUF_COUNT);
    for i in 0..BUF_COUNT {
        let p = alloc_watched(BUF_LEN);
        // SAFETY: committed slice.
        unsafe { std::slice::from_raw_parts_mut(p as *mut u8, BUF_LEN) }.fill((i & 0xFF) as u8);
        let s = make_shadow(p, BUF_LEN).expect("shadow");
        mems.push(p);
        shadows.push(s);
        ranges.push((p, p + BUF_LEN));
    }
    crate::watch::ask_once(&ranges);
    for (i, s) in shadows.iter().enumerate() {
        let _ = s.update(mems[i], BUF_LEN);
    }
    crate::watch::ask_once_end();

    // 16 MiB buffer with two distant 4 KiB refreshes (tests SpanList vs [min, max)).
    const BIG_LEN: usize = 16 << 20;
    let big_p = alloc_watched(BIG_LEN);
    let big_s = make_shadow(big_p, BIG_LEN).expect("big shadow");
    crate::watch::ask_once(&[(big_p, big_p + BIG_LEN)]);
    let _ = big_s.update(big_p, BIG_LEN);
    crate::watch::ask_once_end();

    let run_refresh_baseline = || -> (u64, u64) {
        let t0 = Instant::now();
        crate::watch::ask_once(&ranges);
        let mut scanned_bytes = 0u64;
        let mut ahead_sim: Vec<(usize, usize)> = ranges
            .iter()
            .map(|&(a, b)| (a / crate::watch::PAGE, b.div_ceil(crate::watch::PAGE)))
            .collect();
        ahead_sim.reverse();
        for _flush in 0..16 {
            let mut pieces: Vec<(usize, usize)> = ranges
                .iter()
                .filter(|r| r.0 < r.1)
                .map(|&(a, b)| (a / crate::watch::PAGE, b.div_ceil(crate::watch::PAGE)))
                .collect();
            pieces.sort_unstable();
            std::hint::black_box(&pieces);
            for (idx, s) in shadows.iter().enumerate() {
                let (from, to) = ranges[idx];
                let (pf, pl) = (from / crate::watch::PAGE, to.div_ceil(crate::watch::PAGE));
                let hit = ahead_sim.iter().any(|&(a, b)| a <= pf && pl <= b);
                std::hint::black_box(hit);
                assert!(s.nothing_new(from, to - from));
                scanned_bytes += (to - from) as u64;
            }
            let _ = big_s.nothing_new(big_p, BIG_LEN);
            scanned_bytes += BIG_LEN as u64;
        }
        crate::watch::ask_once_end();
        (t0.elapsed().as_micros() as u64, scanned_bytes)
    };

    let run_refresh_stage04 = || -> (u64, u64) {
        let t0 = Instant::now();
        crate::watch::ask_once(&ranges);
        let mut scanned_bytes = 0u64;
        let mut big_spans = SpanList::default();
        big_spans.insert(big_p, big_p + 4096);
        big_spans.insert(big_p + BIG_LEN - 4096, big_p + BIG_LEN);
        for _flush in 0..16 {
            if !crate::watch::is_kept() {
                crate::watch::ask_ahead(&ranges);
            }
            for (idx, s) in shadows.iter().enumerate() {
                let (from, to) = ranges[idx];
                assert!(s.nothing_new(from, to - from));
                scanned_bytes += (to - from) as u64;
            }
            for &(a, b) in big_spans.iter() {
                let _ = big_s.nothing_new(a, b - a);
                scanned_bytes += (b - a) as u64;
            }
        }
        crate::watch::ask_once_end();
        (t0.elapsed().as_micros() as u64, scanned_bytes)
    };

    let mut base_ref_us = Vec::with_capacity(ROUNDS);
    let mut opt_ref_us = Vec::with_capacity(ROUNDS);
    let (mut base_scanned, mut opt_scanned) = (0u64, 0u64);
    for r in 0..ROUNDS {
        if r % 2 == 0 {
            let (bu, bs) = run_refresh_baseline();
            let (ou, os) = run_refresh_stage04();
            base_ref_us.push(bu);
            opt_ref_us.push(ou);
            base_scanned = bs;
            opt_scanned = os;
        } else {
            let (ou, os) = run_refresh_stage04();
            let (bu, bs) = run_refresh_baseline();
            base_ref_us.push(bu);
            opt_ref_us.push(ou);
            base_scanned = bs;
            opt_scanned = os;
        }
    }
    base_ref_us.sort_unstable();
    opt_ref_us.sort_unstable();

    // -------------------------------------------------------------------------
    // Benchmark 2: 96 MiB CPU buffer comparison (scalar vs Stage 04 AVX2 +
    // lock-free `wide_each`)
    // -------------------------------------------------------------------------
    const CMP_BYTES: usize = 96 << 20;
    let mut buf_now = vec![0x42u8; CMP_BYTES];
    let buf_old = vec![0x42u8; CMP_BYTES];
    for p in (0..CMP_BYTES / crate::watch::PAGE).step_by(50) {
        buf_now[p * crate::watch::PAGE + 128] ^= 0xFF;
    }

    let run_cmp_baseline = || -> (u64, usize) {
        let t0 = Instant::now();
        let mut count = 0usize;
        let mut at = 0;
        while at < CMP_BYTES {
            let n = crate::watch::PAGE.min(CMP_BYTES - at);
            if buf_now[at..at + n] != buf_old[at..at + n] {
                count += 1;
            }
            at += n;
        }
        (t0.elapsed().as_micros() as u64, count)
    };
    let run_cmp_stage04 = || -> (u64, usize) {
        let t0 = Instant::now();
        let n_pieces = CMP_BYTES / crate::watch::PAGE;
        let chunks = n_pieces.div_ceil(16);
        let counts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counts_w = counts.clone();
        let now_p = buf_now.as_ptr() as usize;
        let old_p = buf_old.as_ptr() as usize;
        crate::shadow::wide_each(chunks, move |c| {
            let mut local = 0usize;
            let p_from = c * 16;
            let p_to = (p_from + 16).min(n_pieces);
            for p in p_from..p_to {
                let off = p * crate::watch::PAGE;
                // SAFETY: inside `buf_now` and `buf_old` for the duration of `wide_each`.
                let diff = unsafe { crate::safecopy::differ((now_p + off) as *const u8, (old_p + off) as *const u8, crate::watch::PAGE) };
                if diff {
                    local += 1;
                }
            }
            counts_w.fetch_add(local, Ordering::Relaxed);
        });
        (t0.elapsed().as_micros() as u64, counts.load(Ordering::Relaxed))
    };

    let mut base_cmp_us = Vec::with_capacity(ROUNDS);
    let mut opt_cmp_us = Vec::with_capacity(ROUNDS);
    for r in 0..ROUNDS {
        if r % 2 == 0 {
            let (bu, bc) = run_cmp_baseline();
            let (ou, oc) = run_cmp_stage04();
            assert_eq!(bc, oc, "comparison piece count mismatch!");
            base_cmp_us.push(bu);
            opt_cmp_us.push(ou);
        } else {
            let (ou, oc) = run_cmp_stage04();
            let (bu, bc) = run_cmp_baseline();
            assert_eq!(bc, oc, "comparison piece count mismatch!");
            base_cmp_us.push(bu);
            opt_cmp_us.push(ou);
        }
    }
    base_cmp_us.sort_unstable();
    opt_cmp_us.sort_unstable();

    // -------------------------------------------------------------------------
    // Benchmark 3: `DiffersRing` vs monotonic `taken` GPU pipeline drains
    // across 500 overlapping flights (each 8,192 pieces = 32 KiB in differs)
    // -------------------------------------------------------------------------
    const CAP: u32 = 262_144;
    let (mut mono_taken, mut mono_drains) = (0u32, 0u32);
    let mut ring = DiffersRing::default();
    let mut ring_q: std::collections::VecDeque<(u32, u32)> = std::collections::VecDeque::new();
    let (mut ring_drains, mut ring_wraps) = (0u32, 0u32);
    for _ in 0..500 {
        let need = 8_192u32;
        if u64::from(mono_taken) * 8 > u64::from(CAP) * 4 {
            mono_drains += 1;
            mono_taken = 0;
        }
        mono_taken += need;

        if ring.is_low(CAP) {
            ring_drains += 1;
            while let Some(s) = ring_q.pop_front() {
                ring.free(s);
            }
        }
        let (st, w) = ring.alloc(need, CAP).unwrap();
        if w {
            ring_wraps += 1;
        }
        ring_q.push_back((st, need));
        if ring_q.len() >= 4 {
            let old = ring_q.pop_front().unwrap();
            ring.free(old);
        }
    }

    println!(
        "STAGE04_CPU_AB_REFRESH: base_p50_us={} base_p95_us={} base_p99_us={} opt_p50_us={} opt_p95_us={} opt_p99_us={} base_scanned_kib={} opt_scanned_kib={}",
        pct(&base_ref_us, 50, 100),
        pct(&base_ref_us, 95, 100),
        pct(&base_ref_us, 99, 100),
        pct(&opt_ref_us, 50, 100),
        pct(&opt_ref_us, 95, 100),
        pct(&opt_ref_us, 99, 100),
        base_scanned >> 10,
        opt_scanned >> 10,
    );
    println!(
        "STAGE04_CPU_AB_COMPARE_96MIB: base_p50_us={} base_p95_us={} base_p99_us={} opt_p50_us={} opt_p95_us={} opt_p99_us={}",
        pct(&base_cmp_us, 50, 100),
        pct(&base_cmp_us, 95, 100),
        pct(&base_cmp_us, 99, 100),
        pct(&opt_cmp_us, 50, 100),
        pct(&opt_cmp_us, 95, 100),
        pct(&opt_cmp_us, 99, 100),
    );
    println!(
        "STAGE04_OVERLAP_DIFFERS_RING: flights=500 baseline_forced_gpu_drains={mono_drains} stage04_forced_gpu_drains={ring_drains} ring_wraps={ring_wraps}"
    );

    for p in mems {
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }
    unsafe { VirtualFree(big_p as *mut _, 0, MEM_RELEASE) };
}

/// Stage 04 RTX 3050 D3D12 end-to-end submission benchmark: records thousands
/// of refreshes and copy commands across 16 lists x 48 rounds, verifying
/// byte-for-byte GPU output and printing active CPU prep P50/P95/P99, round
/// P50/P95/P99, optimization counters, and DXGI VRAM.
#[test]
#[ignore = "Stage 04 RTX 3050 D3D12 release benchmark: run with --release --ignored --nocapture"]
fn stage04_d3d12_submission_benchmark() {
    let Some(host) = host() else {
        panic!("no D3D12 host available");
    };
    const LISTS: usize = 16;
    const BUFFERS: usize = 128;
    const BUF_LEN: usize = crate::watch::PAGE; // 64 KiB each = 8 MiB working set
    const ROUNDS: usize = 48;
    const WARMUP: usize = 8;

    let mut mems = Vec::with_capacity(BUFFERS);
    let mut shadows = Vec::with_capacity(BUFFERS);
    for i in 0..BUFFERS {
        let p = alloc_watched(BUF_LEN);
        unsafe { std::slice::from_raw_parts_mut(p as *mut u8, BUF_LEN) }.fill((i as u8).wrapping_mul(3).wrapping_add(1));
        shadows.push(make_shadow(p, BUF_LEN).expect("shadow"));
        mems.push(p);
    }

    let lists: Vec<HostList> = (0..LISTS).map(|_| host.new_list().expect("list")).collect();
    let rb_buf = host.read_back_buffer(BUF_LEN as u64).expect("readback");
    let rb_ptr = map_readback(&rb_buf);
    let vram_start = host.video_memory().map(|v| v[1] >> 20).unwrap_or(0);
    let mut vram_peak = vram_start;

    let mut prep_us = Vec::with_capacity(ROUNDS - WARMUP);
    let mut total_us = Vec::with_capacity(ROUNDS - WARMUP);
    for round in 0..ROUNDS {
        // Mutate 2 buffers per round (~1.5% dirty rate among 128 buffers = 2,048 refreshes/round).
        let dirty_a = round % BUFFERS;
        let dirty_b = (round * 7 + 13) % BUFFERS;
        let expected_byte = ((round + 1) & 0xFF) as u8;
        unsafe {
            std::slice::from_raw_parts_mut(mems[dirty_a] as *mut u8, BUF_LEN).fill(expected_byte);
            std::slice::from_raw_parts_mut(mems[dirty_b] as *mut u8, 4096).fill(expected_byte ^ 0x5A);
        }

        let t_round = Instant::now();
        for (li, list) in lists.iter().enumerate() {
            if round > 0 {
                list.reset();
            }
            for (bi, shadow) in shadows.iter().enumerate() {
                shadow.refresh(list, mems[bi] as u64, BUF_LEN as u64);
            }
            if li == LISTS - 1 {
                unsafe {
                    list.list.CopyBufferRegion(&rb_buf, 0, &shadows[dirty_a].buffer, 0, BUF_LEN as u64);
                }
            }
            list.close();
        }
        let t_prep = Instant::now();
        let refs: Vec<&HostList> = lists.iter().collect();
        let _ = host.submit(&refs, &[], false);
        let round_elapsed = t_round.elapsed().as_micros() as u64;
        let submit_elapsed = t_prep.elapsed().as_micros() as u64;

        let gpu_slice = unsafe { std::slice::from_raw_parts(rb_ptr, BUF_LEN) };
        assert!(
            gpu_slice.iter().all(|&b| b == expected_byte),
            "round {round}: GPU buffer mismatch on mutated buffer {dirty_a}"
        );

        if let Some(v) = host.video_memory() {
            vram_peak = vram_peak.max(v[1] >> 20);
        }
        if round >= WARMUP {
            prep_us.push(submit_elapsed);
            total_us.push(round_elapsed);
        }
    }

    prep_us.sort_unstable();
    total_us.sort_unstable();
    let pct = |s: &[u64], num: usize, den: usize| s[(s.len() * num).div_ceil(den).saturating_sub(1).min(s.len() - 1)];
    let vram_end = host.video_memory().map(|v| v[1] >> 20).unwrap_or(0);
    let adaptive = crate::residency::adaptive();
    let sopt = SUBMIT_OPT_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
    let shopt = crate::shadow::SHADOW_OPT_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
    let wopt = crate::watch::WATCH_OPT_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
    let reused = DEFERRED_REUSED.load(Ordering::Relaxed);
    println!(
        "STAGE04_D3D12_BENCH: adaptive={adaptive} rounds={} refreshes_per_round={} \
         submit_p50_us={} submit_p95_us={} submit_p99_us={} \
         round_p50_us={} round_p95_us={} round_p99_us={} \
         vram_start_mb={vram_start} vram_peak_mb={vram_peak} vram_end_mb={vram_end} \
         ask_ahead_skipped={} air_clones_skipped={} pending_locks_saved={} watch_dedup={} deferred_reused={} verified_bytes={}",
        ROUNDS - WARMUP,
        LISTS * BUFFERS,
        pct(&prep_us, 50, 100),
        pct(&prep_us, 95, 100),
        pct(&prep_us, 99, 100),
        pct(&total_us, 50, 100),
        pct(&total_us, 95, 100),
        pct(&total_us, 99, 100),
        sopt[2],
        sopt[4],
        shopt[0],
        wopt[1],
        reused,
        ROUNDS * BUF_LEN,
    );

    for p in mems {
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }
}
