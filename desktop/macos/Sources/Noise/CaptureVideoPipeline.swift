import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// Encodes one generation of pictures. VideoToolbox can block on a busy
/// encoder, so ScreenCaptureKit delivers on a separate queue with one slot
/// for the latest picture. Encoder state belongs to `queue`.
final class CaptureVideoPipeline: @unchecked Sendable {
    typealias Sink = @Sendable (CaptureVideoPacket) -> Void

    let queue = DispatchQueue(label: "noise.capture.video", qos: .userInteractive)
    let sampleQueue = DispatchQueue(label: "noise.capture.input", qos: .userInteractive)
    let generation: UInt64
    /// Fixed for the pipeline's life. Changing codec takes a new pipeline.
    let codec: CaptureVideoCodec

    private struct Encoder {
        let id: UInt64
        let session: VTCompressionSession
        let info: CaptureEncoderInfo
    }

    private let gate: CaptureGate
    private let sink: Sink
    private let onEncoder: @Sendable (CaptureEncoderInfo) -> Void
    private let onFailure: @Sendable (String) -> Void

    private var framesPerSecond: Int
    // Read only from queue, including when checking a newly installed pipeline.
    private(set) var bitrateKbps: Int
    private var isActive = false
    private var isInvalid = false
    /// The newest picture, so a still source can answer a key frame request.
    private var retained: CVPixelBuffer?
    private var encoder: Encoder?
    private var nextEncoderID: UInt64 = 0
    private var needsKeyframe = true
    private var needsRetry = false
    private var pending = 0
    private var lastTimestamp: Int64?
    /// One-shot preference from preflight or a failed live session.
    private var nextMode: HardwareEncoderMode?
    private var waitingForFirstHEVCFrame = false
    private var hardwareFailures = 0
    private var hardwareRetryAt: TimeInterval = 0
    private var consecutiveFailures = 0

    private let sharedLock = NSLock()
    private var latest: (CVPixelBuffer, CMTime)?
    private var closed = false
    private var sharedStats = CaptureStats()
    private var sharedEncoderID: UInt64 = 0

    init(
        generation: UInt64, settings: CaptureSettings, gate: CaptureGate, sink: @escaping Sink,
        onEncoder: @escaping @Sendable (CaptureEncoderInfo) -> Void,
        onFailure: @escaping @Sendable (String) -> Void
    ) {
        self.generation = generation
        codec = settings.codec
        nextMode = settings.hevcProbe
        self.gate = gate
        self.sink = sink
        self.onEncoder = onEncoder
        self.onFailure = onFailure
        framesPerSecond = CapturePolicy.framesPerSecond(settings.framesPerSecond)
        bitrateKbps = CapturePolicy.bitrateKbps(settings.bitrateKbps)
    }

    var stats: CaptureStats {
        sharedLock.lock()
        defer { sharedLock.unlock() }
        return sharedStats
    }

    // MARK: Any thread

    /// Call after the gate opens. The first picture may have arrived earlier.
    func activate() {
        queue.async { [self] in
            isActive = true
            needsKeyframe = true
            encodeRetained()
        }
    }

    /// Drop the picture and the encoder. The pipeline cannot be used again.
    func invalidate() {
        sharedLock.withLock {
            closed = true
            latest = nil
        }
        queue.async { [self] in
            isInvalid = true
            isActive = false
            retained = nil
            closeEncoder()
        }
    }

    /// Never queue stale pictures behind an encode. The owner of a nonempty
    /// slot has already scheduled a drain, even if a newer frame replaces it.
    func offer(_ image: CVPixelBuffer, at time: CMTime) {
        let schedule = sharedLock.withLock {
            guard !closed else { return false }
            let replacing = latest != nil
            if replacing {
                sharedStats.capturedFrames += 1
                sharedStats.droppedFrames += 1
            }
            latest = (image, time)
            return !replacing
        }
        guard schedule else { return }
        queue.async { [self] in
            let picture = sharedLock.withLock {
                defer { latest = nil }
                return latest
            }
            if let (image, time) = picture { submit(image, at: time) }
        }
    }

    func previewFrame() async -> CGImage? {
        await withCheckedContinuation { reply in
            queue.async { [self] in
                guard isActive, !isInvalid, let retained, gate.deliverVideo(generation, {}) else {
                    reply.resume(returning: nil)
                    return
                }
                DispatchQueue.global(qos: .utility).async { [self] in
                    let image = SharePreview.render(retained)
                    reply.resume(returning: gate.deliverVideo(generation, {}) ? image : nil)
                }
            }
        }
    }

    func requestKeyframe() {
        queue.async { [self] in
            needsKeyframe = true
            encodeRetained()
        }
    }

    func setRate(kbps: Int? = nil, framesPerSecond fps: Int? = nil) {
        queue.async { [self] in
            if let kbps { bitrateKbps = CapturePolicy.bitrateKbps(kbps) }
            if let fps {
                let previous = framesPerSecond
                framesPerSecond = CapturePolicy.framesPerSecond(fps)
                if codec == .h265, let info = encoder?.info,
                   Self.useRealtimeHEVC(width: info.width, height: info.height, fps: previous) !=
                   Self.useRealtimeHEVC(width: info.width, height: info.height, fps: framesPerSecond) {
                    closeEncoder()
                }
            }
            if let encoder {
                Self.applyRate(
                    encoder.session, lowLatency: encoder.info.isLowLatency,
                    bitrateKbps: bitrateKbps, framesPerSecond: framesPerSecond)
            }
        }
    }

    // MARK: On `queue`

    func submit(_ pixelBuffer: CVPixelBuffer, at time: CMTime) {
        dispatchPrecondition(condition: .onQueue(queue))
        guard !isInvalid else { return }
        count { $0.capturedFrames += 1 }
        retained = pixelBuffer
        guard isActive else { return }
        encode(pixelBuffer, at: Self.microseconds(time))
    }

    private func encodeRetained() {
        guard isActive, !isInvalid, let retained else { return }
        encode(retained, at: Self.microseconds(CMClockGetTime(CMClockGetHostTimeClock())))
    }

    private func encode(_ pixelBuffer: CVPixelBuffer, at candidate: Int64) {
        // Skip ahead when the encoder is behind, then send the newest picture:
        // a source that stops moving must not stay on an older one.
        guard pending < 3 else {
            needsRetry = true
            count { $0.droppedFrames += 1 }
            return
        }
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        guard let encoder = readyEncoder(width: width, height: height) else {
            onFailure("No \(codec.displayName) encoder is available")
            isActive = false
            return
        }

        let timestamp = CapturePolicy.nextTimestamp(candidate, after: lastTimestamp)
        lastTimestamp = timestamp
        let forced = needsKeyframe
        needsKeyframe = false
        needsRetry = false
        let properties = forced
            ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
        pending += 1
        let encoderID = encoder.id
        let status = VTCompressionSessionEncodeFrame(
            encoder.session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: CMTime(value: timestamp, timescale: 1_000_000),
            duration: .invalid,
            frameProperties: properties,
            infoFlagsOut: nil
        ) { [weak self] status, _, sample in
            self?.didEncode(
                status, sample, encoderID: encoderID, forced: forced,
                width: width, height: height, timestamp: timestamp)
        }
        if status != noErr {
            // VideoToolbox does not call the handler for a rejected frame.
            encoderFailed(encoderID)
        }
    }

    /// VideoToolbox thread.
    private func didEncode(
        _ status: OSStatus, _ sample: CMSampleBuffer?, encoderID: UInt64, forced: Bool,
        width: Int, height: Int, timestamp: Int64
    ) {
        guard status == noErr else {
            queue.async { [weak self] in self?.encoderFailed(encoderID) }
            return
        }
        var unit: (data: Data, isKeyframe: Bool)?
        if let sample {
            unit = Self.accessUnit(sample, codec: codec)
            if unit == nil {
                queue.async { [weak self] in self?.encoderFailed(encoderID) }
                return
            }
        }
        // A missing forced IDR cannot start a decodable HEVC sequence.
        // Use the bounded retry path instead of retrying an empty encode forever.
        if codec == .h265, forced, unit?.isKeyframe != true {
            queue.async { [weak self] in self?.encoderFailed(encoderID) }
            return
        }
        if let unit {
            gate.deliverVideo(generation) {
                // A replaced encoder must not follow its successor's key frame.
                guard isCurrent(encoderID) else { return }
                sink(CaptureVideoPacket(
                    data: unit.data, isKeyframe: unit.isKeyframe, width: width, height: height,
                    timestampMicroseconds: timestamp, generation: generation))
            }
        }
        let encoded = unit != nil
        queue.async { [weak self] in
            self?.finished(encoderID, encoded: encoded, forced: forced)
        }
    }

    private func finished(_ encoderID: UInt64, encoded: Bool, forced: Bool) {
        guard encoder?.id == encoderID else { return }
        pending = max(pending - 1, 0)
        if encoded {
            waitingForFirstHEVCFrame = false
            consecutiveFailures = 0
            count { $0.encodedFrames += 1 }
            if needsRetry { encodeRetained() }
            return
        }
        // Low-latency rate control may skip a frame. Send the newest one shortly.
        count { $0.droppedFrames += 1 }
        if forced { needsKeyframe = true }
        needsRetry = true
        queue.asyncAfter(deadline: .now() + 0.03) { [weak self] in
            guard let self, self.needsRetry, self.pending == 0 else { return }
            self.encodeRetained()
        }
    }

    private func encoderFailed(_ encoderID: UInt64) {
        guard let failed = encoder, failed.id == encoderID else { return }
        count { $0.encoderFailures += 1 }
        consecutiveFailures += 1
        if failed.info.isHardware { noteHardwareFailure() }
        if codec == .h265 {
            nextMode = HardwareEncoderMode(
                width: failed.info.width, height: failed.info.height, fps: framesPerSecond,
                lowLatency: !failed.info.isLowLatency)
        }
        closeEncoder()
        guard consecutiveFailures < 4 else {
            isActive = false
            onFailure("The \(codec.displayName) encoder stopped")
            return
        }
        encodeRetained()
    }

    // MARK: Encoder

    private func readyEncoder(width: Int, height: Int) -> Encoder? {
        if codec == .h265 {
            // No software to wait in, so no retry delay either. `encoderFailed`
            // limits the attempts and the caller decides what comes next.
            if let encoder, encoder.info.width == width, encoder.info.height == height {
                return encoder
            }
            return makeHardware(width: width, height: height).map(use)
        }
        let now = ProcessInfo.processInfo.systemUptime
        if let encoder, encoder.info.width == width, encoder.info.height == height {
            guard !encoder.info.isHardware, now >= hardwareRetryAt else { return encoder }
            // Hardware may be free again. Keep software if it is not.
            guard let hardware = makeHardware(width: width, height: height) else {
                noteHardwareFailure()
                return encoder
            }
            return use(hardware)
        }
        if now >= hardwareRetryAt {
            if let hardware = makeHardware(width: width, height: height) { return use(hardware) }
            noteHardwareFailure()
        }
        guard let software = makeEncoder(
            width: width, height: height, hardware: false, lowLatency: false) else { return nil }
        return use(software)
    }

    private func use(_ next: Encoder) -> Encoder {
        let previous = encoder?.info
        closeEncoder()
        encoder = next
        setCurrent(next.id)
        if codec == .h265 {
            // A resized session may differ from the one probed at startup.
            // A driver buffering every submitted frame could otherwise fill
            // all three slots and never deliver even a failure callback.
            waitingForFirstHEVCFrame = true
            queue.asyncAfter(deadline: .now() + 1.5) { [weak self, id = next.id] in
                guard let self, self.waitingForFirstHEVCFrame else { return }
                self.encoderFailed(id) // Ignores a replaced or invalidated session.
            }
        }
        needsKeyframe = true
        if previous != next.info { onEncoder(next.info) }
        return next
    }

    private func closeEncoder() {
        setCurrent(0)
        if let encoder { VTCompressionSessionInvalidate(encoder.session) }
        encoder = nil
        pending = 0
        needsKeyframe = true
    }

    private func noteHardwareFailure() {
        hardwareFailures += 1
        hardwareRetryAt = ProcessInfo.processInfo.systemUptime
            + CapturePolicy.hardwareRetryDelay(failures: hardwareFailures)
    }

    // At 4K60 Apple's dedicated low-latency rate controller fell behind on
    // both M4s. Real-time Main with no reordering
    // sustained the cadence. Re-evaluate on size changes as well as FPS edits.
    static func useRealtimeHEVC(width: Int, height: Int, fps: Int) -> Bool {
        width * height * fps > 2560 * 1440 * 60
    }

    // A resize or quality edit can cross the pixel-rate threshold after
    // preflight. Try both hardware modes before giving up on the publication.
    static func lowLatencyOrder(
        _ codec: CaptureVideoCodec, width: Int, height: Int, fps: Int, preferred: HardwareEncoderMode? = nil
    ) -> [Bool] {
        guard codec == .h265 else { return [true, false] }
        if let preferred, preferred.width == width, preferred.height == height, preferred.fps == fps {
            return [preferred.lowLatency, !preferred.lowLatency]
        }
        let regularFirst = useRealtimeHEVC(width: width, height: height, fps: fps)
        return [!regularFirst, regularFirst]
    }

    private func makeHardware(width: Int, height: Int) -> Encoder? {
        let preferred = nextMode
        nextMode = nil
        for lowLatency in Self.lowLatencyOrder(
            codec, width: width, height: height, fps: framesPerSecond, preferred: preferred
        ) {
            if let encoder = makeEncoder(
                width: width, height: height, hardware: true, lowLatency: lowLatency
            ) { return encoder }
        }
        return nil
    }

    private func makeEncoder(width: Int, height: Int, hardware: Bool, lowLatency: Bool) -> Encoder? {
        guard let session = Self.makeSession(
            codec: codec, width: width, height: height, hardware: hardware, lowLatency: lowLatency,
            bitrateKbps: bitrateKbps, framesPerSecond: framesPerSecond) else { return nil }
        nextEncoderID += 1
        return Encoder(
            id: nextEncoderID, session: session,
            info: CaptureEncoderInfo(
                isHardware: Self.usesHardware(session) ?? hardware, isLowLatency: lowLatency,
                width: width, height: height, codec: codec))
    }

    private static func makeSession(
        codec: CaptureVideoCodec, width: Int, height: Int, hardware: Bool, lowLatency: Bool,
        bitrateKbps: Int, framesPerSecond: Int
    ) -> VTCompressionSession? {
        guard hardware || codec == .h264 else { return nil }
        var specification: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: hardware
        ]
        if hardware {
            specification[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder] = true
        }
        if lowLatency {
            specification[kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = true
        }
        var created: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault, width: Int32(width), height: Int32(height),
            codecType: codec == .h264 ? kCMVideoCodecType_H264 : kCMVideoCodecType_HEVC,
            encoderSpecification: specification as CFDictionary,
            imageBufferAttributes: nil, compressedDataAllocator: nil,
            outputCallback: nil, refcon: nil, compressionSessionOut: &created)
        guard status == noErr, let session = created else { return nil }

        func set(_ key: CFString, _ value: CFTypeRef) -> Bool {
            VTSessionSetProperty(session, key: key, value: value) == noErr
        }
        // No reordering is a promise to viewers, so it must hold.
        guard set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse) else {
            VTCompressionSessionInvalidate(session)
            return nil
        }
        _ = set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        switch codec {
        case .h264:
            let profiles = [
                kVTProfileLevel_H264_ConstrainedHigh_AutoLevel,
                kVTProfileLevel_H264_High_AutoLevel,
                kVTProfileLevel_H264_Main_AutoLevel
            ]
            _ = profiles.contains { set(kVTCompressionPropertyKey_ProfileLevel, $0) }
        case .h265:
            // Viewers are offered 8-bit Main, so no other profile will do.
            guard set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_HEVC_Main_AutoLevel)
            else {
                VTCompressionSessionInvalidate(session)
                return nil
            }
            // Key frames must be IDR. Checked again on every key frame.
            _ = set(kVTCompressionPropertyKey_AllowOpenGOP, kCFBooleanFalse)
        }
        // Independent pictures are sent on request.
        _ = set(kVTCompressionPropertyKey_MaxKeyFrameInterval, NSNumber(value: Int32.max))
        _ = set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)
        _ = set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)
        _ = set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        if !lowLatency {
            // M4's real-time HEVC encoder can emit each picture immediately
            // even though it rejects this hint. The preflight tests delivery.
            _ = set(kVTCompressionPropertyKey_MaxFrameDelayCount, NSNumber(value: 0))
            if codec == .h264 {
                _ = set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kCFBooleanTrue)
            }
        }
        applyRate(
            session, lowLatency: lowLatency, bitrateKbps: bitrateKbps,
            framesPerSecond: framesPerSecond)
        // The low-latency encoders may not report this property. Creation then
        // relies on the hardware requirement above; an explicit no is refused.
        guard VTCompressionSessionPrepareToEncodeFrames(session) == noErr,
            codec == .h264 || usesHardware(session) != false else {
            VTCompressionSessionInvalidate(session)
            return nil
        }
        return session
    }

    private static func applyRate(
        _ session: VTCompressionSession, lowLatency: Bool, bitrateKbps: Int, framesPerSecond: Int
    ) {
        VTSessionSetProperty(
            session, key: kVTCompressionPropertyKey_ExpectedFrameRate,
            value: NSNumber(value: framesPerSecond))
        VTSessionSetProperty(
            session, key: kVTCompressionPropertyKey_AverageBitRate,
            value: NSNumber(value: bitrateKbps * 1000))
        if !lowLatency {
            // At most 1.5 times the target in any second: bytes, seconds.
            let limits = [NSNumber(value: bitrateKbps * 1500 / 8), NSNumber(value: 1)]
            VTSessionSetProperty(
                session, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
        }
    }

    // MARK: Preflight

    /// Whether this Mac's hardware encodes `codec` at this size with no frame
    /// delay. Encodes a few blank pictures with the settings a share would use;
    /// `codec` takes precedence over `settings.codec`. It does not measure whether
    /// the encoder sustains the frame rate. Run off the main thread. Both
    /// modes share one timeout budget for their asynchronous callbacks.
    static func supportsHardware(
        _ codec: CaptureVideoCodec, width: Int, height: Int, settings: CaptureSettings
    ) -> Bool {
        hardwareMode(codec, width: width, height: height, settings: settings) != nil
    }

    static func hardwareMode(
        _ codec: CaptureVideoCodec, width: Int, height: Int, settings: CaptureSettings
    ) -> HardwareEncoderMode? {
        guard width > 0, height > 0, width <= Int(Int32.max), height <= Int(Int32.max),
            let picture = blankPicture(width: width, height: height) else { return nil }
        // The same order as `makeHardware`.
        let deadline = DispatchTime.now() + 1.5
        let fps = CapturePolicy.framesPerSecond(settings.framesPerSecond)
        let modes = lowLatencyOrder(codec, width: width, height: height, fps: fps)
        return modes.first { lowLatency in
            DispatchTime.now() < deadline && encodesWithoutDelay(
                codec, picture: picture, width: width, height: height, lowLatency: lowLatency,
                deadline: deadline,
                bitrateKbps: CapturePolicy.bitrateKbps(settings.bitrateKbps),
                framesPerSecond: fps)
        }.map { HardwareEncoderMode(width: width, height: height, fps: fps, lowLatency: $0) }
    }

    private final class PreflightResult: @unchecked Sendable {
        let done = DispatchSemaphore(value: 0)
        // Written before `done` is signalled, read after it.
        var isValid = false
    }

    private static func encodesWithoutDelay(
        _ codec: CaptureVideoCodec, picture: CVPixelBuffer, width: Int, height: Int,
        lowLatency: Bool, deadline: DispatchTime, bitrateKbps: Int, framesPerSecond: Int
    ) -> Bool {
        guard let session = makeSession(
            codec: codec, width: width, height: height, hardware: true, lowLatency: lowLatency,
            bitrateKbps: bitrateKbps, framesPerSecond: framesPerSecond) else { return false }
        defer { VTCompressionSessionInvalidate(session) }
        guard usesHardware(session) != false else { return false }
        for index in 0..<3 {
            let isFirst = index == 0
            let result = PreflightResult()
            let properties = isFirst
                ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
            let status = VTCompressionSessionEncodeFrame(
                session, imageBuffer: picture,
                presentationTimeStamp: CMTime(
                    value: Int64(index) * 1_000_000 / Int64(framesPerSecond) + 1,
                    timescale: 1_000_000),
                duration: .invalid, frameProperties: properties, infoFlagsOut: nil
            ) { status, _, sample in
                if status == noErr {
                    if let sample {
                        let unit = Self.accessUnit(sample, codec: codec)
                        result.isValid = unit != nil && (!isFirst || unit?.isKeyframe == true)
                    } else {
                        // Rate control may skip a later picture, not the first.
                        result.isValid = !isFirst
                    }
                }
                result.done.signal()
            }
            // Each picture must come out before the next goes in. The first
            // includes encoder start-up.
            guard status == noErr,
                result.done.wait(timeout: deadline) == .success,
                result.isValid else { return false }
        }
        return true
    }

    private static func blankPicture(width: Int, height: Int) -> CVPixelBuffer? {
        var created: CVPixelBuffer?
        let attributes = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
        guard CVPixelBufferCreate(
            kCFAllocatorDefault, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            attributes, &created) == kCVReturnSuccess, let picture = created,
            CVPixelBufferLockBaseAddress(picture, []) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(picture, []) }
        for plane in 0..<2 {
            guard let base = CVPixelBufferGetBaseAddressOfPlane(picture, plane) else { return nil }
            memset(
                base, plane == 0 ? 16 : 128,
                CVPixelBufferGetBytesPerRowOfPlane(picture, plane)
                    * CVPixelBufferGetHeightOfPlane(picture, plane))
        }
        return picture
    }

    private static func usesHardware(_ session: VTCompressionSession) -> Bool? {
        var value: CFTypeRef?
        let status = withUnsafeMutablePointer(to: &value) {
            VTSessionCopyProperty(
                session, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                allocator: kCFAllocatorDefault, valueOut: UnsafeMutableRawPointer($0))
        }
        return status == noErr ? (value as? NSNumber)?.boolValue : nil
    }

    // MARK: Samples

    private static func accessUnit(
        _ sample: CMSampleBuffer, codec: CaptureVideoCodec
    ) -> (data: Data, isKeyframe: Bool)? {
        guard let block = CMSampleBufferGetDataBuffer(sample),
            let format = CMSampleBufferGetFormatDescription(sample) else { return nil }
        var bytes = Data(count: CMBlockBufferGetDataLength(block))
        let length = bytes.count
        guard length > 0 else { return nil }
        let copied = bytes.withUnsafeMutableBytes {
            CMBlockBufferCopyDataBytes(
                block, atOffset: 0, dataLength: length, destination: $0.baseAddress!)
        }
        guard copied == noErr else { return nil }

        let attachments = CMSampleBufferGetSampleAttachmentsArray(
            sample, createIfNecessary: false) as? [[CFString: Any]]
        let notSync = attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false

        func parameterSet(
            _ index: Int, _ pointer: UnsafeMutablePointer<UnsafePointer<UInt8>?>?,
            _ size: UnsafeMutablePointer<Int>?, _ count: UnsafeMutablePointer<Int>?,
            _ lengthSize: UnsafeMutablePointer<Int32>?
        ) -> OSStatus {
            switch codec {
            case .h264:
                return CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    format, parameterSetIndex: index, parameterSetPointerOut: pointer,
                    parameterSetSizeOut: size, parameterSetCountOut: count,
                    nalUnitHeaderLengthOut: lengthSize)
            case .h265:
                return CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    format, parameterSetIndex: index, parameterSetPointerOut: pointer,
                    parameterSetSizeOut: size, parameterSetCountOut: count,
                    nalUnitHeaderLengthOut: lengthSize)
            }
        }
        var setCount = 0
        var lengthSize: Int32 = 0
        guard parameterSet(0, nil, nil, &setCount, &lengthSize) == noErr else { return nil }
        var sets: [Data] = []
        if !notSync {
            for index in 0..<setCount {
                var pointer: UnsafePointer<UInt8>?
                var size = 0
                guard parameterSet(index, &pointer, &size, nil, nil) == noErr, let pointer
                else { return nil }
                sets.append(Data(bytes: pointer, count: size))
            }
            switch codec {
            case .h264:
                guard sets.count >= 2 else { return nil }
            case .h265:
                guard let ordered = CaptureAnnexB.hevcParameterSets(sets) else { return nil }
                sets = ordered
            }
        }
        guard let data = CaptureAnnexB.accessUnit(
            lengthPrefixed: bytes, lengthSize: Int(lengthSize), parameterSets: sets, codec: codec)
        else { return nil }
        return (data, !notSync)
    }

    static func microseconds(_ time: CMTime) -> Int64 {
        CMTimeConvertScale(time, timescale: 1_000_000, method: .default).value
    }

    // MARK: Shared with other threads

    private func count(_ change: (inout CaptureStats) -> Void) {
        sharedLock.lock()
        defer { sharedLock.unlock() }
        change(&sharedStats)
    }

    private func setCurrent(_ id: UInt64) {
        sharedLock.lock()
        defer { sharedLock.unlock() }
        sharedEncoderID = id
    }

    private func isCurrent(_ id: UInt64) -> Bool {
        sharedLock.lock()
        defer { sharedLock.unlock() }
        return sharedEncoderID == id
    }
}
