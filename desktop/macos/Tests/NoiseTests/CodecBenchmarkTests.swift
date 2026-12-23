import CoreGraphics
import CoreMedia
import CoreText
import CoreVideo
import Darwin
import Foundation
import VideoToolbox
import XCTest

@testable import Noise

// NOISE_CODEC_BENCH=1 swift test -c release --filter CodecBenchmarkTests
// This exercises the capture encoder and packetizer. No display, transport or player is involved.
final class CodecBenchmarkTests: XCTestCase {
    private let fps = 60
    private let warmup = 60
    private let measured = 360

    func testPacedCapture() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["NOISE_CODEC_BENCH"] == "1")
        // Use the same App Nap policy as HostCoordinator during a real share.
        let process = ProcessInfo.processInfo
        let activity = process.beginActivity(options: .userInitiatedAllowingIdleSystemSleep,
                                             reason: "Noise synthetic share benchmark")
        defer { process.endActivity(activity) }
        for (height, rate) in [(1080, 12_000), (1440, 15_000), (2160, 30_000)] {
            try autoreleasepool {
                let width = height * 16 / 9
                let frames = try makeScene(width: width, height: height)
                var runs = [Run]()
                for codec in [CaptureVideoCodec.h264, .h265] {
                    var settings = CaptureSettings()
                    settings.maxWidth = width
                    settings.maxHeight = height
                    settings.bitrateKbps = rate
                    settings.framesPerSecond = fps
                    settings.codec = codec
                    let mode = try XCTUnwrap(CaptureVideoPipeline.hardwareMode(
                        codec, width: width, height: height, settings: settings), "Hardware preflight failed")
                    if codec == .h265 { settings.hevcProbe = mode }
                    runs.append(try benchmark(settings, frames: frames))
                }
                // Compare exactly the same pictures even if one encoder drops more frames.
                let common = Set(runs[0].squaredErrors.keys).intersection(runs[1].squaredErrors.keys)
                try require(!common.isEmpty, "No common decoded frames")
                for run in runs {
                    var result = run.metrics
                    let error = common.reduce(0) { $0 + run.squaredErrors[$1]! }
                    let samples = common.count * width * height
                    result["qualityFrames"] = common.count
                    result["lumaPSNRdB"] = 10 * log10(255 * 255 * Double(samples) / Double(max(1, error)))
                    let json = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
                    print("NOISE_CODEC_BENCH " + String(decoding: json, as: UTF8.self))
                }
            }
        }
    }

    private struct Run {
        let metrics: [String: Any]
        let squaredErrors: [Int: Int]
    }

    private struct Output {
        let packet: CaptureVideoPacket
        let arrival: Double
    }

    // Only the gate's serialized delivery callback appends packets. The test reads them
    // after closing the gate. Encoder info and failures belong to the pipeline queue.
    private final class Recording: @unchecked Sendable {
        var outputs = [Output]()
        var encoders = [CaptureEncoderInfo]()
        var failure: String?
    }

    private func benchmark(_ settings: CaptureSettings, frames: [CVPixelBuffer]) throws -> Run {
        let recording = Recording()
        recording.outputs.reserveCapacity(warmup + measured)
        let gate = CaptureGate()
        let generation = gate.arm()
        let pipeline = CaptureVideoPipeline(
            generation: generation, settings: settings, gate: gate,
            sink: { recording.outputs.append(Output(packet: $0, arrival: now())) },
            onEncoder: { recording.encoders.append($0) },
            onFailure: { recording.failure = $0 })
        try require(gate.open(generation), "Gate did not open")
        pipeline.activate()

        // Exact 60 Hz PTS, well ahead of the host clock so a retained-picture retry
        // gets lastTimestamp + 1 and cannot masquerade as an original submission.
        let epoch = CaptureVideoPipeline.microseconds(CMClockGetTime(CMClockGetHostTimeClock())) + 60_000_000
        func pts(_ index: Int) -> Int64 { epoch + Int64(index * 1_000_000 / fps) }
        let count = warmup + measured
        let indices = Dictionary(uniqueKeysWithValues: (warmup..<count).map { (pts($0), $0) })
        var starts = [Double](repeating: 0, count: count)
        var initialStats = CaptureStats()
        var cpuStart = 0.0
        var start = now()
        for index in 0..<count {
            if index == warmup {
                // Codec initialization can take longer than the warm-up on
                // a cold system. Never sprint through stale frames to catch up.
                start = max(start, now() - Double(index - 1) / Double(fps))
            }
            let scheduled = start + Double(index) / Double(fps)
            sleepUntil(scheduled)
            if index == warmup {
                initialStats = pipeline.stats
                cpuStart = cpuTime()
            }
            let time = CMTime(value: pts(index), timescale: 1_000_000)
            let frame = frames[index % frames.count]
            let timeNow = now()
            guard timeNow < scheduled + 1 / Double(fps) else { continue }
            starts[index] = timeNow
            pipeline.offer(frame, at: time)
        }
        sleepUntil(start + Double(count) / Double(fps))
        let elapsed = now() - start - Double(warmup) / Double(fps)
        // Account for work on the last frame, but never extend the source window.
        Thread.sleep(forTimeInterval: 0.25)
        let cpu = cpuTime() - cpuStart
        gate.close()
        pipeline.invalidate()
        pipeline.queue.sync {}
        let stats = pipeline.stats
        try require(recording.failure == nil, recording.failure ?? "")
        try require(recording.outputs.first?.packet.isKeyframe == true, "Missing initial keyframe")
        let encoder = try XCTUnwrap(recording.encoders.first)
        let hardware = recording.encoders.allSatisfy(\.isHardware)
        XCTAssertTrue(hardware, "Software encode cannot establish hardware performance")
        XCTAssertEqual(stats.encoderFailures, 0)
        XCTAssertEqual(encoder.width, settings.maxWidth)
        XCTAssertEqual(encoder.height, settings.maxHeight)

        let timed = recording.outputs.filter { $0.packet.timestampMicroseconds >= pts(warmup) }
        let latencies = timed.compactMap { output -> Double? in
            guard let index = indices[output.packet.timestampMicroseconds] else { return nil }
            return 1000 * (output.arrival - starts[index])
        }
        try require(latencies.count > 1, "Insufficient matched output")
        let gaps = zip(timed.dropFirst(), timed).map { 1000 * ($0.arrival - $1.arrival) }
        let late = (warmup..<count).filter { starts[$0] > 0 }.map { 1000 * (starts[$0] - start - Double($0) / Double(fps)) }
        let bytes = timed.reduce(0) { $0 + $1.packet.data.count }
        let metrics: [String: Any] = [
            "codec": settings.codec == .h264 ? "h264" : "h265",
            "width": encoder.width, "height": encoder.height, "targetKbps": settings.bitrateKbps,
            "hardware": hardware, "lowLatency": encoder.isLowLatency,
            "maxPacketBytes": recording.outputs.map { $0.packet.data.count }.max() ?? 0,
            "thermalState": ProcessInfo.processInfo.thermalState.rawValue,
            "encoderSessions": recording.encoders.count, "encoderFailures": stats.encoderFailures,
            "targetFPS": fps, "warmupFrames": warmup, "scheduled": measured,
            "submitted": late.count, "sourceSkipped": measured - late.count,
            "wallSeconds": elapsed, "processCPUPercentOneCore": 100 * cpu / elapsed,
            "submitLatenessP95Ms": percentile(late, 95), "submitLatenessMaxMs": late.max()!,
            "packets": timed.count, "matchedFrames": latencies.count,
            "missingFrames": measured - latencies.count, "retryPackets": timed.count - latencies.count,
            "pipelineDrops": stats.droppedFrames - initialStats.droppedFrames,
            "keyframesIncludingWarmup": recording.outputs.filter { $0.packet.isKeyframe }.count,
            "matchedFPS": Double(latencies.count) / elapsed, "actualMbps": Double(bytes) * 8e-6 / elapsed,
            "encodeP50Ms": percentile(latencies, 50), "encodeP95Ms": percentile(latencies, 95),
            "encodeP99Ms": percentile(latencies, 99), "gapP95Ms": percentile(gaps, 95),
            "gapMaxMs": gaps.max()!, "gapsOverTwoFrames": gaps.filter { $0 > 2000 / Double(fps) }.count
        ]
        let errors = try decode(recording.outputs, codec: settings.codec, indices: indices, frames: frames)
        XCTAssertEqual(errors.count, latencies.count)
        return Run(metrics: metrics, squaredErrors: errors)
    }
}

private func now() -> Double { Double(DispatchTime.now().uptimeNanoseconds) * 1e-9 }

private func sleepUntil(_ deadline: Double) {
    // Avoid Thread.sleep timer coalescing distorting the 60 Hz cadence.
    var scale = mach_timebase_info_data_t()
    mach_timebase_info(&scale)
    let ticks = deadline * 1e9 * Double(scale.denom) / Double(scale.numer)
    while now() < deadline { mach_wait_until(UInt64(ticks)) }
}

private func cpuTime() -> Double {
    Double(clock_gettime_nsec_np(CLOCK_PROCESS_CPUTIME_ID)) * 1e-9
}

private func percentile(_ values: [Double], _ p: Int) -> Double {
    values.sorted()[(values.count * p - 1) / 100]
}

private struct BenchmarkError: Error { let message: String }

private func require(_ success: Bool, _ message: String) throws {
    if !success { throw BenchmarkError(message: message) }
}

private func check(_ status: OSStatus, _ operation: String) throws {
    try require(status == noErr, "\(operation) failed (\(status))")
}

// A looping side-scroller with parallax, high-frequency texture and stationary
// small type. The return pan reuses the same 30 IOSurfaces (~356 MiB at 4K).
private let pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange

private func makeScene(width: Int, height: Int) throws -> [CVPixelBuffer] {
    let attributes = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
    let scale = CGFloat(width) / 1920
    var frames = [CVPixelBuffer]()
    for phase in 0..<30 {
        var image: CVPixelBuffer?
        try check(CVPixelBufferCreate(nil, width, height, pixelFormat, attributes, &image), "Create frame")
        let frame = try XCTUnwrap(image)
        try check(CVPixelBufferLockBaseAddress(frame, []), "Lock frame")
        defer { CVPixelBufferUnlockBaseAddress(frame, []) }
        let yStride = CVPixelBufferGetBytesPerRowOfPlane(frame, 0)
        let uvStride = CVPixelBufferGetBytesPerRowOfPlane(frame, 1)
        let yBase = CVPixelBufferGetBaseAddressOfPlane(frame, 0)!
        let uvBase = CVPixelBufferGetBaseAddressOfPlane(frame, 1)!.assumingMemoryBound(to: UInt8.self)
        let pan = Int(scale * CGFloat(phase * 14))
        for y in 0..<(height / 2) {
            for x in stride(from: 0, to: width, by: 2) {
                let offset = y * uvStride + x
                uvBase[offset] = UInt8(86 + ((x + pan + y) / 5 % 96))
                uvBase[offset + 1] = UInt8(160 - ((x + pan + y * 3) / 8 % 78))
            }
        }
        let canvas = try XCTUnwrap(CGContext(
            data: yBase, width: width, height: height, bitsPerComponent: 8, bytesPerRow: yStride,
            space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue))
        canvas.scaleBy(x: scale, y: scale)
        func rect(_ x: Int, _ y: Int, _ w: Int, _ h: Int, _ luma: Int) {
            canvas.setFillColor(gray: CGFloat(luma) / 255, alpha: 1)
            canvas.fill(CGRect(x: x, y: y, width: w, height: h))
        }
        rect(0, 0, 1920, 1080, 60)
        for layer in 1...3 {
            for tower in 0..<30 {
                let x = tower * 102 - phase * layer * 5
                let h = 280 + (tower * 173 + layer * 181) % 380 + (3 - layer) * 112
                rect(x, 0, 98, h, 125 - layer * 30)
                for y in stride(from: 20, to: h - 15, by: 19) {
                    for dx in stride(from: 7, to: 93, by: 12) {
                        rect(x + dx, y, 7, 11, 72 + (tower * y + dx * 7) % 138)
                    }
                }
            }
        }
        rect(0, 0, 1920, 152, 72)
        for i in 0..<42 { rect(i * 64 - phase * 23, 64, 46, 12, 208) }
        // Moving ground texture. Hash world coordinates so detail tracks the pan.
        for y in height * 7 / 8..<height {
            let row = yBase.advanced(by: y * yStride).assumingMemoryBound(to: UInt8.self)
            for x in 0..<width {
                let seed = UInt32(x + pan) &* 0x9e3779b9 ^ UInt32(y) &* 0x85ebca6b
                row[x] = 45 + UInt8((seed ^ (seed >> 13)) & 63)
            }
        }
        let target = 430 + phase * 33
        rect(target, 420 + phase * 4, 94, 30, 226)
        rect(target + 26, 399 + phase * 4, 32, 72, 196)
        rect(920, 539, 80, 2, 235)
        rect(959, 500, 2, 80, 235)
        rect(30, 980, 425, 76, 20)
        rect(51, 991, 370 - phase * 5, 6, 201)
        let label = NSAttributedString(string: "SHIELD  \(100 - phase)%   |   SECTOR 07   |   60 FPS", attributes: [
            NSAttributedString.Key(kCTFontAttributeName as String): CTFontCreateWithName("Menlo" as CFString, 18, nil),
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): CGColor(gray: 0.92, alpha: 1)
        ])
        canvas.textPosition = CGPoint(x: 51, y: 1014)
        CTLineDraw(CTLineCreateWithAttributedString(label as CFAttributedString), canvas)
        frames.append(frame)
    }
    return frames + frames.dropFirst().dropLast().reversed()
}

// Rebuild length-prefixed samples from the actual Annex B packets after timing.
private extension CodecBenchmarkTests {
    private func decode(_ outputs: [Output], codec: CaptureVideoCodec, indices: [Int64: Int],
                frames: [CVPixelBuffer]) throws -> [Int: Int] {
        let hevc = codec == .h265
        let first = try split(outputs[0].packet.data, hevc: hevc)
        let format = try makeFormat(first.sets, hevc: hevc)
        let attributes = [kCVPixelBufferPixelFormatTypeKey: pixelFormat] as CFDictionary
        var session: VTDecompressionSession?
        try check(VTDecompressionSessionCreate(
            allocator: nil, formatDescription: format, decoderSpecification: nil,
            imageBufferAttributes: attributes, outputCallback: nil, decompressionSessionOut: &session),
            "Create decoder")
        let decoder = try XCTUnwrap(session)
        defer { VTDecompressionSessionInvalidate(decoder) }
        var errors = [Int: Int]()
        for output in outputs {
            let packet = output.packet
            let (sets, data, randomAccess) = try split(packet.data, hevc: hevc)
            if packet.isKeyframe {
                try require(randomAccess && !sets.isEmpty, "Keyframe missing random-access slice or headers")
            }
            let pts = CMTime(value: packet.timestampMicroseconds, timescale: 1_000_000)
            let sample = try makeSample(data, format: format, pts: pts)
            // Without asynchronous decompression or temporal processing the handler
            // completes before DecodeFrame returns. Check the returned PTS as well.
            let decoded = DecodedFrame()
            try check(VTDecompressionSessionDecodeFrame(
                decoder, sampleBuffer: sample, flags: [], infoFlagsOut: nil,
                outputHandler: { status, _, image, timestamp, _ in
                    decoded.status = status
                    decoded.frame = image
                    decoded.pts = timestamp
                }), "Submit decode")
            try check(decoded.status, "Decode")
            let frame = try XCTUnwrap(decoded.frame)
            try require(CMTimeCompare(pts, decoded.pts) == 0, "Decoder changed timestamp")
            if let index = indices[packet.timestampMicroseconds] {
                errors[index] = try squaredError(frame, frames[index % frames.count])
            }
        }
        return errors
    }
}

private final class DecodedFrame: @unchecked Sendable {
    var status: OSStatus = -1
    var frame: CVPixelBuffer?
    var pts = CMTime.invalid
}

private func split(_ data: Data, hevc: Bool) throws -> (sets: [Data], data: Data, randomAccess: Bool) {
    let code = Data([0, 0, 0, 1])
    try require(data.starts(with: code), "Missing Annex B start code")
    var cursor = code.count
    var sets = [Data]()
    var sample = Data(capacity: data.count)
    var randomAccess = false
    while cursor < data.endIndex {
        let end = data.range(of: code, in: cursor..<data.endIndex)?.lowerBound ?? data.endIndex
        try require(cursor < end, "Empty NAL unit")
        let type = hevc ? (data[cursor] >> 1) & 63 : data[cursor] & 31
        if hevc ? (32...34).contains(type) : (7...8).contains(type) {
            sets.append(data.subdata(in: cursor..<end))
        } else {
            if hevc ? (16...21).contains(type) : type == 5 { randomAccess = true }
            var length = UInt32(end - cursor).bigEndian
            withUnsafeBytes(of: &length) { sample.append(contentsOf: $0) }
            sample.append(data[cursor..<end])
        }
        cursor = end + code.count
    }
    return (sets, sample, randomAccess)
}

private func makeFormat(_ sets: [Data], hevc: Bool) throws -> CMFormatDescription {
    try require(sets.count >= (hevc ? 3 : 2), "Missing initial parameter sets")
    let storage = sets.map { $0 as NSData }
    let sizes = storage.map(\.length)
    var format: CMFormatDescription?
    try withExtendedLifetime(storage) {
        let pointers = storage.map { $0.bytes.assumingMemoryBound(to: UInt8.self) }
        if hevc {
            try check(CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                allocator: nil, parameterSetCount: sets.count, parameterSetPointers: pointers,
                parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil,
                formatDescriptionOut: &format), "HEVC headers")
        } else {
            try check(CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: nil, parameterSetCount: sets.count, parameterSetPointers: pointers,
                parameterSetSizes: sizes, nalUnitHeaderLength: 4,
                formatDescriptionOut: &format), "H.264 headers")
        }
    }
    return try XCTUnwrap(format)
}

private func makeSample(_ data: Data, format: CMFormatDescription, pts: CMTime) throws -> CMSampleBuffer {
    var block: CMBlockBuffer?
    var size = data.count
    try check(CMBlockBufferCreateWithMemoryBlock(
        allocator: nil, memoryBlock: nil, blockLength: size, blockAllocator: nil, customBlockSource: nil,
        offsetToData: 0, dataLength: size, flags: 0, blockBufferOut: &block), "Allocate sample")
    let buffer = try XCTUnwrap(block)
    try data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
        let base = try XCTUnwrap(bytes.baseAddress)
        try check(CMBlockBufferReplaceDataBytes(
            with: base, blockBuffer: buffer, offsetIntoDestination: 0, dataLength: size), "Copy sample")
    }
    var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: pts, decodeTimeStamp: .invalid)
    var sample: CMSampleBuffer?
    try check(CMSampleBufferCreateReady(
        allocator: nil, dataBuffer: buffer, formatDescription: format, sampleCount: 1,
        sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
        sampleSizeArray: &size, sampleBufferOut: &sample), "Create sample")
    return try XCTUnwrap(sample)
}

private func squaredError(_ decoded: CVPixelBuffer, _ source: CVPixelBuffer) throws -> Int {
    let width = CVPixelBufferGetWidth(source)
    let height = CVPixelBufferGetHeight(source)
    try require(CVPixelBufferGetPixelFormatType(decoded) == pixelFormat &&
        CVPixelBufferGetWidth(decoded) == width && CVPixelBufferGetHeight(decoded) == height,
        "Expected NV12 video-range output at source dimensions")
    try check(CVPixelBufferLockBaseAddress(decoded, .readOnly), "Lock decoded frame")
    defer { CVPixelBufferUnlockBaseAddress(decoded, .readOnly) }
    try check(CVPixelBufferLockBaseAddress(source, .readOnly), "Lock reference frame")
    defer { CVPixelBufferUnlockBaseAddress(source, .readOnly) }
    let actual = CVPixelBufferGetBaseAddressOfPlane(decoded, 0)!.assumingMemoryBound(to: UInt8.self)
    let expected = CVPixelBufferGetBaseAddressOfPlane(source, 0)!.assumingMemoryBound(to: UInt8.self)
    let actualStride = CVPixelBufferGetBytesPerRowOfPlane(decoded, 0)
    let expectedStride = CVPixelBufferGetBytesPerRowOfPlane(source, 0)
    var total = 0
    for y in 0..<height {
        let a = actual.advanced(by: y * actualStride)
        let b = expected.advanced(by: y * expectedStride)
        for x in 0..<width {
            let delta = Int(a[x]) - Int(b[x])
            total &+= delta &* delta
        }
    }
    return total
}
