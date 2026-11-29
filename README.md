# VIctory-Lite

> **A lightweight VIctory variant focused on performance and memory efficiency for mid-range PCs.**

**VIctory-Lite** is an independent derivative of [VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) (which itself builds on [foxhound](https://github.com/readmet3xt-lab/foxhound) and [Marvisak's VIctory](https://github.com/Marvisak/VIctory)), preserving the full Git history, `GPL-3.0-or-later` license, and upstream attribution.

> **Asset Policy:** This repository contains **no game files, proprietary code, dumps, or assets**. You must provide your own legally obtained copy of the title. This project is not affiliated with or endorsed by the title's developer/publisher, NVIDIA, or AMD. See [docs/asset-policy.md](docs/asset-policy.md).

---

## Project Goal & Target Audience

Most compatibility-layer development has focused on high-end desktop hardware (32–64 GB RAM, 12–24 GB VRAM). **VIctory-Lite** aims to reduce the computational and memory overhead of the compatibility layer itself—without indiscriminately disabling visual features or relying on Frame Generation—so that entry-level and mid-range gaming laptops and desktops can run the layer reliably.

### Target Hardware Profile

- **Primary reference machine:** Acer Nitro V15 (`ANV15-51`), Windows 11 Pro (x64)
  - **CPU:** Intel Core i5-13420H (4 P-cores, 4 E-cores, 12 threads)
  - **GPU:** NVIDIA GeForce RTX 3050 Laptop (6 GB dedicated VRAM)
  - **RAM:** 16 GB system memory
- **Target envelope:** GPUs with **4–8 GB VRAM**, **16 GB RAM**, and mid-range hybrid or conventional CPUs, while preserving full compatibility with higher-end hardware.

---

## Experimental Status & Performance Goals

> **Experimental software:** VIctory-Lite is in active early development (Stages 00–02 completed in experimental scope). The adaptive memory policy (`VICTORY_ADAPTIVE_MEMORY=1`) is **disabled by default (opt-in)** while paired in-scene A/B validation remains pending. No new in-game FPS gains beyond the upstream baseline have been validated yet.

- **Long-term goal:** Reach, if technically feasible, **30 real, stable FPS** on the reference hardware **without relying on Frame Generation** and without excessive visual degradation.
- **Methodology:** Controlled A/B testing, low-overhead telemetry, and evidence-backed changes. FPS gains achieved by dropping geometry or missing textures are not considered valid optimizations.

See [docs/ROADMAP.md](docs/ROADMAP.md) for the full staged development plan (Stage 00 through Stage 08).

---

## Building from Source

### Requirements

- Windows 10 or 11 (x64) with an AVX2-capable CPU
- Direct3D 12 GPU (Shader Model 6.6+; Windows 10 users can fetch the Agility SDK via `victory.exe get-d3d12`)
- [Rust](https://rustup.rs) (toolchain pinned in `rust-toolchain.toml`)
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with **Desktop development with C++**
- Your own legally obtained dump of the title (`game_scarlett_master.exe`, stored outside this repository)

### Build & Run

```powershell
git clone https://github.com/enthonyaraujo/VIctory-Lite.git
cd VIctory-Lite

# Build release binary
cargo build --release -p victory

# Optional: fetch NVIDIA Streamline / DLSS DLLs (from NVIDIA's GitHub, git-ignored)
.\Get-NVIDIA-DLSS.cmd

# Optional: fetch AMD FSR 3 DLLs (from AMD's GitHub, git-ignored)
.\Get-AMD-FSR.cmd

# Launch (replace with the path to your own game_scarlett_master.exe)
target\release\victory.exe play "D:\Games\MyDump\game_scarlett_master.exe"
```

### In-Game Controls

- **F1:** Settings menu (DLSS, frame rate cap, console profile, memory/speed toggles, saved to `%LOCALAPPDATA%\victory\victory-settings.txt`).
- **F3:** Live telemetry overlay (FPS, frame time, draws, GPU/CPU load, RAM and VRAM).

Logs are written to `%LOCALAPPDATA%\victory\logs\`, and saves/data to `%LOCALAPPDATA%\victory\data\`. Set `VICTORY_HOME` to relocate these directories.

---

## Known Limitations

- **16 GB RAM & 6 GB VRAM pressure:** On mid-range laptops, combined title working set, VRAM spillover into shared system memory, and texture/buffer staging can cause severe memory pressure, missing textures, or stalls. Diagnosing and stabilizing this is the focus of Stage 01–03.
- **No ray tracing by default:** The title's ray tracing is disabled (`VICTORY_BVH_BUILDER=1` re-enables it at heavy cost); an ambient/specular estimate stands in for it.
- **First-run shader compilation stutter:** New builds or driver updates invalidate the pipeline library and compile pipelines in the background.
- **Inherited upstream limitations:** See [docs/README-foxhound.md](docs/README-foxhound.md), [docs/windows-memory.md](docs/windows-memory.md), and [docs/findings.md](docs/findings.md).

---

## Documentation

- [docs/ROADMAP.md](docs/ROADMAP.md) — Staged optimization roadmap (Stage 00 to Stage 08).
- [docs/optimization/ETAPA-00-SETUP.md](docs/optimization/ETAPA-00-SETUP.md) — Stage 00 project setup and repository audit report.
- [docs/optimization/ETAPA-01-DIAGNOSTICO.md](docs/optimization/ETAPA-01-DIAGNOSTICO.md) — Stage 01 diagnostics, residency fixes, and telemetry report.
- [docs/optimization/ETAPA-02.2-ESTABILIZACAO.md](docs/optimization/ETAPA-02.2-ESTABILIZACAO.md) — Stage 02 adaptive memory stabilization and controlled A/B validation (`VICTORY_ADAPTIVE_MEMORY`, opt-in).
- [docs/architecture.md](docs/architecture.md) — Architecture of the compatibility layer.
- [docs/README-foxhound.md](docs/README-foxhound.md) — Upstream foxhound technical README.
- [docs/findings.md](docs/findings.md) — Upstream performance measurements.
- [docs/windows-memory.md](docs/windows-memory.md) — Windows memory troubleshooting guide.
- [docs/dlss.md](docs/dlss.md) — DLSS and Frame Generation details.
- [docs/asset-policy.md](docs/asset-policy.md) — Repository asset policy.

---

## Relationship with Upstream

VIctory-Lite is maintained as an independent repository at `https://github.com/enthonyaraujo/VIctory-Lite` with `upstream` tracking `https://github.com/trustno1-coder/VIctory-NVIDIA`. Internal crate names (`victory-*`), environment variables (`VICTORY_*`), and interfaces are preserved to maintain compatibility with upstream updates and community tooling.

---

## Credits & Attribution

VIctory-Lite stands on the work of the upstream projects and contributors whose full commit history is preserved in this repository:

- **[VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA)** by trustno1-coder and contributors — direct base of VIctory-Lite (F1 menu, F3 stats panel, Streamline/DLSS integration, launcher, and NVIDIA fixes).
- **[foxhound](https://github.com/readmet3xt-lab/foxhound)** by readmet3xt-lab — high-performance base integrated into VIctory-NVIDIA.
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and contributors — original loader, HLE runtime services, D3D12 backend, and shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**, **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**, **[codec-d/cool_fox](https://github.com/codec-d/cool_fox)**, **[DexNom/VIctory](https://github.com/DexNom/VIctory)**, **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**, and all community contributors named in the upstream history and [docs/README-foxhound.md](docs/README-foxhound.md).
- NVIDIA Streamline, DLSS, and Reflex are NVIDIA's; AMD FidelityFX / FSR 3 are AMD's. Neither is bundled in this repository.

---

## License

**GPL-3.0-or-later**, identical to VIctory-NVIDIA, foxhound, and VIctory. See [LICENSE](LICENSE). The sole exception is documented in [docs/asset-policy.md](docs/asset-policy.md).
