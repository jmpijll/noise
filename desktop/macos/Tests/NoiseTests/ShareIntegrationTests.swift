import CoreMedia
import CoreVideo
import XCTest

@testable import Noise

final class ShareIntegrationTests: XCTestCase {
    private let server = URL(string: "https://noise.example")!
    private var payload: [String: Any] {
        ["startId": UUID().uuidString, "room": "Studio\n", "channel": 2, "track": 21,
         "audioTrack": 22, "pin": String(repeating: "a", count: 64), "session": "local-test"]
    }

    func testShareSoundDefaultsToTheSelectedAppOnly() throws {
        for value: Bool? in [nil, true, false] {
            var input = payload
            input["includeAudio"] = value
            let request = try ShareRequest(origin: server, payload: input)
            XCTAssertEqual(request.initialAudio(window: true), value == false ? .off : .windowApp)
            XCTAssertEqual(request.initialAudio(window: false), .off)
        }
        for bad in [0, 1, "true", NSNull()] as [Any] {
            var input = payload
            input["includeAudio"] = bad
            XCTAssertThrowsError(try ShareRequest(origin: server, payload: input))
        }
    }

    private func source(window: Bool = true) -> CaptureSource {
        CaptureSource(id: UUID(), kind: window ? .window(windowID: 1, processID: 3) : .display(displayID: 1),
                      title: "Private", appName: nil, bundleID: nil, pixelWidth: 1280, pixelHeight: 720)
    }

    func testShareOnPickRequiresExplicitBooleanOptIn() throws {
        XCTAssertTrue(MacBridgeScript.features.contains("shareOnPick"))
        XCTAssertTrue(MacBridgeScript.features.contains("sharePreview"))
        for flag: Bool? in [nil, false] {
            var input = payload
            input["shareOnPick"] = flag
            let request = try ShareRequest(origin: server, payload: input)
            var selection = ShareSelection()
            let first = source()
            try selection.begin()
            XCTAssertEqual(selection.select(first, request: request), .review(.start))
            XCTAssertEqual(selection.revision, 0)
            XCTAssertTrue(selection.commit(first))
            try selection.begin()
            XCTAssertEqual(selection.select(source(window: false), request: request), .review(.source))
        }
        for bad in [0, 1, "true", NSNull(), Double.infinity] as [Any] {
            var input = payload
            input["shareOnPick"] = bad
            XCTAssertThrowsError(try ShareRequest(origin: server, payload: input))
        }
    }

    func testOnlyAPickerChoiceStartsSharing() throws {
        var input = payload
        input["shareOnPick"] = true
        let request = try ShareRequest(origin: server, payload: input)
        var selection = ShareSelection()
        let picked = source()
        XCTAssertNil(selection.select(picked, request: request))
        try selection.begin()
        XCTAssertThrowsError(try selection.begin())
        selection.cancel()
        XCTAssertNil(selection.select(picked, request: request))
        XCTAssertNil(selection.source)
        try selection.begin()
        XCTAssertEqual(selection.select(picked, request: request), .publish(.start, .windowApp))
        XCTAssertNil(selection.select(source(), request: request))
        XCTAssertEqual(selection.pending, picked.id)
        XCTAssertThrowsError(try selection.begin())
        XCTAssertEqual(selection.revision, 0)
        // The source closed during startup. No live event, no committed rev.
        selection.cancel()
        XCTAssertNil(selection.pending)
        XCTAssertNil(selection.source)
        XCTAssertEqual(selection.revision, 0)
    }

    func testDirectPicksResetScopeAndOnlyLiveChangesRevision() throws {
        for include in [true, false] {
            var input = payload
            input["shareOnPick"] = true
            input["includeAudio"] = include
            let request = try ShareRequest(origin: server, payload: input)
            var selection = ShareSelection()
            let screen = source(window: false), launcher = source(), game = source()
            try selection.begin()
            XCTAssertEqual(selection.select(screen, request: request), .publish(.start, .off))
            XCTAssertTrue(selection.commit(screen))
            try selection.begin()
            XCTAssertEqual(selection.select(launcher, request: request), .publish(.source, include ? .windowApp : .off))
            selection.cancel()
            XCTAssertEqual(selection.source, screen)
            XCTAssertEqual(selection.revision, 1)
            try selection.begin()
            XCTAssertEqual(selection.select(launcher, request: request), .publish(.source, include ? .windowApp : .off))
            XCTAssertTrue(selection.commit(launcher))
            XCTAssertEqual(selection.revision, 2)
            XCTAssertTrue(selection.commit(game))
            XCTAssertFalse(selection.commit(game)) // Resume
            XCTAssertEqual(selection.revision, 3)
            try selection.begin()
            XCTAssertEqual(selection.select(source(window: false), request: request), .publish(.source, .off))
            XCTAssertEqual(selection.source, game)
            XCTAssertEqual(selection.revision, 3)
        }
    }

    func testDisplayPrivacyPrecedesCommitWithoutChangingPageSummary() throws {
        let request = try ShareRequest(origin: server, payload: payload)
        var selection = ShareSelection()
        let window = source(), screen = source(window: false)
        XCTAssertFalse(selection.blocksGameOverlay)
        try selection.begin()
        _ = selection.select(window, request: request)
        XCTAssertTrue(selection.commit(window))
        XCTAssertFalse(selection.redactsNotifications(paused: false, applying: false))
        try selection.begin()
        _ = selection.select(screen, request: request)
        XCTAssertTrue(selection.blocksGameOverlay)
        XCTAssertFalse(selection.screen)
        XCTAssertTrue(selection.redactsNotifications(paused: true, applying: true))
        selection.cancel()
        XCTAssertFalse(selection.blocksGameOverlay)
        try selection.begin()
        _ = selection.select(screen, request: request)
        XCTAssertTrue(selection.commit(screen))
        XCTAssertTrue(selection.screen)
        XCTAssertTrue(selection.redactsNotifications(paused: false, applying: false))
        XCTAssertFalse(selection.redactsNotifications(paused: true, applying: false))
        XCTAssertTrue(selection.redactsNotifications(paused: true, applying: true)) // Resume
        try selection.begin()
        _ = selection.select(window, request: request)
        XCTAssertTrue(selection.screen)
        XCTAssertTrue(selection.blocksGameOverlay)
        XCTAssertTrue(selection.commit(window))
        XCTAssertFalse(selection.screen)
        XCTAssertFalse(selection.blocksGameOverlay)
    }

    func testChangeNeedsCurrentStartRevisionAndMuteState() throws {
        let request = try ShareRequest(origin: server, payload: payload)
        var action: [String: Any] = ["startId": request.startID, "sourceRevision": 1, "change": "preview"]
        func change(_ revision: Int = 1) throws -> String {
            try request.change(action, revision: revision, muted: false)
        }
        XCTAssertEqual(try change(), "preview")
        XCTAssertThrowsError(try change(2))
        action["change"] = "source"
        action["startId"] = UUID().uuidString
        XCTAssertThrowsError(try change())
        action["startId"] = request.startID
        XCTAssertEqual(try change(), "source")
        action["sourceRevision"] = 0
        XCTAssertThrowsError(try change(0))
        for bad in [true, "1", NSNull(), 1.1, Double.greatestFiniteMagnitude, Double.nan, Double.infinity] as [Any] {
            action["sourceRevision"] = bad
            XCTAssertThrowsError(try change())
        }
        action["sourceRevision"] = 1.0
        action["change"] = "mute"
        XCTAssertThrowsError(try change())
        action["muted"] = 0
        XCTAssertThrowsError(try change())
        action["muted"] = true
        XCTAssertThrowsError(try change())
        action["muted"] = false
        XCTAssertEqual(try change(), "mute")
    }

    func testNativeEndpointBelongsToPresence() throws {
        var input = payload
        input["nativeHost"] = "unused.example"
        let request = try ShareRequest(origin: server, payload: input)
        XCTAssertEqual(request.room, "Studio")
        let config = try request.configuration(presence: ["native_host": "2001:db8::1",
            "native_port": 4111, "streaming_version": 1], settings: request.settings, audio: false)
        XCTAssertEqual(config["host"] as? String, "[2001:db8::1]:4111")
        XCTAssertEqual(config["audioLane"] as? Bool, true)
        XCTAssertEqual(config["audioEnabled"] as? Bool, false)
        let legacy = try request.configuration(presence: [:], settings: request.settings, audio: false)
        XCTAssertEqual(legacy["host"] as? String, "noise.example:47990")
        XCTAssertEqual(legacy["audioLane"] as? Bool, false)
        for presence: [String: Any] in [["native_port": 65536], ["native_host": "::1"],
                                       ["native_port": false], ["native_host": "bad/path"]] {
            XCTAssertThrowsError(try request.configuration(presence: presence, settings: request.settings, audio: false))
        }
        let local = try ShareRequest(origin: URL(string: "http://[::1]:8080")!, payload: input)
        XCTAssertTrue(local.local)
    }

    func testInvalidRequestNeverStartsPicker() {
        for (field, value) in ["startId": "invalid", "channel": 1.5, "track": true, "audioTrack": 21,
                               "session": "", "pin": "123", "fps": 121, "resolution": 0, "kbps": -1] as [String: Any] {
            var input = payload
            input[field] = value
            XCTAssertThrowsError(try ShareRequest(origin: server, payload: input), field)
        }
    }

    func testAutoRequiresCompletePositiveRemoteReports() throws {
        func preview(_ states: [String], truncated: Bool = false) -> [String: Any] {
            ["codec": "h265", "decoder_truncated": truncated,
             "decoders": states.map { ["state": $0] }]
        }
        XCTAssertFalse(ShareRequest.canUseHEVC(preview(["hardware", "software"])))
        for unavailable in [preview([]), preview(["unknown"]), preview(["hardware", "unsupported"]),
                            preview(["hardware"], truncated: true), [:]] {
            XCTAssertFalse(ShareRequest.canUseHEVC(unavailable))
        }
        XCTAssertTrue(ShareRequest.canUseHEVC(preview(["hardware", "hardware"])))
    }

    func testCodecSurvivesQualityChangesAndMatchesPublisher() throws {
        var input = payload
        input["codec"] = "h264"
        let high = CaptureSettings(maxWidth: 2560, maxHeight: 1440)
        XCTAssertFalse(try ShareRequest(origin: server, payload: input).considerHEVC(high))
        input["codec"] = "h265"
        XCTAssertTrue(try ShareRequest(origin: server, payload: input).considerHEVC(CaptureSettings()))
        let request = try ShareRequest(origin: server, payload: payload)
        XCTAssertFalse(request.considerHEVC(CaptureSettings()))
        XCTAssertTrue(request.considerHEVC(high))
        XCTAssertFalse(CaptureVideoPipeline.useRealtimeHEVC(width: 2560, height: 1440, fps: 60))
        XCTAssertTrue(CaptureVideoPipeline.useRealtimeHEVC(width: 2560, height: 1440, fps: 120))
        XCTAssertTrue(CaptureVideoPipeline.useRealtimeHEVC(width: 3840, height: 2160, fps: 60))
        for codec in [CaptureVideoCodec.h264, .h265] {
            for preset in QualityPreset.choices(CaptureSettings(codec: codec)) {
                let config = try request.configuration(presence: [:], settings: preset.settings, audio: false)
                XCTAssertEqual(config["codec"] as? String, codec.rawValue)
            }
        }
    }

    func testProbedHEVCStillMatchesHighPreset() {
        let mode = HardwareEncoderMode(width: 2560, height: 1440, fps: 60, lowLatency: true)
        let live = CaptureSettings(maxWidth: 2560, maxHeight: 1440, framesPerSecond: 60,
                                   bitrateKbps: 15000, showsCursor: false, codec: .h265, hevcProbe: mode)
        XCTAssertEqual(QualityPreset.choices(live).first { $0.settings == live }?.name, "High")
    }

    func testMetadataMatchesServerContract() {
        let initial = SharePublication(window: true, rate: 8000)
        let update = SharePublication(window: true, rate: 15000)
        XCTAssertNotEqual(initial, update)
        let fields = update.fields(track: 21, generation: 7)
        XCTAssertEqual(fields["title"] as? String, "Window")
        XCTAssertEqual(fields["requested_kbps"] as? Int, 15000)
        XCTAssertEqual(fields["generation"] as? Int, 7)
        XCTAssertEqual(fields["op"] as? String, "set_publication")
        XCTAssertEqual(SharePublication(window: false, rate: 8000)
            .fields(track: 21, generation: 7)["title"] as? String, "Screen")
    }

    @MainActor
    func testLockRejectsStartBeforePicker() async {
        let service = MacServices(origin: server, emit: { _ in XCTFail("No share should start") },
                                  isIdle: { true }, changed: {})
        service.lock()
        do {
            _ = try await service.handle("shareStart", payload)
            XCTFail("Share started under lock")
        } catch MacRequestError.busy {} catch { XCTFail("Unexpected error \(error)") }
        XCTAssertFalse(service.active)
    }

    // Exercise the real encoder without requesting capture or reading any display pixels.
    func testSyntheticFrameThroughVideoToolbox() throws {
        let shared = CaptureEngine.Shared()
        let gate = shared.gate
        let generation = gate.arm()
        let received = expectation(description: "Initial H.264 keyframe")
        let pipeline = CaptureVideoPipeline(generation: generation, settings: CaptureSettings(), gate: gate,
            sink: { packet in
                XCTAssertTrue(packet.isKeyframe)
                XCTAssertEqual(packet.generation, generation)
                XCTAssertEqual(packet.width, 640)
                XCTAssertEqual(packet.height, 360)
                XCTAssertTrue(packet.data.starts(with: [0, 0, 0, 1]))
                received.fulfill()
            }, onEncoder: { info in
                print("Synthetic frame hardware encoder: \(info.isHardware)")
            }, onFailure: { error in XCTFail(error) })
        defer { gate.close(); pipeline.invalidate() }
        var image: CVPixelBuffer?
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
        XCTAssertEqual(CVPixelBufferCreate(nil, 640, 360, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                           attrs, &image), kCVReturnSuccess)
        let frame = try XCTUnwrap(image)
        CVPixelBufferLockBaseAddress(frame, [])
        for plane in 0..<2 {
            memset(CVPixelBufferGetBaseAddressOfPlane(frame, plane)!, plane == 0 ? 16 : 128,
                   CVPixelBufferGetBytesPerRowOfPlane(frame, plane) * CVPixelBufferGetHeightOfPlane(frame, plane))
        }
        CVPixelBufferUnlockBaseAddress(frame, [])
        XCTAssertTrue(gate.open(generation))
        // The helper grants less bandwidth after pipeline creation but
        // before ScreenCaptureKit has completed the first start.
        shared.setBitrate(3000)
        shared.setPipeline(pipeline)
        pipeline.queue.sync { XCTAssertEqual(pipeline.bitrateKbps, 3000) }
        pipeline.activate()
        pipeline.queue.sync { pipeline.submit(frame, at: CMClockGetTime(CMClockGetHostTimeClock())) }
        wait(for: [received], timeout: 10)
        shared.setBitrate(6000)
        pipeline.queue.sync { XCTAssertEqual(pipeline.bitrateKbps, 6000) }
    }
}
