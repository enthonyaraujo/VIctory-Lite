"""Guarded Stage 08 comparisons. Pass the archived Stage 07 libtest to 'isolated'."""
import argparse
import os
from pathlib import Path
import runpy
import subprocess

guard = runpy.run_path(str(Path(__file__).with_name("bench-stage07.py")))
ROOT = Path("target/stage08-results")
KEYS = ["ADAPTIVE_MEMORY", "RESIDENCY", "CARD_BUDGET_POOL", "CARD_CREATE_RESIDENT", "PSO_COALESCE"]
PROFILES = {
    "P0": {}, **{f"P{i}": {key: "1"} for i, key in enumerate(KEYS, 1)},
    "P6": {"SCHEDULING_POLICY": "balanced"}, "P7": {"SCHEDULING_POLICY": "auto"},
    "memory": {"ADAPTIVE_MEMORY": "1", "RESIDENCY": "1"},
    "buffers": {"CARD_BUDGET_POOL": "1", "CARD_CREATE_RESIDENT": "1"},
    **{f"w{n}": {"THIN_THREADS": str(n)} for n in (4, 6, 8, "auto")},
    "res4": {"RESIDENCY": "1", "THIN_THREADS": "4"},
    "res6": {"RESIDENCY": "1", "THIN_THREADS": "6"},
    "respolicy": {"RESIDENCY": "1", "SCHEDULING_POLICY": "auto"},
}
TESTS = {
    "stream": "stage062_staging_release_benchmark",
    "budget": "stage07_budget_benchmark",
    "cache": "stage07_pso_benchmark",
    "cpu": "stage05_release_ab_benchmark",
    "scene": "stage08_presented_scene",
}


def run(binary, case, profile, index, series):
    env = {k: v for k, v in os.environ.items() if not k.startswith("VICTORY_") or k == "VICTORY_PC_DXC"}
    values = dict.fromkeys(KEYS, "0")
    values.update(THIN="1", SCHEDULING_POLICY="conventional", BUDGET_PACK="1",
                  BUFFERS_AHEAD="0", WAIT_RESIDENT="1", INDIRECT_CARD_BUDGET="1")
    if case == "scene":
        values.update(RELAY="2", LATE_WAIT="3")
    values.update(PROFILES[profile])
    env.update({"VICTORY_" + k: v for k, v in values.items()})
    label = f"{series}{case}-{profile}-{index:02}"
    print(label, values, flush=True)
    print("thermal GPU Celsius,graphics MHz,power W:",
          subprocess.check_output(["nvidia-smi", "--query-gpu=temperature.gpu,clocks.gr,power.draw",
                                   "--format=csv,noheader,nounits"], text=True).strip(), flush=True)
    if case == "cli":
        env.update(VICTORY_STREAMLINE_DIR=str(Path("nvidia-sdk/Streamline/bin/x64").resolve(strict=True)),
                   VICTORY_STREAMLINE_PRESENT="1", VICTORY_DLSS="1", VICTORY_DLSS_MODE="quality")
        log = ROOT / (label + ".log")
        guard["run_guarded"](binary, "", False, label, env, log,
                             arguments=["upscaler-check", "--device", "--output", "1280x720"],
                             completion=b"Streamline shut down: ok (0)")
        output = log.read_bytes()
        if b"DLSS ran three times on stand-in textures; the device is fine" not in output or b"DLSS did not run" in output or b"frame generation ready false" not in output:
            raise RuntimeError("stand-in GPU workload did not complete with Frame Generation off")
        return
    guard["run_guarded"](binary, TESTS[case], True, label, env, ROOT / (label + ".log"))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("case", choices=[*TESTS, "isolated", "cli"])
    p.add_argument("profiles", nargs="*", choices=None)
    p.add_argument("--series", choices=["combined", "confirm", "paired"], help="prefix to preserve prior runs")
    args = p.parse_args()
    ROOT.mkdir(exist_ok=True, parents=True)
    matrix = [("stream", ["P0", "P1", "P2", "memory"]),
              ("budget", ["P0", "P3", "P4", "buffers"]),
              ("cache", ["P0", "P5"]),
              ("cpu", ["P0", "P6", "P7"])] if args.case == "isolated" else [(args.case, args.profiles)]
    for case, seq in matrix:
        if not seq or any(v not in PROFILES for v in seq):
            p.error("supply known profiles")
        for index, profile in enumerate(seq + seq[::-1], 1):
            run(args.binary.resolve(strict=True), case, profile, index, args.series + "-" if args.series else "")
