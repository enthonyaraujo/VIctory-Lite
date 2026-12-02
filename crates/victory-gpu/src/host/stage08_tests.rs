//! Presented procedural benchmark. The caller supplies the Stage 08 safety guard.
use super::*;
use std::{sync::Arc, time::Instant};
use windows::core::s;

const W: u32 = 256;
const H: u32 = 128;
const BUFFER_BYTES: usize = (W * H * 4) as usize;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const FRAMES: usize = 112;
const WARM: usize = 12;
const SHADER: &str = r#"
[RootSignature("RootFlags(0)")]
float4 vs(uint i : SV_VertexID) : SV_Position {
    return float4(i == 1 ? 3 : -1, i == 2 ? -3 : 1, 0, 1);
}
float4 ps() : SV_Target { return 1; }
RWByteAddressBuffer notes : register(u0);
[RootSignature("UAV(u0)")][numthreads(1,1,1)]
void cs() { notes.Store(4, 17); }
"#;

// Owned by one immutable scene generation. No guest address, descriptor handle,
// or per-frame state is captured. The fixture waits for each submission.
struct DrawBundle {
    list: ID3D12GraphicsCommandList,
    _allocator: ID3D12CommandAllocator,
    _pipeline: ID3D12PipelineState,
}

struct Scene {
    bundle: std::sync::OnceLock<DrawBundle>,
    coverage: [i32; 2],
    pipeline_key: &'static str,
    held: Mutex<Vec<ID3D12PipelineState>>,
    vs: Vec<u8>,
    ps: Vec<u8>,
    root: ID3D12RootSignature,
    compute_root: ID3D12RootSignature,
    compute: ID3D12PipelineState,
}

fn code(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr().cast(),
        BytecodeLength: bytes.len(),
    }
}

impl Scene {
    fn new(host: &Host, black: bool, large: bool, coverage: [i32; 2]) -> Self {
        let vs = compile(SHADER, s!("vs"), s!("vs_5_1")).unwrap();
        let source = if black && large {
            SHADER.replace("float4 ps() : SV_Target { return 1; }", "float4 ps(float4 pos : SV_Position) : SV_Target { return ((uint(pos.x) ^ uint(pos.y)) & 1) ? 1 : 0; }")
        } else if black {
            SHADER.replace("return 1;", "return 0;")
        } else {
            SHADER.to_owned()
        };
        let ps = compile(&source, s!("ps"), s!("ps_5_1")).unwrap();
        let cs = compile(SHADER, s!("cs"), s!("cs_5_1")).unwrap();
        // SAFETY: embedded signatures and shader bytecode live through creation.
        unsafe {
            let root = host.device.CreateRootSignature(0, &vs).unwrap();
            let compute_root: ID3D12RootSignature =
                host.device.CreateRootSignature(0, &cs).unwrap();
            let compute = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&compute_root),
                    CS: code(&cs),
                    ..Default::default()
                })
                .unwrap();
            Self {
                bundle: Default::default(),
                coverage,
                pipeline_key: if black && large {
                    "stage10-checker-v1"
                } else if black {
                    "stage09-procedural-black-v1"
                } else {
                    "stage08-procedural-white-v1"
                },
                held: Mutex::default(),
                vs,
                ps,
                root,
                compute_root,
                compute,
            }
        }
    }

    fn record(
        &self,
        host: &Host,
        list: &HostList,
        rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
        draws: usize,
        reuse: bool,
        extent: [u32; 2],
    ) {
        // SAFETY: the worker owns its open list. The scene, back buffer, RTV
        // and the list's independent UAV remain live until the submission fence.
        unsafe {
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&self.vs),
                PS: code(&self.ps),
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                SampleMask: u32::MAX,
                ..Default::default()
            };
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
                D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            desc.RTVFormats[0] = FORMAT;
            let pso = crate::pipeline::test_cached_pipeline(
                self.pipeline_key,
                |lib, key| lib.LoadGraphicsPipeline(key, &desc),
                || host.device.CreateGraphicsPipelineState(&desc),
            )
            .unwrap();
            let budget = list.budget().unwrap();
            list.list.SetComputeRootSignature(&self.compute_root);
            list.list.SetPipelineState(&self.compute);
            list.list.SetComputeRootUnorderedAccessView(0, budget);
            list.list.Dispatch(1, 1, 1);
            list.list.SetGraphicsRootSignature(&self.root);
            list.list.SetPipelineState(&pso);
            list.list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: extent[0] as f32,
                Height: extent[1] as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.list.RSSetScissorRects(&[RECT {
                right: self.coverage[0],
                bottom: self.coverage[1],
                ..Default::default()
            }]);
            if reuse {
                let bundle = self.bundle.get_or_init(|| {
                    let allocator: ID3D12CommandAllocator = host
                        .device
                        .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_BUNDLE)
                        .unwrap();
                    let commands: ID3D12GraphicsCommandList = host
                        .device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_BUNDLE, &allocator, &pso)
                        .unwrap();
                    commands.IASetPrimitiveTopology(
                        windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                    );
                    for _ in 0..draws {
                        commands.DrawInstanced(3, 1, 0, 0);
                    }
                    commands.Close().unwrap();
                    DrawBundle {
                        list: commands,
                        _allocator: allocator,
                        _pipeline: pso.clone(),
                    }
                });
                list.list.ExecuteBundle(&bundle.list);
            } else {
                for _ in 0..draws {
                    list.list.DrawInstanced(3, 1, 0, 0);
                }
            }
            // Native command lists do not retain referenced PSOs.
            self.held.lock().unwrap().push(pso);
        }
    }
}

// Stage 09's upload, shader write and readback use three real queue timelines.
// Both closed lists are immutable. The CPU verifies the final fence before
// reusing the buffer or submitting either list again.
struct PassTimer {
    heap: ID3D12QueryHeap,
    output: ID3D12Resource,
    frequency: u64,
}

impl PassTimer {
    fn elapsed_us(&self) -> f64 {
        // SAFETY: the chained COPY fence completed after the query resolve.
        unsafe {
            let mut p = std::ptr::null_mut();
            self.output.Map(0, None, Some(&mut p)).unwrap();
            let t = p.cast::<u64>();
            let delta = *t.add(1) - *t;
            self.output.Unmap(0, None);
            delta as f64 * 1e6 / self.frequency as f64
        }
    }
}

struct QueuePass {
    timer: Option<PassTimer>,
    queue: ID3D12CommandQueue,
    list: ID3D12CommandList,
    _allocator: ID3D12CommandAllocator,
}

impl QueuePass {
    fn new(
        host: &Host,
        kind: D3D12_COMMAND_LIST_TYPE,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> Self {
        // SAFETY: one allocator and matching list type per queue. Caller keeps
        // all referenced resources alive until the last frame is verified.
        unsafe {
            let queue: ID3D12CommandQueue = host
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: kind,
                    ..Default::default()
                })
                .unwrap();
            let allocator = host.device.CreateCommandAllocator(kind).unwrap();
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, kind, &allocator, None)
                .unwrap();
            let copy = kind == D3D12_COMMAND_LIST_TYPE_COPY;
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
            let supported = !copy
                || (host
                    .device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS3,
                        (&mut options as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS3).cast(),
                        std::mem::size_of_val(&options) as u32,
                    )
                    .is_ok()
                    && options.CopyQueueTimestampQueriesSupported.as_bool());
            let timer = supported.then(|| {
                let mut heap = None;
                host.device
                    .CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC {
                            Type: if copy {
                                D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP
                            } else {
                                D3D12_QUERY_HEAP_TYPE_TIMESTAMP
                            },
                            Count: 2,
                            NodeMask: 0,
                        },
                        &mut heap,
                    )
                    .unwrap();
                PassTimer {
                    heap: heap.unwrap(),
                    output: host.read_back_buffer(16).unwrap(),
                    frequency: queue.GetTimestampFrequency().unwrap(),
                }
            });
            if let Some(t) = &timer {
                list.EndQuery(&t.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            }
            record(&list);
            if let Some(t) = &timer {
                list.EndQuery(&t.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                list.ResolveQueryData(&t.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &t.output, 0);
            }
            list.Close().unwrap();
            Self {
                queue,
                timer,
                list: list.cast().unwrap(),
                _allocator: allocator,
            }
        }
    }
}

struct CrossQueue {
    data: ID3D12Resource,
    readback: ID3D12Resource,
    compute: QueuePass,
    copy: QueuePass,
    fence: ID3D12Fence,
}

impl CrossQueue {
    fn new(host: &Host, scene: &Scene) -> Self {
        let data = host.uav_buffer(BUFFER_BYTES as u64).unwrap();
        let readback = host.read_back_buffer(BUFFER_BYTES as u64).unwrap();
        // SAFETY: a buffer implicitly promotes from COMMON in each execution
        // and decays at its end. Explicit queue waits order those executions.
        unsafe {
            let compute = QueuePass::new(host, D3D12_COMMAND_LIST_TYPE_COMPUTE, |list| {
                list.SetComputeRootSignature(&scene.compute_root);
                list.SetPipelineState(&scene.compute);
                list.SetComputeRootUnorderedAccessView(0, data.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
            });
            let copy = QueuePass::new(host, D3D12_COMMAND_LIST_TYPE_COPY, |list| {
                list.CopyBufferRegion(&readback, 0, &data, 0, BUFFER_BYTES as u64);
            });
            Self {
                data,
                readback,
                compute,
                copy,
                fence: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
            }
        }
    }

    // The buffer was just written as COPY_DEST in this direct submission.
    unsafe fn record_partial(
        &self,
        list: &ID3D12GraphicsCommandList,
        dest: &ID3D12Resource,
        frame: usize,
    ) {
        // SAFETY: resources and both ranges stay live through the direct fence.
        unsafe {
            list.ResourceBarrier(&[transition(
                &self.data,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let count = if frame % 32 < 16 { 256 } else { 64 };
            let ranges = (0..count).map(|i| {
                let offset = i * 256 + (i / 16) * 256;
                (&self.data, offset, offset, 256)
            });
            readback::record(list, dest, ranges);
        }
    }

    fn submit(&self, host: &Host, frame: usize) {
        let base = frame as u64 * 3;
        // SAFETY: single monotonic timeline; each GPU write is ordered before
        // the next consumer. Readback is mapped only after COPY completes.
        unsafe {
            host.queue.Signal(&self.fence, base + 1).unwrap();
            for (i, pass) in [&self.compute, &self.copy].into_iter().enumerate() {
                let value = base + 1 + i as u64;
                pass.queue.Wait(&self.fence, value).unwrap();
                pass.queue.ExecuteCommandLists(&[Some(pass.list.clone())]);
                pass.queue.Signal(&self.fence, value + 1).unwrap();
            }
        }
    }

    fn consume(&self, host: &Host, frame: usize, shade: u8, probe: bool) -> u64 {
        let base = frame as u64 * 3;
        // SAFETY: submission signals the copy fence before this buffer is observed.
        unsafe {
            let start = Instant::now();
            if probe {
                readback::wait(&self.fence, base + 3, host.event);
            } else {
                wait_host_fence(
                    &self.fence,
                    base + 3,
                    host.event,
                    "stage09 cross-queue readback",
                );
            }
            assert_eq!(self.fence.GetCompletedValue(), base + 3);
            let wait = start.elapsed().as_micros() as u64;
            let mut ptr = std::ptr::null_mut();
            self.readback.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), BUFFER_BYTES);
            assert_eq!(&bytes[4..8], &17u32.to_le_bytes());
            assert!(bytes[..4].iter().chain(&bytes[8..]).all(|&v| v == shade));
            self.readback.Unmap(0, None);
            wait
        }
    }
}

fn location(
    resource: &ID3D12Resource,
    offset: Option<u64>,
    extent: [u32; 2],
) -> D3D12_TEXTURE_COPY_LOCATION {
    // SAFETY: borrowed COM pointer. The owner survives recording and execution.
    let p = unsafe { std::mem::transmute_copy(resource) };
    if let Some(offset) = offset {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: p,
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: FORMAT,
                        Width: extent[0],
                        Height: extent[1],
                        Depth: 1,
                        RowPitch: extent[0] * 4,
                    },
                },
            },
        }
    } else {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: p,
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        }
    }
}

#[test]
#[ignore = "guarded release benchmark with a real swap chain"]
fn stage08_presented_scene() {
    presented_scene(256, false, false, false)
}

#[test]
#[ignore = "guarded 4096-draw release benchmark on AC power"]
fn stage09_presented_scene() {
    presented_scene(512, true, false, false)
}

#[test]
#[ignore = "guarded 4096-draw bundle comparison on AC power"]
fn stage09_bundle_scene() {
    presented_scene(512, true, true, false)
}

#[test]
#[ignore = "guarded 1080p readback benchmark on AC power"]
fn stage10_readback_scene() {
    presented_scene(512, true, false, true)
}

fn presented_scene(draws: usize, profile: bool, reuse: bool, large: bool) {
    let overlap = large && std::env::var_os("VICTORY_TEST_OVERLAP").is_some_and(|v| v == "1");
    let streamed = large && std::env::var_os("VICTORY_TEST_STREAMED").is_some_and(|v| v == "1");
    let warm = if streamed { 80 } else { WARM };
    let coverage = if streamed { [96, 48] } else { [8, 8] };
    let extent = if large { [1920, 1080] } else { [W, H] };
    let bytes = (extent[0] * extent[1] * 4) as usize;
    let frames = if large { warm + 400 } else { FRAMES };
    let host = host().unwrap();
    let white = Arc::new(Scene::new(host, false, large, coverage));
    let black = profile.then(|| Arc::new(Scene::new(host, true, large, coverage)));
    let hwnd = window(extent[0], extent[1]).unwrap();
    // SAFETY: the swap chain is attached to our window and uses the same
    // direct queue as Host::execute; all frame resources live past its fence.
    unsafe {
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let swap: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(
                &host.queue,
                hwnd,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: extent[0],
                    Height: extent[1],
                    Format: FORMAT,
                    BufferCount: 2,
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap()
            .cast()
            .unwrap();
        let readback = host
            .read_back_buffer(bytes as u64 + if overlap { 48 } else { 32 })
            .unwrap();
        let mut queries = None;
        host.device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: if overlap { 6 } else { 4 },
                    NodeMask: 0,
                },
                &mut queries,
            )
            .unwrap();
        let queries: ID3D12QueryHeap = queries.unwrap();
        let hz = host.queue.GetTimestampFrequency().unwrap();
        let cross = profile.then(|| CrossQueue::new(host, &white));
        let early = overlap.then(|| host.read_back_buffer(BUFFER_BYTES as u64).unwrap());
        let mut waits = Vec::new();
        let mut auxiliary_us = [0.0; 2];
        let mut partial_us = Vec::new();
        let mut category_ticks = [0u64; 3];
        let mut samples = Vec::new();
        let mut cpu = Vec::new();
        let mut gpu = Vec::new();
        let mut last = Instant::now();
        let mut before = (0, 0, 0);
        let mut peak = [0; 2];
        let mut cache_warm = [0; 4];
        // Each slot is distinct image content read by the GPU. At the streaming
        // tier keep up to 64 mapped uploads, updating alternating halves after
        // the last consumer fence. Grow only as frames touch new slots.
        let mut images = Vec::new();
        for frame in 0..frames {
            if frame == warm {
                last = Instant::now();
                let (made, reuse, _) = card_budgets::metrics();
                before = (made, reuse, RESIDENT[0].load(Ordering::Relaxed));
                cache_warm = crate::pipeline::library_metrics().1;
                let _ = crate::list::thin::metrics();
            }
            // The replacement PSO has a different output. Replaying a stale
            // bundle across this generation fails the per-pixel comparison.
            let next_generation = profile && (frame - frame.min(warm)) / 50 % 2 == 1;
            let scene = if next_generation {
                black.as_ref().unwrap()
            } else {
                &white
            };
            let foreground = if next_generation { 0 } else { 255 };
            let begin = Instant::now();
            let target: ID3D12Resource = swap.GetBuffer(swap.GetCurrentBackBufferIndex()).unwrap();
            let rtv = host.rtv(Some(&target), None);
            // Vary the demand for 128 KiB slices in bounded 16-frame bursts.
            let slices = if frame % 32 < 16 { 8 } else { 1 };
            let (piece, upload, offset, ptr) = crate::pool::staging(
                host,
                (BUFFER_BYTES * slices) as u64,
                (1, frame as u64),
                true,
            )
            .unwrap()
            .unwrap();
            let shade = (frame % 200) as u8;
            std::ptr::write_bytes(ptr, shade, BUFFER_BYTES * slices);
            let mut background = [shade; 2];
            let persistent = if large {
                let index = if streamed { frame % 64 } else { 0 };
                if index == images.len() {
                    let (image, ptr) = host.upload_buffer(bytes as u64).unwrap();
                    std::ptr::write_bytes(ptr, shade, bytes);
                    images.push((image, ptr, background));
                }
                let (image, ptr, colours) = &mut images[index];
                if streamed {
                    let half = (frame / 64) % 2;
                    std::ptr::write_bytes(ptr.add(half * (bytes / 2)), shade, bytes / 2);
                    colours[half] = shade;
                    background = *colours;
                } else {
                    std::ptr::write_bytes(*ptr, shade, bytes);
                }
                Some(&*image)
            } else {
                None
            };
            let first = host.new_list().unwrap();
            first.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            if let Some(cross) = &cross {
                first
                    .list
                    .CopyBufferRegion(&cross.data, 0, &upload, offset, BUFFER_BYTES as u64);
            }
            first.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            for slice in 0..if large { 1 } else { slices } {
                let (texture_upload, at) = persistent
                    .map_or((&upload, offset + (slice * BUFFER_BYTES) as u64), |buf| {
                        (buf, 0)
                    });
                first.list.CopyTextureRegion(
                    &location(&target, None, extent),
                    0,
                    0,
                    0,
                    &location(texture_upload, Some(at), extent),
                    None,
                );
            }
            first.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            if profile {
                first.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            }
            if overlap {
                first.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 4);
                cross
                    .as_ref()
                    .unwrap()
                    .record_partial(&first.list, early.as_ref().unwrap(), frame);
                first.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 5);
                first.list.ResolveQueryData(
                    &queries,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    4,
                    2,
                    &readback,
                    bytes as u64 + 32,
                );
            }
            first.close();
            if overlap {
                host.execute_sync_internal(&first);
                cross.as_ref().unwrap().submit(host, frame);
            }
            let r = (0..8)
                .map(|_| {
                    let scene = Arc::clone(scene);
                    crate::list::thin::scene_recording(Box::new(move |list| {
                        scene.record(host, list, rtv, draws, reuse, extent);
                        false
                    }))
                })
                .collect::<Vec<_>>();
            let end = host.new_list().unwrap();
            if profile {
                end.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            }
            end.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            end.list.CopyTextureRegion(
                &location(&readback, Some(0), extent),
                0,
                0,
                0,
                &location(&target, None, extent),
                None,
            );
            end.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            end.list.EndQuery(
                &queries,
                D3D12_QUERY_TYPE_TIMESTAMP,
                if profile { 3 } else { 1 },
            );
            end.list.ResolveQueryData(
                &queries,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                if profile { 4 } else { 2 },
                &readback,
                bytes as u64,
            );
            if large && !overlap {
                cross.as_ref().unwrap().record_partial(
                    &end.list,
                    &cross.as_ref().unwrap().readback,
                    frame,
                );
            }
            end.close();
            let backs = r
                .iter()
                .map(|rec| {
                    rec.wait();
                    rec.back()
                })
                .collect::<Vec<_>>();
            let (taken, order) = crate::list::detach(&backs);
            assert_eq!(order.len(), 8);
            let mut lists = Vec::with_capacity(order.len() + 2);
            if !overlap {
                lists.push(&first);
            }
            lists.extend(order.iter().map(|&i| taken[i].host()));
            lists.push(&end);
            let prep = begin.elapsed().as_micros() as u64;
            host.execute(&lists);
            if let Some(cross) = &cross {
                if large {
                    let mut ptr = std::ptr::null_mut();
                    let ready = early.as_ref().unwrap_or(&cross.readback);
                    ready.Map(0, None, Some(&mut ptr)).unwrap();
                    let count = if frame % 32 < 16 { 256 } else { 64 };
                    for i in 0..count {
                        let offset = i * 256 + (i / 16) * 256;
                        assert!(
                            std::slice::from_raw_parts(ptr.cast::<u8>().add(offset), 256)
                                .iter()
                                .all(|&v| v == shade)
                        );
                    }
                    ready.Unmap(0, None);
                }
                if !overlap {
                    cross.submit(host, frame);
                }
                let us = cross.consume(host, frame, shade, overlap);
                if frame >= warm {
                    waits.push(us);
                    for (i, pass) in [&cross.compute, &cross.copy].iter().enumerate() {
                        auxiliary_us[i] +=
                            pass.timer.as_ref().map_or(f64::NAN, PassTimer::elapsed_us);
                    }
                }
            }
            for item in &taken {
                let notes =
                    item.host().budget.get().unwrap().as_ref().unwrap().data() as *const u32;
                assert_eq!(*notes.add(1), 17, "compute output");
            }
            crate::list::recycle(taken, &order);
            scene.held.lock().unwrap().clear();
            if crate::residency::experimental() {
                piece.recycle_completed()
            } else {
                drop(piece)
            }
            let mut mapped = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut mapped)).unwrap();
            for y in 0..extent[1] as usize {
                let row = std::slice::from_raw_parts(
                    mapped.cast::<u8>().add(y * extent[0] as usize * 4),
                    extent[0] as usize * 4,
                );
                let split = if y < coverage[1] as usize {
                    coverage[0] as usize * 4
                } else {
                    0
                };
                let row_shade = background[usize::from(y >= extent[1] as usize / 2)];
                assert!(
                    row[..split].iter().enumerate().all(|(i, &v)| v
                        == if large && next_generation && ((i / 4) ^ y) & 1 != 0 {
                            255
                        } else {
                            foreground
                        })
                        && row[split..].iter().all(|&v| v == row_shade),
                    "pixel mismatch frame {frame} row {y}"
                );
            }
            let t = mapped.cast::<u8>().add(bytes).cast::<u64>();
            if profile && frame >= warm {
                for (i, total) in category_ticks.iter_mut().enumerate() {
                    *total += *t.add(i + 1) - *t.add(i);
                }
            }
            let gpu_us = (*t.add(if profile { 3 } else { 1 }) - *t) * 1_000_000 / hz;
            if overlap && frame >= warm {
                partial_us.push((*t.add(5) - *t.add(4)) * 1_000_000 / hz);
            }
            readback.Unmap(0, None);
            assert_eq!(
                swap.Present(0, DXGI_PRESENT(0)).0,
                0,
                "Present must succeed with S_OK"
            );
            let now = Instant::now();
            if frame >= warm {
                samples.push((now - last).as_micros() as u64);
                gpu.push(gpu_us);
                cpu.push(prep);
            }
            if large && (frame + 1) % 20 == 0 {
                eprintln!("stage10 completed={}", frame + 1);
            }
            last = now;
            let staging = crate::pool::summaries().unwrap().1;
            peak[0] = peak[0].max(staging.total);
            peak[1] = peak[1].max(staging.resting);
            if frame == 0 {
                eprintln!("first_frame_pso={:?}", crate::pipeline::library_metrics().1);
            }
        }
        if large {
            eprintln!(
                "stage10 ranges_commands_bytes={:?} ready_wait_us={:?}",
                readback::metrics(),
                readback::waits()
            );
        }
        let seconds = samples.iter().sum::<u64>() as f64 / 1e6;
        let pct = |v: &mut Vec<u64>| {
            v.sort_unstable();
            [50, 95, 99].map(|p| v[(v.len() * p).div_ceil(100) - 1])
        };
        if overlap {
            eprintln!("stage10 partial_gpu_us={:?}", pct(&mut partial_us));
        }
        if profile {
            let us = category_ticks.map(|n| n as f64 * 1e6 / hz as f64 / samples.len() as f64);
            eprintln!(
                "stage09 draws={} gpu_mean_us_upload_render_readback={us:?}",
                draws * 8
            );
            eprintln!("cross_queue_cpu_fence_us={:?}", pct(&mut waits));
            eprintln!(
                "compute_copy_mean_us={:?}",
                auxiliary_us.map(|v| v / samples.len() as f64)
            );
            let mut sorted = samples.clone();
            sorted.sort_unstable();
            eprintln!(
                "median_fps={} longest_us={}",
                1e6 / sorted[(sorted.len() - 1) / 2] as f64,
                sorted[sorted.len() - 1]
            );
        }
        let ft = pct(&mut samples);
        let cp = pct(&mut cpu);
        let gp = pct(&mut gpu);
        let (made, reuse, _) = card_budgets::metrics();
        let (workers, _, thin, _, _, _) = crate::list::thin::metrics();
        let pso = crate::pipeline::library_metrics().1;
        let warm_pso = std::array::from_fn::<_, 4, _>(|i| pso[i] - cache_warm[i]);
        eprintln!(
            "stage08 frames={} fps={:.2} low1={:.2} frame_us={ft:?} prep_us={cp:?} gpu_us={gp:?} workers={workers} policy={} thin_us_total={thin} staging_peak_bytes={peak:?} resident_calls={} budgets={:?} warm_pso={warm_pso:?} verified_pixels={} flags={:?}",
            samples.len(),
            samples.len() as f64 / seconds,
            1e6 * samples.len().div_ceil(100) as f64
                / samples
                    .iter()
                    .rev()
                    .take(samples.len().div_ceil(100))
                    .sum::<u64>() as f64,
            crate::cores::scheduling_policy().as_str(),
            RESIDENT[0].load(Ordering::Relaxed) - before.2,
            [made - before.0, reuse - before.1],
            samples.len() * bytes / 4,
            [
                crate::residency::adaptive(),
                crate::residency::experimental(),
                card_budgets::enabled(),
                create_card_resident(),
                crate::pipeline::library_metrics().0
            ]
        );
    }
}
