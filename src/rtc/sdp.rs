use super::*;

pub(super) fn merge_fmtp(sec: &mut Vec<String>, pt: &str, desired: &[(&str, String)]) {
    let prefix = format!("a=fmtp:{pt} ");
    if let Some(line) = sec.iter_mut().find(|l| l.starts_with(&prefix)) {
        let existing = line[prefix.len()..].trim();
        let mut params: Vec<(String, Option<String>)> = existing
            .split(';')
            .filter_map(|p| {
                let p = p.trim();
                if p.is_empty() {
                    return None;
                }
                if let Some((k, v)) = p.split_once('=') {
                    Some((k.trim().to_owned(), Some(v.trim().to_owned())))
                } else {
                    Some((p.to_owned(), None))
                }
            })
            .collect();
        for (k, v) in desired {
            if let Some(slot) = params.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
                slot.1 = Some(v.clone());
            } else {
                params.push(((*k).to_owned(), Some(v.clone())));
            }
        }
        let joined = params
            .into_iter()
            .map(|(k, v)| match v {
                Some(val) => format!("{k}={val}"),
                None => k,
            })
            .collect::<Vec<_>>()
            .join(";");
        *line = format!("{prefix}{joined}");
    } else {
        let rtpmap = format!("a=rtpmap:{pt} ");
        let Some(at) = sec.iter().position(|line| line.starts_with(&rtpmap)) else {
            return;
        };
        let joined = desired
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(";");
        sec.insert(at + 1, format!("{prefix}{joined}"));
    }
}

pub(super) fn set_bandwidth(sec: &mut Vec<String>, max_kbps: u32) {
    let line = format!("b=AS:{max_kbps}");
    if let Some(existing) = sec.iter_mut().find(|l| l.starts_with("b=AS:")) {
        *existing = line;
        return;
    }
    let at = sec
        .iter()
        .enumerate()
        .skip(1)
        .take_while(|(_, l)| {
            l.starts_with("i=") || l.starts_with("c=") || l.starts_with("b=")
        })
        .last()
        .map(|(i, _)| i + 1)
        .unwrap_or(1);
    sec.insert(at, line);
}

/// Default maximum negotiated SDP ceiling (kbps) when no tighter host budget
/// ceiling is supplied. Separating this from `x-google-start-bitrate` lets live
/// browser quality upgrades take effect without renegotiation while the host's
/// live allocation grant and viewer BWE remain enforced via REMB.
const MAX_NEGOTIATED_VIDEO_KBPS: u32 = 100_000;

/// Tune Opus and video `a=fmtp` lines in the SDP answer for low-latency high-quality
/// speech, full stereo music/game/soundboard fidelity, and crisp high-bitrate screen shares.
pub(super) fn tune_sdp(sdp: &str, tracks: &[TrackMap], video_target_kbps: Option<u32>) -> String {
    tune_sdp_with_ceiling(sdp, tracks, video_target_kbps, None)
}

/// Like [`tune_sdp`], with an optional upper negotiated ceiling (`max_video_kbps`)
/// distinct from the initial startup bitrate (`video_target_kbps`).
pub(super) fn tune_sdp_with_ceiling(
    sdp: &str,
    tracks: &[TrackMap],
    video_target_kbps: Option<u32>,
    max_video_kbps: Option<u32>,
) -> String {
    let mut sections: Vec<Vec<String>> = vec![Vec::new()];
    for line in sdp.lines().filter(|line| !line.is_empty()) {
        if line.starts_with("m=") {
            sections.push(vec![line.to_owned()]);
        } else if let Some(last) = sections.last_mut() {
            last.push(line.to_owned());
        }
    }
    for sec in sections.iter_mut().skip(1) {
        let mid = sec
            .iter()
            .find_map(|l| l.strip_prefix("a=mid:"))
            .map(str::trim);
        let Some(entry) = mid.and_then(|m| tracks.iter().find(|t| t.mid == m)) else {
            continue;
        };
        if sec.first().is_some_and(|l| l.starts_with("m=audio ")) {
            let opus_pt = sec.iter().find_map(|l| {
                let rest = l.strip_prefix("a=rtpmap:")?;
                let (pt, codec) = rest.split_once(' ')?;
                codec
                    .to_ascii_lowercase()
                    .starts_with("opus/")
                    .then(|| pt.to_owned())
            });
            let Some(pt) = opus_pt else { continue };
            let stereo_high = matches!(
                entry.audio_source,
                Some(AudioSource::Game { .. } | AudioSource::Soundboard)
            ) || entry.direction == Direction::Watch;
            let desired: Vec<(&str, String)> = if stereo_high {
                vec![
                    ("minptime", "10".into()),
                    ("useinbandfec", "1".into()),
                    ("stereo", "1".into()),
                    ("sprop-stereo", "1".into()),
                    ("maxaveragebitrate", "192000".into()),
                ]
            } else {
                vec![
                    ("minptime", "10".into()),
                    ("useinbandfec", "1".into()),
                    ("maxaveragebitrate", "128000".into()),
                ]
            };
            merge_fmtp(sec, &pt, &desired);
        } else if sec.first().is_some_and(|l| l.starts_with("m=video "))
            && entry.direction == Direction::Publish
        {
            let codec_prefix = format!("{}/", entry.selected_codec().name());
            let video_pts: Vec<String> = sec
                .iter()
                .filter_map(|l| {
                    let rest = l.strip_prefix("a=rtpmap:")?;
                    let (pt, codec) = rest.split_once(' ')?;
                    codec
                        .to_ascii_lowercase()
                        .starts_with(&codec_prefix)
                        .then(|| pt.to_owned())
                })
                .collect();
            if video_pts.is_empty() {
                continue;
            }
            let ceiling = max_video_kbps
                .map(|limit| limit.max(1))
                .unwrap_or(MAX_NEGOTIATED_VIDEO_KBPS);
            let (start_kbps, min_kbps, max_kbps) = match video_target_kbps {
                Some(target) => {
                    let start_kbps = target.clamp(300, MAX_VIDEO_START_KBPS).min(ceiling);
                    // Keep x-google-min-bitrate low so congestion REMB can
                    // smoothly reduce quality instead of freezing under loss
                    // or constrained links.
                    let min_kbps = 150u32.min(start_kbps);
                    // Separate startup bitrate from the negotiated SDP ceiling
                    // so live browser quality upgrades via setParameters +
                    // set_publication are not permanently clamped by the initial
                    // answer; the host grant and viewer BWE remain enforced via
                    // dynamic REMB.
                    let max_kbps = if max_video_kbps.is_some() {
                        ceiling
                    } else {
                        target.max(ceiling)
                    };
                    (start_kbps, min_kbps, max_kbps)
                }
                None => (
                    DEFAULT_VIDEO_START_KBPS.min(ceiling),
                    150u32.min(ceiling),
                    ceiling,
                ),
            };
            set_bandwidth(sec, max_kbps);
            let desired = vec![
                ("x-google-start-bitrate", start_kbps.to_string()),
                ("x-google-min-bitrate", min_kbps.to_string()),
                ("x-google-max-bitrate", max_kbps.to_string()),
            ];
            for pt in &video_pts {
                merge_fmtp(sec, pt, &desired);
            }
        }
    }
    let mut tuned = sections
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\r\n");
    tuned.push_str("\r\n");
    tuned
}

/// Reject maps that do not describe exactly the offered m-lines.
pub(super) fn validate(offer: &Offer) -> std::result::Result<(), Error> {
    let tracks = &offer.tracks;
    let ok = offer.sdp.len() <= MAX_SDP
        && (1..=MAX_ENTRIES).contains(&tracks.len())
        && tracks
            .iter()
            .filter(|t| t.direction == Direction::Publish)
            .count()
            <= MAX_PUBLISH
        && tracks.iter().all(|t| {
            (1..=16).contains(&t.mid.len()) && t.mid.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        && tracks.iter().map(|t| &t.mid).collect::<HashSet<_>>().len() == tracks.len()
        && tracks
            .iter()
            .map(|t| (t.direction, t.track))
            .collect::<HashSet<_>>()
            .len()
            == tracks.len()
        && tracks.iter().all(|t| {
            t.checked_codec().is_some()
                && (t.generation.is_none() || t.direction == Direction::Watch)
                && (t.audio_source.is_none()
                    || (t.kind == Kind::Audio && t.direction == Direction::Publish))
        });
    if !ok {
        return Err(Error::InvalidOffer);
    }
    // A browser sends with any codec the answer allows on an m-line, so a
    // session that publishes video negotiates only that video codec.
    let published: HashSet<Codec> = tracks
        .iter()
        .filter(|t| t.direction == Direction::Publish && t.kind == Kind::Video)
        .map(TrackMap::selected_codec)
        .collect();
    if published.len() > 1
        || published.iter().any(|codec| {
            tracks
                .iter()
                .any(|t| t.kind == Kind::Video && t.selected_codec() != *codec)
        })
    {
        return Err(Error::UnsupportedCodec);
    }
    let sections = sdp_sections(&offer.sdp).ok_or(Error::InvalidOffer)?;
    let matches = sections.len() == tracks.len()
        && sections.iter().all(|(mid, kind, direction)| {
            tracks
                .iter()
                .any(|t| &t.mid == mid && t.kind == *kind && t.direction == *direction)
        });
    if matches {
        Ok(())
    } else {
        Err(Error::InvalidOffer)
    }
}

/// The (mid, kind, browser direction) of every m-line, or None when any
/// m-line is not a unidirectional audio or video section with a mid.
pub(super) fn sdp_sections(sdp: &str) -> Option<Vec<(String, Kind, Direction)>> {
    let mut sections: Vec<(Option<String>, Kind, Option<Direction>)> = Vec::new();
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some(media) = line.strip_prefix("m=") {
            let kind = match media.split(' ').next() {
                Some("audio") => Kind::Audio,
                Some("video") => Kind::Video,
                _ => return None,
            };
            sections.push((None, kind, None));
        } else if let Some(section) = sections.last_mut() {
            if let Some(mid) = line.strip_prefix("a=mid:") {
                section.0.get_or_insert_with(|| mid.to_owned());
            } else if line == "a=sendonly" {
                section.2 = Some(Direction::Publish);
            } else if line == "a=recvonly" {
                section.2 = Some(Direction::Watch);
            } else if line == "a=sendrecv" || line == "a=inactive" {
                return None;
            }
        }
    }
    sections
        .into_iter()
        .map(|(mid, kind, direction)| Some((mid?, kind, direction?)))
        .collect()
}

/// Register AV1 payload parameters matching every AV1 `fmtp` offered in
/// `offer_sdp`. `str0m`'s `enable_av1(true)` registers only `(profile=0,
/// level-idx=5, tier=0)` and its matcher requires exact equality on all three,
/// which refuses browsers (such as Firefox or high-level decoders) that offer
/// a different `level-idx`, `profile`, or `tier`.
pub(super) fn configure_av1_for_offer(config: &mut str0m::RtcConfig, offer_sdp: &str) {
    #[derive(Clone, Copy)]
    struct OfferedAv1 {
        pt: u8,
        rtx: Option<u8>,
        profile: Option<u8>,
        level_idx: Option<u8>,
        tier: Option<u8>,
    }

    type Av1Fmtp = (Option<u8>, Option<u8>, Option<u8>);

    let mut offered: Vec<OfferedAv1> = Vec::new();
    let mut in_video = false;
    let mut section_av1: Vec<u8> = Vec::new();
    let mut section_fmtp: HashMap<u8, Av1Fmtp> = HashMap::new();
    let mut section_rtx_pts: HashSet<u8> = HashSet::new();
    let mut section_apt: HashMap<u8, u8> = HashMap::new();

    let flush_section = |av1: &mut Vec<u8>,
                         fmtp: &mut HashMap<u8, Av1Fmtp>,
                         rtx_pts: &mut HashSet<u8>,
                         apt: &mut HashMap<u8, u8>,
                         out: &mut Vec<OfferedAv1>| {
        for pt in av1.drain(..) {
            let (profile, level_idx, tier) = fmtp.get(&pt).copied().unwrap_or((None, None, None));
            let rtx = apt.get(&pt).copied().filter(|r| rtx_pts.contains(r));
            out.push(OfferedAv1 {
                pt,
                rtx,
                profile,
                level_idx,
                tier,
            });
        }
        fmtp.clear();
        rtx_pts.clear();
        apt.clear();
    };

    for raw in offer_sdp.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(media) = line.strip_prefix("m=") {
            if in_video {
                flush_section(
                    &mut section_av1,
                    &mut section_fmtp,
                    &mut section_rtx_pts,
                    &mut section_apt,
                    &mut offered,
                );
            }
            in_video = media.starts_with("video ");
            continue;
        }
        if !in_video {
            continue;
        }
        if let Some(rest) = line.strip_prefix("a=rtpmap:")
            && let Some((pt_str, codec_str)) = rest.split_once(' ')
            && let Ok(pt) = pt_str.parse::<u8>()
            && is_dynamic_pt(pt)
        {
            let lower = codec_str.trim().to_ascii_lowercase();
            if lower == "av1/90000" {
                section_av1.push(pt);
            } else if lower == "rtx/90000" {
                section_rtx_pts.insert(pt);
            }
        } else if let Some(rest) = line.strip_prefix("a=fmtp:")
            && let Some((pt_str, params)) = rest.split_once(' ')
            && let Ok(pt) = pt_str.parse::<u8>()
            && is_dynamic_pt(pt)
        {
            let mut profile = None;
            let mut level_idx = None;
            let mut tier = None;
            for item in params.split(';') {
                let Some((k, v)) = item.trim().split_once('=') else {
                    continue;
                };
                let (k, v) = (k.trim(), v.trim());
                if k.eq_ignore_ascii_case("apt") {
                    if let Ok(target) = v.parse::<u8>() {
                        section_apt.entry(target).or_insert(pt);
                    }
                } else if k.eq_ignore_ascii_case("profile") {
                    if let Ok(val) = v.parse::<u8>()
                        && val <= 2
                    {
                        profile = Some(val);
                    }
                } else if k.eq_ignore_ascii_case("level-idx") {
                    if let Ok(val) = v.parse::<u8>()
                        && val <= 31
                    {
                        level_idx = Some(val);
                    }
                } else if k.eq_ignore_ascii_case("tier")
                    && let Ok(val) = v.parse::<u8>()
                    && val <= 1
                {
                    tier = Some(val);
                }
            }
            if profile.is_some() || level_idx.is_some() || tier.is_some() {
                section_fmtp.insert(pt, (profile, level_idx, tier));
            }
        }
    }
    if in_video {
        flush_section(
            &mut section_av1,
            &mut section_fmtp,
            &mut section_rtx_pts,
            &mut section_apt,
            &mut offered,
        );
    }

    if offered.is_empty() {
        config.codec_config().enable_av1(true);
        return;
    }

    // Prefer Main profile (profile=0, used by both SDR and 10-bit PQ HDR 4:2:0)
    // ahead of High/Professional profiles while preserving relative offer order.
    offered.sort_by_key(|entry| u8::from(entry.profile.unwrap_or(0) != 0));

    let mut used_pts: HashSet<u8> = config
        .codec_config()
        .params()
        .iter()
        .flat_map(|p| std::iter::once(*p.pt()).chain(p.resend().map(|r| *r)))
        .collect();
    let mut seen_formats: HashSet<(u8, u8, u8)> = HashSet::new();
    let next_free_pt = |used: &mut HashSet<u8>| -> Option<u8> {
        (35u8..=63).chain(96u8..=127).find(|&pt| used.insert(pt))
    };

    let mut added = 0usize;
    for entry in offered {
        let key = (
            entry.profile.unwrap_or(0),
            entry.level_idx.unwrap_or(5),
            entry.tier.unwrap_or(0),
        );
        if !seen_formats.insert(key) {
            continue;
        }
        let local_pt = if used_pts.insert(entry.pt) {
            entry.pt
        } else {
            let Some(pt) = next_free_pt(&mut used_pts) else {
                break;
            };
            pt
        };
        let local_rtx = match entry.rtx {
            Some(r) if used_pts.insert(r) => Some(r),
            Some(_) => next_free_pt(&mut used_pts),
            None => None,
        };
        config.codec_config().add_config(
            local_pt.into(),
            local_rtx.map(Into::into),
            SdpCodec::Av1,
            Frequency::NINETY_KHZ,
            None,
            str0m::format::FormatParams {
                profile: entry.profile,
                level_idx: entry.level_idx,
                tier: entry.tier,
                ..Default::default()
            },
        );
        added += 1;
    }
    if added == 0 {
        config.codec_config().enable_av1(true);
    }
}

/// Extract the first `a=ice-ufrag:<val>` from an SDP answer so the UDP demuxer
/// can route initial STUN binding requests directly to the owning shard in O(1).
pub(super) fn extract_ice_ufrag_from_sdp(sdp: &str) -> Option<String> {
    sdp.lines().find_map(|line| {
        let ufrag = line.trim_end_matches('\r').strip_prefix("a=ice-ufrag:")?.trim();
        (!ufrag.is_empty()).then(|| ufrag.to_owned())
    })
}
