import XCTest
@testable import Noise

/// Runs the real process path against small shell stand-ins for the helper.
final class PublisherPipeTests: XCTestCase {
    private var folder: URL!

    override func setUpWithError() throws {
        folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("noise-publisher-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try FileManager.default.removeItem(at: folder)
    }

    private func helper(_ body: String) throws -> URL {
        let url = folder.appendingPathComponent("helper")
        try "#!/bin/sh\ncd '\(folder.path)'\nIFS= read -r line\n\(body)\n"
            .write(to: url, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755],
                                              ofItemAtPath: url.path)
        return url
    }

    private func file(_ name: String) -> Data {
        (try? Data(contentsOf: folder.appendingPathComponent(name))) ?? Data()
    }

    /// Runs the main loop until the condition holds.
    private func wait(_ what: String, seconds: TimeInterval = 8, until done: () -> Bool) {
        let limit = Date() + seconds
        while !done(), Date() < limit {
            RunLoop.main.run(until: Date() + 0.01)
        }
        XCTAssertTrue(done(), what)
    }

    private func picture(_ size: Int = 4, generation: UInt64 = 1) -> CaptureVideoPacket {
        CaptureVideoPacket(data: Data(repeating: 1, count: size), isKeyframe: true,
                           width: 1280, height: 720, timestampMicroseconds: 0, generation: generation)
    }

    func testMediaReachesTheHelperAndStopIsClean() throws {
        let url = try helper("""
            printf '%s' "$line" > config
            printf '%s' "$NOISE_DESKTOP_HELPER_ORIGIN" > origin
            echo '{"event":"ready","audioState":"off"}'
            cat > wire
            echo '{"event":"ended","reason":"stop"}'
            touch done
            """)
        var events: [[String: Any]] = []
        let pipe = PublisherPipe(helperURL: url) {
            XCTAssertTrue(Thread.isMainThread)
            events.append($0)
        }
        try pipe.start(config: PublisherQueueTests.config, local: true)
        XCTAssertThrowsError(try pipe.start(config: PublisherQueueTests.config, local: true))
        wait("start key frame request") { events.count >= 2 }
        XCTAssertEqual(events.map { $0["event"] as? String }, ["ready", "keyframe"])
        XCTAssertEqual(file("origin"), Data("local".utf8))
        let sent = try JSONSerialization.jsonObject(with: file("config")) as? [String: Any]
        XCTAssertEqual(sent?["session"] as? String, "session-secret")

        pipe.resume(capture: 1)
        pipe.video(picture())
        // VIDEO_FORMAT (11), then the frame (22).
        wait("video") { self.file("wire").count == 33 }
        pipe.stop()
        wait("exit") { FileManager.default.fileExists(atPath: self.folder.path + "/done") }
        XCTAssertEqual(file("wire").suffix(5), Data([8, 0, 0, 0, 0]))
        XCTAssertEqual(events.count, 2, "no events after stop")
        pipe.video(picture())
    }

    func testUnexpectedExitIsReportedOnceAndAllowsRestart() throws {
        var events: [[String: Any]] = []
        let pipe = PublisherPipe(helperURL: try helper("exit 3")) { events.append($0) }
        for _ in 0..<2 {
            events = []
            try pipe.start(config: PublisherQueueTests.config, local: false)
            wait("ended") { events.last?["event"] as? String == "ended" }
            XCTAssertEqual(events.map { $0["event"] as? String }, ["error", "ended"])
            XCTAssertEqual(events.last?["reason"] as? String, "process")
            XCTAssertFalse("\(events)".contains("secret"))
        }
    }

    func testAStuckHelperNeverBlocksCaptureAndIsKilled() throws {
        let url = try helper("""
            trap '' TERM
            echo $$ > pid
            echo '{"event":"ready"}'
            while :; do sleep 0.1; done
            """)
        var ready = false
        let pipe = PublisherPipe(helperURL: url, stopGrace: 0.2) { _ in ready = true }
        try pipe.start(config: PublisherQueueTests.config, local: true)
        wait("ready") { ready }
        let started = Date()
        pipe.resume(capture: 1)
        let large = picture(500_000)
        for _ in 0..<200 { pipe.video(large) }
        pipe.pause()
        pipe.stop()
        XCTAssertLessThan(Date().timeIntervalSince(started), 0.5)
        let pid = try XCTUnwrap(Int32(
            String(decoding: file("pid"), as: UTF8.self)
                .trimmingCharacters(in: .whitespacesAndNewlines)))
        wait("killed") { kill(pid, 0) != 0 }
    }

    func testRevocationBypassesBlockedMediaWriter() throws {
        let url = try helper("""
            echo '{"event":"ready"}'
            dd bs=1 count=30 of=header 2>/dev/null
            dd bs=1 count=3 of=signals <&2 2>/dev/null
            touch drained
            """)
        var ready = false
        let pipe = PublisherPipe(helperURL: url) { _ in ready = true }
        try pipe.start(config: PublisherQueueTests.config, local: true)
        wait("ready") { ready }
        pipe.resume(capture: 1)
        pipe.video(picture(1_500_000))
        wait("writer in the middle of a packet") { self.file("header").count == 30 }
        pipe.switchSource()
        pipe.resume(capture: 2)
        pipe.pause()
        pipe.stop()
        wait("switch, pause and stop bypass stdin") {
            FileManager.default.fileExists(atPath: self.folder.path + "/drained")
        }
        XCTAssertEqual(file("signals"), Data([1, 1, 1]))
    }

    func testOnlyCurrentSourceConfirmationReleasesSound() throws {
        let url = try helper("""
            echo '{"event":"ready"}'
            dd bs=1 count=55 of=video 2>/dev/null
            echo '{"event":"status","reason":"resume","keyframesSent":0,"awaitingKeyframe":true}'
            echo '{"event":"sourceKeyframe","sourceGeneration":0}'
            echo '{"event":"status","reason":"old","keyframesSent":1,"awaitingKeyframe":false}'
            dd bs=1 count=10 of=rate 2>/dev/null
            echo '{"event":"sourceKeyframe","sourceGeneration":1}'
            echo '{"event":"status","reason":"new"}'
            cat > audio
            touch done
            """)
        var state = ""
        let pipe = PublisherPipe(helperURL: url) { event in
            XCTAssertFalse(event["event"] as? String == "sourceKeyframe")
            state = (event["reason"] ?? event["event"]) as? String ?? ""
        }
        try pipe.start(config: PublisherQueueTests.config, local: true)
        wait("ready") { state == "start" }
        pipe.resume(capture: 1)
        pipe.switchSource()
        pipe.resume(capture: 2)
        pipe.video(picture(generation: 2))
        wait("switch and first IDR") { state == "old" }
        func sound(_ id: UInt64, _ byte: UInt8) {
            pipe.audio(.init(data: Data(repeating: byte, count: 8), frameCount: 1,
                             timestampMicroseconds: 0, generation: id))
        }
        pipe.video(picture())
        sound(2, 1)
        pipe.update(fps: 60, kbps: 4500)
        wait("matching IDR") { state == "new" }
        XCTAssertEqual(file("rate").first, 6)
        sound(1, 2)
        sound(2, 3)
        wait("current PCM") { self.file("audio").count >= 21 }
        pipe.stop()
        wait("exit") { FileManager.default.fileExists(atPath: self.folder.path + "/done") }
        XCTAssertEqual(file("audio"), Data([2,0,0,0,16, 0,0,0,0,0,0,0,1] + Array(repeating: 3, count: 8) + [8,0,0,0,0]))
    }

    func testMissingHelperThrows() {
        let pipe = PublisherPipe(helperURL: folder.appendingPathComponent("none")) { _ in }
        XCTAssertThrowsError(try pipe.start(config: PublisherQueueTests.config, local: true)) {
            XCTAssertEqual($0 as? PublisherError, .helperMissing)
        }
    }
}
