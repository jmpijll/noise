"""Score synthetic 8-bit NV12 patches sampled before encode and after live decode."""

import argparse
import json
import math
import struct
from pathlib import Path


PLANE_BYTES = 4 * 4 * 64
N = (PLANE_BYTES, PLANE_BYTES // 2, PLANE_BYTES // 2)
RECORD_BYTES = 4 + 2 * PLANE_BYTES


def samples(path):
    rows = {}
    with path.open("rb") as src:
        while block := src.read(RECORD_BYTES):
            if len(block) != RECORD_BYTES:
                raise ValueError(f"truncated quality record in {path.name}")
            frame, = struct.unpack_from("<I", block)
            if frame in rows:
                raise ValueError(f"duplicate quality sample for frame {frame}")
            rows[frame] = block[4:]
    return rows


def squared_errors(reference, decoded):
    squared = [(a-b)**2 for a,b in zip(reference, decoded, strict=True)]
    return [sum(squared[:PLANE_BYTES]), sum(squared[PLANE_BYTES::2]), sum(squared[PLANE_BYTES+1::2])]


def aggregate(errors):
    if not errors:
        return None
    scores = {}
    for i, plane in enumerate(("y", "cb", "cr")):
        count = N[i] * len(errors)
        summed = sum(row[i] for row in errors)
        mse = summed/count
        scores[plane] = dict(samples=count, squared_error=summed, mse=round(mse, 5),
                             psnr_db=round(10*math.log10(255**2/mse), 3) if mse else None, exact=summed == 0)
    return scores


def load(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("phases", type=Path)
    parser.add_argument("order", choices=("DualFirst", "SingleFirst"))
    args = parser.parse_args()
    phases = load(args.phases)
    primary, late = ([21,22], [21]) if args.order == "DualFirst" else ([21], [21,22])
    ledger, tiles = [], []
    for name, directory, tracks in (("incumbent", args.root, primary), ("late", args.root / "late-viewer", late)):
        for track in tracks:
            base = f"source-{track}"
            frame_view = load(directory / f"{base}.view.json")
            fps = frame_view["fps"]
            stride = math.ceil(fps/4)
            epoch = load(args.root / f"{base}.json")["epoch_us"]
            origins = {p["id"]: epoch+p["present_offset_us"] for p in load(args.root / f"{base}.presents.json")}
            pixels = {p["id"]:p["pixel_us"] for p in frame_view["samples"] if p["pixel_us"] is not None}
            reference = samples(args.root / f"{base}.input.nv12-samples")
            observed = samples(directory / f"{base}.output.nv12-samples")
            if not observed or not observed.keys() <= pixels.keys() or not reference.keys() <= origins.keys():
                raise ValueError(f"{name} track {track} has an unverified sample identity")
            due = {i for i in pixels if i % stride == 0}
            if not due <= observed.keys() or not due <= reference.keys():
                raise ValueError(f"{name} track {track} is missing a periodic sample of a decoded picture")
            matched = {i:squared_errors(reference[i], observed[i]) for i in sorted(reference.keys() & observed.keys())}
            first = min(pixels)
            tile_phases = []
            for phase in phases:
                if name == "late" and phase["name"] not in ("shared","late_watch_start"):
                    continue
                start,end = phase["start_us"],phase["end_us"]
                ids = {i for i,t in origins.items() if i % stride == 0 and start <= t < end-75_000}
                selected = [matched[i] for i in ids if i in matched and pixels[i] <= end]
                if not selected:
                    raise ValueError(f"{name} track {track} has no matched quality samples in {phase['name']}")
                tile_phases.append(dict(name=phase["name"], eligible_pictures=len(ids),
                                        reference_pictures=len(ids & reference.keys()), matched_pictures=len(selected),
                                        planes=aggregate(selected)))
            tiles.append(dict(viewer=name, track=track, first_decoded_id=first,
                              first_decoded_planes=aggregate([matched[first]]) if first in matched else None, phases=tile_phases))
            ledger.append(dict(viewer=name, track=track, stride=stride, source_sample_ids=sorted(reference),
                               errors=[[i,*errors] for i,errors in matched.items()]))
    (args.root / "quality-errors.json").write_text(json.dumps(ledger, separators=(",",":")), encoding="utf-8")
    print(json.dumps(dict(method="16 stratified 64-pixel NV12 line samples per picture, matched by checked source ID; 8-bit peak 255",
                          measured_stage="NV12 encoder input to native-resolution NVDEC output", tiles=tiles)))


if __name__ == "__main__":
    main()
