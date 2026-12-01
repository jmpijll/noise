// Runs inside the generated browser fixture under a separate member login.
// The two original peers stay connected while this member joins voice and
// attempts an additional, deliberately incompatible receive-only video offer.
export async function checkCodecFallback(session, channel) {
  const rpc = async (area, command) => {
    const response = await fetch('/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session, request: { area, command } }),
    });
    if (!response.ok) throw new Error('fallback RPC HTTP ' + response.status);
    return response.json();
  };
  const voice = new RTCPeerConnection({ bundlePolicy: 'max-bundle' });
  const attempt = new RTCPeerConnection({ bundlePolicy: 'max-bundle' });
  const context = new AudioContext();
  const analyser = context.createAnalyser();
  const waveform = new Float32Array(analyser.fftSize);
  const audio = document.createElement('audio');
  audio.autoplay = true;
  audio.muted = true;
  document.body.append(audio);
  voice.ontrack = ({ track }) => {
    audio.srcObject = new MediaStream([track]);
    audio.play().catch(() => {});
    const source = context.createMediaStreamSource(new MediaStream([track]));
    const silent = context.createGain();
    silent.gain.value = 0;
    source.connect(analyser).connect(silent).connect(context.destination);
  };
  async function offer(pc, kind, track, codec) {
    const rx = pc.addTransceiver(kind, { direction: 'recvonly' });
    const allowed = RTCRtpReceiver.getCapabilities(kind).codecs.filter(
      (c) => c.mimeType.toLowerCase() === kind + '/' + codec,
    );
    if (!allowed.length) throw new Error('fixture lacks browser decoder for ' + codec);
    rx.setCodecPreferences(allowed);
    await pc.setLocalDescription(await pc.createOffer());
    const gatheredBy = performance.now() + 4_000;
    while (pc.iceGatheringState !== 'complete' && performance.now() < gatheredBy) {
      await new Promise((r) => setTimeout(r, 25));
    }
    return rpc('rtc', {
      channel,
      sdp: pc.localDescription.sdp,
      tracks: [{ mid: rx.mid, track, kind, direction: 'watch', codec }],
    });
  }
  async function audioAfter(minimum) {
    const end = performance.now() + 8_000;
    let last;
    while (performance.now() < end) {
      analyser.getFloatTimeDomainData(waveform);
      const rms = Math.sqrt(
        waveform.reduce((sum, sample) => sum + sample * sample, 0) / waveform.length,
      );
      for (const stats of (await voice.getStats()).values()) {
        if (stats.type === 'inbound-rtp' && stats.kind === 'audio') {
          last = {
            packets: stats.packetsReceived,
            samples: stats.totalSamplesReceived,
            energy: stats.totalAudioEnergy,
            rms,
          };
        }
        if (
          stats.type === 'inbound-rtp' &&
          stats.kind === 'audio' &&
          stats.totalSamplesReceived >= minimum &&
          (rms >= 0.01 || stats.totalAudioEnergy > 0)
        ) {
          return {
            ssrc: stats.ssrc,
            samples: stats.totalSamplesReceived,
            energy: stats.totalAudioEnergy,
            rms,
          };
        }
      }
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(
      'fallback voice timed out, peer=' +
        voice.connectionState +
        ', ice=' +
        voice.iceConnectionState +
        ', decoded=' +
        JSON.stringify(last),
    );
  }
  const tracks = async () => {
    const reply = await rpc('presence', { channel });
    if (!reply.ok) throw new Error(reply.error);
    return reply.result.tracks
      .map(({ track, member_id, codec, rendition_of }) => ({
        track,
        member_id,
        codec,
        rendition_of,
      }))
      .sort((a, b) => a.track - b.track);
  };
  try {
    await context.resume();
    const joined = await offer(voice, 'audio', 1, 'opus');
    if (!joined.ok) throw new Error(joined.error);
    await voice.setRemoteDescription({ type: 'answer', sdp: joined.result.sdp });
    const before = await audioAfter(4_800);
    const original = await tracks();
    const rejected = await offer(attempt, 'video', 11, 'av1');
    const rendition = await rpc('rendition', {
      channel,
      source: 11,
      height: 180,
      fps: 15,
      kbps: 600,
    });
    const id = crypto.randomUUID();
    const send = await rpc('history', {
      op: 'send_message',
      channel_id: 1,
      client_message_id: id,
      body: 'Synthetic codec fallback check',
    });
    const receipt = await rpc('history', {
      op: 'get_receipt',
      channel_id: 1,
      client_message_id: id,
    });
    // Count only samples received after both failures and verify the same SSRC.
    const failedAt = await audioAfter(before.samples);
    const after = await audioAfter(failedAt.samples + 4_800);
    const remaining = await tracks();
    return {
      requested: 'av1',
      original: original.find((t) => t.track === 11)?.codec,
      reason: rejected.error,
      rendition: rendition.error,
      tracksUnchanged: JSON.stringify(remaining) === JSON.stringify(original),
      voiceSamplesAfter: after.samples - failedAt.samples,
      voiceContinued:
        before.ssrc === after.ssrc && (after.rms >= 0.01 || after.energy > failedAt.energy),
      voiceRmsAfter: after.rms,
      chatDelivered: send.ok && receipt.result?.status === 'delivered',
    };
  } finally {
    attempt.close();
    voice.close();
    audio.srcObject = null;
    audio.remove();
    await context.close();
  }
}
