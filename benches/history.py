"""Measure first-parent history using an isolated clone and the release binary."""
import argparse
import hashlib
from pathlib import Path
import re
import sqlite3
import statistics
import subprocess
import tempfile
import time


def run(*args, cwd):
    return subprocess.run(args, cwd=cwd, capture_output=True, check=True)


def benchmark(repo, binary, count, zstd):
    command = [binary, "--zstd"] if zstd else [binary]
    commits = run("git", "rev-list", "--first-parent", f"--max-count={count}",
                  "HEAD", cwd=repo).stdout.decode().splitlines()
    if len(commits) != count:
        raise ValueError("not enough first-parent commits")
    print("range", commits[0], commits[-1], flush=True)
    db = repo / ".git/committags" / ("zstd.sqlite3" if zstd else "metadata.sqlite3")
    samples = []
    expected = {}
    parsed = 0
    for n, commit in enumerate(commits, 1):
        start = time.perf_counter()
        p = run(*command, "index", "--rev", commit, cwd=repo)
        elapsed = time.perf_counter() - start
        parsed += int(re.search(rb"parsed=(\d+)", p.stderr)[1])
        samples.append(elapsed)
        if n % 50 == 0:
            print("progress", n, round(sum(samples), 2), db.stat().st_size, flush=True)
        if n not in (1, 10, 100, count):
            continue
        print("checkpoint", n, "parsed", parsed, "bytes", db.stat().st_size,
              "total_s", sum(samples), "median_s", statistics.median(samples),
              "p95_s", sorted(samples)[(95*n-1)//100], flush=True)
        print(run(*command, "cache", "stats", cwd=repo).stdout.decode().strip(), flush=True)
        for action in ("def", "ref"):
            times = []
            for _ in range(21):
                start = time.perf_counter()
                result = run(*command, action, "schedule", cwd=repo)
                times.append((time.perf_counter() - start)*1000)
                assert b"cached=true parsed=0" in result.stderr
                assert result.stdout == expected.setdefault(action, result.stdout)
            print(action, len(result.stdout.splitlines()), hashlib.sha256(result.stdout).hexdigest(),
                  "median_ms", statistics.median(times), "p95_ms", sorted(times)[19], flush=True)
    with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
        assert conn.execute("PRAGMA quick_check").fetchall() == [("ok",)]
        assert not conn.execute("PRAGMA foreign_key_check").fetchall()
    print("DB checks passed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--count", type=int, default=1000)
    parser.add_argument("--zstd", action="store_true")
    args = parser.parse_args()
    target = Path(__file__).resolve().parents[1] / "target"
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        repo = Path(tmp)
        run("git", "clone", "--shared", "--no-checkout", args.source.resolve(), repo, cwd=target)
        benchmark(repo, target / "release/committags", args.count, args.zstd)
