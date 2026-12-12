"""Exercise only --check-config on disposable RC profiles without a console."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(executable, case, content, expected):
    with tempfile.TemporaryDirectory(prefix="noise-profile-check-") as root:
        profile = Path(root) / "Noise" / "desktop.json"
        profile.parent.mkdir()
        if content is not None:
            profile.write_bytes(content)
        result = subprocess.run(
            [executable, "--check-config"],
            env=dict(os.environ, LOCALAPPDATA=root),
            capture_output=True,
            timeout=15,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        if result.returncode != expected:
            raise RuntimeError(f"{case} returned {result.returncode}, expected {expected}")
        files = {f.name: f.read_bytes() for f in profile.parent.iterdir()}
        if files != ({} if content is None else {profile.name: content}):
            raise RuntimeError(f"{case} changed the profile")
        print(f"PASS {case}, exit {expected}, profile unchanged")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve(strict=True)
    check(binary, "missing", None, 0)
    check(binary, "truncated", b'{"servers":[{"name":"Synthetic"', 2)
    check(binary, "wrong shape", b'{"servers":"unexpected","prefs":{}}', 2)
    check(binary, "valid RC8 profile", b'{"servers":[{"name":"Example","url":"https://noise.example.invalid/client/","lastUsed":1}],"prefs":{"duckPercent":20}}', 0)
