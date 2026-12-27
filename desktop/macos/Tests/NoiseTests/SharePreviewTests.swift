import CoreVideo
import ImageIO
import XCTest
@testable import Noise

final class SharePreviewTests: XCTestCase {
    func testCursorChoicesAreIndependentAndReachCapture() throws {
        let suite = UUID().uuidString
        let store = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { store.removePersistentDomain(forName: suite) }
        XCTAssertFalse(CursorKind.game.shown(store))
        XCTAssertTrue(CursorKind.window.shown(store))
        store.set(true, forKey: CursorKind.game.key)
        store.set(false, forKey: CursorKind.window.key)
        XCTAssertTrue(CursorKind.screen.shown(store))
        XCTAssertTrue(CursorKind.game.shown(store))
        XCTAssertFalse(CursorKind.window.shown(store))
        let settings = CaptureSettings(showsCursor: false)
        XCTAssertTrue(QualityPreset.choices(settings).allSatisfy { !$0.settings.showsCursor })
        XCTAssertFalse(CaptureStreamSession.videoConfiguration(width: 640, height: 360, settings: settings).showsCursor)
    }

    func testNoHiddenFrames() {
        for visible in [true, false] {
            for minimized in [true, false] {
                for covered in [true, false] {
                    XCTAssertEqual(SharePreview.wanted(visible: visible, occluded: covered, minimized: minimized),
                                   visible && !minimized && !covered)
                }
            }
        }
        XCTAssertTrue(MacBridgeMethod.shareChange.needsUserAction(change: "preview"))
    }

    func testWarningsFollowSelectedCodecAndViewerCost() {
        var data: [String: Any] = ["decoder_states": ["h264": ["unsupported"], "h265": ["hardware"]]]
        func warning(_ codec: CaptureVideoCodec = .h264) -> String {
            ShareRequest.warning(data, codec: codec, rate: 8000) ?? ""
        }
        XCTAssertTrue(warning().contains("can’t play H.264"))
        XCTAssertEqual(warning(.h265), "")
        data = ["codec": "h264", "decoders": [["state": "software"]], "assumed_viewers": [1], "grant_kbps": 4000]
        XCTAssertTrue(warning().contains("software"))
        XCTAssertTrue(warning().contains("4000"))
        data["consequence"] = ["viewer": 2]
        XCTAssertTrue(warning().contains("other streams"))
        XCTAssertTrue(warning(.h265).contains("haven’t reported"))
    }
}

extension SharePreviewTests {
    func testStillRequiresConsentAndMatchingLiveRoot() {
        var track: [String: Any] = ["kind": "video", "track": 7, "generation": 42]
        func allows(_ consent: Any, room: Int64 = 2, generation: NSNumber = 42) -> Bool {
            ShareStill.allowed(["channel": Int64(2), "voice_preview": ["allow_stills": consent], "tracks": [track]],
                               channel: room, track: 7, generation: generation)
        }
        XCTAssertFalse(allows(1))
        XCTAssertFalse(allows(false))
        XCTAssertFalse(allows(true, room: 3))
        XCTAssertFalse(allows(true, generation: 43))
        XCTAssertTrue(allows(true))
        track["paused"] = true
        XCTAssertFalse(allows(true))
        track["paused"] = false
        track["rendition_of"] = 1
        XCTAssertFalse(allows(true))
    }

    func testPortraitStillFitsBrowserLimits() throws {
        var buffer: CVPixelBuffer?
        XCTAssertEqual(CVPixelBufferCreate(nil, 360, 720, kCVPixelFormatType_32BGRA, nil, &buffer), 0)
        let frame = try XCTUnwrap(SharePreview.render(try XCTUnwrap(buffer)))
        XCTAssertEqual(frame.width, 180)
        XCTAssertEqual(frame.height, 360)
        let data = try XCTUnwrap(ShareStill.jpeg(frame))
        XCTAssertLessThanOrEqual(data.count, 49_152)
        let source = try XCTUnwrap(CGImageSourceCreateWithData(data as CFData, nil))
        let still = try XCTUnwrap(CGImageSourceCreateImageAtIndex(source, 0, nil))
        XCTAssertEqual(still.width, 320)
        XCTAssertEqual(still.height, 180)
        XCTAssertEqual(data.prefix(2), Data([255, 216]))
        XCTAssertEqual(data.suffix(2), Data([255, 217]))
    }
}
