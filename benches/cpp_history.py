"""Compare two cache-compatible binaries on C++ reference queries (GNU time)."""

import argparse
from pathlib import Path
import re
from statistics import median
import subprocess
import tempfile
import time


def run(repo, *cmd):
    return subprocess.run(cmd, cwd=repo, capture_output=True, check=True)


def measure(repo, binaries, key, repeats, expected):
    for options in ([], ["--zstd"]):
        stats = run(repo, binaries[1], *options, "cache", "stats").stdout.decode().strip()
        warm = run(repo, binaries[1], *options, "ref", key, "--cpp-diagnostics")
        sites = int(re.search(rb"cpp_candidate_sites=(\d+)", warm.stderr)[1])
        if warm.stdout != expected.setdefault(key, warm.stdout):
            raise ValueError(f"Output mismatch for {key}")
        samples = [[], []]
        for i in range(repeats):
            for j in ((0, 1) if i % 2 == 0 else (1, 0)):
                start = time.perf_counter()
                result = run(repo, "/usr/bin/time", "-f", "rss=%M",
                             binaries[j], *options, "ref", key)
                ms = (time.perf_counter() - start) * 1000
                if result.stdout != warm.stdout or b"cached=true parsed=0" not in result.stderr:
                    raise ValueError(f"Output mismatch or cache miss for {key}")
                rss = int(re.search(rb"rss=(\d+)", result.stderr)[1])
                samples[j].append((ms, rss))
        print(key, "zstd" if options else "plain", stats,
              "sites", sites, "hits", len(warm.stdout.splitlines()),
              "median_ms_peak_KiB",
              *[(round(median(t for t, _ in s), 2), median(r for _, r in s))
                for s in samples], flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("keys", nargs="+")
    parser.add_argument("--count", type=int, default=50)
    parser.add_argument("--repeats", type=int, default=6)
    parser.add_argument("--cached", action="store_true",
                        help="Measure an existing benchmark clone without adding history")
    args = parser.parse_args()
    if args.count < 2 or args.repeats < 1:
        parser.error("Need at least two revisions and one repeat")
    binaries = [args.baseline.resolve(), args.candidate.resolve()]
    expected = {}
    with tempfile.TemporaryDirectory() as tmp:
        repo = args.source.resolve()
        if not args.cached:
            run(tmp, "git", "clone", "--shared", "--no-checkout", repo, tmp)
            repo = Path(tmp)
        print("HEAD", run(repo, "git", "rev-parse", "HEAD").stdout.decode().strip())
        if args.cached:
            for key in args.keys:
                measure(repo, binaries, key, args.repeats, expected)
            return
        for n in range(1, args.count + 1):
            for options in ([], ["--zstd"]):
                run(repo, binaries[1], *options, "index", "--rev", f"HEAD~{n-1}")
            if n in (2, args.count):
                print("commits", n)
                for key in args.keys:
                    measure(repo, binaries, key, args.repeats, expected)


if __name__ == "__main__":
    main()
