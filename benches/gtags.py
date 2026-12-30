"""Measure GNU Global snapshots in an isolated clone on Linux."""
import argparse
import fcntl
import os
from pathlib import Path
import statistics
import struct
import subprocess
import tempfile
import time


def extents(path):
    # Linux FS_IOC_FIEMAP. Compare whole mappings, not physical byte intervals:
    # Btrfs reports logical lengths even for compressed extents.
    start = 0
    capacity = 512
    with path.open("rb") as f:
        while True:
            buf = bytearray(32 + 56 * capacity)
            struct.pack_into("=QQIIII", buf, 0, start, (1 << 64) - 1 - start,
                             1, 0, capacity, 0)
            fcntl.ioctl(f, 0xC020660B, buf)
            count, = struct.unpack_from("=I", buf, 20)
            if not count:
                break
            for i in range(count):
                logical, physical, length, flags = struct.unpack_from(
                    "=QQQ16xI", buf, 32 + 56 * i)
                if not physical or flags & 6:
                    raise RuntimeError("FIEMAP returned an unresolved extent")
                yield logical, physical, length
                start = logical + length
            if flags & 1:
                break


def storage(paths):
    seen = set()
    logical = mapped = duplicate = 0
    for db in paths:
        for name in ("GPATH", "GTAGS", "GRTAGS"):
            path = db / name
            logical += path.stat().st_size
            for extent in extents(path):
                mapped += extent[2]
                key = (name, *extent)
                if key in seen:
                    duplicate += extent[2]
                else:
                    seen.add(key)
    print("snapshots", len(paths), "logical", logical, "mapped", mapped,
          "repeated_mappings", duplicate, "distinct_mappings", mapped - duplicate,
          flush=True)


def snapshot(repo, binary, n):
    start = time.perf_counter()
    p = subprocess.run([binary, "dbpath", "--cpp-only", "--rev", f"HEAD~{n}"],
                       cwd=repo, capture_output=True, text=True)
    elapsed = time.perf_counter() - start
    if p.returncode:
        raise RuntimeError(p.stderr)
    print(n, elapsed, p.stderr.strip(), flush=True)
    return Path(p.stdout.strip()), elapsed


def queries(repo, db):
    env = dict(os.environ, GTAGSROOT=str(repo), GTAGSDBPATH=str(db))
    for flag in ("-d", "-r"):
        samples = []
        expected = None
        for _ in range(21):
            start = time.perf_counter()
            p = subprocess.run(["global", "--result=ctags", flag, "schedule"],
                               env=env, cwd=repo, capture_output=True, check=True)
            samples.append((time.perf_counter() - start) * 1000)
            if expected is None:
                expected = p.stdout
            assert p.stdout and p.stdout == expected
        print(flag, len(expected.splitlines()), "median_ms", statistics.median(samples),
              "p95_ms", sorted(samples)[19])


def benchmark(source, depth, verify):
    target = Path(__file__).resolve().parents[1] / "target"
    binary = target / "release/committags"
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        def clone(name):
            repo = Path(tmp) / name
            subprocess.run(["git", "clone", "--shared", "--no-checkout",
                            source.resolve(), repo], check=True)
            return repo

        repo = clone("history")
        subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True)
        paths = {}
        samples = []
        for n in [0, 1, 2, depth, 0, *range(3, depth)]:
            path, elapsed = snapshot(repo, binary, n)
            if n in paths:
                assert paths[n] == path
            paths[n] = path
            if 3 <= n < depth:
                samples.append(elapsed)
        print("remaining_s", sum(samples), "median_s", statistics.median(samples))
        queries(repo, paths[0])
        storage(set(paths.values()))
        if verify:
            clean, _ = snapshot(clone("clean"), binary, depth)
            subprocess.run(["bash", Path(__file__).with_name("compare-gtags.sh"),
                            paths[depth], clean], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--depth", type=int, default=100)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if args.depth < 4:
        parser.error("depth must be at least 4")
    benchmark(args.source, args.depth, args.verify)
