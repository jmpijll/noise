"""Recompute a native playback report's window timing gates from its ZIP ledgers."""

import argparse
import bisect
import json
import math
import zipfile
from pathlib import Path


def check_stage(report, name, delays, eligible):
    observed = sorted(delays)
    rank = math.ceil(eligible * 95 / 100)
    timely = sum(delay <= 75_000 for delay in observed)
    expected = {
        "eligible_ids": eligible,
        "matched": len(observed),
        "missing": eligible - len(observed),
        "all_id_p95_us": observed[rank - 1] if 0 < rank <= len(observed) else None,
        "on_time_75ms": timely,
        "deadline_met": eligible > 0 and timely >= rank,
    }
    for key, value in expected.items():
        if report[name].get(key) != value:
            raise ValueError(f"track {report['track']} {name}.{key}: "
                             f"reported {report[name].get(key)!r}, reconstructed {value!r}")


def explain_capture(presented, stages, observed, margin, dxgi_events, start):
    """Partition every eligible ID by the first absent checkpoint or its viewer latency."""
    groups = {}
    checkpoints = [*stages, ("absent_from_viewer_capture", observed)]
    for period, include in (("all", lambda t: True), ("first_250ms", lambda t: t < start + 250_000)):
        counts = {name: 0 for name, _ in checkpoints}
        counts.update(observed_late=0, observed_on_time=0)
        for i, t in presented.items():
            if include(t):
                missing = next((name for name, stage in checkpoints if i not in stage), None)
                key = missing or ("observed_late" if observed[i] - t + margin > 75_000 else "observed_on_time")
                counts[key] += 1
        groups[period] = counts
    # Use successive successful Presents for this tile. This measures the time
    # between DXGI submissions, not the physical display duration of either image.
    limits = (2_000, 4_000, 6_000, 8_000, 10_000)
    bands = {n: {"presented": 0, "absent_from_viewer_capture": 0} for n in (*limits, "longer")}
    for first, second in zip(dxgi_events, dxgi_events[1:]):
        i = first["id"]
        if i in presented:
            interval = second["success_us"] - first["success_us"]
            band = bands[next((n for n in limits if interval < n), "longer")]
            band["presented"] += 1
            band["absent_from_viewer_capture"] += i not in observed
    return {"by_first_missing_stage": groups, "next_tile_present_under_us": bands}


def variable_timelines(load, track, source, rows, view, report):
    slots = load(".slots")
    rate = slots["slot_fps"]
    if rate != 120 or slots["rtp_clock_hz"] != 90_000:
        raise ValueError("invalid variable fixture output clock")
    origins = {}
    by_id = {r["id"]: r for r in rows}
    previous_slot = previous_id = -1
    for s in slots["submitted"]:
        slot, i = s["slot"], s["id"]
        if (slot <= previous_slot or i < previous_id or s["rtp"] != slot * 90_000 // rate
                or s["fresh"] != (i != previous_id) or by_id[i]["captured_offset_us"] > s["encoded_offset_us"]):
            raise ValueError(f"bad source slot {slot} on track {track}")
        origins[slot] = i
        previous_slot, previous_id = slot, i
    merged = {}
    for s in view["samples"]:
        i = origins[s["id"]]
        entry = merged.setdefault(i, {"id": i, "input_us": s["input_us"], "pixel_us": None})
        if s["pixel_us"] is not None:
            if s["origin_id"] != i:
                raise ValueError(f"decoded marker disagrees with source at slot {s['id']}")
            if entry["pixel_us"] is None:
                entry["pixel_us"] = s["pixel_us"]
    start, stop = view["watch_us"] - source["epoch_us"], view["end_us"] - source["epoch_us"] - 75_000
    sent = [s for s in slots["submitted"] if start <= s["slot"] * 1_000_000 // rate < stop]
    expected = dict(encoded_output_slots=len(sent), fresh_encoded_slots=sum(s["fresh"] for s in sent),
                    repeat_encoded_slots=sum(not s["fresh"] for s in sent),
                    scheduled_output_slots=sum(start <= s * 1_000_000 // rate < stop for s in range(slots["scheduled_slots"])),
                    decoder_inputs_during_watch=len(view["samples"]),
                    verified_pixel_outputs_during_watch=sum(s["pixel_us"] is not None for s in view["samples"]))
    rates = (70, 110, 85, 100, 75, 95, 80, 105)
    ticks = []
    for sec in range(slots["scheduled_slots"] // rate):
        hz = rates[(sec + (0 if track % 2 else 4)) % len(rates)]
        ticks.extend(sec * 1_000_000 + j * 1_000_000 // hz for j in range(hz))
    hold = None
    if slots["hold"]:
        a = slots["hold"]["at_ms"] * 1000
        b = a + slots["hold"]["duration_ms"] * 1000
        resume = sum(t < a for t in ticks)
        ticks = sorted({t for t in ticks if t < a or t >= b} | {b})
        before = next((r for r in reversed(rows) if r["id"] < resume), None)
        if before:
            after = next((r["present_offset_us"] for r in rows if r["id"] >= resume), b)
            hold = (before["id"], source["epoch_us"] + max(a, before["present_offset_us"]), source["epoch_us"] + min(b, after))
    expected["scheduled_source_pictures"] = sum(start <= t < stop for t in ticks)
    if "missing_scheduled_source_presents" in report:
        missing = sum(i not in by_id for i, t in enumerate(ticks) if start <= t < stop)
        if (missing != report["missing_scheduled_source_presents"]
                or report["scheduled_source_presents"] != expected["scheduled_source_pictures"]):
            raise ValueError(f"track {track} variable source cadence differs from its ledger")
    for key, value in expected.items():
        if report["variable_cadence"][key] != value:
            raise ValueError(f"track {track} variable {key} differs from raw slots")
    return merged, origins, hold


def active_gap(view, events, hold):
    prev_id, prev_time = None, view["watch_us"]
    longest = 0
    events = [(i, t) for i, t in events if prev_time <= t <= view["end_us"]]
    for i, t in [*events, (None, view["end_us"])]:
        credit = max(0, min(t, hold[2]) - max(prev_time, hold[1])) if hold and hold[0] == prev_id else 0
        longest = max(longest, t - prev_time - credit)
        prev_id, prev_time = i, t
    return longest


def check_continuity(report, field, view, timeline, hold):
    if field not in report:
        return  # Older trace schema.
    first = next((t for _, t in timeline if view["watch_us"] <= t <= view["end_us"]), None)
    steady = active_gap(dict(view, watch_us=first), timeline, hold) if first is not None else None
    expected = {"startup_us": first - view["watch_us"] if first is not None else None,
                "longest_after_first_us": steady, "limit_after_first_us": 100_000,
                "within_limit": steady is not None and steady <= 100_000}
    if report[field] != expected:
        raise ValueError(f"{field} disagrees with first picture and steady intervals")


def check_av(archive, track, view, submitted, pixels, dxgi, composed, reported, external):
    def load(name):
        return json.loads(archive.read(name + ".json"))

    fps, anchors = load(f"source-{track}.game")
    if external:
        clock, audio_view = load("game-source-6"), load("game-view-6")
        sample = [f for f in audio_view["frames"] if f["phase"] == 0][::10]
        if len(anchors) != len(sample):
            raise ValueError("stereo anchor count differs from source-process ledger")
        bound = clock["uncertainty_us"] + audio_view["uncertainty_us"] + view["uncertainty_us"] + 3
        for anchor, frame in zip(anchors, sample):
            due = clock["epoch_us"] + frame["frame"] * 10_000 - view["watch_us"]
            pcm = anchor["pcm_after_watch_us"]
            if (abs(due - anchor["input_after_watch_us"]) > bound or (pcm is not None) != frame["matched"]
                    or (pcm is not None and abs(pcm + view["watch_us"] - frame["pcm_us"]) > bound)):
                raise ValueError("selected stereo anchor disagrees with checked source and decoded PCM")
    outputs = {"decoded_pixel_minus_pcm_latency": pixels, "viewer_present_return_minus_pcm_latency": dxgi}
    if composed is not None:
        outputs["viewer_wgc_readback_minus_pcm_latency"] = composed
    values = {name: [] for name in outputs}
    phase = values["input_phase_video_minus_audio"] = []
    times = sorted((t, i) for i, t in submitted.items())
    cutoff = view["end_us"] - 75_000
    available = 0
    for anchor in anchors:
        due = view["watch_us"] + anchor["input_after_watch_us"]
        if due >= cutoff:
            continue
        available += 1
        pcm = anchor["pcm_after_watch_us"]
        if pcm is None or view["watch_us"] + pcm > view["end_us"]:
            continue
        if not times:
            continue
        ix = bisect.bisect_left(times, (due, -1))
        t, i = min(times[max(0, ix-1):ix+1], key=lambda item: abs(item[0]-due))
        if t < view["watch_us"] or t >= cutoff or abs(t-due) > 1_000_000 // fps:
            continue
        phase.append(t-due)
        for name, observed in outputs.items():
            if i in observed and observed[i] <= view["end_us"]:
                values[name].append(observed[i] - t - (pcm - anchor["input_after_watch_us"]))
    if reported["eligible_100ms_anchors"] != available:
        raise ValueError("A/V anchor denominator differs")
    for name, vals in values.items():
        vals.sort()
        expected = dict(matched_anchors=len(vals),
                        median_signed_us=vals[(len(vals)-1)//2] if vals else None,
                        signed_range_us=[vals[0], vals[-1]] if vals else [None, None],
                        p95_absolute_us=sorted(map(abs, vals))[math.ceil(.95*len(vals))-1] if vals else None)
        if reported[name] != expected:
            raise ValueError(f"{name} differs from source and viewer clocks")


def check_track(archive, report, conditions, explanations=None, late_viewer=False, startup_scores=None):
    track = report["track"]

    def load(suffix):
        name = f"source-{track}{suffix}.json"
        if late_viewer == "auto" and suffix in (".view", ".dxgi", ".composed"):
            name = f"late-{name}"
        elif late_viewer and suffix in (".view", ".dxgi", ".composed"):
            part = "pixels" if suffix == ".view" else suffix[1:]
            name = f"second-viewer-{part}.json"
        with archive.open(name) as stream:
            return json.load(stream)

    source = load("")
    view = load(".view")
    rows = load(".presents")
    submitted = {r["id"]: r["present_offset_us"] + source["epoch_us"] for r in rows}
    if len(submitted) != len(rows):
        raise ValueError(f"track {track} contains duplicate source IDs")
    cutoff = view["end_us"] - 75_000
    presented = {i: t for i, t in submitted.items() if view["watch_us"] <= t < cutoff}
    if "source_measurement_window_us" in report:
        duration = cutoff - view["watch_us"]
        if (duration != report["source_measurement_window_us"] or not math.isclose(
                len(presented) * 1_000_000 / duration, report["distinct_source_presents_per_second"])):
            raise ValueError(f"track {track} source cadence denominator differs from Watch")
        if not conditions.get("variable_cadence"):
            tick = lambda t: (max(0, t - source["epoch_us"]) * view["fps"] + 999_999) // 1_000_000
            intended = range(tick(view["watch_us"]), tick(cutoff))
            if len(intended) != report["scheduled_source_presents"] or sum(i not in submitted for i in intended) != report["missing_scheduled_source_presents"]:
                raise ValueError(f"track {track} fixed source cadence differs from its ledger")
    received = {r["id"]: r for r in view["samples"]}
    if len(received) != len(view["samples"]):
        raise ValueError(f"track {track} contains duplicate decoder IDs")
    variable = conditions.get("variable_cadence", False)
    hold = None
    if variable:
        received, origins, hold = variable_timelines(load, track, source, rows, view, report)
    bound = view["uncertainty_us"] + source["uncertainty_us"] + 2

    def source_stage(field):
        return {r["id"]: source["epoch_us"] + r[field] for r in rows
                if r["id"] in presented and r.get(field) is not None
                and source["epoch_us"] + r[field] <= view["end_us"]}

    capture = source_stage("captured_offset_us")
    inputs = {i: r["input_us"] for i, r in received.items()
              if i in presented and r["input_us"] <= view["end_us"]}
    pixels = {i: r["pixel_us"] for i, r in received.items()
              if i in presented and r["pixel_us"] is not None and r["pixel_us"] <= view["end_us"]}

    def delays(begin, end, margin):
        return [t - begin[i] + margin for i, t in end.items()]

    count = len(presented)
    check_stage(report, "present_to_capture_marker", delays(presented, capture, 1), count)
    check_stage(report, "present_to_decoder_input", delays(presented, inputs, bound), count)
    check_stage(report, "present_to_decoded_pixel", delays(presented, pixels, bound), count)
    check_stage(report, "capture_marker_to_decoded_pixel", delays(capture, pixels, bound), len(capture))
    if "present_to_encoder_output" in report:
        check_stage(report, "present_to_encoder_output",
                    delays(presented, source_stage("encoded_offset_us"), 1), count)
    dxgi_events = []
    composed = None
    if conditions.get("present_tiles") or "present_to_viewer_present_return" in report:
        dxgi_uncertainty, events = load(".dxgi")
        dxgi_events = events
        check_continuity(report, "viewer_present_continuity", view, [(e["id"], e["success_us"]) for e in events], hold)
        if variable:
            if any(origins[e["slot_id"]] != e["id"] for e in events):
                raise ValueError(f"track {track} wrong backbuffer marker for encoded slot")
            if active_gap(view, [(e["id"],e["success_us"]) for e in events], hold) != report["variable_cadence"]["max_active_viewer_present_gap_us"]:
                raise ValueError(f"track {track} active DXGI gap disagrees with timeline")
        margin = dxgi_uncertainty + source["uncertainty_us"] + 2
        unique = {e["id"]: e["begin_us"] for e in events}
        if len(unique) != len(events):
            raise ValueError(f"track {track} contains duplicate viewer presentation IDs")
        visible = [e for e in events if e["id"] in presented and e["success_us"] <= view["end_us"]]
        for name, endpoint in (("start", "begin_us"), ("return", "success_us")):
            check_stage(report, "present_to_viewer_present_" + name,
                        [e[endpoint] - presented[e["id"]] + margin for e in visible], count)
        times = [view["watch_us"], *(e["success_us"] for e in events
                 if view["watch_us"] <= e["success_us"] <= view["end_us"]), view["end_us"]]
        gap = max(b - a for a, b in zip(times, times[1:]))
        if gap != report["max_viewer_present_gap_us"]:
            raise ValueError(f"track {track} viewer gap: {gap} us")
    if conditions.get("observe_tiles") or "present_to_viewer_wgc_readback" in report:
        observer_uncertainty, events = load(".composed")
        events = [e for e in events if view["watch_us"] <= e[2] <= view["end_us"]]
        composed = {i: t for i, _, t in events}
        check_continuity(report, "viewer_capture_continuity", view, [(i, t) for i, _, t in events], hold)
        margin = observer_uncertainty + source["uncertainty_us"] + 2
        if any(a[0] >= b[0] for a, b in zip(events, events[1:])):
            raise ValueError(f"track {track} contains reordered or duplicate WGC IDs")
        previous = view["watch_us"]
        gaps = []
        for i, arrived, observed in events:
            if (i not in unique or unique[i] > observed + observer_uncertainty + dxgi_uncertainty + 2
                    or not (previous <= observed <= view["end_us"] and arrived <= observed)):
                raise ValueError(f"track {track} invalid viewer WGC observation of {i}")
            gaps.append(observed - previous)
            previous = observed
        gaps.append(view["end_us"] - previous)
        if max(gaps) != report["max_viewer_wgc_gap_us"]:
            raise ValueError(f"track {track} viewer WGC gap differs from its ledger")
        if variable and active_gap(view, [(i,t) for i,_,t in events], hold) != report["variable_cadence"]["max_active_viewer_wgc_gap_us"]:
            raise ValueError(f"track {track} active WGC gap disagrees with timeline")
        delays_to_viewer = [t - presented[i] + margin for i, _, t in events if i in presented]
        check_stage(report, "present_to_viewer_wgc_readback", delays_to_viewer, count)
        if startup_scores is not None:
            start = view["watch_us"]
            end = min(start + 2_000_000, view["end_us"])
            viewer = "late" if late_viewer else "primary"
            score = video_window(start, end, submitted, composed, margin)
            score["window_us"] = end - start
            startup_scores[f"{viewer}-{track}"] = score
        if explanations is not None:
            checkpoints = [("missing_source_capture", capture)]
            if "present_to_encoder_output" in report:
                checkpoints.append(("missing_encoder_output", source_stage("encoded_offset_us")))
            checkpoints.extend((("missing_decoder_input", inputs), ("missing_decoded_pixel", pixels),
                                ("missing_viewer_present", {e["id"] for e in visible})))
            attribution = explain_capture(presented, checkpoints, {i: t for i, _, t in events},
                                          margin, dxgi_events, view["watch_us"])
            during_watch = sorted(t for t in submitted.values() if view["watch_us"] <= t < view["end_us"])
            spacing = sorted(b-a for a, b in zip(during_watch, during_watch[1:]))
            attribution["source_present_cadence_during_watch"] = {
                "count": len(during_watch),
                "distinct_per_second": len(during_watch) * 1_000_000 / (view["end_us"]-view["watch_us"]),
                "p99_interval_us": spacing[math.ceil(.99 * len(spacing))-1] if spacing else None,
                "longest_interval_us": spacing[-1] if spacing else None,
            }
            if events:
                first = events[0][2]
                attribution["viewer_capture_continuity"] = {
                    "startup_us": first - view["watch_us"],
                    "longest_after_first_us": active_gap(
                        dict(view, watch_us=first), [(i, t) for i, _, t in events], hold),
                }
            counts = attribution["by_first_missing_stage"]["all"]
            if counts["observed_on_time"] != report["present_to_viewer_wgc_readback"]["on_time_75ms"]:
                raise ValueError(f"track {track} viewer observation is missing a prior checkpoint")
            explanations[track] = attribution
    if (conditions.get("stereo_game_audio") and track == 21
            and ("game_av_timing" in report or "playback_harness_sha256" in conditions)):
        check_av(archive, track, view, submitted, pixels, {e["id"]:e["success_us"] for e in dxgi_events},
                 composed, report["game_av_timing"], conditions.get("source_process_game_audio"))
    return count


def check_game_audio(archive, report):
    track = report["track"]

    def load(part):
        with archive.open(f"game-{part}-{track}.json") as stream:
            return json.load(stream)

    source, sender, view = (load(part) for part in ("source", "sender", "view"))
    margin = source["uncertainty_us"] + view["uncertainty_us"] + 2
    for phase in report["phases"]:
        selected = 0 if phase["phase"] == "sample" else 1
        rows = [r for r in view["frames"] if r["phase"] == selected]
        ids = [r["frame"] for r in rows]
        if not ids or ids != list(range(ids[0], ids[0] + len(ids))):
            raise ValueError(f"game track {track} has an incomplete scored sequence")
        delays = []
        unsent = lost = unmatched = 0
        for row in rows:
            i = row["frame"]
            if i >= sender["frames"] or sender["sent_after_complete_us"][i] == 2**32 - 1:
                unsent += 1
            elif row["arrival_us"] is None:
                lost += 1
            elif row["pcm_us"] is None or not row["matched"]:
                unmatched += 1
            else:
                delays.append(row["pcm_us"] - (source["epoch_us"] + i * 10_000) + margin)
        rank = math.ceil(len(rows) * 0.95)
        expected = dict(scheduled=len(rows), not_sent=unsent, sent_not_received=lost,
                        received_not_matched=unmatched, matched=len(delays),
                        on_time_75ms=sum(t <= 75_000 for t in delays),
                        input_to_pcm_p95_over_scheduled_us=sorted(delays)[rank - 1]
                        if rank <= len(delays) else None)
        for field, value in expected.items():
            if phase[field] != value:
                raise ValueError(f"game track {track} {field} differs from its ledger")


def check_allocation(archive, report):
    trial = report["manual_allocation"]
    phases = trial["phases"]
    if [p["name"] for p in phases] != ["first_viewer", "shared", "restored"]:
        raise ValueError("incomplete Manual allocation trial")
    for p in phases:
        if "class_bytes" in p:
            rates = {k: round(v*8/1000/p["counter_interval_seconds"]) for k,v in p["class_bytes"].items()}
            if rates != p["wire_kbps"] or (rates["server_upload"] <= p["egress_measurement_ceiling_kbps"]) != p["egress_cap_verified"]:
                raise ValueError("measured phase wire rates disagree with its class-byte counters")
    load = lambda name: json.loads(archive.read(name))
    source = load("source-21.json")
    presents = load("source-21.presents.json")
    primary = load("source-21.view.json")
    secondary = load("second-viewer-pixels.json")
    for phase in [*phases, *trial.get("transitions", [])]:
        start, end = phase["start_us"], phase["end_us"]
        eligible = {p["id"]: source["epoch_us"] + p["present_offset_us"] for p in presents
                    if start <= source["epoch_us"] + p["present_offset_us"] < end - 75_000}
        viewers = [("viewer_a", primary, report["tracks"][0])]
        if phase["name"] in ("shared", "late_watch_start"):
            viewers.append(("viewer_b", secondary, trial["late_viewer"]))
        for name, view, track in viewers:
            times = {s["id"]: s["pixel_us"] for s in view["samples"] if s["pixel_us"] is not None}
            margin = source["uncertainty_us"] + view["uncertainty_us"] + 2
            delays = sorted(times[i] - t + margin for i, t in eligible.items() if i in times and times[i] <= end)
            rank = math.ceil(0.95 * len(eligible))
            observed = sorted(t for t in times.values() if start <= t <= end)
            gap = max(b-a for a,b in zip([start, *observed], [*observed, end]))
            bins = [n for i,n in enumerate(track["received_media"]["compressed_bytes_per_second"])
                    if start <= view["watch_us"] + i*1_000_000 and view["watch_us"] + (i+1)*1_000_000 <= end]
            timely = sum(d <= 75_000 for d in delays)
            score = dict(eligible=len(eligible), matched=len(delays), timely_75ms=timely,
                         p95_us=delays[rank-1] if 0 < rank <= len(delays) else None,
                         max_gap_us=gap, deadline_met=0 < rank <= timely and gap <= 250_000,
                         rate_sample_seconds=len(bins), received_av1_kbps=round(8*sum(bins)/1000/len(bins)))
            if score != phase[name]:
                raise ValueError(f"Manual {phase['name']} {name} does not match raw receiver data")
        if len(phase["voice"]) != 2:
            raise ValueError("Manual trial is missing a voice direction")
        for row in phase["voice"]:
            v = next(x for x in report["opus_voice"] if x["track"] == row["track"])
            frames = [t for i,t in enumerate(v["measured_pcm_latency_us"])
                      if start <= primary["watch_us"] + i*10_000 < end - 75_000]
            timely = sum(t is not None and t <= 75_000 for t in frames)
            if (len(frames), timely, timely >= math.ceil(0.95*len(frames))) != (
                    row["scheduled"], row["timely_75ms"], row["deadline_met"]):
                raise ValueError(f"Manual {phase['name']} voice {row['track']} differs from PCM observations")


def video_window(start, end, presents, observed, uncertainty):
    eligible = {i: t for i, t in presents.items() if start <= t < end - 75_000}
    delays = sorted(observed[i] - due + uncertainty for i, due in eligible.items()
                    if i in observed and observed[i] <= end)
    times = [start, *sorted(t for t in observed.values() if start <= t <= end), end]
    gap = max(b - a for a, b in zip(times, times[1:]))
    rank = math.ceil(0.95 * len(eligible))
    timely = sum(d <= 75_000 for d in delays)
    return dict(eligible=len(eligible), matched=len(delays), timely_75ms=timely,
                p95_us=delays[rank - 1] if 0 < rank <= len(delays) else None,
                max_gap_us=gap, deadline_met=0 < rank <= timely and gap <= 250_000)


def phase_video_score(start, end, presents, observed, uncertainty, watch, buckets):
    bins = [n for i, n in enumerate(buckets)
            if start <= watch + i * 1_000_000 and watch + (i + 1) * 1_000_000 <= end]
    if not bins:
        raise ValueError("phase contains no complete AV1 receive interval")
    score = video_window(start, end, presents, observed, uncertainty)
    score.update(received_av1_kbps=round(8 * sum(bins) / 1000 / len(bins)), rate_sample_seconds=len(bins))
    return score


def check_auto(archive, report):
    trial = report["auto_allocation"]
    budget = trial["video_payload_budget_kbps"]
    dual_first = trial["join_order"] == "DualFirst"
    if trial["join_order"] not in ("DualFirst", "SingleFirst") or trial["join_order"] != report["conditions"]["auto_join_order"]:
        raise ValueError("Auto trial has an invalid join order")
    alone = [budget // 2, budget // 2] if dual_first else [50_000, 0]
    if [p["name"] for p in trial["phases"]] != ["first_viewer", "shared", "restored"]:
        raise ValueError("incomplete Auto grant phases")
    late_tracks = [21] if dual_first else [21, 22]
    first_tracks = [21, 22] if dual_first else [21]
    sides = {
        "incumbent": (report["tracks"], report["opus_voice"], first_tracks, [4, 5], ""),
        "late": (trial["late_tracks"], trial["late_voice"], late_tracks, [8, 9], "late-"),
    }
    load = lambda name: json.loads(archive.read(name))
    cache = {}
    for side, (tiles, audio, expected, pair, prefix) in sides.items():
        if sorted(t["track"] for t in tiles) != expected or sorted(a["track"] for a in audio) != pair:
            raise ValueError(f"{side} lacks the expected media subscriptions")
        for track in expected:
            base = f"source-{track}"
            clock = load(base + ".json")
            presents = {p["id"]: clock["epoch_us"] + p["present_offset_us"] for p in load(base + ".presents.json")}
            view = load(prefix + base + ".view.json")
            uncertainty, events = load(prefix + base + ".composed.json")
            pixel = {p["id"]: p["pixel_us"] for p in view["samples"] if p["pixel_us"] is not None}
            capture = {i: read for i, _, read in events}
            cache[side, track] = (clock, presents, view, pixel, uncertainty, capture)
    if report["conditions"].get("sampled_quality"):
        recorded = {(r["viewer"], r["track"]):r for r in load("quality-errors.json")}
        quality = {(r["viewer"], r["track"]):r for r in trial["sampled_quality"]["tiles"]}
        if recorded.keys() != cache.keys() or quality.keys() != cache.keys():
            raise ValueError("incomplete spatial quality paths")
        for key, q in quality.items():
            _, presents, view, pixels, _, _ = cache[key]
            raw = recorded[key]
            stride = math.ceil(view["fps"]/4)
            ref = set(raw["source_sample_ids"])
            error = {i:(y,u,v) for i,y,u,v in raw["errors"]}
            if raw["stride"] != stride or not error.keys() <= pixels.keys() & ref:
                raise ValueError("quality sample identity mismatch")
            def check_planes(ids, planes):
                if not ids:
                    if planes is not None:
                        raise ValueError("quality reported without matched samples")
                    return
                for k, (plane, per_frame) in enumerate((("y",1024), ("cb",512), ("cr",512))):
                    count = len(ids)*per_frame
                    sse = sum(error[i][k] for i in ids)
                    expected = dict(samples=count, squared_error=sse, mse=round(sse/count,5),
                                    psnr_db=round(10*math.log10(255**2*count/sse),3) if sse else None, exact=sse == 0)
                    if planes[plane] != expected:
                        raise ValueError(f"{key} {plane} sampled PSNR disagrees with per-picture errors")
            first = min(pixels)
            if first != q["first_decoded_id"]:
                raise ValueError("quality first picture differs from marker ledger")
            check_planes([first] if first in error else [], q["first_decoded_planes"])
            for phase in q["phases"]:
                p = next(p for p in [*trial["phases"], *trial["transitions"]] if p["name"] == phase["name"])
                ids = {i for i,t in presents.items() if i % stride == 0 and p["start_us"] <= t < p["end_us"]-75_000}
                matched = [i for i in ids & error.keys() if pixels[i] <= p["end_us"]]
                if (len(ids), len(ids & ref), len(matched)) != (phase["eligible_pictures"], phase["reference_pictures"], phase["matched_pictures"]):
                    raise ValueError(f"{key} sampled quality coverage mismatch")
                check_planes(matched, phase["planes"])
    stable_ok = transition_ok = control_ok = True
    for p in [*trial["phases"], *trial["transitions"]]:
        stable = p["name"] in ("first_viewer", "shared", "restored")
        shared = p["name"] in ("shared", "late_watch_start")
        start, end = p["start_us"], p["end_us"]
        if stable:
            want = [budget // 3, budget // 3] if shared else alone
            grants = p["grants"]
            if len(grants) != len(want):
                raise ValueError("missing allocation")
            for g, expected in zip(grants, want):
                reason = "no_viewers" if not expected else ("server_upload" if expected < 50_000 else None)
                control_ok &= (g["requested_kbps"], g["effective_kbps"], g.get("limiting_reason")) == (50_000, expected, reason)
            rates = {k: round(v * 8 / 1000 / p["counter_interval_seconds"]) for k, v in p["class_bytes"].items()}
            if rates != p["wire_kbps"] or p["egress_cap_verified"] != (rates["server_upload"] <= p["egress_measurement_ceiling_kbps"]):
                raise ValueError("Auto phase wire rates differ from class counters")
            control_ok &= p["egress_cap_verified"]
        if [v["name"] for v in p["viewers"]] != (["incumbent", "late"] if shared else ["incumbent"]):
            raise ValueError("Auto phase lacks expected viewer")
        for v in p["viewers"]:
            side = v["name"]
            tiles, audio, expected, pair, _ = sides[side]
            if sorted(t["track"] for t in v["tiles"]) != expected or sorted(a["track"] for a in v["voice"]) != pair:
                raise ValueError(f"{side} missing phase media")
            ok = True
            received_rates = []
            for tile in v["tiles"]:
                track = tile["track"]
                clock, presents, view, pixels, uncertainty, capture = cache[side, track]
                buckets = next(t for t in tiles if t["track"] == track)["received_media"]["compressed_bytes_per_second"]
                for name, events, margin in (("decoded", pixels, view["uncertainty_us"]), ("viewer_capture", capture, uncertainty)):
                    score = phase_video_score(start, end, presents, events, margin + clock["uncertainty_us"] + 2,
                                              view["watch_us"], buckets)
                    gap = score["max_gap_us"]
                    if name == "decoded":
                        rate = score["received_av1_kbps"]
                        received_rates.append(rate)
                        if stable:
                            grant = want[track-21]
                            control_ok &= 0 < grant and 0.9 * grant <= rate <= 1.1 * grant
                    if tile[name] != score:
                        raise ValueError(f"{side} track {track} {p['name']} {name} differs from its raw ledger")
                    limit = (250_000 if p["name"] == f"{side}_watch_start" else 100_000) if "capture_gap_limit_us" in v else 100_000
                    ok &= score["deadline_met"] and (name != "viewer_capture" or gap <= limit)
            if "received_video_kbps" in v and v["received_video_kbps"] != sum(received_rates):
                raise ValueError("Auto per-viewer bitrate differs from sum of tile rates")
            watch = cache[side, expected[0]][2]["watch_us"]
            for row in v["voice"]:
                raw = next(a for a in audio if a["track"] == row["track"])
                blocks = [t for i,t in enumerate(raw["measured_pcm_latency_us"]) if start <= watch+i*10_000 < end-75_000]
                timely = sum(t is not None and t <= 75_000 for t in blocks)
                passed = bool(blocks) and timely >= math.ceil(0.95 * len(blocks))
                if "longest_pcm_gap_us" in row:
                    observed = sorted(watch+i*10_000+t for i,t in enumerate(raw["measured_pcm_latency_us"])
                                      if t is not None and start <= watch+i*10_000+t <= end)
                    gap = max(b-a for a,b in zip([start,*observed], [*observed,end]))
                    if gap != row["longest_pcm_gap_us"]:
                        raise ValueError("PCM output gap differs from the observed block timestamps")
                    passed &= gap <= 250_000
                if (row["scheduled"], row["timely_75ms"], row["deadline_met"]) != (len(blocks), timely, passed):
                    raise ValueError(f"{side} track {row['track']} PCM counts differ")
                ok &= passed
            if v["phase_deadlines_met"] != ok:
                raise ValueError("phase verdict differs")
            if stable:
                stable_ok &= ok
            elif side == "incumbent":
                transition_ok &= ok
    if (stable_ok, transition_ok, control_ok) != (trial["phase_media_deadlines_met"], trial["incumbent_transitions_met"], trial["control_verified"]):
        raise ValueError("Auto trial verdicts differ from observations")
    if trial.get("late_join_scored_in_checkpoint"):
        late_join = next(v for p in trial["transitions"] if p["name"] == "late_watch_start"
                         for v in p["viewers"] if v["name"] == "late")["phase_deadlines_met"]
        if late_join != trial["late_join_two_second_deadlines_met"] or trial["checkpoint_met"] != (
                stable_ok and transition_ok and control_ok and late_join and trial["late_viewer_met"]):
            raise ValueError("Auto checkpoint disagrees with late Watch or stable-phase evidence")


def transition_range(earliest, latest, inputs):
    """Worst on-time share over any two-second window starting inside the clock bracket."""
    length = 2_000_000 - 75_000
    observations = sorted(inputs)
    times = [t for t, _ in observations]
    prefix = [0]
    starts = {earliest, latest}
    for t, timely in observations:
        prefix.append(prefix[-1] + int(timely))
        # The source is eligible when start <= t < start + length.
        for boundary in (t + 1, t - length + 1):
            if earliest <= boundary <= latest:
                starts.add(boundary)
    worst = None
    for start in sorted(starts):
        first = bisect.bisect_left(times, start)
        last = bisect.bisect_left(times, start + length)
        eligible = last - first
        timely = prefix[last] - prefix[first]
        if not eligible:
            raise ValueError("no source frames inside the possible transition window")
        if worst is None or timely * worst[1] < worst[0] * eligible:
            worst = (timely, eligible, start)
    timely, eligible, start = worst
    return dict(timely_75ms=timely, eligible=eligible, offset_into_change_us=start-earliest,
                every_possible_start_met=timely * 100 >= eligible * 95)


def check_uplink(archive, report, explanations=None):
    trial = report["sender_uplink_step"]
    changes = trial["changes"]
    phases = trial["phases"]
    if [p["name"] for p in phases] != ["before_reduction", "constrained", "restored"]:
        raise ValueError("missing sender uplink phases")
    caps = [p["classes"]["source_a"]["cap_kbps"] for p in phases]
    if caps != [62500, 30000, 62500] or [c["cap_kbps"] for c in changes] != caps[1:]:
        raise ValueError("source uplink was not reduced and restored")
    for a, b, change in zip(phases, phases[1:], changes):
        if not a["end_us"] <= change["earliest_us"] <= change["latest_us"] <= b["start_us"]:
            raise ValueError("bandwidth change outside the phase boundary")
    def load(name):
        return json.loads(archive.read(name))
    views = {t: load(f"source-{t}.view.json") for t in (21,22)}
    phases_ok = True
    transitions_ok = True
    transition_video_ok = True
    sensitivity = {}
    for p in phases + trial.get("transitions", []):
        start, end = p["start_us"], p["end_us"]
        transition = p not in phases
        if sorted(t["track"] for t in p["tiles"]) != [21,22] or sorted(v["track"] for v in p["voice"]) != [4,5]:
            raise ValueError("incomplete video or voice streams during uplink measurement")
        for t in p["tiles"]:
            track = t["track"]
            clock = load(f"source-{track}.json")
            presents = {r["id"]: clock["epoch_us"] + r["present_offset_us"] for r in load(f"source-{track}.presents.json")}
            uncertainty, events = load(f"source-{track}.composed.json")
            pixels = {i: read for i, _, read in events}
            counts = next(r for r in report["tracks"] if r["track"] == track)["received_media"]["compressed_bytes_per_second"]
            score = phase_video_score(start, end, presents, pixels, uncertainty + clock["uncertainty_us"] + 2,
                                      views[track]["watch_us"], counts)
            gap = score["max_gap_us"]
            if score != t["viewer_capture"]:
                raise ValueError(f"uplink phase {p['name']} track {track} differs from observed pixels or bytes")
            if transition:
                transitions_ok &= gap <= 250000
                transition_video_ok &= score["deadline_met"]
                if explanations is not None:
                    change = changes[0 if p["name"] == "cap_falls" else 1]
                    bound = uncertainty + clock["uncertainty_us"] + 2
                    inputs = [(due, i in pixels and pixels[i] - due + bound <= 75_000) for i, due in presents.items()]
                    sensitivity.setdefault(p["name"], {})[str(track)] = transition_range(change["earliest_us"], change["latest_us"], inputs)
            else:
                phases_ok &= score["deadline_met"] and gap <= 100000
        for row in p["voice"]:
            voice = next(v for v in report["opus_voice"] if v["track"] == row["track"])
            watch = views[21]["watch_us"] if trial.get("transitions") else views[22]["watch_us"]
            samples = list(enumerate(voice["measured_pcm_latency_us"]))
            blocks = [t for i,t in samples if start <= watch+i*10000 < end-75000]
            timely = sum(t is not None and t <= 75000 for t in blocks)
            times = [start, *sorted(watch+i*10000+t for i,t in samples if t is not None and start <= watch+i*10000+t <= end), end]
            gap = max(b-a for a,b in zip(times,times[1:]))
            ok = bool(blocks) and timely >= math.ceil(0.95*len(blocks)) and gap <= 250000
            if (len(blocks),timely,gap,ok) != (row["scheduled"],row["timely_75ms"],row["longest_pcm_gap_us"],row["deadline_met"]):
                raise ValueError("uplink phase differs from decoded Opus evidence")
            if transition:
                transitions_ok &= ok
                if explanations is not None:
                    inputs = [(watch + i * 10_000, t is not None and t <= 75_000) for i, t in samples]
                    change = changes[0 if p["name"] == "cap_falls" else 1]
                    sensitivity[p["name"]][str(row["track"])] = transition_range(change["earliest_us"], change["latest_us"], inputs)
            else:
                phases_ok &= ok
    rates = [p["tiles"][0]["viewer_capture"]["received_av1_kbps"] for p in phases]
    recovered = rates[2] >= 0.85*rates[0]
    if "transition_deadlines_met" in trial:
        if transitions_ok != trial["transition_continuity_met"]:
            raise ValueError("transition continuity differs from observed media")
        transitions_ok &= transition_video_ok
        if transitions_ok != trial["transition_deadlines_met"]:
            raise ValueError("transition deadline verdict differs from observed media")
    rate_ok = recovered
    if "restored_to_85pct_of_offer" in trial:
        rate_ok = rates[2] >= 42500
        if rate_ok != trial["restored_to_85pct_of_offer"]:
            raise ValueError("restored bitrate disagrees with the 50 Mbps offer")
    if (phases_ok, recovered, phases_ok and rate_ok and transitions_ok) != (
            trial["all_phases_playable"], trial["restored_to_85pct_of_before"], trial["checkpoint_met"]):
        raise ValueError("uplink playback verdict differs from channels")
    if explanations is not None:
        explanations["sender_uplink_transitions"] = sensitivity


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("trace", type=Path)
    parser.add_argument("--explain", action="store_true", help="emit per-track loss and submission-interval counts")
    parser.add_argument("--assert-startup", action="store_true",
                        help="require every observed tile to pass the first two seconds of Watch")
    args = parser.parse_args()
    report = json.loads(args.report.read_text(encoding="utf-8-sig"))
    with zipfile.ZipFile(args.trace) as archive:
        explanations = {} if args.explain else None
        startup = {} if args.explain or args.assert_startup else None
        tracks = report["generated_window_stages"]
        expected = report["conditions"].get("video_tracks", [21, 22])
        if sorted(t["track"] for t in tracks) != sorted(expected):
            raise ValueError("reported video tracks differ from the expected capture sources")
        counts = [check_track(archive, track, report["conditions"], explanations, startup_scores=startup) for track in tracks]
        if report["conditions"].get("auto_join_order"):
            check_auto(archive, report)
            counts.extend(check_track(archive, t, report["conditions"], late_viewer="auto", startup_scores=startup)
                          for t in report["auto_allocation"]["late_viewer_stages"])
        if report["conditions"].get("sender_uplink_step"):
            check_uplink(archive, report, explanations)
        for game in report.get("source_game_audio_stages", []):
            check_game_audio(archive, game)
        if report["conditions"].get("manual_allocation_trial"):
            check_allocation(archive, report)
            if "late_viewer_stages" in report["manual_allocation"]:
                counts.append(check_track(archive, report["manual_allocation"]["late_viewer_stages"],
                                          report["conditions"], late_viewer=True, startup_scores=startup))
    if not counts:
        raise ValueError("report contains no capture stages")
    if args.explain:
        if startup:
            explanations["first_two_seconds_of_watch"] = startup
        print(json.dumps(explanations, indent=2))
    else:
        print(f"{args.report.name}: verified {len(counts)} video paths, {sum(counts)} eligible source Presents")
    if args.assert_startup:
        if len(startup) != len(counts):
            raise SystemExit("startup check requires independent viewer capture on every video path")
        # The ledger rounds each endpoint to integer microseconds.
        failures = [name for name, score in startup.items()
                    if score["window_us"] < 1_999_999 or not score["deadline_met"]]
        if failures:
            raise SystemExit(f"first two seconds of Watch missed the playback deadline on {', '.join(failures)}")


if __name__ == "__main__":
    main()
