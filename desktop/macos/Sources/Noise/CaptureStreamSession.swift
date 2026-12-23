import CoreAudio
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// The window server's own lock state. Reading it needs no main run loop, so a
/// busy interface cannot delay the check.
enum CaptureLock {
    static func isLocked() -> Bool {
        CapturePolicy.isLocked(session: CGSessionCopyCurrentDictionary() as? [String: Any])
    }
}

/// One `SCStream`. Picture and sound use separate streams, so losing or
/// changing sound never interrupts the picture.
final class CaptureStreamSession: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    struct Handlers {
        var picture: @Sendable (CVPixelBuffer, CMTime) -> Void = { _, _ in }
        var sound: @Sendable (Data, Int, Int64) -> Void = { _, _, _ in }
        var unsupportedSound: @Sendable () -> Void = {}
        /// A sample arrived while the Mac was locked.
        var locked: @Sendable () -> Void = {}
        var presenterOverlay: @Sendable () -> Void = {}
        var presenterOverlayStopped: @Sendable () -> Void = {}
        var stopped: @Sendable (NSError) -> Void = { _ in }
    }

    private let type: SCStreamOutputType
    private let queue: DispatchQueue
    private let handlers: Handlers
    private var stream: SCStream!
    private let lock = NSLock()
    private var isStopped = false
    private var storedError: NSError?
    private var overlayActive = false

    init(
        filter: SCContentFilter, configuration: SCStreamConfiguration,
        type: SCStreamOutputType, queue: DispatchQueue, handlers: Handlers
    ) {
        self.type = type
        self.queue = queue
        self.handlers = handlers
        super.init()
        stream = SCStream(filter: filter, configuration: configuration, delegate: self)
    }

    /// Set when macOS stopped the stream, including before `start` returned.
    var stopError: NSError? {
        lock.lock()
        defer { lock.unlock() }
        return storedError
    }

    var isOverlayActive: Bool {
        lock.lock()
        defer { lock.unlock() }
        return overlayActive
    }

    func start() async throws {
        try stream.addStreamOutput(self, type: type, sampleHandlerQueue: queue)
        try await stream.startCapture()
        // `stop` during startup has nothing to stop yet, so finish it here.
        if wasStopped() {
            if let stopError { throw stopError }
            try? await stream.stopCapture()
            throw CaptureFailure.superseded
        }
    }

    func stop() {
        lock.lock()
        let first = !isStopped
        isStopped = true
        lock.unlock()
        guard first else { return }
        Task { try? await stream.stopCapture() }
    }

    func update(_ configuration: SCStreamConfiguration) async throws {
        try await stream.updateConfiguration(configuration)
    }

    private func wasStopped() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return isStopped
    }

    // MARK: Samples

    func stream(
        _ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard type == self.type, sampleBuffer.isValid, !wasStopped() else { return }
        if CaptureLock.isLocked() {
            handlers.locked()
            return
        }
        if type == .screen {
            receivePicture(sampleBuffer)
        } else {
            receiveSound(sampleBuffer)
        }
    }

    private func receivePicture(_ sample: CMSampleBuffer) {
        guard
            let attachments = CMSampleBufferGetSampleAttachmentsArray(
                sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
            let status = (attachments.first?[.status] as? NSNumber)?.intValue,
            SCFrameStatus(rawValue: status) == .complete,
            let pixelBuffer = CMSampleBufferGetImageBuffer(sample)
        else { return }
        handlers.picture(pixelBuffer, CMSampleBufferGetPresentationTimeStamp(sample))
    }

    private func receiveSound(_ sample: CMSampleBuffer) {
        guard let format = CMSampleBufferGetFormatDescription(sample),
            let description = CMAudioFormatDescriptionGetStreamBasicDescription(format)?.pointee,
            description.mFormatID == kAudioFormatLinearPCM,
            description.mFormatFlags & kAudioFormatFlagIsFloat != 0,
            description.mBitsPerChannel == 32,
            description.mSampleRate == Double(CaptureAudioPacket.sampleRate),
            (1...2).contains(description.mChannelsPerFrame)
        else {
            handlers.unsupportedSound()
            return
        }
        let frames = CMSampleBufferGetNumSamples(sample)
        guard frames > 0 else { return }
        let channels = Int(description.mChannelsPerFrame)
        let planar = description.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
        let data = try? sample.withAudioBufferList { list, _ -> Data? in
            guard let first = list.first, let base = first.mData else { return nil }
            let samples = UnsafeBufferPointer(
                start: base.assumingMemoryBound(to: Float.self),
                count: Int(first.mDataByteSize) / MemoryLayout<Float>.size)
            if !planar && channels == 2 {
                guard samples.count >= frames * 2 else { return nil }
                return Data(buffer: UnsafeBufferPointer(rebasing: samples[0..<(frames * 2)]))
            }
            guard channels == 2 else {
                return CapturePCM.interleave(left: samples, right: samples, frames: frames)
            }
            guard list.count >= 2, let rightBase = list[1].mData else { return nil }
            let right = UnsafeBufferPointer(
                start: rightBase.assumingMemoryBound(to: Float.self),
                count: Int(list[1].mDataByteSize) / MemoryLayout<Float>.size)
            return CapturePCM.interleave(left: samples, right: right, frames: frames)
        }
        guard let data else { return }
        let time = CMSampleBufferGetPresentationTimeStamp(sample)
        handlers.sound(data, frames, CaptureVideoPipeline.microseconds(time))
    }

    // MARK: Stream state

    func stream(_ stream: SCStream, didStopWithError error: any Error) {
        lock.lock()
        let expected = isStopped
        isStopped = true
        if !expected { storedError = error as NSError }
        lock.unlock()
        if !expected { handlers.stopped(error as NSError) }
    }

    func outputVideoEffectDidStart(for stream: SCStream) {
        setOverlayActive(true)
        handlers.presenterOverlay()
    }

    func outputVideoEffectDidStop(for stream: SCStream) {
        setOverlayActive(false)
        handlers.presenterOverlayStopped()
    }

    private func setOverlayActive(_ active: Bool) {
        lock.lock()
        defer { lock.unlock() }
        overlayActive = active
    }

    // MARK: Configuration

    static func videoConfiguration(
        width: Int, height: Int, settings: CaptureSettings
    ) -> SCStreamConfiguration {
        let configuration = SCStreamConfiguration()
        configuration.width = width
        configuration.height = height
        configuration.minimumFrameInterval = CMTime(
            value: 1,
            timescale: CMTimeScale(CapturePolicy.framesPerSecond(settings.framesPerSecond)))
        configuration.queueDepth = 8
        configuration.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        configuration.colorSpaceName = CGColorSpace.sRGB
        configuration.colorMatrix = kCVImageBufferYCbCrMatrix_ITU_R_709_2
        configuration.scalesToFit = true
        configuration.preservesAspectRatio = true
        configuration.showsCursor = settings.showsCursor
        configuration.ignoreShadowsSingleWindow = true
        configuration.capturesAudio = false
        return configuration
    }

    static func audioConfiguration() -> SCStreamConfiguration {
        let configuration = SCStreamConfiguration()
        // A stream always has a picture size. No picture output is attached.
        configuration.width = 2
        configuration.height = 2
        configuration.minimumFrameInterval = CMTime(value: 1, timescale: 1)
        configuration.showsCursor = false
        configuration.capturesAudio = true
        configuration.excludesCurrentProcessAudio = true
        configuration.sampleRate = CaptureAudioPacket.sampleRate
        configuration.channelCount = CaptureAudioPacket.channelCount
        return configuration
    }
}
