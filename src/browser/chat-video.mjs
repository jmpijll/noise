// The file type can be absent on Windows and for older downloads. Only use
// extensions when there is no more specific MIME type to contradict them.
const formats = new Map([
  ['mp4', 'video/mp4'], ['m4v', 'video/mp4'], ['webm', 'video/webm'],
  ['mov', 'video/quicktime'], ['mkv', 'video/x-matroska'], ['ogv', 'video/ogg'],
]);
export function videoType(file) {
  const type = (file.content_type || file.type || '').split(';')[0].trim().toLowerCase();
  if (type === 'video/x-m4v') return 'video/mp4';
  if (type && type !== 'application/octet-stream') return [...formats.values()].includes(type) ? type : null;
  const ext = /\.([a-z0-9]+)$/i.exec(file.filename ?? file.name);
  return ext && formats.get(ext[1].toLowerCase()) || null;
}

export function canCompress(file, limit) {
  const type = videoType(file);
  return !!type && type !== 'video/ogg' && (file.size >= 16 * 1024 ** 2 || file.size > limit)
    && file.size <= 512 * 1024 ** 2 && !!globalThis.VideoEncoder && !!globalThis.VideoDecoder;
}

// Keep native dimensions and timestamps. Budget extra bits for fast action,
// and skip efficient sources instead of targeting the server's size limit.
export function clipBitrate(width, height, fps, codec) {
  if (!(width > 0 && height > 0 && width * height <= 4096 * 2160 && fps > 0 && fps <= 120)) return null;
  const motion = Math.max(1, Math.sqrt(fps / 30));
  return Math.round(Math.max(2e6, width * height * motion * (codec === 'avc' ? 5 : 3.5)));
}

// On demand only. The conversion never opens an audio device or sends media
// anywhere. A failed/cancelled conversion leaves the draft's original intact.
export async function compressClip(file, limit, signal, progress) {
  const m = await import('./vendor/mediabunny.min.mjs');
  signal.throwIfAborted();
  const input = new m.Input({ formats: [m.MP4, m.QTFF, m.WEBM, m.MATROSKA], source: new m.BlobSource(file) });
  let conversion;
  const stop = () => {
    if (conversion?.state === 'executing') void conversion.cancel().catch(() => {});
    input.dispose();
  };
  signal.addEventListener('abort', stop, { once: true });
  const skip = reason => ({ reason });
  try {
    const tracks = await input.getTracks();
    const video = await input.getPrimaryVideoTrack();
    const audio = await input.getPrimaryAudioTrack();
    if (!video || tracks.length !== (audio ? 2 : 1) || await video.hasHighDynamicRange()
        || await video.canBeTransparent() || (audio && await audio.getNumberOfChannels() > 2))
      return skip('Keep original for this format');
    const width = await video.getDisplayWidth(), height = await video.getDisplayHeight();
    const { averagePacketRate: fps, averageBitrate } = await video.computePacketStats(180);
    const duration = await input.computeDuration();
    const target = new m.BufferTarget();
    const sizeCap = Math.min(file.size * 0.9, limit, 128 * 1024 ** 2);
    const sourceCodec = await video.getCodec();
    const sound = await audio?.getCodec();
    const mp4 = (!audio || sound === 'aac' || await m.canEncodeAudio('aac')) &&
      await m.canEncodeVideo('avc', { width, height, frameRate: fps });
    const codec = mp4 ? 'avc' : 'vp9';
    const bitrate = clipBitrate(width, height, fps, codec);
    if (!bitrate || !(duration > 0 && Number.isFinite(duration))) return skip('Unsupported video');
    const efficient = ['av1', 'hevc', 'vp9'].includes(sourceCodec) && mp4;
    if (averageBitrate < bitrate * (efficient ? 1.8 : 1.2) || file.size * 8 / duration < bitrate * 1.15)
      return skip('Already efficient');
    const output = new m.Output({ target, format: mp4 ? new m.Mp4OutputFormat() : new m.WebMOutputFormat() });
    const audioCodec = mp4 ? 'aac' : 'opus';
    conversion = await m.Conversion.init({
      input, output, video: { codec, bitrate, forceTranscode: true, keyFrameInterval: 2 },
      audio: sound === audioCodec ? { codec: audioCodec } : { codec: audioCodec, bitrate: 192000 },
      tags: {}, showWarnings: false,
    });
    if (!conversion.isValid || conversion.discardedTracks.length || conversion.utilizedTracks.length !== tracks.length)
      return skip('Unsupported video or audio');
    signal.throwIfAborted();
    let tooLarge = false;
    target.on('write', ({ end }) => {
      if (end > sizeCap && !tooLarge) {
        tooLarge = true;
        void conversion.cancel().catch(() => {});
      }
    });
    conversion.onProgress = fraction => progress(Math.min(99, Math.floor(fraction * 100)));
    try { await conversion.execute(); }
    catch (error) { if (!tooLarge) throw error; }
    signal.throwIfAborted();
    if (tooLarge || !target.buffer?.byteLength || target.buffer.byteLength > sizeCap)
      return skip(file.size > limit ? 'Still too large' : 'Too little space saved');
    const ext = mp4 ? 'mp4' : 'webm';
    const name = file.name.replace(/\.[^.]*$/, '') + '.' + ext;
    const result = new File([target.buffer], name, { type: 'video/' + ext });
    const check = new m.Input({ formats: [m.MP4, m.WEBM], source: new m.BlobSource(result) });
    try {
      const encoded = await check.getPrimaryVideoTrack();
      const encodedAudio = await check.getPrimaryAudioTrack();
      if (!encoded || await encoded.getDisplayWidth() !== width || await encoded.getDisplayHeight() !== height ||
          !(await encoded.canDecode()) || Math.abs(await check.computeDuration() - duration) > 0.25 ||
          (audio && (!encodedAudio || !(await encodedAudio.canDecode()))))
        return skip('Couldn’t verify compressed clip');
    } finally { check.dispose(); }
    return { file: result };
  } finally {
    signal.removeEventListener('abort', stop);
    input.dispose();
  }
}
