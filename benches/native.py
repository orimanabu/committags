"""Compare global-pygments startup and history on two release builds."""
import argparse
import hashlib
from functools import lru_cache
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


@lru_cache(None)
def parser_name(binary):
    # Older builds only accept the original option name.
    help_text = subprocess.check_output([binary, "--help"])
    return "global-pygments" if b"global-pygments" in help_text else "native-pygments"


def timed(repo, binary, *args):
    mode = parser_name(binary)
    start = time.perf_counter()
    result = subprocess.run([binary, "--parser", mode, *args],
                            cwd=repo, capture_output=True, check=True)
    return result, time.perf_counter() - start


def history(repo, binary):
    db = repo / ".git/committags/metadata.sqlite3"
    rest = []
    for n in [0, 1, 2, 100, 0, *range(3, 100)]:
        result, elapsed = timed(repo, binary, "index", "--rev", f"HEAD~{n}")
        if 3 <= n < 100:
            rest.append(elapsed)
        else:
            print(n, elapsed, result.stderr.decode().strip(), db.stat().st_size, flush=True)
    print("97 additional", sum(rest), "bytes", db.stat().st_size, flush=True)


def compare(repo, binaries, symbol="schedule"):
    for args in [("index",), ("def", symbol), ("ref", symbol)]:
        samples = [[], []]
        expected = None
        for i in range(22):
            for j in (i % 2, 1 - i % 2):
                result, elapsed = timed(repo, binaries[j], *args)
                assert b"cached=true parsed=0" in result.stderr
                if expected is None:
                    expected = result.stdout
                assert result.stdout == expected
                if i:
                    samples[j].append(elapsed * 1000)
        print(args, len(expected.splitlines()), hashlib.sha256(expected).hexdigest())
        for binary, times in zip(binaries, samples):
            print(binary, "median_ms", statistics.median(times), "p95_ms", sorted(times)[19])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("before", type=Path)
    args = parser.parse_args()
    target = Path(__file__).resolve().parents[1] / "target"
    binaries = [args.before.resolve(), target / "release/committags"]
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        for i, binary in enumerate(binaries):
            repo = Path(tmp) / str(i)
            subprocess.run(["git", "clone", "--shared", "--no-checkout",
                            args.source.resolve(), repo], check=True)
            subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True)
            history(repo, binary)
            compare(repo, binaries)
