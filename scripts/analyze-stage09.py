"""Summarize complete Victory logs without exporting command lines or guest data."""
import argparse
import hashlib
import json
import re
from bisect import bisect_left
from collections import Counter, defaultdict
from datetime import datetime
from pathlib import Path
from statistics import mean, median

PATTERNS = {
    "frame": r"([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing: copies ([\d.]+) ms .*?; ([\d.]+) on the GPU; ([\d.]+) copying back .*?\), (\d+) draws/frame",
    "thin": r"translated by threads of ours per frame .*?: \d+ in ([\d.]+) ms",
    "clock": r"nothing of ours queued ([\d.]+) ms .*? about (\d+)% busy .*? ([\d.]+) ms of that while",
    "refresh": r"in the lists' steps \(refreshes ([\d.]+) in .*? flushes of (\d+), (\d+) of them known",
    "memory": r"physical free (\d+)/\d+ MiB .*?, commit free (\d+)/\d+ MiB, process working_set=(\d+) MiB private=(\d+) MiB, shared VRAM (\d+)/",
    "pool": r"staging (\d+) blocks \((\d+) MiB, (\d+) MiB held, (\d+) MiB free, (\d+) MiB resting",
    "longest": r"frame times: .*? longest ([\d.]+)",
    "recycled": r"staging_fence_recycled_calls_bytes=\[(\d+), (\d+)\]",
    "locks": r"locks contended: submit \d+ \(([\d.]+) ms\) lane \d+ \(([\d.]+) ms\) card_work \d+ \(([\d.]+) ms\)",
    "card": r"(\d+) hash passes over \d+ pieces .*? (\d+) compare passes",
}
PATTERNS = {name: re.compile(expr) for name, expr in PATTERNS.items()}


def analyze(path):
    rows = defaultdict(list)
    counts = Counter()
    raw = path.read_bytes()
    lines = raw.decode("utf-8-sig", errors="replace").splitlines()
    for line in lines:
        counts["presentCommon"] += "presentCommon() was not observed" in line
        counts["oom_hresult"] += "0x8007000e" in line.lower()
        for name, pattern in PATTERNS.items():
            match = pattern.search(line)
            if match:
                rows[name].append((datetime.fromisoformat(line[:26]), tuple(map(float, match.groups()))))
    summary = dict(lines=len(lines), sha256=hashlib.sha256(raw).hexdigest(), events=counts)
    for threshold in [1000, 4000]:
        frames = [(t, v) for t, v in rows["frame"] if v[-1] >= threshold]
        if not frames:
            continue
        group = dict(windows=len(frames), mean_fps=mean(v[0] for _, v in frames),
                     median_frame_fields=list(map(median, zip(*(v for _, v in frames)))))
        for name in ["thin", "clock", "refresh", "card"]:
            series = sorted(rows[name], key=lambda row: row[0])
            if not series:
                continue
            stamps = [t for t, _ in series]
            selected = []
            for t, _ in frames:
                i = bisect_left(stamps, t)
                near, values = min(series[max(0, i - 1):i + 1], key=lambda row: abs(row[0] - t))
                if abs((near - t).total_seconds()) < 0.5:
                    selected.append(values)
            group[name] = dict(windows=len(selected), median=list(map(median, zip(*selected))))
        summary[str(threshold)] = group
    for name in ["memory", "pool", "longest", "locks", "recycled"]:
        columns = list(zip(*(v for _, v in rows[name])))
        summary[name] = dict(min=list(map(min, columns)), max=list(map(max, columns)))
    return summary


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    print(json.dumps({p.name: analyze(p) for p in sorted(args.directory.glob("*.log"))}, indent=2))
