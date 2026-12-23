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

    private func picture(_ size: Int = 4) -> CaptureVideoPacket {
        CaptureVideoPacket(data: Data(repeating: 1, count: size), isKeyframe: true,
                           width: 1280, height: 720, timestampMicroseconds: 0, generation: 1)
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

        pipe.video(picture())
        // VIDEO_FORMAT (11), then the frame (14).
        wait("video") { self.file("wire").count == 25 }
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

    func testMissingHelperThrows() {
        let pipe = PublisherPipe(helperURL: folder.appendingPathComponent("none")) { _ in }
        XCTAssertThrowsError(try pipe.start(config: PublisherQueueTests.config, local: true)) {
            XCTAssertEqual($0 as? PublisherError, .helperMissing)
        }
    }
}
