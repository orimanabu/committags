"""Compare two release binaries on isolated copies of one revision range."""
import argparse
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time


def run(repo, *command):
    return subprocess.run(command, cwd=repo, check=True, capture_output=True).stdout


def benchmark(args, work):
    revisions = run(args.repo, "git", "rev-list", "--first-parent",
                    f"--max-count={args.count}", args.rev).decode().splitlines()
    if len(revisions) != args.count:
        raise ValueError("not enough first-parent commits")
    print("range", revisions[0], revisions[-1])
    repos = [work / "before", work / "after"]
    commands = [[binary.resolve()] + (["--zstd"] if args.zstd else [])
                for binary in (args.before, args.after)]
    for repo in repos:
        run(work, "git", "clone", "--shared", "--no-checkout", args.repo.resolve(), repo)

    def measure(i, *argv):
        start = time.perf_counter()
        out = run(repos[i], *commands[i], *argv)
        return out, (time.perf_counter() - start) * 1000

    def sizes():
        name = "zstd.sqlite3" if args.zstd else "metadata.sqlite3"
        return [round((repo / ".git/committags" / name).stat().st_size / 2**20, 3)
                for repo in repos]

    def compare(op, symbol, rev, repeats):
        expected = None
        times = [[], []]
        for n in range(repeats + 1):
            for i in ((1, 0) if n % 2 else (0, 1)):
                output, ms = measure(i, op, symbol, "--rev", rev)
                if expected is None:
                    expected = output
                if expected != output:
                    raise ValueError(f"output mismatch for {op} {symbol} at {rev}")
                if n:
                    times[i].append(ms)
        if repeats:
            print(op, symbol, len(expected.splitlines()), "median_ms",
                  *(round(median(t), 2) for t in times), flush=True)

    print("initial_ms", *(round(measure(i, "index", "--rev", revisions[0])[1], 2)
                          for i in range(2)))
    print("initial_MiB", *sizes())
    for symbol in args.symbol:
        compare("def", symbol, revisions[0], 0)
        compare("ref", symbol, revisions[0], args.repeat)
    for rev in revisions[1:]:
        for i in range(2):
            measure(i, "index", "--rev", rev)
    print("history_MiB", *sizes())
    for rev in (revisions[-1], revisions[0]):
        for symbol in args.symbol:
            for op in ("def", "ref"):
                compare(op, symbol, rev, 0)
    for i in range(2):
        measure(i, "cache", "gc", "--keep", "2")
    print("gc_MiB", *sizes())
    for symbol in args.symbol:
        compare("ref", symbol, revisions[0], 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("repo", "before", "after"):
        parser.add_argument(name, type=Path)
    parser.add_argument("symbol", nargs="+")
    parser.add_argument("--rev", default="HEAD")
    parser.add_argument("--count", type=int, default=11)
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--zstd", action="store_true")
    args = parser.parse_args()
    if args.count < 1 or args.repeat < 1:
        parser.error("--count and --repeat must be positive")
    with tempfile.TemporaryDirectory() as work:
        benchmark(args, Path(work))
