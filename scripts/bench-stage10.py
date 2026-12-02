"""Compare the same authored 1080p readback workload on two release libtests."""
import argparse
import os
from pathlib import Path
import re
import runpy
import subprocess

previous = runpy.run_path(str(Path(__file__).with_name("bench-stage09.py")))
guard = previous["GUARD"]


def run(binary, arm, index, output, overlap, streamed):
    previous["check_power"]()
    env = {k: v for k, v in os.environ.items() if not k.startswith("VICTORY_") or k == "VICTORY_PC_DXC"}
    env.update(
        VICTORY_ADAPTER="RTX", VICTORY_THIN="1", VICTORY_RELAY="2", VICTORY_LATE_WAIT="3",
        VICTORY_BUDGET_PACK="1", VICTORY_INDIRECT_CARD_BUDGET="1", VICTORY_WAIT_RESIDENT="1",
        VICTORY_BUFFERS_AHEAD="0", VICTORY_RESIDENCY=str(int(arm != "A")),
        VICTORY_SCHEDULING_POLICY="conventional" if arm == "A" else "auto",
        VICTORY_READBACK_BATCH=str(int(arm == "D")), VICTORY_TEST_OVERLAP=str(int(overlap)),
        VICTORY_TEST_STREAMED=str(int(streamed)),
    )
    label = f"{arm}-{index}"
    sensors = subprocess.check_output(["nvidia-smi", "--query-gpu=temperature.gpu,clocks.gr",
                                       "--format=csv,noheader"], text=True).strip()
    print(label, sensors, flush=True)
    guard["run_guarded"](binary.resolve(strict=True), "stage10_readback_scene", True, label, env,
                         output / (label + ".log"), progress=re.compile(rb"stage10 completed=(\d+)"))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("baseline", type=Path)
    p.add_argument("candidate", type=Path)
    p.add_argument("--streamed", action="store_true", help="cycle 64 full-size uploads and render a larger scissor")
    p.add_argument("--overlap", action="store_true", help="run candidate with independent graphics during compute/copy")
    p.add_argument("--order", default="ABCDDCBA")
    p.add_argument("--output", type=Path, default=Path("target/stage10-results"))
    args = p.parse_args()
    if not re.fullmatch("[ABCD]+", args.order):
        p.error("use arms A, B, C or D")
    args.output.mkdir(parents=True, exist_ok=True)
    for i, arm in enumerate(args.order):
        run(args.baseline if arm in "AB" else args.candidate, arm, i, args.output, args.overlap, args.streamed)
