import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// Encodes one generation of pictures. Encoder state belongs to `queue`, which
/// also receives ScreenCaptureKit's video samples. Nothing waits on that queue.
final class CaptureVideoPipeline: @unchecked Sendable {
    typealias Sink = @Sendable (CaptureVideoPacket) -> Void

    let queue = DispatchQueue(label: "noise.capture.video", qos: .userInteractive)
    let generation: UInt64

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
    private var hardwareFailures = 0
    private var hardwareRetryAt: TimeInterval = 0
    private var consecutiveFailures = 0

    private let sharedLock = NSLock()
    private var sharedStats = CaptureStats()
    private var sharedEncoderID: UInt64 = 0

    init(
        generation: UInt64, settings: CaptureSettings, gate: CaptureGate, sink: @escaping Sink,
        onEncoder: @escaping @Sendable (CaptureEncoderInfo) -> Void,
        onFailure: @escaping @Sendable (String) -> Void
    ) {
        self.generation = generation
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
        queue.async { [self] in
            isInvalid = true
            isActive = false
            retained = nil
            closeEncoder()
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
            if let fps { framesPerSecond = CapturePolicy.framesPerSecond(fps) }
            if let encoder { applyRate(encoder.session, lowLatency: encoder.info.isLowLatency) }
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
            onFailure("No H.264 encoder is available")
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
            unit = Self.accessUnit(sample)
            if unit == nil {
                queue.async { [weak self] in self?.encoderFailed(encoderID) }
                return
            }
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
        closeEncoder()
        guard consecutiveFailures < 4 else {
            isActive = false
            onFailure("The H.264 encoder stopped")
            return
        }
        encodeRetained()
    }

    // MARK: Encoder

    private func readyEncoder(width: Int, height: Int) -> Encoder? {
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

    private func makeHardware(width: Int, height: Int) -> Encoder? {
        makeEncoder(width: width, height: height, hardware: true, lowLatency: true)
            ?? makeEncoder(width: width, height: height, hardware: true, lowLatency: false)
    }

    private func makeEncoder(width: Int, height: Int, hardware: Bool, lowLatency: Bool) -> Encoder? {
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
            codecType: kCMVideoCodecType_H264,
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
        let profiles = [
            kVTProfileLevel_H264_ConstrainedHigh_AutoLevel,
            kVTProfileLevel_H264_High_AutoLevel,
            kVTProfileLevel_H264_Main_AutoLevel
        ]
        _ = profiles.contains { set(kVTCompressionPropertyKey_ProfileLevel, $0) }
        // Independent pictures are sent on request.
        _ = set(kVTCompressionPropertyKey_MaxKeyFrameInterval, NSNumber(value: Int32.max))
        _ = set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)
        _ = set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)
        _ = set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        if !lowLatency {
            _ = set(kVTCompressionPropertyKey_MaxFrameDelayCount, NSNumber(value: 0))
            _ = set(
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kCFBooleanTrue)
        }
        applyRate(session, lowLatency: lowLatency)
        guard VTCompressionSessionPrepareToEncodeFrames(session) == noErr else {
            VTCompressionSessionInvalidate(session)
            return nil
        }
        nextEncoderID += 1
        return Encoder(
            id: nextEncoderID, session: session,
            info: CaptureEncoderInfo(
                isHardware: Self.usesHardware(session) ?? hardware, isLowLatency: lowLatency,
                width: width, height: height))
    }

    private func applyRate(_ session: VTCompressionSession, lowLatency: Bool) {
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

    private static func accessUnit(_ sample: CMSampleBuffer) -> (data: Data, isKeyframe: Bool)? {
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

        var setCount = 0
        var lengthSize: Int32 = 0
        guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, parameterSetIndex: 0, parameterSetPointerOut: nil,
            parameterSetSizeOut: nil, parameterSetCountOut: &setCount,
            nalUnitHeaderLengthOut: &lengthSize) == noErr else { return nil }
        var sets: [Data] = []
        if !notSync {
            for index in 0..<setCount {
                var pointer: UnsafePointer<UInt8>?
                var size = 0
                guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    format, parameterSetIndex: index, parameterSetPointerOut: &pointer,
                    parameterSetSizeOut: &size, parameterSetCountOut: nil,
                    nalUnitHeaderLengthOut: nil) == noErr, let pointer else { return nil }
                sets.append(Data(bytes: pointer, count: size))
            }
            guard sets.count >= 2 else { return nil }
        }
        guard let data = CaptureAnnexB.accessUnit(
            lengthPrefixed: bytes, lengthSize: Int(lengthSize), parameterSets: sets)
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
