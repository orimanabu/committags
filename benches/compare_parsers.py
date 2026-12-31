"""Compare Tree-sitter and global-pygments path/line sets in isolated clones."""

import argparse
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

from native import parser_name


def measure(repo, binary, parser, symbols):
    def query(*args):
        start = time.perf_counter()
        result = subprocess.run([binary, "--parser", parser, *args], cwd=repo,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        elapsed = time.perf_counter() - start
        if result.returncode:
            raise RuntimeError(result.stderr.decode(errors="replace"))
        return elapsed, result

    def size():
        return (repo / ".git/committags/metadata.sqlite3").stat().st_size

    elapsed, result = query("index")
    print(parser, "initial", elapsed, size(), result.stderr.decode().strip(), flush=True)
    hits = {}
    for symbol in symbols:
        for action in ("def", "ref"):
            _, result = query(action, symbol)
            hits[symbol, action] = set(result.stdout.splitlines())
            if symbol == "schedule":
                samples = []
                for _ in range(21):
                    elapsed, repeat = query(action, symbol)
                    assert result.stdout == repeat.stdout
                    assert b"cached=true parsed=0" in repeat.stderr
                    samples.append(elapsed * 1000)
                print(action, "median_ms", statistics.median(samples),
                      "p95_ms", sorted(samples)[19], flush=True)
    return hits


def compare(source, tree_sitter, native, symbols, examples):
    target = Path(__file__).resolve().parents[1] / "target"
    revision = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"]).strip()
    print("HEAD", revision.decode(), flush=True)
    results = []
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        for mode, binary in [("tree-sitter", tree_sitter), (parser_name(native.resolve()), native)]:
            repo = Path(tmp) / mode
            subprocess.run(["git", "clone", "-q", "--shared", "--no-checkout",
                            source.resolve(), repo], check=True)
            if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo).strip() != revision:
                raise RuntimeError("source HEAD changed during comparison")
            results.append(measure(repo, binary.resolve(), mode, symbols))

    left, right = results
    print("symbol action tree-sitter global-pygments common")
    for key, a in left.items():
        b = right[key]
        print(*key, len(a), len(b), len(a & b))
        for label, diff in [("tree-sitter only", a - b), ("global-pygments only", b - a)]:
            for row in sorted(diff)[:examples]:
                print(" ", label, row.decode())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("tree_sitter", type=Path)
    parser.add_argument("native", type=Path)
    parser.add_argument("symbols", nargs="*", default=[
        "schedule", "printk", "kmalloc", "mutex_lock", "GFP_KERNEL", "file_from_location"])
    parser.add_argument("--examples", type=int, default=3)
    args = parser.parse_args()
    compare(args.source, args.tree_sitter, args.native, args.symbols, args.examples)
