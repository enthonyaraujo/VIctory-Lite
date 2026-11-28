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

### Stage 02 — RAM & VRAM Optimization (`Etapa 02`)
- Reduce host RAM and commit pressure on 16 GB systems (reactive command allocator trimming, staging/mirror budgets, shared-VRAM spill prevention).
- Optimize VRAM budget allocation between render targets, card buffer copies, and textures on 4–8 GB GPUs.

### Stage 03 — Adaptive Texture Management & Streaming (`Etapa 03`)
- Improve texture queue admission, priority scheduling, and bindless slot eviction/mip demotion under tight VRAM budgets.
- Minimize pool fragmentation and `MakeResident` latency spikes while preserving texture completeness.

### Stage 04 — Refresh & Submission Thread Optimization (`Etapa 04`)
- Attack CPU overhead in `victory-submit`, specifically eliminating redundant no-copy resource refreshes and reducing lock contention (`submission lock`, `TextureQueue lock`).
- Reduce CPU buffer comparison/snapshot overhead by leveraging GPU compares where VRAM budget allows.

### Stage 05 — Parallelism & Hybrid CPU Optimization (`Etapa 05`)
- Tune worker thread counts (`VICTORY_THIN_THREADS`, `dstorage`, `victory-wide`, `victory-land`, pipeline workers) for hybrid P-core / E-core architectures (e.g., 4P+4E / 12 threads) to eliminate oversubscription and tail-latency spikes.

### Stage 06 — Shader & Pipeline Optimization (`Etapa 06`)
- Reduce pipeline compilation overhead, memory footprint during cold/warm shader cache loads, and descriptor heap scanning cost.

### Stage 07 — Adaptive Profile for Mid-Range Hardware (`Etapa 07`)
- Introduce automatic, hardware-aware default profiles (detecting VRAM tier, 16 GB RAM hosts, and hybrid CPUs) without requiring manual switch tuning, while leaving high-end hardware defaults unaffected.

### Stage 08 — Stability & Performance Validation (`Etapa 08`)
- Full controlled A/B validation across scenes, checkpoints, and hardware tiers.
- Verify visual integrity, long-session stability (no freezes/leaks/crashes), and real FPS / P95 / P99 frame-time targets.
