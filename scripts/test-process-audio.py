"""Verify selected-process stereo through two real relay memberships on Windows."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, help="built Noise relay image")
    parser.add_argument("--probe", type=Path, help="already-built Windows noise-probe with windows-audio,opus-audio")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("Windows process loopback is required")
    repo = Path(__file__).resolve().parents[1]
    env = dict(os.environ, NOISE_NATIVE_TRANSPORT="tcp")

    def run(*cmd, stdin=None, capture=False, timeout=120):
        # Invites and session tokens only travel over stdin and private files.
        return subprocess.run(
            cmd, cwd=repo, input=stdin, text=True, env=env,
            stdout=subprocess.PIPE if capture else None, check=True, timeout=timeout,
        ).stdout

    features = "windows-audio,opus-audio"
    name = "noise-audio-" + uuid.uuid4().hex
    mount = f"source={name},target=/data"
    with tempfile.TemporaryDirectory(prefix="noise-process-audio-") as directory:
        if args.probe is None:
            run("cargo", "build", "--locked", "--release", "--features", features,
                "--bin", "noise-probe", timeout=600)
        client = Path(directory) / "noise-probe.exe"
        shutil.copyfile(args.probe or repo / "target/release/noise-probe.exe", client)
        run("cargo", "test", "--locked", "--features", features, "--lib", "--no-run", timeout=600)
        sender = Path(directory) / "source.json"
        viewer = Path(directory) / "viewer.json"
        run("docker", "volume", "create", name, capture=True)
        try:
            run("docker", "run", "--rm", "--network", "none", "--mount", mount,
                args.image, "init", "/data/identity", capture=True)
            claim = json.loads(run("docker", "run", "--rm", "--network", "none",
                                  "--env", "NOISE_NATIVE_TRANSPORT", "--mount", mount,
                                  args.image, "bootstrap", "/data/identity",
                                  "127.0.0.1:47990", capture=True))
            run("docker", "run", "-d", "--name", name, "--no-healthcheck",
                "--env", "NOISE_NATIVE_TRANSPORT", "--mount", mount,
                "-p", "127.0.0.1::47990/tcp", args.image, "host",
                "/data/identity", "0.0.0.0:47990", capture=True)
            try:
                address = run("docker", "port", name, "47990/tcp", capture=True).strip()
                run(client, "join", sender, "SyntheticSource",
                    stdin=claim["url"].replace("127.0.0.1:47990", address) + "\n", capture=True)
                invitation = {"area": "account", "command": {"op": "create_invite",
                              "max_uses": 1, "expires_at": int(time.time()) + 600}}
                link = json.loads(run(client, "call", sender, capture=True,
                                      stdin=json.dumps(invitation) + "\n"))["url"]
                run(client, "join", viewer, "SyntheticListener", stdin=link + "\n", capture=True)
                env.update(NOISE_LOOPBACK_PUBLISHER=str(sender), NOISE_LOOPBACK_VIEWER=str(viewer),
                           NOISE_LOOPBACK_CLIENT=str(client))
                run("cargo", "test", "--locked", "--features", features, "--lib",
                    "native_audio::smoke::signed_in_process_game_audio", "--", "--exact",
                    "--ignored", "--nocapture", "--test-threads=1")
            finally:
                run("docker", "rm", "-f", name, capture=True)
        finally:
            run("docker", "volume", "rm", name, capture=True)


if __name__ == "__main__":
    main()
