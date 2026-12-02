# VIctory-Lite Development Roadmap

**Target hardware reference:** Acer Nitro V15 — Intel Core i5-13420H (4 P-cores + 4 E-cores / 12 threads), NVIDIA GeForce RTX 3050 Laptop (6 GB VRAM), 16 GB RAM, Windows 11.  
**Target envelope:** 4–8 GB VRAM GPUs, 16 GB RAM, mid-range CPUs (preserving compatibility with higher-end hardware).  
**Long-term goal:** Stable **30 real FPS** without Frame Generation and without sacrificing core visual fidelity.

---

## Stages

### Stage 00 — Project Creation & Structuring (`Etapa 00`)
- Create independent repository `enthonyaraujo/VIctory-Lite` preserving full Git history, `GPL-3.0-or-later` license, and upstream attribution.
- Configure `origin`, `upstream`, and temporary `old-fork` remotes.
- Establish a streamlined development workflow exclusively on `main`.
- Update user-facing project identity, documentation (`README.md`, `docs/ROADMAP.md`, `docs/optimization/ETAPA-00-SETUP.md`), and audit GitHub Actions workflows.

### Stage 01 — Diagnostics, Instrumentation & Stabilization (`Etapa 01`)
- Establish a reproducible hardware baseline from local gameplay logs and crash reports.
- Audit rendering flow, VRAM/RAM usage, texture pool fragmentation, and freeze/crash root causes.
- Add low-overhead telemetry for host RAM/commit/shared VRAM and texture pool fragmentation.
- Implement minimal, evidence-backed stability fixes (correctness first; interactive A/B validation required before declaring stabilization complete).

### Stage 02 — RAM & VRAM Optimization (`Etapa 02`) — *Completed (experimental opt-in)*
- Stage 02.2 makes adaptive memory experimental (`VICTORY_ADAPTIVE_MEMORY=1` opt-in; unset or `0` selects conventional allocation). Required-transfer error propagation and validation before queue submission apply in both modes.
- Controlled D3D12 A/B validation (29/11/2026) confirmed `-120 MiB` scratch/private/shared VRAM under fixed high pressure, `-52%` to `-97.2%` fewer buffer creations, and `24/24` integrity/staging/OOM checks passing; `VICTORY_ADAPTIVE_MEMORY` remains **disabled by default** pending paired in-scene A/B validation, mixed-load peak refinement (`+16.6/+20.0 MiB`), and long-session stability tests. See [ETAPA-02-GERENCIAMENTO-MEMORIA.md](optimization/ETAPA-02-GERENCIAMENTO-MEMORIA.md), [ETAPA-02.1-VALIDACAO.md](optimization/ETAPA-02.1-VALIDACAO.md), and [ETAPA-02.2-ESTABILIZACAO.md](optimization/ETAPA-02.2-ESTABILIZACAO.md).

### Stage 03 — Adaptive Texture Management & Streaming (`Etapa 03`) — *Implemented & synthetically validated (awaiting in-scene validation & commit approval)*
- Audited texture streaming (`TextureQueue`, `draw.rs`, `tiles.rs`, `texture.rs`, `resource.rs`, `pool.rs`) and eliminated proven bottlenecks: O(K) `by_due` queue indexing + incremental census (`16.6x–17.2x` faster scans on 25k slots, `-83%` to `-90.3%` concurrent lock wait), lock-free `KnownSlot`/`has_held`/`away_count`/`unmade` fast paths, obsolete-write cancellation, and per-pass deduplication.
- Added best-fit tile heap packing, per-heap batched `UpdateTileMappings` (`-75.6%` calls, `1.81x–1.87x` faster on RTX 3050), zero-VRAM `ReuseExistingOnly` tile promotion under `!room` (`16/16` promoted with `0 B` heap growth), one-shot `on_demand` trimmed staging (`-98.3%` redundant bytes on 1024×1024 mips `3..10`), `written_mips` zero-fill avoidance, unmapped `PreludeUpload` copy skipping, and 5-second streaming telemetry (with admission latency P50/P95/P99).
- Validated across the full workspace suite (`1,151` passed, `0` failed), pixel-exact RGBA8 RTX 3050 readback, and both `VICTORY_ADAPTIVE_MEMORY=0` (default) and `1`; interactive in-scene paired validation remains pending. See [ETAPA-03-STREAMING-TEXTURAS.md](optimization/ETAPA-03-STREAMING-TEXTURAS.md).

### Stage 04 — Refresh & Submission Thread Optimization (`Etapa 04`) — *Completed (committed on `main`: `1498966`, `09bc22b`, `58c5fbe`, `e64c388`)*
- Audited `victory-submit`, `watch.rs`, `shadow.rs`, `host.rs`, `queue/behind.rs`, `texture.rs`, and `list.rs`, eliminating proven redundant work and lock contention: lock-free `watch::is_kept()` short-circuiting redundant `ask_ahead`/`ask_ahead_done`, unified single-lock `ask_once` with `O(log M)` binary lookup, inline `SpanList` preventing bounding-box gap over-scans (`-33.3%` bytes scanned), merged `CopiedState` (8-slot `ranged` + single mutex) + lock-free `pending_count` + gap-aware `nothing_new`, and alias-safe narrowed `Batch::title_written_range`.
- Accelerated CPU buffer comparisons and snapshots via lock-free `wide_each` + `SyncSlots` + runtime-dispatched AVX2 `slices_differ` in `find_pieces` (`-52.5%` P50 / `-63.7%` P95–P99 on 96 MiB), AVX2 `word_runs` in `Shadow::take`, `O(log N)` binary insert in `shadow::give_back`, and allocation-free `Shadow::land_card` fast paths.
- Cut critical sections and submission allocations by running `Lane::unfold` outside `LANE.state`, shrinking `CARD_WORK` in `Host::card_before` (moving `card_make_before`, `send::take`, and `sync`/`check` list recording out of the lock), adding `HostList::step_flags` and `Deferred::clear_for_reuse`, in-place `join_ranges`, lock-free `HOST_WRITTEN`/`VALUE_WAITS`/`IDLE` fast paths, `DiffersRing` eliminating monotonic `WHY_MOST` GPU drains (`29 -> 0` over 500 overlapping flights), and 5-second `submission telemetry (5s)` (with active prep P50/P95/P99).
- Validated across the full workspace (`1,171` passed, `0` failed; `499` GPU / `552` diagnostics), RTX 3050 byte-exact & pixel-exact readback, and release A/B benchmarks (`-40.8%` P50 / `-53.3%` P95–P99 unchanged refreshes) in both `VICTORY_ADAPTIVE_MEMORY=0` (default) and `1`; real-gameplay baseline logged (`victory-nvidia-play-20261201-183935-14568.log`: refreshes reduced to `11.1 ms` median, `20.6 GiB` gap scans avoided per 5s). See [ETAPA-04-OTIMIZACAO-CPU.md](optimization/ETAPA-04-OTIMIZACAO-CPU.md).

### Stage 05 — Parallelism, Scheduling & CPU/GPU Synchronization (`Etapa 05`) — *Committed on local `main` (in-scene validation pending)*
- Added portable CPU topology detection (`GetSystemCpuSetInformation` across Intel Hybrid P+E, Intel/AMD uniform, AMD dual-CCD multi-LLC, non-SMT, and safe fallback), fixed `VICTORY_HELPER_PRIORITY` accidentally elevating Stage 3 `victory-list-*` threads to `ABOVE_NORMAL`, aligned `victory-relay`/`victory-late-wait` priority, and added opt-in reversible scheduling (`VICTORY_SCHEDULING_POLICY=conventional|balanced|auto`, `VICTORY_THIN_THREADS=auto`, E-core background hints for pipelines/ahead).
- Eliminated hot-path lock contention in command-list translation and worker pools: `StateLease` eliding per-call `List::state` locks, batched `Recording::run` chunk draining, `TLS_WORDS` chunk cache, stack `[u64; 8]` in `state::targets`, lock-free atomic `land::Pool::each` (`-79.1%` P50), and single-box atomic `BatchDone` + chunked stride `shadow::wide_each` (`-14.3%` P50). Controlled `--release` A-B-B-A benchmarks measured `-64.5%` wall P50 (`-91.9%` cumulative worker CPU) on `THIN` translation and confirmed `4` (`auto`)–`6` workers outperform conventional `8` on 4P+4E under CPU pressure.
- Eliminated proven avoidable CPU/GPU waits without weakening barriers/fences/coherence: moved `LINE_LANDED` wakeup ahead of `log_messages()` and offloaded `bury()` to `victory-late-wait` (after waking `victory-submit`), eliminated the unconditional 1.5s `sweep()` GPU settle (`-98.6%` P50 on RTX 3050, retiring `texture::let_go_idle` staging via `host::retire`), enabled targeted partial `relay_wait` in `settle_stale()`, `card_results_low()`, `late_met()`, and `settle_for_fence_value()`, added monotonic-ticket coalescing to `mapped()` (`-45.9%` P50 across 8 concurrent threads), guarded `victory-ahead` under host RAM/commit pressure, and added low-overhead 5-second `parallelism telemetry (5s)` (topology, workers, work/wait, queue depths, migrations, frame P50/P95/P99, sweeps).
- Validated across the full workspace (`1,184` passed, `0` failed; `512` GPU / `565` diagnostics; `0` clippy warnings in `victory-gpu`), RTX 3050 byte-exact & pixel-exact readback, and release build (`target/release/victory.exe` SHA-256 `0D3A76868AAC24A94289201E3702148F78AFA20FB6BE67B0D56A4A5042D0C97F`) with `VICTORY_ADAPTIVE_MEMORY=0`; interactive in-scene paired validation remains pending. See [ETAPA-05-PARALELISMO.md](optimization/ETAPA-05-PARALELISMO.md).

### Stage 06 — Memory Residency, VRAM & RAM (`Etapa 06`)
- Audit allocation ownership, reuse, quarantine and fence lifetimes. Use effective DXGI budgets to size idle staging and limit speculative growth. Measure host and GPU memory pressure, texture queue progress and residency stalls.
- Keep `VICTORY_RESIDENCY=1` experimental and `VICTORY_ADAPTIVE_MEMORY` disabled by default. Compare with the Stage 05 baseline at `9541d7b`. See [ETAPA-06-RESIDENCIA-MEMORIA.md](optimization/ETAPA-06-RESIDENCIA-MEMORIA.md).

### Stage 06.1 — Performance Regression and Resource Retirement (`Etapa 06.1`)
- Correlate gameplay stalls with CPU preparation, residency and retirement. Release eligible references in bounded batches on a separate worker, retaining the existing submission watermark and safety lag. See [ETAPA-06.1-REGRESSOES.md](optimization/ETAPA-06.1-REGRESSOES.md).

### Stage 06.2 — Residency Calls, Paging & Staging (`Etapa 06.2`)
- Attribute residency calls to their allocation paths. Experiment with resident-at-creation UPLOAD buffers and early staging reuse for copies with confirmed fence completion. See [ETAPA-06.2-RESIDENCIA-PAGINACAO.md](optimization/ETAPA-06.2-RESIDENCIA-PAGINACAO.md).

### Stage 07 — Graphics Pipeline, Shaders & Card Buffers (`Etapa 07`)
- On the RTX 3050 Laptop, reusing completed indirect-budget buffers removed all 256 post-warmup creations in the four-list churn test. Coordinating concurrent PSO requests cut builds from 97–99 to 32 per 128 requests. Draw GPU timestamps stayed near 0.98 ms and some submission P99 samples worsened. All three experiments default to off pending paired interactive frame times and longer memory-pressure runs. See [ETAPA-07-PIPELINE-GRAFICO.md](optimization/ETAPA-07-PIPELINE-GRAFICO.md).

### Stage 08 — Integration, Performance Profiles & Validation (`Etapa 08`)

- Added opt-in LOW, BALANCED, PERFORMANCE and AUTO profiles to `victory play`. CONVENTIONAL remains the default. AUTO selected BALANCED on the reference RTX 3050 Laptop with the measured memory headroom.
- Completed 86 controlled release runs. In the paired procedural scene, BALANCED reduced staging backing from 128 to 64 MiB and non-local peaks from 166–170 to 102–103 MiB. Byte and pixel comparisons passed. The two comparisons gave different directions for frame-time P99.
- Paired title frame times, long sessions and physical hardware tiers beyond the reference Nitro remain open. See [ETAPA-08-PERFIS-DESEMPENHO.md](optimization/ETAPA-08-PERFIS-DESEMPENHO.md).

### Stage 09 — CPU/GPU Pipeline Architecture (`Etapa 09`)

- Compared command re-recording and immutable D3D12 bundles at 4,096 draws per frame with ordered graphics, compute and copy work. Reuse passed byte and pixel validation across a shader change. Preparation and frame-time gains did not repeat across paired runs, so the bundle prototype stays in the benchmark.
- A 120-frame DLSS presentation probe reproduced the Streamline warning only without its presentation proxy. Neither route showed increasing DXGI usage between samples at frames 30 and 120 with fixed inputs. See [ETAPA-09-ARQUITETURA-PIPELINE.md](optimization/ETAPA-09-ARQUITETURA-PIPELINE.md).

### Stage 10 — Readbacks, Comparisons & CPU/GPU Synchronization

- Added an opt-in contiguous card-readback recorder to the relay and synchronous production paths. The recorder retains range order, checks resource identity and keeps the original publication fence. The relay validates completion before exposing results.
- Guarded 1080p experiments reduced readback command count and targeted fence overhead. Frame-time tails varied across paired runs. See [ETAPA-10-SINCRONIZACAO-READBACKS.md](optimization/ETAPA-10-SINCRONIZACAO-READBACKS.md).
