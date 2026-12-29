"""Compare fresh Linux indexes and verify exact CLI output against the default."""
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

target = Path(__file__).resolve().parents[1] / 'target'
binary = target / 'release/committags'
expected = {}


def measure(repo, size, level):
    args = [binary]
    if size:
        args += ['--zstd', '--block-kib', str(size), '--zstd-level', str(level)]
    start = time.perf_counter()
    subprocess.run([*args, 'index'], cwd=repo, check=True, capture_output=True)
    elapsed = time.perf_counter() - start
    db = repo / '.git/committags' / ('zstd.sqlite3' if size else 'metadata.sqlite3')
    print(size, level, round(elapsed, 2), db.stat().st_size, end=' ', flush=True)
    for query in [('def', 'schedule'), ('ref', 'schedule'), ('ref', 'printk')]:
        times = []
        for _ in range(7):
            start = time.perf_counter()
            p = subprocess.run([*args, *query], cwd=repo, check=True, capture_output=True)
            times.append((time.perf_counter() - start) * 1000)
            assert p.stdout == expected.setdefault(query, p.stdout) and p.stdout
        print(round(statistics.median(times), 2), end=' ', flush=True)
    print(flush=True)


print('KiB level seconds bytes def_schedule_ms ref_schedule_ms ref_printk_ms')
for size, level in [(0, 0), (4, 3), (16, 3), (64, 3), (256, 3), (16, 1), (16, 6)]:
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        subprocess.run(['git', 'clone', '--shared', '-qn', str(Path(sys.argv[1]).resolve()), tmp], check=True)
        measure(Path(tmp), size, level)
