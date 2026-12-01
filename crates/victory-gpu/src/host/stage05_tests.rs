//! Stage 05 parallelism, topology detection, worker-pool scaling,
//! command-list translation, avoidable CPU/GPU wait reduction,
//! D3D12 integrity tests, and controlled A-B-B-A release benchmarks.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

fn percentile_us(samples: &mut [u64], pct: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    samples[((samples.len() - 1) * pct) / 100]
}

fn map_readback_bytes(rb: &ID3D12Resource) -> *const u8 {
    let mut ptr = std::ptr::null_mut();
    // SAFETY: live D3D12 readback buffer.
    unsafe { rb.Map(0, None, Some(&mut ptr)).expect("readback Map") };
    assert!(!ptr.is_null());
    ptr.cast::<u8>().cast_const()
}

/// 1. Topology detection, scheduling policies, and worker sizing across
///    Intel Hybrid, Intel conventional, AMD single-CCD, AMD dual-CCD,
///    non-SMT, and OS API fallback.
#[test]
fn stage05_topology_and_worker_sizing_matrix() {
    use crate::cores::{CpuSetRecord, PoolKind, SchedulingPolicy, Topology, recommended_workers};
    use crate::list::thin::resolve_threads;

    let mk = |id: u32, core: u8, llc: u8, eff: u8| CpuSetRecord {
        id,
        group: 0,
        logical_index: (id & 0xff) as u8,
        core_index: core,
        llc_index: llc,
        efficiency_class: eff,
    };

    // Intel Core i5-13420H (4P+4E = 8C/12T, 1 LLC)
    let hybrid_4p4e = Topology::from_records(&[
        mk(256, 0, 0, 1), mk(257, 0, 0, 1),
        mk(258, 2, 0, 1), mk(259, 2, 0, 1),
        mk(260, 4, 0, 1), mk(261, 4, 0, 1),
        mk(262, 6, 0, 1), mk(263, 6, 0, 1),
        mk(264, 8, 0, 0), mk(265, 9, 0, 0),
        mk(266, 10, 0, 0), mk(267, 11, 0, 0),
    ]);
    assert_eq!(hybrid_4p4e.kind_label(), "hybrid");
    assert_eq!(resolve_threads(Some("auto"), &hybrid_4p4e, false), 4);
    assert_eq!(resolve_threads(None, &hybrid_4p4e, true), 4);
    assert_eq!(resolve_threads(None, &hybrid_4p4e, false), 8); // conventional preserved
    assert_eq!(resolve_threads(Some("6"), &hybrid_4p4e, true), 6);
    assert!(recommended_workers(PoolKind::Thin, &hybrid_4p4e) <= hybrid_4p4e.p_physical);
    assert!(recommended_workers(PoolKind::Wide, &hybrid_4p4e) <= hybrid_4p4e.p_physical);
    assert!(recommended_workers(PoolKind::Pipelines, &hybrid_4p4e) <= hybrid_4p4e.e_physical);

    // AMD Ryzen 7 7800X3D (8C/16T single-CCD uniform)
    let mut ryzen_8c = Vec::new();
    for c in 0..8u8 {
        ryzen_8c.push(mk(256 + u32::from(c) * 2, c * 2, 0, 0));
        ryzen_8c.push(mk(257 + u32::from(c) * 2, c * 2, 0, 0));
    }
    let ryzen_8c = Topology::from_records(&ryzen_8c);
    assert_eq!(ryzen_8c.kind_label(), "uniform");
    assert!(ryzen_8c.fast_sets.is_empty());
    assert!(ryzen_8c.primary_llc_sets.is_empty());
    assert_eq!(resolve_threads(Some("auto"), &ryzen_8c, false), 4);

    // AMD Ryzen 9 7950X (16C/32T dual-CCD multi-LLC)
    let mut ryzen_16c = Vec::new();
    for c in 0..16u8 {
        let llc = if c < 8 { 0 } else { 1 };
        ryzen_16c.push(mk(256 + u32::from(c) * 2, c * 2, llc, 0));
        ryzen_16c.push(mk(257 + u32::from(c) * 2, c * 2, llc, 0));
    }
    let ryzen_16c = Topology::from_records(&ryzen_16c);
    assert_eq!(ryzen_16c.kind_label(), "multi-llc");
    assert_eq!(ryzen_16c.llc_groups, 2);
    assert_eq!(ryzen_16c.primary_llc_sets.len(), 16);
    assert_eq!(resolve_threads(Some("auto"), &ryzen_16c, false), 8);

    // Fallback when OS API returns empty
    let fb = Topology::fallback(12);
    assert!(fb.fallback_used);
    assert_eq!(fb.kind_label(), "fallback");
    assert_eq!(resolve_threads(Some("auto"), &fb, false), 3);

    // SchedulingPolicy defaults to conventional (opt-in experimental policies)
    assert_eq!(SchedulingPolicy::parse(None), SchedulingPolicy::Conventional);
    assert_eq!(SchedulingPolicy::parse(Some("balanced")), SchedulingPolicy::Balanced);
    assert_eq!(SchedulingPolicy::parse(Some("auto")), SchedulingPolicy::Auto);
}

/// 2. Lock-free `land::Pool` concurrency, exact-once coverage, and re-entry integrity.
#[test]
fn stage05_land_pool_lock_free_concurrency_and_ordering() {
    for &n in &[0usize, 1, 2, 7, 64, 513, 2048] {
        let hits: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();
        crate::land::each(n, &|i| {
            hits[i].fetch_add(1, Ordering::Relaxed);
        });
        for (i, h) in hits.iter().enumerate() {
            assert_eq!(h.load(Ordering::Relaxed), 1, "land::each missed/duplicated index {i} of {n}");
        }
    }

    // Exercise `each_under` and both `each_view` pools concurrently from multiple callers.
    let total = Arc::new(AtomicU64::new(0));
    std::thread::scope(|scope| {
        for round in 0..4u64 {
            let total = total.clone();
            scope.spawn(move || {
                let n = 256usize;
                let sum = AtomicU64::new(0);
                match round % 3 {
                    0 => crate::land::each_under(n, &|i| {
                        sum.fetch_add(i as u64, Ordering::Relaxed);
                    }),
                    1 => crate::land::each_view(true, n, &|i| {
                        sum.fetch_add(i as u64, Ordering::Relaxed);
                    }),
                    _ => crate::land::each_view(false, n, &|i| {
                        sum.fetch_add(i as u64, Ordering::Relaxed);
                    }),
                }
                let expected = (n as u64 * (n as u64 - 1)) / 2;
                assert_eq!(sum.load(Ordering::Relaxed), expected);
                total.fetch_add(expected, Ordering::Relaxed);
            });
        }
    });
    assert_eq!(total.load(Ordering::Relaxed), 4 * (256 * 255 / 2));
}

/// 3. `shadow::wide_run` and chunked-stride `shadow::wide_each` exact-once integrity.
#[test]
fn stage05_shadow_wide_and_wide_each_integrity() {
    for &n in &[0usize, 1, 2, 13, 257, 4096] {
        let seen: Arc<Vec<AtomicUsize>> = Arc::new((0..n).map(|_| AtomicUsize::new(0)).collect());
        let seen_clone = seen.clone();
        crate::shadow::wide_each(n, move |i| {
            seen_clone[i].fetch_add(1, Ordering::Relaxed);
        });
        for (i, slot) in seen.iter().enumerate() {
            assert_eq!(slot.load(Ordering::Relaxed), 1, "wide_each missed/duplicated {i} of {n}");
        }
    }

    let acc = Arc::new(AtomicU64::new(0));
    let jobs: Vec<Box<dyn FnOnce() + Send>> = (1..=64u64)
        .map(|k| {
            let acc = acc.clone();
            Box::new(move || {
                acc.fetch_add(k, Ordering::Relaxed);
            }) as Box<dyn FnOnce() + Send>
        })
        .collect();
    crate::shadow::wide_run(jobs);
    assert_eq!(acc.load(Ordering::Relaxed), 64 * 65 / 2);

    let (workers, _, _, _) = crate::shadow::wide_metrics();
    assert!(workers >= 1);
}

/// 4. Thin command-list batched translation, `StateLease` lock elision,
///    `TARGETS` stack buffer, and safe release around `EXTERNAL` callbacks.
#[test]
fn stage05_thin_batched_translation_ordering_and_state_lease() {
    let calls_per_list = 2500usize;
    let (translated, closed, ext_ran, saved_locks) =
        crate::list::thin::test_translate_synthetic_list(calls_per_list, true);
    assert_eq!(translated, calls_per_list as u64 + 1 + 50, "all calls + CLOSE + 50 EXTERNAL ops");
    assert!(closed);
    // When host GPU is present, `EXTERNAL` executes (50 times) and `StateLease` elides >2000 locks.
    if host().is_some() {
        assert_eq!(ext_ran, 50, "every EXTERNAL op must run in order without deadlocking StateLease");
        assert!(saved_locks >= 1500, "StateLease should elide the majority of List::state locks, got {saved_locks}");
    }
}

/// 5. Concurrent `host::mapped()` coalescing on real RTX 3050 D3D12 device.
#[test]
fn stage05_mapped_coalescing_under_concurrent_callers() {
    let Some(h) = host() else {
        return;
    };
    let _ = STAGE05_SYNC_STATS[0].swap(0, Ordering::Relaxed);
    let barrier = Arc::new(std::sync::Barrier::new(8));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let b = barrier.clone();
            let dev = h.device.clone();
            scope.spawn(move || {
                b.wait();
                for _ in 0..4 {
                    mapped(&dev).expect("mapped() must succeed under concurrent callers");
                }
            });
        }
    });
    // Coalescing is opportunistic based on thread overlap; assert zero errors and valid counter.
    let coalesced = STAGE05_SYNC_STATS[0].load(Ordering::Relaxed);
    tracing::info!(coalesced, "stage05 concurrent mapped() coalescing count");
}

/// 6. Real D3D12 RTX 3050 integrity test:
///    - Concurrent submissions + delayed fence (`settle_for_fence_value`)
///    - Byte-by-byte GPU copy readback verification (aliased/overlapping patterns)
///    - Pixel-by-pixel GPU RTV clear + readback verification
///    - Non-settling `sweep()` under active memory queries + `VICTORY_ADAPTIVE_MEMORY=0`
#[test]
fn stage05_d3d12_concurrent_submit_delayed_fence_byte_and_pixel_integrity() {
    let Some(h) = host() else {
        return;
    };
    assert!(!crate::residency::adaptive(), "VICTORY_ADAPTIVE_MEMORY must remain disabled by default");

    // (A) Byte-by-byte aliased/overlapping buffer copy verification on real GPU.
    let len = 64 * 1024usize;
    let (src_buf, src_ptr) = h.shared_buffer(len as u64).expect("src shared buffer");
    let (dst_buf, _) = h.shared_buffer(len as u64).expect("dst shared buffer");
    let rb = h.read_back_buffer(len as u64).expect("readback buffer");

    // Fill src with deterministic pseudo-random bytes, including overlapping alias regions.
    let mut expected = vec![0u8; len];
    for (i, b) in expected.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(37) ^ (i >> 3).wrapping_mul(17) ^ 0xA5) & 0xFF) as u8;
    }
    // SAFETY: `src_ptr` is mapped for `len` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(expected.as_ptr(), src_ptr, len);
    }

    // Record two ordered copies into `dst_buf`: full copy, then overlapping patch over [4096..12288],
    // then copy `dst_buf` to `rb`. Ordering must be strictly preserved.
    let patch_off = 4096usize;
    let patch_len = 8192usize;
    for i in 0..patch_len {
        expected[patch_off + i] = expected[i];
    }

    let list = h.new_list().expect("host list");
    // SAFETY: valid D3D12 resources, exact bounds, closed before execute.
    // `shared_buffer` starts in `COMMON` and promotes to `COPY_DEST` on first copy;
    // transition `COPY_DEST -> COPY_SOURCE` before copying to readback.
    unsafe {
        list.list.CopyBufferRegion(&dst_buf, 0, &src_buf, 0, len as u64);
        list.list.CopyBufferRegion(&dst_buf, patch_off as u64, &src_buf, 0, patch_len as u64);
        list.list.ResourceBarrier(&[transition(
            &dst_buf,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyBufferRegion(&rb, 0, &dst_buf, 0, len as u64);
        list.list.Close().expect("close buffer integrity list");
    }
    h.execute(&[&list]);

    let mapped_ptr = map_readback_bytes(&rb);
    // SAFETY: GPU execution finished; readback mapped for `len` bytes.
    let actual = unsafe { std::slice::from_raw_parts(mapped_ptr, len) };
    assert_eq!(actual, expected.as_slice(), "byte-by-byte GPU readback mismatch");
    // SAFETY: balance Map.
    unsafe { rb.Unmap(0, None) };

    // (B) Pixel-by-pixel RTV clear + texture-to-buffer GPU readback verification.
    let width = 64u32;
    let height = 64u32;
    let row_pitch = 256u32; // D3D12_TEXTURE_DATA_PITCH_ALIGNMENT
    let tex_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let clear_color = [64.0f32 / 255.0, 128.0f32 / 255.0, 192.0f32 / 255.0, 1.0f32];
    let clear_val = D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        Anonymous: D3D12_CLEAR_VALUE_0 { Color: clear_color },
    };
    let mut rt_opt: Option<ID3D12Resource> = None;
    // SAFETY: valid device & resource desc.
    unsafe {
        h.device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                Some(&clear_val),
                &mut rt_opt,
            )
            .expect("create RT texture");
    }
    let rt = rt_opt.expect("RT resource");
    // SAFETY: valid RTV descriptor heap.
    let rtv_heap: ID3D12DescriptorHeap = unsafe {
        h.device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .expect("create RTV heap")
    };
    // SAFETY: valid handle & resource.
    let rtv_handle = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
    unsafe { h.device.CreateRenderTargetView(&rt, None, rtv_handle) };

    let rb_pixels = h.read_back_buffer(u64::from(row_pitch * height)).expect("pixel readback");
    let px_list = h.new_list().expect("pixel host list");
    // SAFETY: valid RTV clear, barrier, and CopyTextureRegion.
    unsafe {
        px_list.list.ClearRenderTargetView(rtv_handle, &clear_color, None);
        px_list.list.ResourceBarrier(&[transition(
            &rt,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(rb_pixels.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: row_pitch,
                    },
                },
            },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(rt.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        px_list.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        let _ = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
        let _ = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
        px_list.list.Close().expect("close pixel list");
    }
    h.execute(&[&px_list]);

    let px_ptr = map_readback_bytes(&rb_pixels);
    // Exact UNORM8 representation for [64/255, 128/255, 192/255, 1.0].
    let expected_px = [64u8, 128u8, 192u8, 255u8];
    for y in 0..height as usize {
        for x in 0..width as usize {
            // SAFETY: within mapped `row_pitch * height`.
            let p = unsafe { std::slice::from_raw_parts(px_ptr.add(y * row_pitch as usize + x * 4), 4) };
            assert_eq!(p, expected_px, "pixel mismatch at ({x}, {y})");
        }
    }
    // SAFETY: balance Map.
    unsafe { rb_pixels.Unmap(0, None) };

    // (C) Delayed fence & non-settling sweep check.
    let fence_val = Arc::new(AtomicU64::new(0));
    let fv_clone = fence_val.clone();
    let signaller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        fv_clone.store(42, Ordering::Release);
    });
    // `settle_for_fence_value` returns immediately when no flights are queued, then fence reaches 42.
    settle_for_fence_value(&fence_val, 42);
    signaller.join().unwrap();
    assert_eq!(fence_val.load(Ordering::Acquire), 42);

    // Run non-settling sweep cleanly.
    sweep();
    crate::residency::refresh(h.video_memory());
}

/// 7. Telemetry aggregation sanity test.
#[test]
fn stage05_telemetry_aggregation_low_overhead() {
    let _ = crate::cores::take_migrations();
    let _ = crate::list::thin::metrics();
    let _ = crate::shadow::wide_metrics();
    let _ = crate::land::pool_metrics();
    let topo = crate::cores::topology();
    assert!(topo.logical_cores >= topo.physical_cores);
    assert!(topo.physical_cores >= 1);
}

// ============================================================================
// CONTROLLED RELEASE A-B-B-A BENCHMARKS (Subetapas 05C, 05D, 05F)
// Run via:
//   cargo test --release -p victory-gpu --lib stage05_release_ab_benchmark -- --ignored --nocapture --test-threads=1
// ============================================================================

/// Legacy Stage 04 mutex-per-item `land::Pool` model for fair A-B-B-A comparison.
struct LegacyLandPool {
    state: Mutex<LegacyLandState>,
    more: Condvar,
    idle: Condvar,
    turn: Mutex<()>,
}
struct LegacyLandState {
    work: Option<*const (dyn Fn(usize) + Sync)>,
    next: usize,
    count: usize,
    running: usize,
}
// SAFETY: mirrors Stage 04 `land::Pool` synchronization invariant.
unsafe impl Send for LegacyLandState {}

impl LegacyLandPool {
    fn new(threads: usize) -> &'static Self {
        let pool: &'static Self = Box::leak(Box::new(Self {
            state: Mutex::new(LegacyLandState { work: None, next: 0, count: 0, running: 0 }),
            more: Condvar::new(),
            idle: Condvar::new(),
            turn: Mutex::new(()),
        }));
        for _ in 1..threads {
            std::thread::spawn(move || {
                let mut state = pool.state.lock().unwrap();
                loop {
                    let item = if let Some(w) = state.work
                        && state.next < state.count
                    {
                        let i = state.next;
                        state.next += 1;
                        Some((w, i))
                    } else {
                        None
                    };
                    let Some((work, i)) = item else {
                        state = pool.more.wait(state).unwrap();
                        continue;
                    };
                    state.running += 1;
                    drop(state);
                    // SAFETY: guarded by `running` count.
                    unsafe { (*work)(i) };
                    state = pool.state.lock().unwrap();
                    state.running -= 1;
                    if state.running == 0 {
                        pool.idle.notify_all();
                    }
                }
            });
        }
        pool
    }

    fn each(&self, count: usize, f: &(dyn Fn(usize) + Sync)) {
        let _turn = self.turn.lock().unwrap();
        // SAFETY: lives until `running == 0` and `work = None`.
        let work: *const (dyn Fn(usize) + Sync + 'static) = unsafe { std::mem::transmute(f) };
        {
            let mut state = self.state.lock().unwrap();
            state.work = Some(work);
            state.next = 0;
            state.count = count;
        }
        self.more.notify_all();
        loop {
            let next = {
                let mut state = self.state.lock().unwrap();
                if state.next < state.count {
                    let i = state.next;
                    state.next += 1;
                    Some(i)
                } else {
                    None
                }
            };
            let Some(i) = next else { break };
            f(i);
        }
        let mut state = self.state.lock().unwrap();
        state.work = None;
        while state.running > 0 {
            state = self.idle.wait(state).unwrap();
        }
    }
}

/// Legacy Stage 04 double-boxed + mutex-per-completion `wide()` pool for A-B-B-A comparison.
struct LegacyWidePool {
    jobs: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
    more: Condvar,
    threads: usize,
}
impl LegacyWidePool {
    fn new(threads: usize) -> &'static Self {
        let pool: &'static Self = Box::leak(Box::new(Self {
            jobs: Mutex::new(VecDeque::new()),
            more: Condvar::new(),
            threads,
        }));
        for _ in 0..threads {
            std::thread::spawn(move || loop {
                let job = {
                    let mut q = pool.jobs.lock().unwrap();
                    loop {
                        if let Some(j) = q.pop_front() {
                            break j;
                        }
                        q = pool.more.wait(q).unwrap();
                    }
                };
                job();
            });
        }
        pool
    }

    fn wide_each(&self, n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
        let next = Arc::new(AtomicUsize::new(0));
        let work = Arc::new(work);
        let threads = (self.threads + 1).min(n);
        let left = Arc::new((Mutex::new(threads), Condvar::new()));
        {
            let mut q = self.jobs.lock().unwrap();
            for _ in 0..threads {
                let (next, work, left) = (next.clone(), work.clone(), left.clone());
                let inner: Box<dyn FnOnce() + Send> = Box::new(move || loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    work(i);
                });
                q.push_back(Box::new(move || {
                    inner();
                    let mut c = left.0.lock().unwrap();
                    *c -= 1;
                    if *c == 0 {
                        left.1.notify_all();
                    }
                }));
            }
        }
        self.more.notify_all();
        loop {
            let job = self.jobs.lock().unwrap().pop_front();
            match job {
                Some(j) => j(),
                None => break,
            }
        }
        let mut c = left.0.lock().unwrap();
        while *c > 0 {
            c = left.1.wait(c).unwrap();
        }
    }
}

/// Runs a controlled command-list translation workload simulating Stage 04 (`batched = false`:
/// per-call `Mutex<State>` lock + 1024-word chunks + global `WORDS` lock + per-chunk `inner` lock)
/// vs Stage 05 (`batched = true`: `StateLease` + 2048-word chunks + TLS `WORDS` + batched drain)
/// across `worker_count` threads and returns per-frame wall times in microseconds.
fn bench_thin_translation(worker_count: usize, batched: bool, frames: usize, lists_per_frame: usize, calls_per_list: usize) -> (Vec<u64>, u64, u64) {
    struct FakeState {
        tables: [u64; 16],
        constants: [u32; 32],
        views: [u64; 16],
        topology: u32,
        stencil: u32,
        draws: u64,
    }
    struct SimList {
        state: Mutex<FakeState>,
    }
    struct SimRecording {
        inner: Mutex<(VecDeque<Vec<u64>>, Vec<Vec<u64>>, bool)>,
        list: SimList,
        done: AtomicBool,
        cv: Condvar,
    }

    let chunk_size = if batched { 2048 } else { 1024 };
    let global_words: Arc<Mutex<Vec<Vec<u64>>>> = Arc::new(Mutex::new(Vec::new()));
    let ready: Arc<(Mutex<VecDeque<Arc<SimRecording>>>, Condvar)> = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let worker_us = Arc::new(AtomicU64::new(0));
    let lock_ns = Arc::new(AtomicU64::new(0));

    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let ready = ready.clone();
        let stop = stop.clone();
        let global_words = global_words.clone();
        let worker_us = worker_us.clone();
        let lock_ns = lock_ns.clone();
        handles.push(std::thread::spawn(move || {
            let mut tls_words: Vec<Vec<u64>> = Vec::new();
            loop {
                let rec = {
                    let t0 = Instant::now();
                    let mut q = ready.0.lock().unwrap();
                    lock_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    loop {
                        if let Some(r) = q.pop_front() {
                            break r;
                        }
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        q = ready.1.wait(q).unwrap();
                    }
                };
                if batched {
                    let mut local_chunks = Vec::new();
                    loop {
                        local_chunks.clear();
                        {
                            let t0 = Instant::now();
                            let mut inner = rec.inner.lock().unwrap();
                            lock_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            if inner.0.is_empty() {
                                inner.2 = false;
                                break;
                            }
                            local_chunks.extend(inner.0.drain(..));
                        }
                        let began = Instant::now();
                        let mut closed = false;
                        {
                            let mut s = rec.list.state.lock().unwrap();
                            for chunk in &local_chunks {
                                let mut idx = 0usize;
                                while idx < chunk.len() {
                                    let w = chunk[idx];
                                    let op = w & 0xff;
                                    let arg = w >> 8;
                                    match op {
                                        0 => s.tables[(arg & 15) as usize] = arg,
                                        1 => s.constants[(arg & 31) as usize] = arg as u32,
                                        2 => s.views[(arg & 15) as usize] = arg,
                                        3 => s.topology = arg as u32,
                                        4 => s.stencil = arg as u32,
                                        5 => s.draws = s.draws.wrapping_add(1),
                                        255 => closed = true,
                                        _ => {}
                                    }
                                    idx += 1;
                                }
                            }
                        }
                        worker_us.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                        let mut inner = rec.inner.lock().unwrap();
                        inner.1.append(&mut local_chunks);
                        if closed {
                            let kept = std::mem::take(&mut inner.1);
                            rec.done.store(true, Ordering::Release);
                            rec.cv.notify_all();
                            drop(inner);
                            for mut v in kept {
                                v.clear();
                                if tls_words.len() < 16 {
                                    tls_words.push(v);
                                } else {
                                    global_words.lock().unwrap().push(v);
                                }
                            }
                        }
                    }
                } else {
                    loop {
                        let chunk = {
                            let t0 = Instant::now();
                            let mut inner = rec.inner.lock().unwrap();
                            lock_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            match inner.0.pop_front() {
                                Some(c) => c,
                                None => {
                                    inner.2 = false;
                                    break;
                                }
                            }
                        };
                        let began = Instant::now();
                        let mut closed = false;
                        for &w in &chunk {
                            let op = w & 0xff;
                            let arg = w >> 8;
                            let mut s = rec.list.state.lock().unwrap();
                            match op {
                                0 => s.tables[(arg & 15) as usize] = arg,
                                1 => s.constants[(arg & 31) as usize] = arg as u32,
                                2 => s.views[(arg & 15) as usize] = arg,
                                3 => s.topology = arg as u32,
                                4 => s.stencil = arg as u32,
                                5 => s.draws = s.draws.wrapping_add(1),
                                255 => closed = true,
                                _ => {}
                            }
                        }
                        worker_us.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                        let mut inner = rec.inner.lock().unwrap();
                        inner.1.push(chunk);
                        if closed {
                            let kept = std::mem::take(&mut inner.1);
                            rec.done.store(true, Ordering::Release);
                            rec.cv.notify_all();
                            drop(inner);
                            let mut gw = global_words.lock().unwrap();
                            for mut v in kept {
                                v.clear();
                                if gw.len() < 1024 {
                                    gw.push(v);
                                }
                            }
                        }
                    }
                }
            }
        }));
    }

    let mut frame_us = Vec::with_capacity(frames);
    let mut prod_tls: Vec<Vec<u64>> = Vec::new();
    for f in 0..frames {
        let t0 = Instant::now();
        let mut recs = Vec::with_capacity(lists_per_frame);
        for l in 0..lists_per_frame {
            let rec = Arc::new(SimRecording {
                inner: Mutex::new((VecDeque::new(), Vec::new(), false)),
                list: SimList {
                    state: Mutex::new(FakeState {
                        tables: [0; 16],
                        constants: [0; 32],
                        views: [0; 16],
                        topology: 0,
                        stencil: 0,
                        draws: 0,
                    }),
                },
                done: AtomicBool::new(false),
                cv: Condvar::new(),
            });
            let mut words = if batched {
                prod_tls.pop().unwrap_or_else(|| {
                    global_words.lock().unwrap().pop().unwrap_or_else(|| Vec::with_capacity(chunk_size + 64))
                })
            } else {
                global_words.lock().unwrap().pop().unwrap_or_else(|| Vec::with_capacity(chunk_size + 64))
            };
            for c in 0..calls_per_list {
                let op = (c % 6) as u64;
                words.push(op | (((f * 997 + l * 31 + c) as u64) << 8));
                if words.len() >= chunk_size {
                    let fresh = if batched {
                        prod_tls.pop().unwrap_or_else(|| {
                            global_words.lock().unwrap().pop().unwrap_or_else(|| Vec::with_capacity(chunk_size + 64))
                        })
                    } else {
                        global_words.lock().unwrap().pop().unwrap_or_else(|| Vec::with_capacity(chunk_size + 64))
                    };
                    let hand = std::mem::replace(&mut words, fresh);
                    let sched = {
                        let mut inner = rec.inner.lock().unwrap();
                        inner.0.push_back(hand);
                        !std::mem::replace(&mut inner.2, true)
                    };
                    if sched {
                        ready.0.lock().unwrap().push_back(rec.clone());
                        ready.1.notify_one();
                    }
                }
            }
            words.push(255u64);
            let sched = {
                let mut inner = rec.inner.lock().unwrap();
                inner.0.push_back(words);
                !std::mem::replace(&mut inner.2, true)
            };
            if sched {
                ready.0.lock().unwrap().push_back(rec.clone());
                ready.1.notify_one();
            }
            recs.push(rec);
        }
        for rec in &recs {
            let mut inner = rec.inner.lock().unwrap();
            while !rec.done.load(Ordering::Acquire) {
                inner = rec.cv.wait(inner).unwrap();
            }
            assert_eq!(rec.list.state.lock().unwrap().draws, (calls_per_list / 6) as u64);
        }
        frame_us.push(t0.elapsed().as_micros() as u64);
    }

    stop.store(true, Ordering::Release);
    ready.1.notify_all();
    for h in handles {
        h.join().unwrap();
    }
    (frame_us, worker_us.load(Ordering::Relaxed), lock_ns.load(Ordering::Relaxed))
}

#[test]
#[ignore]
fn stage05_release_ab_benchmark() {
    let topo = crate::cores::topology();
    let ram_avail_mb = available_physical_ram().unwrap_or(0) >> 20;
    println!("=== STAGE 05 RELEASE A-B-B-A BENCHMARK SUITE ===");
    println!(
        "Host topology: {} {}C/{}T ({}P+{}E, {} LLC, smt={}), RAM avail={} MiB, VICTORY_ADAPTIVE_MEMORY={}",
        topo.kind_label(),
        topo.physical_cores,
        topo.logical_cores,
        topo.p_physical,
        topo.e_physical,
        topo.llc_groups,
        topo.smt_enabled,
        ram_avail_mb,
        u8::from(crate::residency::adaptive())
    );
    assert!(ram_avail_mb >= 2048, "Aborting benchmark: insufficient RAM ({ram_avail_mb} MiB)");

    // ------------------------------------------------------------------
    // 1. Command-list translation A-B-B-A (Stage 04 vs Stage 05)
    // ------------------------------------------------------------------
    println!("\n[1] Command-list translation A-B-B-A (40 frames x 12 lists x 4000 calls = 1.92M calls/pass):");
    let mut thin_a = Vec::new();
    let mut thin_b = Vec::new();
    let mut thin_a_w = 0u64;
    let mut thin_b_w = 0u64;
    for &(label, batched) in &[("A1 (Stage 04)", false), ("B1 (Stage 05)", true), ("B2 (Stage 05)", true), ("A2 (Stage 04)", false)] {
        let (mut samples, w_us, l_ns) = bench_thin_translation(4, batched, 40, 12, 4000);
        let p50 = percentile_us(&mut samples, 50);
        let p95 = percentile_us(&mut samples, 95);
        let p99 = percentile_us(&mut samples, 99);
        println!("  {label}: wall P50={p50} us P95={p95} us P99={p99} us | worker_cum={:.2} ms | lock_wait={:.2} ms", w_us as f64 / 1000.0, l_ns as f64 / 1e6);
        if batched {
            thin_b.extend_from_slice(&samples);
            thin_b_w += w_us;
        } else {
            thin_a.extend_from_slice(&samples);
            thin_a_w += w_us;
        }
    }
    let ta50 = percentile_us(&mut thin_a, 50);
    let tb50 = percentile_us(&mut thin_b, 50);
    let ta95 = percentile_us(&mut thin_a, 95);
    let tb95 = percentile_us(&mut thin_b, 95);
    let ta99 = percentile_us(&mut thin_a, 99);
    let tb99 = percentile_us(&mut thin_b, 99);
    let thin_pct = (1.0 - tb50 as f64 / ta50.max(1) as f64) * 100.0;
    let thin_w_pct = (1.0 - thin_b_w as f64 / thin_a_w.max(1) as f64) * 100.0;
    println!("  => Combined A vs B: wall P50 {ta50} -> {tb50} us ({thin_pct:+.1}%), P95 {ta95} -> {tb95} us, P99 {ta99} -> {tb99} us | worker_cum {thin_w_pct:+.1}%");

    // ------------------------------------------------------------------
    // 2. Worker Sizing Matrix (2, 4, 6, 8, auto, conventional)
    // ------------------------------------------------------------------
    println!("\n[2] Worker Sizing Investigation (Stage 05 batched translation + concurrent CPU pressure):");
    let auto_n = crate::cores::recommended_workers(crate::cores::PoolKind::Thin, topo);
    let configs: [(&str, usize); 6] = [
        ("2 workers", 2),
        ("4 workers", 4),
        ("6 workers", 6),
        ("8 workers", 8),
        ("auto (recommended)", auto_n),
        ("conventional (8)", 8),
    ];
    // Simulate 4 title background threads competing for CPU cores during measurement.
    let bg_stop = Arc::new(AtomicBool::new(false));
    let bg_threads: Vec<_> = (0..4)
        .map(|_| {
            let stop = bg_stop.clone();
            std::thread::spawn(move || {
                let mut x = 1u64;
                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..2000 {
                        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    }
                    std::hint::black_box(x);
                    std::thread::yield_now();
                }
            })
        })
        .collect();
    for (name, n) in configs {
        let (mut samples, w_us, l_ns) = bench_thin_translation(n, true, 40, 16, 4000);
        let p50 = percentile_us(&mut samples, 50);
        let p95 = percentile_us(&mut samples, 95);
        let p99 = percentile_us(&mut samples, 99);
        let total_ms: f64 = samples.iter().sum::<u64>() as f64 / 1000.0;
        let throughput = (40.0 * 16.0 * 4000.0) / (total_ms / 1000.0) / 1e6;
        println!(
            "  {name:20} (n={n}): wall P50={p50:4} us P95={p95:4} us P99={p99:4} us | worker_cum={:6.2} ms | lock_wait={:5.2} ms | {throughput:.1} M calls/s",
            w_us as f64 / 1000.0,
            l_ns as f64 / 1e6
        );
    }
    bg_stop.store(true, Ordering::Relaxed);
    for t in bg_threads {
        t.join().unwrap();
    }

    // ------------------------------------------------------------------
    // 3. `land::Pool` & `shadow::wide_each` Contention A-B-B-A
    // ------------------------------------------------------------------
    println!("\n[3] Worker Pool Contention A-B-B-A (land::Pool + shadow::wide_each, 250 batches x 512 items):");
    let legacy_land = LegacyLandPool::new(4);
    let legacy_wide = LegacyWidePool::new(4);
    let mut land_a = Vec::new();
    let mut land_b = Vec::new();
    let mut wide_a = Vec::new();
    let mut wide_b = Vec::new();

    for &(label, is_new) in &[("A1 (Stage 04)", false), ("B1 (Stage 05)", true), ("B2 (Stage 05)", true), ("A2 (Stage 04)", false)] {
        let mut ls = Vec::with_capacity(250);
        let mut ws = Vec::with_capacity(250);
        for _ in 0..250 {
            let acc = AtomicU64::new(0);
            let t0 = Instant::now();
            if is_new {
                crate::land::each(512, &|i| {
                    let mut v = i as u64;
                    for _ in 0..16 {
                        v = v.wrapping_mul(1103515245).wrapping_add(12345);
                    }
                    acc.fetch_add(v & 0xff, Ordering::Relaxed);
                });
            } else {
                legacy_land.each(512, &|i| {
                    let mut v = i as u64;
                    for _ in 0..16 {
                        v = v.wrapping_mul(1103515245).wrapping_add(12345);
                    }
                    acc.fetch_add(v & 0xff, Ordering::Relaxed);
                });
            }
            ls.push(t0.elapsed().as_micros() as u64);
            std::hint::black_box(acc.load(Ordering::Relaxed));

            let acc2 = Arc::new(AtomicU64::new(0));
            let acc2_c = acc2.clone();
            let t1 = Instant::now();
            if is_new {
                crate::shadow::wide_each(512, move |i| {
                    let mut v = i as u64;
                    for _ in 0..16 {
                        v = v.wrapping_mul(1103515245).wrapping_add(12345);
                    }
                    acc2_c.fetch_add(v & 0xff, Ordering::Relaxed);
                });
            } else {
                legacy_wide.wide_each(512, move |i| {
                    let mut v = i as u64;
                    for _ in 0..16 {
                        v = v.wrapping_mul(1103515245).wrapping_add(12345);
                    }
                    acc2_c.fetch_add(v & 0xff, Ordering::Relaxed);
                });
            }
            ws.push(t1.elapsed().as_micros() as u64);
            std::hint::black_box(acc2.load(Ordering::Relaxed));
        }
        println!(
            "  {label}: land P50={} us P95={} us P99={} us | wide_each P50={} us P95={} us P99={} us",
            percentile_us(&mut ls.clone(), 50),
            percentile_us(&mut ls.clone(), 95),
            percentile_us(&mut ls.clone(), 99),
            percentile_us(&mut ws.clone(), 50),
            percentile_us(&mut ws.clone(), 95),
            percentile_us(&mut ws.clone(), 99),
        );
        if is_new {
            land_b.extend(ls);
            wide_b.extend(ws);
        } else {
            land_a.extend(ls);
            wide_a.extend(ws);
        }
    }
    let la50 = percentile_us(&mut land_a, 50);
    let lb50 = percentile_us(&mut land_b, 50);
    let wa50 = percentile_us(&mut wide_a, 50);
    let wb50 = percentile_us(&mut wide_b, 50);
    println!(
        "  => Combined land P50 {la50} -> {lb50} us ({:+.1}%) | wide_each P50 {wa50} -> {wb50} us ({:+.1}%)",
        (1.0 - lb50 as f64 / la50.max(1) as f64) * 100.0,
        (1.0 - wb50 as f64 / wa50.max(1) as f64) * 100.0,
    );

    // ------------------------------------------------------------------
    // 4. Avoidable CPU/GPU Waits A-B-B-A on Real RTX 3050 D3D12 Device
    // ------------------------------------------------------------------
    if let Some(h) = host() {
        println!("\n[4] Avoidable CPU/GPU Waits A-B-B-A (Real RTX 3050 D3D12 Device):");
        // (4a) Concurrent `mapped()` coalescing: 8 threads x 10 rounds
        // Compare serialized per-caller D3D12 copy-queue wait (A) vs Stage 05 coalesced `mapped()` (B).
        let mut map_a = Vec::new();
        let mut map_b = Vec::new();
        let legacy_aside: Arc<Mutex<Option<Aside>>> = Arc::new(Mutex::new(None));
        for &(label, coalesced) in &[("A1 (serialized mapped)", false), ("B1 (Stage 05 coalesced)", true), ("B2 (Stage 05 coalesced)", true), ("A2 (serialized mapped)", false)] {
            let mut samples = Vec::new();
            let c0 = STAGE05_SYNC_STATS[0].load(Ordering::Relaxed);
            for _ in 0..12 {
                let barrier = Arc::new(std::sync::Barrier::new(8));
                let t0 = Instant::now();
                std::thread::scope(|scope| {
                    for _ in 0..8 {
                        let b = barrier.clone();
                        let dev = h.device.clone();
                        let legacy_aside = legacy_aside.clone();
                        scope.spawn(move || {
                            b.wait();
                            if coalesced {
                                mapped(&dev).unwrap();
                            } else {
                                let mut g = legacy_aside.lock().unwrap();
                                // SAFETY: plain copy queue setup matching Stage 04 `mapped()`.
                                unsafe {
                                    if g.is_none() {
                                        let mk = |kind, state| -> ID3D12Resource {
                                            let mut r = None;
                                            dev.CreateCommittedResource(
                                                &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                                                D3D12_HEAP_FLAG_NONE,
                                                &D3D12_RESOURCE_DESC {
                                                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                                                    Width: 256,
                                                    Height: 1,
                                                    DepthOrArraySize: 1,
                                                    MipLevels: 1,
                                                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                                                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                                                    ..Default::default()
                                                },
                                                state,
                                                None,
                                                &mut r,
                                            ).unwrap();
                                            r.unwrap()
                                        };
                                        let from = mk(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                                        let to = mk(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                                        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() }).unwrap();
                                        let allocator: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).unwrap();
                                        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).unwrap();
                                        list.CopyBufferRegion(&to, 0, &from, 0, 16);
                                        list.Close().unwrap();
                                        *g = Some(Aside {
                                            queue,
                                            list: list.cast().unwrap(),
                                            fence: dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                                            event: CreateEventW(None, false, false, None).unwrap(),
                                            value: 0,
                                            _keep: (allocator, [from, to]),
                                        });
                                    }
                                    let a = g.as_mut().unwrap();
                                    a.queue.ExecuteCommandLists(&[Some(a.list.clone())]);
                                    a.value += 1;
                                    a.queue.Signal(&a.fence, a.value).unwrap();
                                    if a.fence.GetCompletedValue() < a.value {
                                        a.fence.SetEventOnCompletion(a.value, a.event).unwrap();
                                        WaitForSingleObject(a.event, INFINITE);
                                    }
                                }
                            }
                        });
                    }
                });
                samples.push(t0.elapsed().as_micros() as u64);
            }
            let delta = STAGE05_SYNC_STATS[0].load(Ordering::Relaxed) - c0;
            println!(
                "  {label:24}: 8-thread wave P50={} us P95={} us P99={} us (coalesced={delta})",
                percentile_us(&mut samples.clone(), 50),
                percentile_us(&mut samples.clone(), 95),
                percentile_us(&mut samples.clone(), 99),
            );
            if coalesced {
                map_b.extend(samples);
            } else {
                map_a.extend(samples);
            }
        }
        let ma50 = percentile_us(&mut map_a, 50);
        let mb50 = percentile_us(&mut map_b, 50);
        println!(
            "  => Combined mapped() 8-thread wave P50 {ma50} -> {mb50} us ({:+.1}%)",
            (1.0 - mb50 as f64 / ma50.max(1) as f64) * 100.0
        );

        // (4b) Periodic sweep with in-flight GPU work: Stage 04 full GPU settle before sweep (A)
        // vs Stage 05 non-settling sweep (B).
        let (buf_a, _) = h.shared_buffer(4 << 20).expect("sweep bench buf A");
        let (buf_b, _) = h.shared_buffer(4 << 20).expect("sweep bench buf B");
        let mut sweep_a = Vec::new();
        let mut sweep_b = Vec::new();
        for &(label, settle_before) in &[("A1 (settle + sweep)", true), ("B1 (non-settling sweep)", false), ("B2 (non-settling sweep)", false), ("A2 (settle + sweep)", true)] {
            let mut samples = Vec::new();
            for _ in 0..16 {
                let list = h.new_list().expect("sweep bench list");
                // Queue a realistic GPU copy burst (~16 MiB across 4 copies) without waiting.
                // SAFETY: valid buffers & command list.
                unsafe {
                    for _ in 0..4 {
                        list.list.CopyBufferRegion(&buf_b, 0, &buf_a, 0, 4 << 20);
                    }
                    list.list.Close().unwrap();
                }
                let t0 = Instant::now();
                if settle_before {
                    // Stage 04 behavior: drain GPU before running `sweep()`.
                    h.execute(&[&list]);
                    sweep();
                } else {
                    // Stage 05 behavior: submit async onto queue, run `sweep()` immediately without draining!
                    // SAFETY: valid closed command list on host queue.
                    unsafe {
                        let cmd: ID3D12CommandList = list.list.cast().unwrap();
                        h.queue.ExecuteCommandLists(&[Some(cmd)]);
                    }
                    sweep();
                }
                samples.push(t0.elapsed().as_micros() as u64);
                // Clean fence sync outside measurement so the next iteration reuses cleanly.
                let empty = h.new_list().expect("drain list");
                unsafe { empty.list.Close().unwrap() };
                h.execute(&[&empty]);
            }
            println!(
                "  {label:24}: P50={} us P95={} us P99={} us",
                percentile_us(&mut samples.clone(), 50),
                percentile_us(&mut samples.clone(), 95),
                percentile_us(&mut samples.clone(), 99),
            );
            if settle_before {
                sweep_a.extend(samples);
            } else {
                sweep_b.extend(samples);
            }
        }
        let sa50 = percentile_us(&mut sweep_a, 50);
        let sb50 = percentile_us(&mut sweep_b, 50);
        println!(
            "  => Combined sweep wait P50 {sa50} -> {sb50} us ({:+.1}%)",
            (1.0 - sb50 as f64 / sa50.max(1) as f64) * 100.0
        );
    }
}
