//! Presented procedural benchmark. The caller supplies the Stage 08 safety guard.
use super::*;
use std::{sync::Arc, time::Instant};
use windows::core::s;

const W: u32 = 256;
const H: u32 = 128;
const BYTES: usize = (W * H * 4) as usize;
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

struct Scene {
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
    fn new(host: &Host) -> Self {
        let vs = compile(SHADER, s!("vs"), s!("vs_5_1")).unwrap();
        let ps = compile(SHADER, s!("ps"), s!("ps_5_1")).unwrap();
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
                held: Mutex::default(),
                vs,
                ps,
                root,
                compute_root,
                compute,
            }
        }
    }

    fn record(&self, host: &Host, list: &HostList, rtv: D3D12_CPU_DESCRIPTOR_HANDLE) {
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
                "stage08-procedural-white-v1",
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
                Width: W as f32,
                Height: H as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.list.RSSetScissorRects(&[RECT {
                right: 8,
                bottom: 8,
                ..Default::default()
            }]);
            for _ in 0..256 {
                list.list.DrawInstanced(3, 1, 0, 0);
            }
            // Native command lists do not retain referenced PSOs.
            self.held.lock().unwrap().push(pso);
        }
    }
}

fn location(resource: &ID3D12Resource, offset: Option<u64>) -> D3D12_TEXTURE_COPY_LOCATION {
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
                        Width: W,
                        Height: H,
                        Depth: 1,
                        RowPitch: W * 4,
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
    let host = host().unwrap();
    let scene = Arc::new(Scene::new(host));
    let hwnd = window(W, H).unwrap();
    // SAFETY: the swap chain is attached to our window and uses the same
    // direct queue as Host::execute; all frame resources live past its fence.
    unsafe {
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let swap: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(
                &host.queue,
                hwnd,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: W,
                    Height: H,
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
        let readback = host.read_back_buffer(BYTES as u64 + 16).unwrap();
        let mut queries = None;
        host.device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 2,
                    NodeMask: 0,
                },
                &mut queries,
            )
            .unwrap();
        let queries: ID3D12QueryHeap = queries.unwrap();
        let hz = host.queue.GetTimestampFrequency().unwrap();
        let mut samples = Vec::new();
        let mut cpu = Vec::new();
        let mut gpu = Vec::new();
        let mut last = Instant::now();
        let mut before = (0, 0, 0);
        let mut peak = [0; 2];
        let mut cache_warm = [0; 4];
        for frame in 0..FRAMES {
            if frame == WARM {
                last = Instant::now();
                let (made, reuse, _) = card_budgets::metrics();
                before = (made, reuse, RESIDENT[0].load(Ordering::Relaxed));
                cache_warm = crate::pipeline::library_metrics().1;
                let _ = crate::list::thin::metrics();
            }
            let begin = Instant::now();
            let target: ID3D12Resource = swap.GetBuffer(swap.GetCurrentBackBufferIndex()).unwrap();
            let rtv = host.rtv(Some(&target), None);
            // Vary the demand for 128 KiB slices in bounded 16-frame bursts.
            let slices = if frame % 32 < 16 { 8 } else { 1 };
            let (piece, upload, offset, ptr) =
                crate::pool::staging(host, (BYTES * slices) as u64, (1, frame as u64), true)
                    .unwrap()
                    .unwrap();
            let shade = (frame % 200) as u8;
            std::ptr::write_bytes(ptr, shade, BYTES * slices);
            let first = host.new_list().unwrap();
            first.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            first.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            for slice in 0..slices {
                first.list.CopyTextureRegion(
                    &location(&target, None),
                    0,
                    0,
                    0,
                    &location(&upload, Some(offset + (slice * BYTES) as u64)),
                    None,
                );
            }
            first.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            first.close();
            let r = (0..8)
                .map(|_| {
                    let scene = Arc::clone(&scene);
                    crate::list::thin::scene_recording(Box::new(move |list| {
                        scene.record(host, list, rtv);
                        false
                    }))
                })
                .collect::<Vec<_>>();
            let end = host.new_list().unwrap();
            end.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            end.list.CopyTextureRegion(
                &location(&readback, Some(0)),
                0,
                0,
                0,
                &location(&target, None),
                None,
            );
            end.list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            end.list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            end.list.ResolveQueryData(
                &queries,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                2,
                &readback,
                BYTES as u64,
            );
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
            let mut lists = vec![&first];
            lists.extend(order.iter().map(|&i| taken[i].host()));
            lists.push(&end);
            let prep = begin.elapsed().as_micros() as u64;
            host.execute(&lists);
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
            for y in 0..H as usize {
                let row = std::slice::from_raw_parts(
                    mapped.cast::<u8>().add(y * W as usize * 4),
                    W as usize * 4,
                );
                let split = if y < 8 { 32 } else { 0 };
                assert!(
                    row[..split].iter().all(|&v| v == 255)
                        && row[split..].iter().all(|&v| v == shade),
                    "pixel mismatch frame {frame} row {y}"
                );
            }
            let t = mapped.cast::<u8>().add(BYTES).cast::<u64>();
            let gpu_us = (*t.add(1) - *t) * 1_000_000 / hz;
            readback.Unmap(0, None);
            assert_eq!(
                swap.Present(0, DXGI_PRESENT(0)).0,
                0,
                "Present must succeed with S_OK"
            );
            let now = Instant::now();
            if frame >= WARM {
                samples.push((now - last).as_micros() as u64);
                gpu.push(gpu_us);
                cpu.push(prep);
            }
            last = now;
            let staging = crate::pool::summaries().unwrap().1;
            peak[0] = peak[0].max(staging.total);
            peak[1] = peak[1].max(staging.resting);
            if frame == 0 {
                eprintln!("first_frame_pso={:?}", crate::pipeline::library_metrics().1);
            }
        }
        let seconds = samples.iter().sum::<u64>() as f64 / 1e6;
        let pct = |v: &mut Vec<u64>| {
            v.sort_unstable();
            [v[49], v[94], v[98]]
        };
        let ft = pct(&mut samples);
        let cp = pct(&mut cpu);
        let gp = pct(&mut gpu);
        let (made, reuse, _) = card_budgets::metrics();
        let (workers, _, thin, _, _, _) = crate::list::thin::metrics();
        let pso = crate::pipeline::library_metrics().1;
        let warm_pso = std::array::from_fn::<_, 4, _>(|i| pso[i] - cache_warm[i]);
        eprintln!(
            "stage08 frames=100 fps={:.2} low1={:.2} frame_us={ft:?} prep_us={cp:?} gpu_us={gp:?} workers={workers} policy={} thin_us_total={thin} staging_peak_bytes={peak:?} resident_calls={} budgets={:?} warm_pso={warm_pso:?} verified_pixels={} flags={:?}",
            100.0 / seconds,
            1e6 / (*samples.last().unwrap() as f64),
            crate::cores::scheduling_policy().as_str(),
            RESIDENT[0].load(Ordering::Relaxed) - before.2,
            [made - before.0, reuse - before.1],
            100 * W * H,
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
