import Foundation

enum PublisherError: LocalizedError, Equatable {
    case alreadyRunning
    case invalidConfig
    case helperMissing

    var errorDescription: String? {
        switch self {
        case .alreadyRunning: return "A share is already being published."
        case .invalidConfig: return "The share settings are not valid."
        case .helperMissing: return "The publishing helper is missing from Noise."
        }
    }
}

/// Bounded wire state for `noise-mac-publish`. No I/O and no locking: the
/// owning session serialises access. Controls are kept as wanted state, so
/// they cannot pile up behind a slow pipe.
struct PublisherQueue {
    enum Step {
        case write(head: Data, body: Data?)
        /// Last bytes for the helper. Close stdin after them.
        case finish(Data)
    }

    struct Format: Equatable {
        var width: Int
        var height: Int
        var fps: Int
    }

    private struct Frame {
        let data: Data
        let isKeyframe: Bool
        let width: Int
        let height: Int
        let rtpTime: UInt32
        let queuedAt: UInt64
    }

    static let maxConfigBytes = 8192
    static let maxFrameBytes = 2_097_144
    static let maxAudioPacketBytes = 384_000
    static let maxQueuedFrames = 8
    static let maxQueuedVideoBytes = 4 * 1024 * 1024
    /// 200 ms of 48 kHz stereo Float32.
    static let maxQueuedAudioBytes = 76_800
    static let maxDeltaAge: UInt64 = 150_000_000

    /// Reason for a wanted key frame. The session rate-limits and clears it.
    var keyframeNeeded: String?
    /// Problem to report once. The session clears it.
    var notice: String?

    private var config: Data?
    private let manual: Bool
    private let hasAudioTrack: Bool
    private var ready = false
    private var stopping = false
    private var closed = false

    private var paused: Bool
    private var sentPaused: Bool
    private var pausePending = false
    private var kbps: Int
    private var ratePending = false
    private var audioEnabled: Bool
    private var audioPending = false
    private var audioFailed = false
    private var fps: Int
    private var sentFormat: Format

    private var frames: [Frame] = []
    private var frameBytes = 0
    private var pcm: [Data] = []
    private var audioBytes = 0
    private var awaitingKeyframe = true
    private var switchingSource = false
    private var retireAudio = false
    // Per helper, distinct from the relay publication and capture stream IDs.
    private(set) var source: UInt64 = 0
    private(set) var capture: UInt64?
    private var unsupported = false

    init(config: [String: Any]) throws {
        func number(_ key: String) -> Int? { (config[key] as? NSNumber)?.intValue }
        func flag(_ key: String) -> Bool { (config[key] as? NSNumber)?.boolValue ?? false }

        guard JSONSerialization.isValidJSONObject(config),
              let width = number("width"), let height = number("height"),
              let fps = number("fps"),
              Self.supports(width: width, height: height), (1...120).contains(fps),
              var line = try? JSONSerialization.data(
                withJSONObject: config, options: [.withoutEscapingSlashes])
        else { throw PublisherError.invalidConfig }
        line.append(0x0A)
        guard line.count <= Self.maxConfigBytes else { throw PublisherError.invalidConfig }

        self.config = line
        self.fps = fps
        sentFormat = Format(width: width, height: height, fps: fps)
        kbps = number("requestedKbps") ?? 6000
        manual = flag("manual")
        paused = flag("paused")
        sentPaused = paused
        audioEnabled = flag("audioEnabled")
        hasAudioTrack = number("audioTrack") != nil
    }

    // MARK: Input

    mutating func markReady() {
        guard !closed, !ready else { return }
        ready = true
        if !paused { keyframeNeeded = "start" }
    }

    mutating func video(data: Data, isKeyframe: Bool, width: Int, height: Int,
                        timestampMicroseconds: Int64, now: UInt64) {
        guard accepting, !data.isEmpty else { return }
        guard data.count <= Self.maxFrameBytes else {
            dropVideo()
            notice = "A picture was too large to send."
            return
        }
        if isKeyframe {
            // Independent, so anything still queued before it is out of date.
            clearVideo()
            guard Self.supports(width: width, height: height) else {
                awaitingKeyframe = true
                keyframeNeeded = nil
                if !unsupported { notice = "Can’t share this picture size." }
                unsupported = true
                return
            }
            unsupported = false
            awaitingKeyframe = false
            keyframeNeeded = nil
        } else {
            guard !awaitingKeyframe else {
                if !unsupported { keyframeNeeded = keyframeNeeded ?? "queue_drop" }
                return
            }
            guard frames.count < Self.maxQueuedFrames,
                  frameBytes + data.count <= Self.maxQueuedVideoBytes
            else {
                dropVideo()
                return
            }
        }
        frames.append(Frame(data: data, isKeyframe: isKeyframe, width: width, height: height,
                            rtpTime: Self.rtpTime(timestampMicroseconds), queuedAt: now))
        frameBytes += data.count
    }

    mutating func audio(data: Data) {
        guard accepting, audioEnabled, !switchingSource, !data.isEmpty,
              data.count.isMultiple(of: 8), data.count <= Self.maxAudioPacketBytes
        else { return }
        pcm.append(data)
        audioBytes += data.count
        while audioBytes > Self.maxQueuedAudioBytes, pcm.count > 1 {
            audioBytes -= pcm.removeFirst().count
        }
    }

    /// Flush both queues and reset the helper's GOP and PCM buffers on the
    /// existing publication. Sound cannot overtake the new source's first IDR.
    mutating func switchSource() {
        pause()
        switchingSource = true
        // PAUSE clears partial PCM but an old worker can still own complete
        // packets. Retire it before RESUME and reuse the same reserved lane.
        if hasAudioTrack && (audioEnabled || audioPending) {
            retireAudio = true
            audioPending = audioEnabled
        }
        resume()
    }

    mutating func confirmedKeyframe(source: UInt64) {
        if canWrite(source) { switchingSource = false }
    }

    /// Check again after taking a packet out of the queue, before writing its header.
    func canWrite(_ selected: UInt64) -> Bool { accepting && source == selected }

    mutating func pause() {
        guard !paused, !stopping else { return }
        source += 1
        capture = nil
        paused = true
        if !sentPaused { pausePending = true }
        clearVideo()
        clearAudio()
        awaitingKeyframe = true
        keyframeNeeded = nil
    }

    /// The helper asks for the key frame once it has read RESUME.
    mutating func resume(capture: UInt64? = nil) {
        self.capture = capture
        paused = false
    }

    mutating func setAudio(_ enabled: Bool) {
        guard hasAudioTrack else { return }
        if enabled != audioEnabled || (enabled && audioFailed) { audioPending = true }
        audioEnabled = enabled
        audioFailed = false
        if !enabled { clearAudio() }
    }

    mutating func audioState(_ state: String) { audioFailed = state == "failed" }

    mutating func update(fps newFPS: Int, kbps newKbps: Int) {
        let rate = min(max(newKbps, 1), 1_000_000)
        if rate != kbps {
            kbps = rate
            ratePending = true
        }
        fps = min(max(newFPS, 1), 120)
        // The format goes out just ahead of the next key frame, so the
        // current picture keeps moving until then.
        if fps != sentFormat.fps, accepting, !unsupported {
            keyframeNeeded = keyframeNeeded ?? "format"
        }
    }

    mutating func stop() {
        guard !stopping else { return }
        source += 1
        stopping = true
        clearVideo()
        clearAudio()
        keyframeNeeded = nil
    }

    mutating func close() {
        stop()
        closed = true
        config = nil
    }

    // MARK: Output

    mutating func next(now: UInt64) -> Step? {
        guard !closed else { return nil }
        if stopping {
            let started = config == nil
            close()
            return .finish(started ? Self.packet(0x08) : Data())
        }
        if let line = config {
            config = nil
            return .write(head: line, body: nil)
        }
        if pausePending {
            pausePending = false
            sentPaused = true
            return .write(head: Self.packet(0x03), body: nil)
        }
        if retireAudio {
            retireAudio = false
            return .write(head: Self.packet(0x07, [0]), body: nil)
        }
        if sentPaused, !paused {
            sentPaused = false
            return .write(head: Self.packet(0x04), body: nil)
        }
        if ratePending {
            ratePending = false
            return .write(head: Self.packet(0x06, Self.be32(UInt32(kbps)) + [manual ? 1 : 0]),
                          body: nil)
        }
        if audioPending {
            audioPending = false
            return .write(head: Self.packet(0x07, [audioEnabled ? 1 : 0]), body: nil)
        }
        if !pcm.isEmpty {
            let data = pcm.removeFirst()
            audioBytes -= data.count
            return .write(head: mediaHeader(0x02, length: data.count), body: data)
        }
        return nextFrame(now: now)
    }

    private mutating func nextFrame(now: UInt64) -> Step? {
        guard let frame = frames.first else { return nil }
        if frame.isKeyframe {
            let format = Format(width: frame.width, height: frame.height, fps: fps)
            if format != sentFormat {
                sentFormat = format
                let payload = Self.be16(format.width) + Self.be16(format.height)
                    + Self.be16(format.fps)
                return .write(head: Self.packet(0x05, payload), body: nil)
            }
        } else if now > frame.queuedAt, now - frame.queuedAt > Self.maxDeltaAge {
            dropVideo()
            return nil
        }
        frames.removeFirst()
        frameBytes -= frame.data.count
        var head = mediaHeader(0x01, length: 5 + frame.data.count)
        head.append(frame.isKeyframe ? 1 : 0)
        head.append(contentsOf: Self.be32(frame.rtpTime))
        return .write(head: head, body: frame.data)
    }

    // MARK: Helpers

    private var accepting: Bool { ready && !paused && !stopping && !closed }

    private mutating func dropVideo() {
        clearVideo()
        awaitingKeyframe = true
        keyframeNeeded = "queue_drop"
    }

    private mutating func clearVideo() {
        frames.removeAll(keepingCapacity: true)
        frameBytes = 0
    }

    private mutating func clearAudio() {
        pcm.removeAll(keepingCapacity: true)
        audioBytes = 0
    }

    static func supports(width: Int, height: Int) -> Bool {
        (2...3840).contains(width) && (2...2160).contains(height)
    }

    /// 90 kHz clock, wrapping at 32 bits. Split to avoid overflow.
    static func rtpTime(_ microseconds: Int64) -> UInt32 {
        UInt32(truncatingIfNeeded: microseconds / 100 * 9 + microseconds % 100 * 9 / 100)
    }

    private func mediaHeader(_ type: UInt8, length: Int) -> Data {
        var head = Self.header(type, length: length + 8)
        withUnsafeBytes(of: source.bigEndian) { head.append(contentsOf: $0) }
        return head
    }

    private static func packet(_ type: UInt8, _ payload: [UInt8] = []) -> Data {
        var data = header(type, length: payload.count)
        data.append(contentsOf: payload)
        return data
    }

    private static func header(_ type: UInt8, length: Int) -> Data {
        Data([type] + be32(UInt32(length)))
    }

    private static func be16(_ value: Int) -> [UInt8] {
        [UInt8(truncatingIfNeeded: value >> 8), UInt8(truncatingIfNeeded: value)]
    }

    private static func be32(_ value: UInt32) -> [UInt8] {
        [24, 16, 8, 0].map { UInt8(truncatingIfNeeded: value >> $0) }
    }
}

/// Splits stdout into lines. An overlong line is skipped, not buffered.
struct PublisherLines {
    static let maxLineBytes = 64 * 1024
    private var pending = Data()
    private var skipping = false

    mutating func append(_ chunk: Data) -> [Data] {
        var lines: [Data] = []
        var rest = chunk[...]
        while let newline = rest.firstIndex(of: 0x0A) {
            add(rest[..<newline])
            if !skipping, !pending.isEmpty { lines.append(pending) }
            pending = Data()
            skipping = false
            rest = rest[(newline + 1)...]
        }
        add(rest)
        return lines
    }

    private mutating func add(_ part: Data) {
        guard !skipping else { return }
        guard pending.count + part.count <= Self.maxLineBytes else {
            pending = Data()
            skipping = true
            return
        }
        pending.append(part)
    }
}
