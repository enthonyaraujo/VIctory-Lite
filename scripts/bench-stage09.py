"""Run the Stage 09 paired fixtures or the Streamline present probe on AC power."""
import argparse
import ctypes
import os
import re
import runpy
import subprocess
from pathlib import Path

GUARD = runpy.run_path(str(Path(__file__).with_name("bench-stage07.py")))
ROOT = Path("target/stage09-results")


def check_power():
    status = (ctypes.c_ubyte * 12)()
    if not ctypes.windll.kernel32.GetSystemPowerStatus(status) or status[0] != 1:
        raise RuntimeError("AC power not confirmed")


def run(binary, label, test, balanced, arguments=None):
    check_power()
    env = {
        key: value for key, value in os.environ.items()
        if not key.startswith("VICTORY_") or key == "VICTORY_PC_DXC"
    }
    env.update(
        VICTORY_RELAY="2", VICTORY_LATE_WAIT="3", VICTORY_THIN="1",
        VICTORY_ADAPTER="RTX", VICTORY_BUDGET_PACK="1", VICTORY_INDIRECT_CARD_BUDGET="1",
        VICTORY_BUFFERS_AHEAD="0", VICTORY_WAIT_RESIDENT="1", VICTORY_RESIDENCY=str(int(balanced)),
        VICTORY_SCHEDULING_POLICY="auto" if balanced else "conventional",
    )
    completion = GUARD["PASSED"]
    if arguments:
        env.update(
            VICTORY_FRAMEGEN="0", VICTORY_STREAMLINE_PRESENT="0" if label.startswith("plain") else "1",
            VICTORY_DLSS="1", VICTORY_DLSS_MODE="quality",
            VICTORY_STREAMLINE_DIR=str(Path("nvidia-sdk/Streamline/bin/x64").resolve(strict=True)),
        )
        completion = b"Streamline shut down: ok (0)"
    log = ROOT / (label + ".log")
    readings = subprocess.check_output(
        ["nvidia-smi", "--query-gpu=temperature.gpu,clocks.gr", "--format=csv,noheader"], text=True,
    )
    print(label, readings.strip(), flush=True)
    GUARD["run_guarded"](
        binary.resolve(strict=True), test, True, label, env, log, arguments=arguments, completion=completion,
        progress=re.compile(rb"upscaler-check completed=(\d+) ") if arguments else None,
    )
    if arguments:
        output = log.read_bytes()
        proxy = b"NOT Streamline's proxy" if label.startswith("plain") else b"is Streamline's proxy"
        if (b"DLSS ran 120 times" not in output or proxy not in output
                or b"frame generation ready false" not in output):
            raise RuntimeError("presentation count, proxy or Frame Generation state differs from request")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("case", choices=["baseline", "scene", "profiles", "streamline"])
    args = p.parse_args()
    ROOT.mkdir(exist_ok=True, parents=True)
    if args.case == "streamline":
        for index, mode in enumerate(["plain", "proxy", "proxy", "plain"]):
            run(args.binary, f"{mode}-{index}", "", True, ["upscaler-check", "--device", "--present", "--output", "1280x720"])
    else:
        baseline = args.case == "baseline"
        arms = {"baseline": "ABBA", "profiles": "EFFE", "scene": "CDDC"}
        for index, arm in enumerate(arms[args.case]):
            test = "stage08_presented_scene" if baseline else "stage09_presented_scene"
            if arm == "D":
                test = "stage09_bundle_scene"
            run(args.binary, f"{arm}-{index}", test, arm not in ("A", "E"))
