import XCTest
@testable import Noise

@MainActor
final class ShareStillPublisherTests: XCTestCase {
    @MainActor
    private final class Room {
        var support: Any? = true
        var generation = 42
        var sent: [[String: Any]] = []
        var operations: [String] { sent.compactMap { $0["op"] as? String } }
        var sources: [Int] { sent.compactMap { $0["source"] as? Int } }
        var send: ([String: Any]) async -> Void = { _ in }
        var presence: [String: Any] {
            var preview: [String: Any] = ["allow_stills": true]
            preview["source_revisions"] = support
            return ["channel": Int64(2), "voice_preview": preview,
                    "tracks": [["kind": "video", "track": 7, "generation": generation]]]
        }

        func publisher(picture: @escaping (UUID) async -> Data? = { _ in Data([1]) }) -> ShareStillPublisher {
            let publisher = ShareStillPublisher(channel: 2, track: 7, post: { [self] area, fields in
                if area == "presence" { return presence }
                XCTAssertEqual(area, "voice_preview")
                XCTAssertEqual(fields["track"] as? Int, 7)
                XCTAssertEqual(fields["generation"] as? Int, generation)
                sent.append(fields)
                await send(fields)
                return [:]
            }, picture: picture)
            publisher.configure(presence)
            return publisher
        }
    }

    func testHeldEncoderCannotRelabelOldPixels() async {
        let room = Room(), old = UUID(), next = UUID()
        let started = expectation(description: "encoding")
        let uploaded = expectation(description: "replacement uploaded")
        var held: CheckedContinuation<Void, Never>?
        let publisher = room.publisher { id in
            if id == old {
                await withCheckedContinuation { held = $0; started.fulfill() }
                return Data([0])
            }
            XCTAssertEqual(id, next)
            return Data([1])
        }
        defer { publisher.stop() }
        room.send = {
            if $0["op"] as? String == "put_still", $0["source"] as? Int == 1 { uploaded.fulfill() }
        }
        publisher.commit(old, generation: 42)
        publisher.resume()
        let work = publisher.pictures
        await fulfillment(of: [started], timeout: 2)
        publisher.commit(next, generation: 42)
        publisher.resume()
        await fulfillment(of: [uploaded], timeout: 2)
        held?.resume()
        await work?.value
        XCTAssertEqual(room.operations, ["still_source", "put_still"])
        XCTAssertEqual(room.sources, [1, 1])
        XCTAssertEqual(room.sent.last?["jpeg"] as? String, Data([1]).base64EncodedString())
    }

    func testSwitchCancelsInFlightUploadAndRetiresBeforeNewUpload() async {
        let room = Room()
        let started = expectation(description: "upload in flight")
        let cancelled = expectation(description: "upload cancelled")
        let clearing = expectation(description: "server retiring old picture")
        let uploaded = expectation(description: "next upload")
        var confirm: CheckedContinuation<Void, Never>?
        room.send = { fields in
            if fields["source"] as? Int == 0 {
                started.fulfill()
                do { try await Task.sleep(for: .seconds(5)) }
                catch is CancellationError { cancelled.fulfill() }
                catch { XCTFail("Unexpected error") }
            } else if fields["op"] as? String == "still_source" {
                await withCheckedContinuation { confirm = $0; clearing.fulfill() }
            } else { uploaded.fulfill() }
        }
        let publisher = room.publisher()
        defer { publisher.stop() }
        publisher.commit(UUID(), generation: 42)
        publisher.resume()
        await fulfillment(of: [started], timeout: 2)
        publisher.commit(UUID(), generation: 42)
        await fulfillment(of: [cancelled, clearing], timeout: 2)
        publisher.resume()
        await Task.yield()
        XCTAssertEqual(room.operations, ["put_still", "still_source"])
        confirm?.resume()
        await fulfillment(of: [uploaded], timeout: 2)
        XCTAssertEqual(room.sources, [0, 1, 1])
    }

    func testLauncherHandoverWithoutPickerAndSameSourceResume() async {
        let room = Room(), launcher = UUID(), game = UUID()
        let publisher = room.publisher()
        defer { publisher.stop() }
        let cleared = expectation(description: "launcher retired without waiting for a picture")
        room.send = { _ in cleared.fulfill() }
        publisher.commit(launcher, generation: 42)
        XCTAssertEqual(publisher.source, 0)
        publisher.commit(game, generation: 42)
        await fulfillment(of: [cleared], timeout: 2)
        publisher.pause()
        publisher.commit(game, generation: 42)
        XCTAssertEqual(publisher.source, 1)
        let again = expectation(description: "next change")
        room.send = { _ in again.fulfill() }
        publisher.commit(UUID(), generation: 42)
        await fulfillment(of: [again], timeout: 2)
        XCTAssertEqual(room.operations, ["still_source", "still_source"])
        XCTAssertEqual(room.sources, [1, 2])
        room.generation = 43
        publisher.commit(game, generation: 43)
        XCTAssertEqual(publisher.source, 0)
    }

    func testLegacyServerNeverGetsRevisionOrAnotherPictureAfterSwitch() async {
        for flag: Any? in [nil, false, 1, "true"] {
            let room = Room()
            room.support = flag
            let publisher = room.publisher()
            defer { publisher.stop() }
            let initial = expectation(description: "initial legacy upload")
            room.send = { _ in initial.fulfill() }
            publisher.commit(UUID(), generation: 42)
            publisher.resume()
            await fulfillment(of: [initial], timeout: 2)
            let next = UUID()
            publisher.commit(next, generation: 42)
            publisher.resume()
            publisher.pause()
            publisher.commit(next, generation: 42)
            publisher.resume()
            XCTAssertNil(publisher.pictures)
            let restarted = expectation(description: "new publication")
            room.send = { _ in restarted.fulfill() }
            room.generation = 43
            publisher.commit(next, generation: 43)
            publisher.resume()
            await fulfillment(of: [restarted], timeout: 2)
            XCTAssertEqual(room.operations, ["put_still", "put_still"])
            XCTAssertTrue(room.sent.allSatisfy { $0["source"] == nil })
        }
    }
}
