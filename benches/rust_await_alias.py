"""Check the Rust v63 navigation examples against a cached Zed checkout."""

from pathlib import Path
import subprocess
import sys

BIN = Path(__file__).resolve().parents[1] / "target/release/committags"
REV = "a83ce67129ca2ba66addf5f5707cd2aa775f9f5b"
RESOURCE = "crates/managed_resources/src/managed_resources.rs"


def evaluate(repo):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=repo, text=True)

    if git("rev-parse", "HEAD").strip() != REV:
        raise ValueError(f"Expected Zed HEAD {REV}")

    def query(operation, symbol):
        outputs = []
        for options in ([], ["--zstd"]):
            result = subprocess.run(
                [BIN, *options, operation, symbol], cwd=repo, check=True,
                capture_output=True, text=True,
            )
            if "cached=true" not in result.stderr:
                raise RuntimeError(result.stderr)
            outputs.append(result.stdout)
        if outputs[0] != outputs[1]:
            raise ValueError((operation, symbol, "storage formats disagree"))
        lines = set(outputs[0].splitlines())
        print(operation, symbol, len(lines))
        return lines

    source = git("show", f"HEAD:{RESOURCE}").splitlines()
    combined = set()
    for alias in ["TestResource", "OtherResource"]:
        expected = {
            f"{RESOURCE}:{number}" for number, line in enumerate(source, 1)
            if f"{alias}::id(" in line
        }
        assert expected and expected.isdisjoint(combined)
        assert query("ref", alias + "::id") == expected
        assert query("def", alias + "::id") == {f"{RESOURCE}:960"}
        combined.update(expected)
    assert query("ref", "Counter::id") == combined
    assert f"{RESOURCE}:767" in query("def", "TestResource")
    key = "LoadStatus::into_authenticate_result"
    assert "crates/language_model/src/api_key.rs:312" in query("ref", key)
    assert "crates/language_model/src/api_key.rs:341" in query("def", key)
    assert "crates/keymap_editor/src/ui_components/keystroke_input.rs:1233" in query(
        "ref", "KeystrokeInputTestHelper::send_keystroke"
    )


if __name__ == "__main__":
    evaluate(Path(sys.argv[1]))
