"""Exercise SQLite rollback after dirty pages have reached disk (Linux only)."""
import argparse
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time


def recover(repo, binary, zstd):
    command = [binary, "--zstd"] if zstd else [binary]
    env = dict(os.environ, TMPDIR=str(repo))
    db = repo / ".git/committags" / ("zstd.sqlite3" if zstd else "metadata.sqlite3")
    journal = db.with_name(db.name + "-journal")

    def cli(*args):
        return subprocess.run([*command, *args], cwd=repo, env=env,
                              capture_output=True, check=True)

    # Seed a smaller tree from the same Linux checkout.
    tree = subprocess.check_output(["git", "rev-parse", "HEAD:kernel"], cwd=repo, text=True).strip()
    seed = ("def", "schedule", "--rev", tree)
    before = cli(*seed)
    assert before.stdout
    size = db.stat().st_size
    deadline = time.monotonic() + 120
    with subprocess.Popen([*command, "index"], cwd=repo, env=env,
                          start_new_session=True) as writer:
        try:
            while writer.poll() is None:
                if journal.exists() and db.stat().st_size > size + 64 * 1024**2:
                    print("seed_bytes", size, "interrupted_bytes", db.stat().st_size,
                          "journal_bytes", journal.stat().st_size, flush=True)
                    break
                if time.monotonic() > deadline:
                    raise TimeoutError("writer did not spill dirty pages")
                time.sleep(0.01)
            else:
                raise RuntimeError("writer exited before interruption")
        finally:
            if writer.poll() is None:
                os.killpg(writer.pid, signal.SIGKILL)
    assert writer.returncode == -signal.SIGKILL
    after = cli(*seed)
    assert after.stdout == before.stdout and b"cached=true parsed=0" in after.stderr
    assert db.stat().st_size == size and not journal.exists()
    print("recovered", cli("cache", "stats").stdout.decode().strip(), flush=True)
    retry = cli("index")
    assert b"cached=false" in retry.stderr
    print("retry", retry.stderr.decode().strip(), flush=True)
    assert cli(*seed).stdout == before.stdout
    assert cli("ref", "schedule").stdout
    with sqlite3.connect(db) as conn:
        assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert not conn.execute("PRAGMA foreign_key_check").fetchall()
    print("recovery checks passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--zstd", action="store_true")
    args = parser.parse_args()
    target = Path(__file__).resolve().parents[1] / "target"
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        subprocess.run(["git", "clone", "--shared", "--no-checkout", "-q",
                        args.source.resolve(), tmp], check=True)
        recover(Path(tmp), target / "release/committags", args.zstd)
