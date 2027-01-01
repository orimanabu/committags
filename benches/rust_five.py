"""Compare Rust syntax candidates with cached HEAD search results in both formats."""

from collections import defaultdict
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time

BIN = Path(__file__).resolve().parents[1] / "target/release"


def candidates(repo):
    files = subprocess.check_output(
        ["git", "ls-tree", "-r", "HEAD"], cwd=repo, text=True
    ).splitlines()
    blobs = [line.split("\t", 1) for line in files if line.endswith(".rs")]
    ids = "".join(meta.split()[-1] + "\n" for meta, _ in blobs)
    source = subprocess.check_output(["git", "cat-file", "--batch"], cwd=repo, input=ids.encode())
    records = subprocess.check_output([BIN / "examples/rust_probe"], input=source)
    data = defaultdict(lambda: defaultdict(set))
    paths = iter(path for _, path in blobs)
    for line in records.decode().splitlines():
        if line == "@":
            path = next(paths)
        elif re.fullmatch(r"\w+\t[A-Z]\w*::(?:\w+::)?\w+\t\d+", line):
            kind, key, num = line.split()
            data[kind][key].add(path + ":" + num)
    assert next(paths, None) is None
    return data


def evaluate(repo):
    data = candidates(repo)
    cache = {}

    def query(op, key):
        if (op, key) in cache:
            return cache[op, key]
        times = [[], []]
        out = None
        for z in [0, 1] * 3:
            start = time.perf_counter()
            result = subprocess.run(
                [BIN / "committags"] + ["--zstd"] * z + [op, key],
                cwd=repo, capture_output=True, check=True,
            )
            times[z].append((time.perf_counter() - start) * 1000)
            if b"cached=true" not in result.stderr or out not in (None, result.stdout):
                raise ValueError((repo, op, key, result.stderr))
            out = result.stdout
        locations = set(out.decode().splitlines())
        print("time", repo.name, op, key, len(locations),
              *(round(statistics.median(x), 2) for x in times))
        cache[op, key] = locations
        return locations

    for op in ("def", "ref"):
        query(op, "new")
    for kind in ["static", "self", "param", "chain"]:
        eligible = defaultdict(set)
        for key, lines in data[kind].items():
            if kind == "chain":
                if key.rsplit("::", 1)[0] not in data["returns"]:
                    continue
                key = key.split("::")[0] + "::" + key.split("::")[-1]
            if key in data["def"]:
                eligible[key].update(lines)
        print("pool", repo.name, kind, len(eligible), sum(map(len, eligible.values())))
        for key in sorted(eligible, key=lambda k: (-len(eligible[k]), k))[:10]:
            for op, expected in [("def", data["def"][key]), ("ref", eligible[key])]:
                got = query(op, key)
                print("score", repo.name, kind, op, key, len(expected & got), len(expected),
                      min(expected - got, default="-"), min(expected & got, default="-"))


if __name__ == "__main__":
    for directory in sys.argv[1:]:
        evaluate(Path(directory))
