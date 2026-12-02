"""Run a single project-owned D3D12 release test with the Stage 06.1 memory guard."""
import argparse
import ctypes as c
import ctypes.wintypes as w
import os
from pathlib import Path
import re
import subprocess
import time

MIB = 1 << 20
FATAL = re.compile(
    rb"upload allocation failure|E_OUTOFMEMORY|0x8007000e|DEVICE_REMOVED|device removed|0x887a0005", re.I
)
PASSED = b"test result: ok. 1 passed; 0 failed;"


class Performance(c.Structure):
    _fields_ = (
        [("cb", w.DWORD)]
        + [(name, c.c_size_t) for name in "commit limit peak physical available cache kernel paged nonpaged page".split()]
        + [(name, w.DWORD) for name in ("handles", "processes", "threads")]
    )


class Counters(c.Structure):
    _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [
        (name, c.c_size_t)
        for name in "peak working quota_pg_peak quota_pg quota_np_peak quota_np private private_peak".split()
    ]


class Adapter(c.Structure):
    _fields_ = [
        ("handle", w.UINT), ("luid_low", w.DWORD), ("luid_high", w.LONG),
        ("sources", w.ULONG), ("preferred", w.BOOL),
    ]


class Enumeration(c.Structure):
    _fields_ = [("count", w.ULONG), ("adapters", c.POINTER(Adapter))]


class Query(c.Structure):
    _fields_ = (
        [("process", w.HANDLE), ("adapter", w.UINT), ("segment", c.c_int)]
        + [(name, c.c_uint64) for name in ("budget", "used", "reserved", "available")]
        + [("node", w.UINT)]
    )


gdi = c.WinDLL("gdi32")
kernel = c.WinDLL("kernel32")
kernel.K32GetPerformanceInfo.argtypes = [c.POINTER(Performance), w.DWORD]
kernel.K32GetProcessMemoryInfo.argtypes = [w.HANDLE, c.POINTER(Counters), w.DWORD]


def ram():
    p = Performance()
    p.cb = c.sizeof(p)
    if not kernel.K32GetPerformanceInfo(c.byref(p), p.cb):
        raise RuntimeError("GetPerformanceInfo failed")
    return p.available * p.page, (p.limit - p.commit) * p.page


def adapters():
    info = Enumeration()
    if gdi.D3DKMTEnumAdapters2(c.byref(info)) or not info.count:
        raise RuntimeError("D3DKMTEnumAdapters2 count failed")
    array = (Adapter * info.count)()
    info.adapters = array
    if gdi.D3DKMTEnumAdapters2(c.byref(info)):
        raise RuntimeError("D3DKMTEnumAdapters2 failed")
    return [a.handle for a in array[:info.count]]


def video(handles, process):
    for handle in handles:
        for segment in (0, 1):
            q = Query(process, handle, segment)
            if gdi.D3DKMTQueryVideoMemoryInfo(c.byref(q)) == 0 and q.budget:
                yield segment, q.budget, q.used


def idle():
    quiet = 0
    for _ in range(75):
        readings = subprocess.check_output(
            ["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"], timeout=5
        ).splitlines()
        quiet = quiet + 1 if readings and max(map(int, readings)) <= 5 else 0
        if quiet == 2:
            return
        time.sleep(1)
    raise RuntimeError("GPU was not idle")


def monitor(process, handles, log, completion, progress=None):
    begun = time.monotonic()
    last_progress = begun
    last_frame = 0
    low_since = None
    samples = []
    observed_budget = False
    while process.poll() is None:
        now = time.monotonic()
        available, commit = ram()
        if available >= 768 * MIB:
            low_since = None
        elif low_since is None:
            low_since = now
        segments = list(video(handles, int(process._handle)))
        shared = [(budget, used) for segment, budget, used in segments if segment == 1]
        observed_budget |= bool(shared)
        counters = Counters()
        counters.cb = c.sizeof(counters)
        if not kernel.K32GetProcessMemoryInfo(int(process._handle), c.byref(counters), counters.cb):
            if process.poll() is not None:
                break
            raise RuntimeError("GetProcessMemoryInfo failed")
        local_peak = max((used for segment, _, used in segments if segment == 0), default=0)
        shared_peak = max((used for _, used in shared), default=0)
        samples.append((available, commit, counters.working, counters.private, local_peak, shared_peak))
        if commit < 1536 * MIB or low_since is not None and now - low_since >= 3:
            raise RuntimeError("RAM/commit safety limit")
        if any(used * 10 >= budget * 9 for budget, used in shared):
            raise RuntimeError("90% nonlocal budget")
        output = log.read_bytes()
        # D3DKMT stops reporting a budget as the process exits, sometimes
        # one poll after libtest wrote its final result and before wait().
        if not shared and now - begun > 0.5 and not (observed_budget and completion in output):
            raise RuntimeError("nonlocal budget unavailable")
        if progress is not None:
            frames = progress.findall(output)
            if frames and int(frames[-1]) > last_frame:
                last_frame = int(frames[-1])
                last_progress = now
        if now - last_progress >= 10:
            raise RuntimeError("10 seconds without confirmed progress")
        if FATAL.search(output):
            raise RuntimeError("OOM/device removed")
        time.sleep(0.025)
    if not observed_budget or not samples:
        raise RuntimeError("no valid nonlocal budget sample")
    return samples


def run(args):
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", args.label):
        raise ValueError("invalid log label")
    path = args.binary.resolve(strict=True)
    root = Path("target/stage07-results")
    root.mkdir(parents=True, exist_ok=True)
    log = root / f"compare-{args.label}.log"
    env = {key: value for key, value in os.environ.items() if not key.startswith("VICTORY_") or key == "VICTORY_PC_DXC"}
    profile = args.profile
    combined = profile in ("C", "D", "E")
    env.update(
        VICTORY_ADAPTER="RTX", VICTORY_BUFFERS_AHEAD="0", VICTORY_WAIT_RESIDENT="1",
        VICTORY_BUDGET_PACK="1", VICTORY_INDIRECT_CARD_BUDGET="1",
        VICTORY_CARD_BUDGET_POOL=str(int(combined or profile == "pool")),
        VICTORY_CARD_CREATE_RESIDENT=str(int(combined or profile == "creation")),
        VICTORY_PSO_COALESCE=str(int(combined or profile == "pso")),
        VICTORY_RESIDENCY=str(int(profile in ("D", "E"))), VICTORY_ADAPTIVE_MEMORY=str(int(profile == "E")),
    )
    run_guarded(path, args.test, args.ignored, args.label, env, log)


def run_guarded(path, test, ignored, label, env, log, *, arguments=None, completion=PASSED, progress=None):
    cmd = [str(path), *arguments] if arguments else [str(path), test, *(["--ignored"] if ignored else []), "--nocapture", "--test-threads=1"]
    idle()
    initial = ram()
    if initial[0] < 4096 * MIB or initial[1] < 6144 * MIB:
        raise RuntimeError(f"insufficient initial RAM/commit {initial}")
    handles = adapters()
    try:
        with log.open("wb", buffering=0) as out:
            with subprocess.Popen(cmd, stdout=out, stderr=out, env=env) as process:
                try:
                    samples = monitor(process, handles, log, completion, progress)
                finally:
                    if process.poll() is None:
                        process.kill()
    finally:
        for handle in handles:
            gdi.D3DKMTCloseAdapter(c.byref(w.UINT(handle)))
    output = log.read_bytes()
    print(output.decode("utf-8", errors="replace"), flush=True)
    if (process.returncode or FATAL.search(output) or completion not in output
            or re.search(rb"no host GPU|; skipped", output, re.I)):
        raise RuntimeError(f"{label} failed or test workload skipped")
    available, commit, *usage = zip(*samples)
    print(f"{label} samples={len(samples)} before_mib={[n // MIB for n in initial]} "
          f"min_ram_commit_mib={[min(available) // MIB, min(commit) // MIB]} "
          f"peaks_ws_private_local_shared_mib={[max(col) // MIB for col in usage]}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("test")
    parser.add_argument("profile", choices=["A", "B", "pool", "creation", "pso", "C", "D", "E"])
    parser.add_argument("label")
    parser.add_argument("--ignored", action="store_true")
    run(parser.parse_args())
