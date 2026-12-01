"""Check native Watch with signed-in synthetic SDR and HDR sources on a fresh Docker host."""
import argparse
import datetime
import hashlib
import json
import math
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import uuid


FPS = 30
CHANNEL = 2


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*args, stdin=None, timeout=30, check=True):
    # Claim and invite URLs travel on stdin. Do not print the input or arguments.
    result = subprocess.run(args, input=stdin, text=True, capture_output=True, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError(f"{pathlib.Path(args[0]).name} returned {result.returncode}: {result.stderr.strip()}")
    return result


def member_call(client, member, area, command):
    return json.loads(run(client, "call", member, stdin=json.dumps({"area": area, "command": command})).stdout)


def collect_viewer(client, publisher, image, root, report):
    # Windows keeps a running executable locked. Stage these exact build artifacts.
    client = pathlib.Path(shutil.copy2(client, root))
    publisher = pathlib.Path(shutil.copy2(publisher, root))
    report["binaries_sha256"] = {f.name: hashlib.sha256(f.read_bytes()).hexdigest()
                                  for f in (client, publisher)}
    name = "noise-viewer-" + uuid.uuid4().hex
    volume = name + "-state"
    mount = ["--mount", f"source={volume},target=/data"]
    tcp = ["-e", "NOISE_NATIVE_TRANSPORT=tcp"]
    children = []
    outputs = []

    def launch(label, *args):
        stdout = (root / (label + ".out")).open("wb")
        stderr = (root / (label + ".err")).open("wb")
        outputs.extend([stdout, stderr])
        child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr)
        children.append(child)
        return child

    def log(label, stream):
        return (root / f"{label}.{stream}").read_text(encoding="utf-8", errors="replace")

    def publish(label, command, member, track, seconds):
        return launch(label, publisher, command, member, str(CHANNEL), str(track),
                      "640", "360", str(FPS), "3000", str(seconds))

    run("docker", "volume", "create", volume)
    try:
        run("docker", "run", "--rm", "--network", "none", *mount, image, "init", "/data/identity")
        claim = json.loads(run("docker", "run", "--rm", "--network", "none", *mount, *tcp, image,
                               "bootstrap", "/data/identity", "127.0.0.1:47990").stdout)["url"]
        run("docker", "run", "-d", "--name", name, *mount, *tcp,
            "-p", "127.0.0.1::47990/tcp", image, "host", "/data/identity", "0.0.0.0:47990")
        report["image_id"] = run("docker", "inspect", "--format", "{{.Image}}", name).stdout.strip()
        address = run("docker", "port", name, "47990/tcp").stdout.strip()
        for _ in range(40):
            if not run("docker", "exec", name, "noise-server", "check", "/data/identity",
                       "127.0.0.1:47990", check=False).returncode:
                break
            time.sleep(0.25)
        else:
            raise RuntimeError("container failed native readiness check")
        owner, a, b, viewer = [root / (label + ".json") for label in ("owner", "a", "b", "viewer")]
        run(client, "join", owner, "Operator", stdin=claim.replace("127.0.0.1:47990", address, 1))
        invite = member_call(client, owner, "account", {"op": "create_invite", "max_uses": 3,
                                                         "expires_at": int(time.time()) + 600})["url"]
        for member in (a, b, viewer):
            run(client, "join", member, member.stem, stdin=invite)

        def tracks():
            rows = member_call(client, viewer, "presence", {"channel": CHANNEL})["tracks"]
            return {t["track"]: t for t in rows}

        def await_tracks(expected, timeout=5):
            until = time.monotonic() + timeout
            while time.monotonic() < until:
                now = tracks()
                if set(now) == expected:
                    return now
                time.sleep(0.05)
            raise RuntimeError(f"presence never reached {sorted(expected)}")

        no_source = run(client, "watch", viewer, str(CHANNEL), "21", timeout=5, check=False)
        report["no_source"] = {"returncode": no_source.returncode, "reason": no_source.stderr.strip()}
        require(no_source.returncode and "source_unavailable" in no_source.stderr, "missing source reason")

        source_a = publish("sdr", "share-live", a, 21, 6)
        source_b = publish("hdr", "share-live-hdr", b, 22, 13)
        live = await_tracks({21, 22})
        report["sources"] = [{"track": n, "member_id": t["member_id"], "format": t["format"],
                              "codec": t["codec"]} for n, t in sorted(live.items())]
        require(live[21]["member_id"] != live[22]["member_id"] and
                [live[n]["format"]["color"] for n in (21, 22)] == ["sdr", "hdr"],
                "unexpected publishing members or formats")
        started = time.monotonic()
        watch = launch("viewer", client, "watch", viewer, str(CHANNEL), "21,22", "--sdr-output")
        source_a.wait(timeout=12)
        first_end = time.monotonic() - started
        report["seconds_to_sdr_exit"] = round(first_end, 3)
        require(source_a.returncode == 0, "SDR publisher failed: " + log("sdr", "err"))
        await_tracks({22})
        require(watch.poll() is None and source_b.poll() is None,
                "viewer or surviving source exited with the first publisher")
        report["viewer_alive_with_hdr_only"] = True
        # Both exits can be ordered either way: the publisher releases the room
        # before its own process teardown completes.
        end = time.monotonic() + 15
        while time.monotonic() < end:
            for label, proc in (("viewer", watch), ("hdr", source_b)):
                key = f"seconds_to_{label}_exit"
                if key not in report and proc.poll() is not None:
                    report[key] = round(time.monotonic() - started, 3)
            if watch.poll() is not None and source_b.poll() is not None:
                break
            time.sleep(0.02)
        require(watch.poll() == 0, "dual Watch failed or timed out: " + log("viewer", "err"))
        require(source_b.poll() == 0, "HDR publisher failed or timed out: " + log("hdr", "err"))
        require(abs(report["seconds_to_viewer_exit"] - report["seconds_to_hdr_exit"]) < 2,
                "viewer exit did not follow end of HDR publication")
        await_tracks(set(), timeout=3)
        report["dual_watch"] = json.loads(log("viewer", "out"))
        rows = {r["track"]: r for r in report["dual_watch"]["tracks"]}
        require(set(rows) == {21, 22} and all(min(r["decoded_pictures"], r["presented_updates"]) >= 2
                for r in rows.values()), "both tiles must decode and present changing frames")
        # No other viewer was subscribed. At most one source frame per slot can
        # arrive before A exits. Even crediting two boundary frames, the rest of
        # B's updates must have been presented after A's publisher process exited.
        after = rows[22]["presented_updates"] - math.ceil(FPS * first_end) - 2
        report["minimum_hdr_presented_after_sdr_exit"] = after
        require(after >= FPS and rows[22]["last_present_ms"] > rows[21]["ended_ms"] + 250,
                "surviving HDR tile failed to advance after the SDR subscription ended")
        require(report["dual_watch"]["failed_presents"] == 0, "DXGI reported a failed presentation")

        single = publish("solo", "share-live", a, 21, 4)
        await_tracks({21})
        reply = run(client, "watch", viewer, str(CHANNEL), "21", timeout=10)
        report["single_watch"] = json.loads(reply.stdout)
        row, = report["single_watch"]["tracks"]
        require(row["track"] == 21 and min(row["decoded_pictures"], row["presented_updates"]) >= 2,
                "single-source tile stalled")
        require(single.wait(timeout=3) == 0, "single-source publisher failed")
    finally:
        for child in children:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=5)
        for output in outputs:
            output.close()
        # Keep the timing/diagnostics on a failure without saving credentials.
        for label in ("sdr", "hdr", "viewer", "solo"):
            if (root / (label + ".err")).exists():
                detail = log(label, "err").strip()
                if detail:
                    report.setdefault("diagnostics", {})[label] = detail[-3000:]
        if (root / "viewer.out").exists() and "dual_watch" not in report:
            for line in reversed(log("viewer", "out").splitlines()):
                if line.startswith("{"):
                    try:
                        report["dual_watch"] = json.loads(line)
                    except ValueError:
                        pass
                    break
        run("docker", "rm", "-f", name, check=False)
        run("docker", "volume", "rm", volume)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", type=pathlib.Path, default=pathlib.Path("target/release/noise-probe.exe"))
    parser.add_argument("--publisher", type=pathlib.Path, default=pathlib.Path("target/release/noise-codec-probe.exe"))
    parser.add_argument("--image", default="noise-relay:backend-20261130")
    parser.add_argument("--output", required=True, type=pathlib.Path)
    args = parser.parse_args()
    report = {"ok": False, "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "image": args.image, "channel": CHANNEL, "transport": "tcp", "output_color": "sdr",
              "source_size": [640, 360], "source_fps": FPS}
    # Exclusive creation keeps the evidence from failed attempts.
    with args.output.open("x", encoding="utf-8") as out:
        try:
            with tempfile.TemporaryDirectory(prefix="noise-viewer-") as scratch:
                collect_viewer(args.probe.resolve(), args.publisher.resolve(), args.image,
                               pathlib.Path(scratch), report)
            report["ok"] = True
        except Exception as error:
            report["failure"] = str(error)
        json.dump(report, out, indent=2)
        out.write("\n")
    print(json.dumps(report))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
