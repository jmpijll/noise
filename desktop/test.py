"""Exercise a hidden Windows form against a fresh loopback-only Docker relay."""
import argparse
import json
import pathlib
import subprocess
import tempfile
import time
import uuid


def docker(*args, check=True):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=60)
    if check and result.returncode:
        raise RuntimeError(f"Docker {args[0]} failed with status {result.returncode}")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", type=pathlib.Path, required=True)
    parser.add_argument("--image", required=True)
    options = parser.parse_args()
    check = options.check.resolve(strict=True)
    name = "noise-desktop-check-" + uuid.uuid4().hex
    volume = name + "-data"
    mount = ["--mount", f"source={volume},target=/data"]
    transport = ["-e", "NOISE_NATIVE_TRANSPORT=tcp"]
    docker("volume", "create", volume)
    try:
        docker("run", "--rm", *mount, options.image, "init", "/data/identity")
        # Generate the owner claim before the server opens the identity database.
        claim = json.loads(docker("run", "--rm", *mount, *transport, options.image,
                                  "bootstrap", "/data/identity", "127.0.0.1:47990").stdout)["url"]
        docker("run", "-d", "--name", name, *mount, *transport, "-p", "127.0.0.1::47990/tcp", options.image)
        address = docker("port", name, "47990/tcp").stdout.strip()
        claim = claim.replace("127.0.0.1:47990", address, 1)
        for _ in range(40):
            if not docker("exec", name, "/usr/local/bin/noise-server", "check",
                          "/data/identity", "127.0.0.1:47990", check=False).returncode:
                break
            time.sleep(0.25)
        else:
            raise RuntimeError("The synthetic relay did not start")
        with tempfile.TemporaryDirectory(prefix="Noise desktop check ") as profiles:
            subprocess.run([str(check), profiles], input=claim, text=True, timeout=150, check=True)
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume, check=False)


if __name__ == "__main__":
    main()
