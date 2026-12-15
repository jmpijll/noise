"""Collect redistribution notices from the same locked Cargo graph as a release build."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[1]
NOTICE_NAME = re.compile(r"^(?:licen[cs]es?|notices?|copying|copyright|authors)(?:$|[._-])", re.I)
# These registry packages omit the parent project's license file. Each tuple
# identifies the source revision recorded by Cargo in the published crate.
PARENT_NOTICES = {
    ("asn1-rs-impl", "0.2.0"): ("asn1-rs-MIT.txt", "a20e5f7319c896737ad0f2557037817b91ad854f"),
    ("is", "0.12.1"): ("str0m-MIT.txt", "6b996d994df0f333c943e77fba2cc35ee484cabe"),
    ("str0m-proto", "0.8.0"): ("str0m-MIT.txt", "5f2183ce7c67117cd1960dfeb11bed11fc188b66"),
    ("str0m-rust-crypto", "0.7.0"): ("str0m-MIT.txt", "5f2183ce7c67117cd1960dfeb11bed11fc188b66"),
    ("webview2-com", "0.39.1"): ("webview2-rs-MIT.txt", "edc2caf886175ccaebe86078c9cfe1ae2a187328"),
    ("webview2-com-macros", "0.8.1"): ("webview2-rs-MIT.txt", "dffa41a8a46d3f5565eefbff2de57d38d399f158"),
    ("webview2-com-sys", "0.39.1"): ("webview2-rs-MIT.txt", "edc2caf886175ccaebe86078c9cfe1ae2a187328"),
}


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8").strip()


def locked_packages(target, features):
    selection = ["--features", features] if features else ["--all-features"]
    graph = json.loads(command("cargo", "metadata", "--offline", "--locked", "--format-version",
                               "1", "--filter-platform", target, *selection))
    nodes = {node["id"]: node for node in graph["resolve"]["nodes"]}
    packages = {p["id"]: p for p in graph["packages"]}
    root = graph["resolve"]["root"]
    todo, seen = [root], set()
    while todo:
        pkg = todo.pop()
        if pkg in seen:
            continue
        seen.add(pkg)
        for dep in nodes[pkg]["deps"]:
            if any(k["kind"] in (None, "build") for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    return sorted((packages[p] for p in seen if p != root), key=lambda p: (p["name"], p["version"]))


def package_notices(pkg):
    root = Path(pkg["manifest_path"]).parent
    files = {}
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        rel = path.relative_to(root)
        in_license_dir = any(segment.lower() in ("licenses", "licences") for segment in rel.parts[:-1])
        if NOTICE_NAME.match(path.name) or in_license_dir:
            files[rel.as_posix()] = path.read_bytes()
    if pkg["license_file"]:
        explicit = (root / pkg["license_file"]).resolve()
        files[explicit.relative_to(root.resolve()).as_posix()] = explicit.read_bytes()
    if not files:
        key = (pkg["name"], pkg["version"])
        if key not in PARENT_NOTICES:
            raise ValueError(f"No notice file for {key}; review the new dependency before distribution.")
        name, revision = PARENT_NOTICES[key]
        vcs = json.loads((root / ".cargo_vcs_info.json").read_text(encoding="utf-8"))
        if vcs["git"]["sha1"] != revision:
            raise ValueError(f"Unverified parent notice for {key}")
        files[name] = (ROOT / "docs" / "release-notices" / name).read_bytes()
    return files


def write_bundle(path, files):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
        scratch = Path(out.name)
    try:
        with zipfile.ZipFile(scratch, "w") as archive:
            for name, content in sorted(files.items()):
                entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
                entry.create_system = 3
                entry.external_attr = 0o100644 << 16
                archive.writestr(entry, content, compress_type=zipfile.ZIP_DEFLATED)
        os.replace(scratch, path)
    finally:
        scratch.unlink(missing_ok=True)


def write_plain_text(path, files):
    # One copy of every distinct original, with all associated package names.
    # Keep upstream bytes, line endings and copyright holders intact.
    grouped = {}
    for name in sorted(files):
        if name != "INDEX.txt":
            content = files[name]
            content.decode("utf-8")
            grouped.setdefault(content, []).append(name)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
        scratch = Path(out.name)
    try:
        with scratch.open("wb") as stream:
            stream.write(files["INDEX.txt"])
            for content, names in grouped.items():
                stream.write(b"\n" + b"=" * 72 + b"\n")
                stream.write(("\n".join(names) + "\n\n").encode())
                stream.write(content)
        os.replace(scratch, path)
    finally:
        scratch.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default="x86_64-pc-windows-msvc")
    parser.add_argument("--features", help="comma-separated release features (default: all)")
    parser.add_argument("--output-dir", type=Path, default=ROOT / "target")
    args = parser.parse_args()
    packages = locked_packages(args.target, args.features)
    rust = command("rustc", "--version")
    files = {}
    lines = ["Noise release – third-party notices", "", f"Target: {args.target}", rust,
             f"Features: {args.features or 'all'}",
             f"Cargo.lock SHA-256: {hashlib.sha256((ROOT / 'Cargo.lock').read_bytes()).hexdigest()}",
             "", "Includes normal and build-time dependencies for the selected target.",
             "Per-package directories retain the license and attribution files from the source distribution.",
             "Vendored subcomponents may have additional notices in those directories.",
             "Rust standard library attributions are under rust/. Lucide notices are under icons/. The Figtree and JetBrains Mono licenses are under fonts/. FastEnhancer voice noise suppression notices are under voice-ns/. Mediabunny source and license information is under chat-video/.", ""]
    for pkg in packages:
        label = f"{pkg['name']}-{pkg['version']}"
        lines.append(f"{label} | {pkg['license'] or 'see license file'} | {pkg['repository'] or ''}")
        for name, data in package_notices(pkg).items():
            files[f"crates/{label}/{name}"] = data
    rust_docs = Path(command("rustc", "--print", "sysroot")) / "share" / "doc" / "rust"
    files["rust/COPYRIGHT-library.html"] = (rust_docs / "COPYRIGHT-library.html").read_bytes()
    for path in (rust_docs / "licenses").glob("*.txt"):
        files[f"rust/licenses/{path.name}"] = path.read_bytes()
    if not any(k.startswith("rust/licenses/") for k in files):
        raise ValueError("Install the rust-docs component for the release toolchain.")
    files["icons/lucide-LICENSE.txt"] = (ROOT / "docs/mockups/images/lucide-LICENSE.txt").read_bytes()
    files["fonts/Figtree-OFL.txt"] = (ROOT / "assets/fonts/figtree/OFL.txt").read_bytes()
    files["fonts/JetBrainsMono-OFL.txt"] = (ROOT / "assets/fonts/jetbrains-mono/OFL.txt").read_bytes()
    files["voice-ns/fastenhancer-LICENSE.txt"] = (ROOT / "assets/voice-ns/LICENSE.txt").read_bytes()
    files["INDEX.txt"] = ("\n".join(lines) + "\n").encode()
    vendor = ROOT / "src/browser/vendor"
    files["chat-video/mediabunny.LICENSE"] = (vendor / "mediabunny.LICENSE").read_bytes()
    files["chat-video/README.md"] = (vendor / "README.md").read_bytes()
    write_bundle(args.output_dir / "THIRD-PARTY-NOTICES.zip", files)
    write_plain_text(args.output_dir / "THIRD-PARTY-NOTICES.txt", files)
    print(f"{len(packages)} Cargo packages; {len(files)} notice files in {args.output_dir}")


if __name__ == "__main__":
    main()
