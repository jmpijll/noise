import CoreMedia
import CoreVideo
import XCTest

@testable import Noise

final class CaptureHEVCTests: XCTestCase {
    private let vps = Data([0x40, 1, 2])
    private let sps = Data([0x42, 1, 3])
    private let pps = Data([0x44, 1, 4])
    private let start = Data([0, 0, 0, 1])

    func testSettingsDefaultToH264() {
        XCTAssertEqual(CaptureSettings().codec, .h264)
        XCTAssertEqual(CaptureVideoCodec(rawValue: "h265"), .h265)
    }

    func testHEVCHardwareFallbackAcrossQualityChanges() {
        let order = CaptureVideoPipeline.lowLatencyOrder
        XCTAssertEqual(order(.h265, 2560, 1440, 60, nil), [true, false])
        XCTAssertEqual(order(.h265, 2560, 1440, 90, nil), [false, true])
        XCTAssertEqual(order(.h265, 3840, 2160, 60, nil), [false, true])
        let alternate = HardwareEncoderMode(width: 3840, height: 2160, fps: 60, lowLatency: true)
        XCTAssertEqual(order(.h265, 3840, 2160, 60, alternate), [true, false])
        XCTAssertEqual(order(.h265, 3840, 2160, 90, alternate), [false, true])
        XCTAssertEqual(order(.h265, 3840, 2000, 60, alternate), [false, true])
        let ordinary = HardwareEncoderMode(width: 2560, height: 1440, fps: 60, lowLatency: false)
        XCTAssertEqual(order(.h265, 2560, 1440, 60, ordinary), [false, true])
        XCTAssertEqual(order(.h265, 1920, 1080, 60, ordinary), [true, false])
        XCTAssertEqual(order(.h264, 3840, 2160, 60, nil), [true, false])
    }

    func testParameterSetsAreOrderedAndAllRequired() {
        let sei = Data([0x4e, 1, 5])
        XCTAssertEqual(CaptureAnnexB.hevcParameterSets([pps, sei, sps, vps]), [vps, sps, pps])
        XCTAssertNil(CaptureAnnexB.hevcParameterSets([sps, pps]))
        XCTAssertNil(CaptureAnnexB.hevcParameterSets([vps, sps]))
        XCTAssertNil(CaptureAnnexB.hevcParameterSets([vps, sps, Data([0x44])]))
    }

    func testKeyframeReplacesInBandParameterSetsAndDelimiter() {
        let sei = Data([0x4e, 1, 5])
        let idr = Data([0x26, 1, 9])
        let input = prefixed([Data([0x46, 1, 0x10]), vps, sps, pps, sei, idr])
        XCTAssertEqual(
            unit(input, sets: [vps, sps, pps]),
            Data([vps, sps, pps, sei, idr].flatMap { [0, 0, 0, 1] + [UInt8]($0) }))
    }

    func testKeyframeMustBeIDR() {
        XCTAssertNotNil(unit(prefixed([Data([0x28, 1, 9])]), sets: [vps, sps, pps]))
        // CRA, then a trailing picture.
        XCTAssertNil(unit(prefixed([Data([0x2a, 1, 9])]), sets: [vps, sps, pps]))
        XCTAssertNil(unit(prefixed([Data([0x02, 1, 9])]), sets: [vps, sps, pps]))
    }

    func testDeltaAndMalformedUnits() {
        let delta = Data([0x02, 1, 7])
        XCTAssertEqual(unit(prefixed([delta]), sets: []), start + delta)
        XCTAssertNil(unit(prefixed([Data([0x02])]), sets: []))
        XCTAssertNil(unit(prefixed([Data([0x4e, 1, 5])]), sets: []))
        XCTAssertNil(unit(Data([0, 0, 0, 9, 0x02, 1]), sets: []))
    }

    func testPreflightRefusesImpossibleSizes() {
        for codec in [CaptureVideoCodec.h264, .h265] {
            XCTAssertFalse(CaptureVideoPipeline.supportsHardware(
                codec, width: 0, height: 0, settings: CaptureSettings()))
        }
    }

    /// Real hardware: an IDR key frame, then a delta, with the timestamps sent.
    func testSyntheticFramesThroughHardware() throws {
        var settings = CaptureSettings()
        settings.codec = .h265
        try XCTSkipUnless(
            CaptureVideoPipeline.supportsHardware(
                .h265, width: 1280, height: 720, settings: settings),
            "No hardware H.265 encoder")

        let gate = CaptureEngine.Shared().gate
        let generation = gate.arm()
        let packets = PacketLog()
        let first = expectation(description: "Key frame")
        let second = expectation(description: "Next frame")
        let pipeline = CaptureVideoPipeline(
            generation: generation, settings: settings, gate: gate,
            sink: { packet in
                switch packets.add(packet) {
                case 1: first.fulfill()
                case 2: second.fulfill()
                default: break
                }
            },
            onEncoder: { info in
                XCTAssertTrue(info.isHardware)
                XCTAssertEqual(info.codec, .h265)
                print("Synthetic H.265 low latency: \(info.isLowLatency)")
            }, onFailure: { XCTFail($0) })
        defer { gate.close(); pipeline.invalidate() }

        XCTAssertTrue(gate.open(generation))
        pipeline.activate()
        let begin = CMClockGetTime(CMClockGetHostTimeClock())
        let next = CMTimeAdd(begin, CMTime(value: 1, timescale: 60))
        let frame = try picture(luma: 40)
        pipeline.queue.sync { pipeline.submit(frame, at: begin) }
        wait(for: [first], timeout: 10)
        let changed = try picture(luma: 180)
        pipeline.queue.sync { pipeline.submit(changed, at: next) }
        wait(for: [second], timeout: 10)

        let received = packets.all
        XCTAssertTrue(received[0].isKeyframe)
        XCTAssertFalse(received[1].isKeyframe)
        XCTAssertEqual(received[0].timestampMicroseconds, CaptureVideoPipeline.microseconds(begin))
        XCTAssertGreaterThan(received[1].timestampMicroseconds, received[0].timestampMicroseconds)
        let types = nalTypes(received[0].data)
        XCTAssertEqual(Array(types.prefix(3)), [32, 33, 34])
        XCTAssertTrue(types.contains(19) || types.contains(20), "\(types)")
    }

    func testCaptureCoalescesWhileEncoderQueueIsBusy() throws {
        let frame = try picture(luma: 120)
        let gate = CaptureGate()
        let pipeline = CaptureVideoPipeline(
            generation: gate.arm(), settings: CaptureSettings(), gate: gate,
            sink: { _ in XCTFail("Unopened gate") }, onEncoder: { _ in }, onFailure: { XCTFail($0) })
        // Hold the encoder queue while the source offers a burst. Only the
        // final frame may still be waiting when the queue is released.
        pipeline.queue.sync {
            for index in 0..<20 {
                pipeline.offer(frame, at: CMTime(value: Int64(index), timescale: 60))
            }
            XCTAssertEqual(pipeline.stats.droppedFrames, 19)
        }
        pipeline.queue.sync {}
        XCTAssertEqual(pipeline.stats.capturedFrames, 20)
        pipeline.invalidate()
        pipeline.offer(frame, at: .zero)
        pipeline.queue.sync {}
        XCTAssertEqual(pipeline.stats.capturedFrames, 20)
    }

    // MARK: Helpers

    private final class PacketLog: @unchecked Sendable {
        private let lock = NSLock()
        private var packets: [CaptureVideoPacket] = []

        func add(_ packet: CaptureVideoPacket) -> Int {
            lock.lock()
            defer { lock.unlock() }
            packets.append(packet)
            return packets.count
        }

        var all: [CaptureVideoPacket] {
            lock.lock()
            defer { lock.unlock() }
            return packets
        }
    }

    private func prefixed(_ units: [Data]) -> Data {
        var output = Data()
        for unit in units {
            output.append(contentsOf: [0, 0, 0, UInt8(unit.count)])
            output.append(unit)
        }
        return output
    }

    private func unit(_ input: Data, sets: [Data]) -> Data? {
        CaptureAnnexB.accessUnit(
            lengthPrefixed: input, lengthSize: 4, parameterSets: sets, codec: .h265)
    }

    private func nalTypes(_ data: Data) -> [UInt8] {
        let bytes = [UInt8](data)
        var types: [UInt8] = []
        var index = 0
        while index + 4 < bytes.count {
            if bytes[index] == 0, bytes[index + 1] == 0, bytes[index + 2] == 0, bytes[index + 3] == 1 {
                types.append((bytes[index + 4] >> 1) & 0x3f)
                index += 4
            } else {
                index += 1
            }
        }
        return types
    }

    private func picture(luma: Int32) throws -> CVPixelBuffer {
        var image: CVPixelBuffer?
        let attributes = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
        XCTAssertEqual(
            CVPixelBufferCreate(
                nil, 1280, 720, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, attributes, &image),
            kCVReturnSuccess)
        let frame = try XCTUnwrap(image)
        CVPixelBufferLockBaseAddress(frame, [])
        defer { CVPixelBufferUnlockBaseAddress(frame, []) }
        for plane in 0..<2 {
            memset(
                try XCTUnwrap(CVPixelBufferGetBaseAddressOfPlane(frame, plane)),
                plane == 0 ? luma : 128,
                CVPixelBufferGetBytesPerRowOfPlane(frame, plane)
                    * CVPixelBufferGetHeightOfPlane(frame, plane))
        }
        return frame
    }
}
