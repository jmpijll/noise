"""Exercise the installed native client against a fresh loopback-only Docker host."""
import argparse
import hashlib
import json
import pathlib
import socket
import time
import subprocess
import tempfile
import uuid


def run(*args, stdin=None, check=True):
    result = subprocess.run(
        [str(arg) for arg in args], input=stdin, text=True,
        capture_output=True, timeout=60, check=False,
    )
    if check and result.returncode:
        # Keep the claim URL and membership secret out of failure reports.
        raise RuntimeError(f"{args[0]} exited {result.returncode}: {result.stderr.strip()}")
    return result


def check_client(probe, image, volume, name, scratch):
    mount = ["--mount", f"source={volume},target=/data"]
    transport = ["-e", "NOISE_NATIVE_TRANSPORT=tcp"]
    run("docker", "run", "--rm", *mount, image, "init", "/data/identity")
    claim = json.loads(run(
        "docker", "run", "--rm", *mount, *transport, image, "bootstrap",
        "/data/identity", "127.0.0.1:47990",
    ).stdout)["url"]
    # Docker Desktop can reassign automatically published ports on restart.
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    run("docker", "run", "-d", "--name", name, "-p", f"127.0.0.1:{port}:47990/tcp",
        *mount, *transport, image)
    def wait_ready():
        end = time.monotonic() + 20
        while time.monotonic() < end:
            if run("docker", "exec", name, "/usr/local/bin/noise-server", "check",
                   "/data/identity", "127.0.0.1:47990", check=False).returncode == 0:
                return
            time.sleep(0.25)
        raise RuntimeError("container host failed its native readiness check")

    wait_ready()
    address = run("docker", "port", name, "47990/tcp").stdout.strip()
    member = scratch / "owner.json"
    probe_file = scratch / "synthetic.bin"
    cached_file = scratch / "cached.bin"
    probe_file.write_bytes(bytes(range(256)) * 700)
    expected = hashlib.sha256(probe_file.read_bytes()).hexdigest()
    run(probe, "join", member, "Offline test owner",
        stdin=claim.replace("127.0.0.1:47990", address, 1))

    def offline(*args, stdin=None):
        return run(probe, "offline", scratch / "device.db", member, *args, stdin=stdin).stdout

    initial = json.loads(offline("sync"))
    assert 1 in initial["text_channels"]
    # A real disconnection between queueing and delivery exercises the saved bytes
    # and the host's persistent identity on the same published port.
    run("docker", "stop", "-t", "1", name)
    item = int(offline("queue", 1, probe_file, stdin="synthetic offline message"))
    probe_file.write_bytes(b"edited after queueing")
    outbox = json.loads(offline("outbox"))
    assert outbox[0]["id"] == item and outbox[0]["state"] == "pending"
    run("docker", "start", name)
    wait_ready()
    for _ in range(2):
        assert not json.loads(offline("sync"))["outbox"]
    run("docker", "stop", "-t", "1", name)
    history = json.loads(offline("history", 1))["messages"]
    assert len(history) == 1 and history[0]["body"] == "synthetic offline message"
    file = history[0]["attachments"][0]
    assert file["available_offline"]
    offline("save-file", 1, file["attachment_id"], cached_file)
    assert hashlib.sha256(cached_file.read_bytes()).hexdigest() == expected
    assert not json.loads(offline("sign-out"))
    signed_out = json.loads(offline("sign-out", "--confirm"))
    assert signed_out == {"local_signed_out": True, "host_confirmed": False}
    assert not json.loads(member.read_text(encoding="utf-8")).get("session")
    print(json.dumps({"ok": True, "transport": "tcp", "messages": len(history),
                      "attachment_bytes": cached_file.stat().st_size,
                      "attachment_sha256": expected, **signed_out}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", required=True, type=pathlib.Path)
    parser.add_argument("--image", required=True)
    opts = parser.parse_args()
    name = "noise-client-test-" + uuid.uuid4().hex
    volume = name + "-state"
    run("docker", "volume", "create", volume)
    try:
        with tempfile.TemporaryDirectory(prefix="noise-client-") as work:
            check_client(opts.probe.resolve(), opts.image, volume, name, pathlib.Path(work))
    finally:
        run("docker", "rm", "-f", name, check=False)
        run("docker", "volume", "rm", volume)


if __name__ == "__main__":
    main()
