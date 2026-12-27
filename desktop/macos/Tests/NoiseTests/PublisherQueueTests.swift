import XCTest
@testable import Noise

final class PublisherQueueTests: XCTestCase {
    static let config: [String: Any] = [
        "host": "127.0.0.1:1", "pin": "pin-secret", "session": "session-secret",
        "channel": 1, "track": 1, "audioTrack": 2, "audioEnabled": true,
        "width": 1920, "height": 1080, "fps": 60, "requestedKbps": 6000,
    ]

    /// A queue that has sent its config and seen `ready`.
    private func live(_ changes: [String: Any] = [:]) throws -> PublisherQueue {
        var queue = try PublisherQueue(
            config: Self.config.merging(changes) { $1 })
        XCTAssertEqual(drain(&queue).count, 1)
        queue.markReady()
        return queue
    }

    private func drain(_ queue: inout PublisherQueue, now: UInt64 = 0) -> [[UInt8]] {
        var packets: [[UInt8]] = []
        while let step = queue.next(now: now) {
            switch step {
            case .write(let head, let body): packets.append([UInt8](head + (body ?? Data())))
            case .finish(let last): packets.append([UInt8](last))
            }
        }
        return packets
    }

    private func frame(_ queue: inout PublisherQueue, key: Bool, byte: UInt8 = 0x65,
                       width: Int = 1920, height: Int = 1080, now: UInt64 = 0) {
        queue.video(data: Data([byte]), isKeyframe: key, width: width, height: height,
                    timestampMicroseconds: 1_000_000, now: now)
    }

    func testConfigIsOneLineAndBadConfigThrows() throws {
        var queue = try PublisherQueue(config: Self.config)
        let line = try XCTUnwrap(drain(&queue).first)
        XCTAssertEqual(line.filter { $0 == 0x0A }.count, 1)
        XCTAssertEqual(line.last, 0x0A)
        for change: [String: Any] in [["width": 0], ["fps": 0], ["host": Date()],
                                      ["session": String(repeating: "x", count: 9000)]] {
            XCTAssertThrowsError(
                try PublisherQueue(config: Self.config.merging(change) { $1 }))
        }
    }

    func testNothingIsQueuedBeforeReady() throws {
        var queue = try PublisherQueue(config: Self.config)
        _ = drain(&queue)
        frame(&queue, key: true)
        queue.audio(data: Data(count: 8))
        XCTAssertTrue(drain(&queue).isEmpty)
        queue.markReady()
        XCTAssertEqual(queue.keyframeNeeded, "start")
    }

    func testVideoFraming() throws {
        var queue = try live()
        frame(&queue, key: false)
        XCTAssertTrue(drain(&queue).isEmpty)
        frame(&queue, key: true)
        XCTAssertNil(queue.keyframeNeeded)
        frame(&queue, key: false, byte: 0x41)
        XCTAssertEqual(drain(&queue), [
            [1, 0, 0, 0, 14, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0x00, 0x01, 0x5F, 0x90, 0x65],
            [1, 0, 0, 0, 14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x01, 0x5F, 0x90, 0x41],
        ])
    }

    func testRTPClock() {
        XCTAssertEqual(PublisherQueue.rtpTime(1_000_000), 90_000)
        XCTAssertEqual(PublisherQueue.rtpTime(111), 9)
        XCTAssertEqual(PublisherQueue.rtpTime(47_721_858_945), 9)
    }

    func testFormatGoesJustBeforeTheKeyframeThatNeedsIt() throws {
        var queue = try live()
        frame(&queue, key: true, width: 1280, height: 720)
        var packets = drain(&queue)
        XCTAssertEqual(packets.map { $0[0] }, [5, 1])
        XCTAssertEqual(packets[0], [5, 0, 0, 0, 6, 0x05, 0x00, 0x02, 0xD0, 0, 60])

        queue.update(fps: 30, kbps: 4500)
        XCTAssertEqual(queue.keyframeNeeded, "format")
        frame(&queue, key: false, width: 1280, height: 720)
        packets = drain(&queue)
        XCTAssertEqual(packets.map { $0[0] }, [6, 1])
        XCTAssertEqual(packets[0], [6, 0, 0, 0, 5, 0, 0, 0x11, 0x94, 0])

        frame(&queue, key: true, width: 1280, height: 720)
        packets = drain(&queue)
        XCTAssertEqual(packets.map { $0[0] }, [5, 1])
        XCTAssertEqual(packets[0].last, 30)
        frame(&queue, key: true, width: 1280, height: 720)
        XCTAssertEqual(drain(&queue).map { $0[0] }, [1])
    }

    func testUnsupportedSizeIsReportedOnce() throws {
        var queue = try live()
        frame(&queue, key: true, width: 5120, height: 2880)
        XCTAssertNotNil(queue.notice)
        queue.notice = nil
        frame(&queue, key: true, width: 5120, height: 2880)
        frame(&queue, key: false, width: 5120, height: 2880)
        XCTAssertNil(queue.notice)
        XCTAssertNil(queue.keyframeNeeded)
        XCTAssertTrue(drain(&queue).isEmpty)
        frame(&queue, key: true)
        XCTAssertEqual(drain(&queue).map { $0[0] }, [1])
    }

    func testOverflowDropsUntilAKeyframe() throws {
        var queue = try live()
        frame(&queue, key: true)
        for _ in 0..<PublisherQueue.maxQueuedFrames { frame(&queue, key: false) }
        XCTAssertEqual(queue.keyframeNeeded, "queue_drop")
        frame(&queue, key: false)
        XCTAssertTrue(drain(&queue).isEmpty)
        frame(&queue, key: true)
        XCTAssertEqual(drain(&queue).count, 1)
    }

    func testStaleDeltasAreDropped() throws {
        var queue = try live()
        frame(&queue, key: true)
        frame(&queue, key: false)
        XCTAssertEqual(drain(&queue, now: PublisherQueue.maxDeltaAge + 1).count, 1)
        XCTAssertEqual(queue.keyframeNeeded, "queue_drop")
    }

    func testAudioIsBoundedAndChecked() throws {
        var queue = try live()
        queue.audio(data: Data(count: 12))
        XCTAssertTrue(drain(&queue).isEmpty)
        for _ in 0..<100 { queue.audio(data: Data(count: 7680)) }
        XCTAssertEqual(drain(&queue).count, 10)
        queue.audio(data: Data(count: 8))
        queue.setAudio(false)
        XCTAssertEqual(drain(&queue), [[7, 0, 0, 0, 1, 0]])
        queue.audio(data: Data(count: 8))
        XCTAssertTrue(drain(&queue).isEmpty)
    }

    func testFailedAudioCanBeRetried() throws {
        var queue = try live()
        queue.setAudio(true)
        XCTAssertTrue(drain(&queue).isEmpty)
        queue.audioState("failed")
        queue.setAudio(true)
        XCTAssertEqual(drain(&queue), [[7, 0, 0, 0, 1, 1]])

        var silent = try live(["audioTrack": NSNull(), "audioEnabled": false])
        silent.setAudio(true)
        XCTAssertTrue(drain(&silent).isEmpty)
    }

    func testPauseFlushesAndResumeWaitsForAKeyframe() throws {
        var queue = try live()
        frame(&queue, key: true)
        queue.audio(data: Data(count: 8))
        queue.pause()
        frame(&queue, key: true)
        XCTAssertEqual(drain(&queue), [[3, 0, 0, 0, 0]])
        queue.resume()
        frame(&queue, key: false)
        XCTAssertEqual(drain(&queue), [[4, 0, 0, 0, 0]])
        frame(&queue, key: true)
        XCTAssertEqual(drain(&queue).map { $0[0] }, [1])
        // A quick pair still reaches the helper.
        queue.pause()
        queue.resume()
        XCTAssertEqual(drain(&queue).map { $0[0] }, [3, 4])
    }

    func testStopDropsMediaAndIsLast() throws {
        var queue = try live()
        frame(&queue, key: true)
        queue.stop()
        XCTAssertEqual(drain(&queue), [[8, 0, 0, 0, 0]])
        frame(&queue, key: true)
        queue.pause()
        XCTAssertTrue(drain(&queue).isEmpty)
    }

    func testLinesSplitAndSkipOverlongInput() {
        var lines = PublisherLines()
        XCTAssertEqual(lines.append(Data("a".utf8)), [])
        XCTAssertEqual(lines.append(Data("b\n\nc\nd".utf8)), [Data("ab".utf8), Data("c".utf8)])
        XCTAssertEqual(lines.append(Data(count: PublisherLines.maxLineBytes)), [])
        XCTAssertEqual(lines.append(Data("x\ny\n".utf8)), [Data("y".utf8)])
    }
}

extension PublisherQueueTests {
    func testSourceSwitchFlushesBothQueuesAndWaitsForNewKeyframe() throws {
        var queue = try live()
        frame(&queue, key: true, byte: 10)
        queue.audio(data: Data(repeating: 1, count: 8))
        queue.switchSource()
        queue.audio(data: Data(repeating: 2, count: 8))
        frame(&queue, key: false)
        XCTAssertEqual(drain(&queue), [[3,0,0,0,0], [7,0,0,0,1,0], [4,0,0,0,0], [7,0,0,0,1,1]])
        frame(&queue, key: true, byte: 11, width: 1280)
        queue.audio(data: Data(repeating: 3, count: 8))
        let output = drain(&queue)
        XCTAssertEqual(output.map { $0[0] }, [5, 1])
        XCTAssertEqual(output.last?.last, 11)
        XCTAssertEqual(Array(output.last![5..<13]), [0,0,0,0,0,0,0,1])
        queue.confirmedKeyframe(source: 0)
        queue.audio(data: Data(count: 8))
        XCTAssertTrue(drain(&queue).isEmpty)
        queue.confirmedKeyframe(source: 1)
        queue.audio(data: Data(repeating: 4, count: 8))
        let audio = try XCTUnwrap(drain(&queue).first)
        XCTAssertEqual(Array(audio[5..<13]), [0,0,0,0,0,0,0,1])
        XCTAssertEqual(audio.last, 4)
    }

    func testSelectedMediaCannotStartWritingAfterRevocation() throws {
        for action in ["pause", "switch", "stop"] {
            var queue = try live()
            frame(&queue, key: true)
            let selected = queue.source
            XCTAssertNotNil(queue.next(now: 0))
            XCTAssertTrue(queue.canWrite(selected))
            switch action {
            case "pause": queue.pause()
            case "switch": queue.switchSource()
            default: queue.stop()
            }
            XCTAssertEqual(queue.source, selected + 1)
            XCTAssertFalse(queue.canWrite(selected))
            queue.resume()
            XCTAssertFalse(queue.canWrite(selected))
        }
    }

    func testLateKeyframeDoesNotOpenAudioAndCurrentOneAlwaysDoes() throws {
        var queue = try live()
        queue.switchSource()
        let old = queue.source
        frame(&queue, key: true)
        _ = drain(&queue)
        queue.switchSource()
        frame(&queue, key: true)
        _ = drain(&queue)
        queue.confirmedKeyframe(source: old)
        queue.audio(data: Data(count: 8))
        XCTAssertTrue(drain(&queue).isEmpty)
        queue.pause()
        queue.resume()
        frame(&queue, key: true)
        _ = drain(&queue)
        queue.confirmedKeyframe(source: old + 1)
        queue.audio(data: Data(count: 8))
        XCTAssertTrue(drain(&queue).isEmpty)
        queue.confirmedKeyframe(source: queue.source)
        queue.audio(data: Data(count: 8))
        XCTAssertEqual(drain(&queue).first?.first, 2)
    }

    func testSilentShareAndMuteDuringSwitchStaySilent() throws {
        for enabled in [false, true] {
            var queue = try live(["audioEnabled": enabled])
            queue.switchSource()
            if enabled { queue.setAudio(false) }
            frame(&queue, key: true)
            XCTAssertFalse(drain(&queue).contains { $0.first == 7 && $0.last == 1 })
            queue.audio(data: Data(count: 8))
            XCTAssertTrue(drain(&queue).isEmpty)
        }
    }
}
