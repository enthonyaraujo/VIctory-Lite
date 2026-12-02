"""Build the Stage 09 backend and the current test-only Stage 10 workload together."""
from io import BytesIO
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "target/stage10-results"
FIXTURE = Path("crates/victory-gpu/src/host/stage08_tests.rs")

# The baseline has no batch recorder. Its fixture records each requested copy
# and waits on the real fence exactly as the original synchronous fixture did.
REFERENCE = """
mod readback {
    use super::*;
    static RANGES: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    static WAITS: AtomicU64 = AtomicU64::new(0);
    static WAIT_US: AtomicU64 = AtomicU64::new(0);
    pub(super) unsafe fn record<'a>(list: &ID3D12GraphicsCommandList, dest: &ID3D12Resource,
        ranges: impl Iterator<Item=(&'a ID3D12Resource,u64,u64,u64)>) {
        let (mut count, mut total) = (0, 0);
        for (resource, src, dst, bytes) in ranges {
            unsafe { list.CopyBufferRegion(dest, dst, resource, src, bytes) };
            count += 1;
            total += bytes;
        }
        RANGES.fetch_add(count, Ordering::Relaxed);
        BYTES.fetch_add(total, Ordering::Relaxed);
    }
    pub(super) unsafe fn wait(f: &ID3D12Fence, v: u64, e: HANDLE) {
        let start = Instant::now();
        unsafe { wait_host_fence(f, v, e, "Stage 09 baseline") };
        WAITS.fetch_add(1, Ordering::Relaxed);
        WAIT_US.fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
    pub(super) fn waits() -> [u64;3] { [0, WAITS.load(Ordering::Relaxed), WAIT_US.load(Ordering::Relaxed)] }
    pub(super) fn metrics() -> [u64;3] {
        let count = RANGES.load(Ordering::Relaxed);
        [count, count, BYTES.load(Ordering::Relaxed)]
    }
}
"""

if __name__ == "__main__":
    RESULTS.mkdir(parents=True, exist_ok=True)
    archive = subprocess.check_output(["git", "archive", "--format=zip", "26ecef0"], cwd=ROOT)
    with tempfile.TemporaryDirectory(dir=RESULTS, prefix="baseline-src-") as temp:
        snapshot = Path(temp)
        with zipfile.ZipFile(BytesIO(archive)) as files:
            files.extractall(snapshot)
        (snapshot / FIXTURE).write_text((ROOT / FIXTURE).read_text(encoding="utf8") + REFERENCE,
                                        encoding="utf8")
        result = subprocess.run(
            ["cargo", "test", "--release", "--locked", "-p", "victory-gpu", "--lib", "--no-run",
             "--target-dir", str(RESULTS / "baseline-build"), "--message-format=json-render-diagnostics"],
            cwd=snapshot, stdout=subprocess.PIPE, check=True, text=True,
        )
        for line in result.stdout.splitlines():
            event = json.loads(line)
            if event.get("executable") and event["target"]["name"] == "victory_gpu":
                shutil.copy2(event["executable"], RESULTS / "stage09-streamed-tests.exe")
                break
        else:
            raise RuntimeError("Cargo returned no GPU libtest")
