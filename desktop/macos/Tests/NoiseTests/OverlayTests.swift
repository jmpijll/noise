import AppKit
import XCTest
@testable import Noise

final class OverlayTests: XCTestCase {
    let a = ServerAddress("a.example")!.origin
    let b = ServerAddress("b.example")!.origin
    let row: [String: Any] = ["id": 1, "name": "Mira", "muted": false, "speaking": true]

    func testBridgeGates() throws {
        XCTAssertTrue(MacBridgeScript.features.contains("gameOverlay"))
        let report = try MacBridgeCall(body: ["method": "reportGameOverlay", "payload": #"{"members":[]}"#])
        let read = try MacBridgeCall(body: ["method": "gameOverlay", "payload": "{}"])
        let write = try MacBridgeCall(body: ["method": "gameOverlay", "payload": #"{"corner":"off"}"#])
        var action = HostUserAction()
        func check(_ call: MacBridgeCall, _ sender: ServerOrigin, _ voice: ServerOrigin?, locked: Bool = false) throws {
            try call.authorize(from: sender, shown: a, voice: voice, locked: locked, userAction: &action, now: 10)
        }
        try check(report, b, b)
        XCTAssertThrowsError(try check(report, a, b))
        XCTAssertThrowsError(try check(report, a, nil))
        XCTAssertThrowsError(try check(report, b, b, locked: true))
        try check(read, b, nil, locked: true)
        XCTAssertThrowsError(try check(write, a, nil))
        action.record(b, at: 9)
        XCTAssertThrowsError(try check(write, b, b))
        action.record(a, at: 9)
        XCTAssertThrowsError(try check(write, a, b, locked: true))
        try check(write, a, b)
        XCTAssertThrowsError(try check(write, a, b))
    }

    func testSettings() throws {
        let suite = "noise.overlay.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertEqual(OverlayCorner.saved(in: defaults), .off)
        for corner in OverlayCorner.allCases {
            try OverlayCorner.setting(["corner": corner.rawValue]).save(to: defaults)
            XCTAssertEqual(OverlayCorner.saved(in: defaults), corner)
        }
        for bad: [String: Any] in [[:], ["corner": 1], ["corner": "left"], ["corner": "off", "x": true]] {
            XCTAssertThrowsError(try OverlayCorner.setting(bad))
        }
    }

    func testInvalidMembers() throws {
        func reject(_ key: String, _ value: Any) {
            var bad = row
            bad[key] = value
            XCTAssertThrowsError(try OverlayMember.roster(["members": [bad]], previous: []), key)
        }
        for id: Any in [0, -1, 1.5, true, "1", NSNull(), 1e19, Double.nan, Double.infinity,
                        -Double.infinity, UInt64.max, 9_007_199_254_740_992] as [Any] { reject("id", id) }
        for name in ["", " ", "A\nB", "\u{0}", "A\u{85}", "\u{202e}a", String(repeating: "🙂", count: 49)] {
            reject("name", name)
        }
        reject("muted", 0)
        reject("speaking", 1)
        reject("extra", false)
        reject("avatar", NSNull())
        reject("avatar", String(repeating: "!", count: 5464))
        for size in [1, 4095, 4097, 4098] { reject("avatar", Data(count: size).base64EncodedString()) }
        let nine = (1...9).map { id in row.merging(["id": id]) { _, new in new } }
        for bad: [String: Any] in [[:], ["members": 1], ["members": [row, row]], ["members": nine],
                                   ["members": [[:]]], ["members": [], "other": 1]] {
            XCTAssertThrowsError(try OverlayMember.roster(bad, previous: []))
        }
        for id in ["1e300", "1e9999", "-1e100", "18446744073709551616", "false", "0.5"] {
            let text = #"{"members":[{"id":\#(id),"name":"A","muted":false,"speaking":true}]}"#
            XCTAssertThrowsError(try OverlayMember.roster(MacBridgeCall(body: [
                "method": "reportGameOverlay", "payload": text
            ]).payload, previous: []))
        }
    }

    func testLeaseAndAvatars() throws {
        var state = OverlayState(corner: .off)
        let image = Data(repeating: 73, count: 4096)
        var first = row
        first["avatar"] = image.base64EncodedString()
        first["muted"] = true
        var second = row
        second["id"] = 2
        func send(_ rows: [[String: Any]], _ time: Double) throws {
            try state.report(["members": rows], from: a, now: time)
        }
        try send([row], 0)
        XCTAssertNil(state.nextWake(now: 0, sharingDisplay: false))
        state.corner = .bottomRight
        try send([first, second], 1)
        XCTAssertFalse(try XCTUnwrap(state.members.first).speaking)
        try send([second, row], 6)
        XCTAssertEqual(state.members.map(\.avatar), [nil, image])
        XCTAssertTrue(try XCTUnwrap(state.members.last).speaking)
        XCTAssertEqual(state.nextWake(now: 7, sharingDisplay: false), 0.4)
        XCTAssertEqual(state.nextWake(now: 7, sharingDisplay: true), 15)
        XCTAssertThrowsError(try send([row, row], 19))
        XCTAssertEqual(state.nextWake(now: 21.75, sharingDisplay: false), 0.25)
        XCTAssertNil(state.nextWake(now: 22, sharingDisplay: false))
        XCTAssertNil(state.owner)
        XCTAssertTrue(state.members.isEmpty)
        try send([first], 23)
        first["avatar"] = ""
        try send([first], 24)
        XCTAssertNil(state.members.first?.avatar)
        try send([], 25)
        XCTAssertNil(state.nextWake(now: 25, sharingDisplay: false))
        try send([row], 26)
        state.corner = .off
        XCTAssertNil(state.nextWake(now: 26, sharingDisplay: false))
    }

    @MainActor
    func testDisplayShareAndVoiceHandoff() throws {
        // With a whole display selected the controller must never look for a game or open a panel.
        let overlay = GameOverlay(corner: .topLeft)
        defer { overlay.clear() }
        try overlay.report(["members": [row]], from: a, sharingDisplay: true)
        overlay.reconcile(voice: a, sharingDisplay: true)
        XCTAssertTrue(overlay.active)
        overlay.reconcile(voice: b, sharingDisplay: true)
        XCTAssertFalse(overlay.active)
        try overlay.report(["members": [row]], from: b, sharingDisplay: true)
        overlay.reconcile(voice: nil, sharingDisplay: true)
        XCTAssertFalse(overlay.active)
        XCTAssertTrue(CaptureSourceResolver.isNoise(getpid(), nil, []))
        XCTAssertTrue(CaptureSourceResolver.isNoise(1234, "test.noise", ["test.noise"]))
    }

    func testGameRules() {
        func kind(_ exe: String, _ id: String? = nil) -> GameRules.Kind {
            GameRules.classify(bundle: id, executable: exe, pid: 10) { _ in nil }
        }
        for file in ["League of Legends", "WoW", "Stardew Valley", "/games/Dota2", "BG3.exe", "Factorio"] {
            XCTAssertEqual(kind(file), .game)
        }
        XCTAssertEqual(kind("Client", "com.blizzard.Hearthstone"), .game)
        XCTAssertEqual(kind("NewGame"), .unknown)
        for file in ["Noise", "Finder", "Safari", "Firefox", "Google Chrome", "Code", "Xcode", "Discord", "IINA",
                     "QuickTime Player", "steam_osx", "Battle.net", "LeagueClient", "PrismLauncher", "java", ""] {
            XCTAssertEqual(kind(file), .excluded, file)
        }
        XCTAssertEqual(kind("Hades", "com.apple.Safari"), .excluded)
        XCTAssertEqual(kind("Main", "com.jmpijll.noise"), .excluded)
        XCTAssertEqual(GameRules.classify(bundle: nil, executable: "java", pid: 10) {
            $0 == 10 ? (9, "sh") : (8, "/apps/PrismLauncher")
        }, .game)
        XCTAssertEqual(GameRules.classify(bundle: nil, executable: "java", pid: 10) { _ in
            (8, "/Applications/Minecraft.app/Contents/MacOS/launcher")
        }, .game)
        XCTAssertEqual(GameRules.classify(bundle: nil, executable: "java", pid: 10) { _ in (10, "Minecraft") }, .excluded)
        XCTAssertEqual(GameRules.classify(bundle: nil, executable: "java", pid: 10) {
            ($0 + 1, $0 == 18 ? "Minecraft" : "sh")
        }, .excluded)
    }

    func testPlacement() {
        let main = CGRect(x: 0, y: 0, width: 1440, height: 900)
        let left = CGRect(x: -1280, y: 100, width: 1280, height: 800)
        let above = CGRect(x: 0, y: 900, width: 1200, height: 800)
        let screens = [main, left, above].map {
            OverlayScreen(frame: $0, visible: CGRect(x: $0.minX, y: $0.minY + 50, width: $0.width, height: $0.height - 74),
                          insets: NSEdgeInsets(top: 32, left: 0, bottom: 0, right: 0))
        }
        func place(_ rect: CGRect, _ corner: OverlayCorner, _ kind: GameRules.Kind = .game) -> CGRect? {
            OverlayScreen.placement(quartz: rect, screens: screens, kind: kind, corner: corner, count: 9)
        }
        XCTAssertEqual(place(main, .topLeft, .unknown), CGRect(x: 18, y: 498, width: 184, height: 352))
        XCTAssertEqual(place(main, .bottomRight)?.origin, CGPoint(x: 1238, y: 68))
        XCTAssertEqual(place(left.offsetBy(dx: 0, dy: -100), .topRight)?.origin, CGPoint(x: -202, y: 498))
        XCTAssertEqual(place(CGRect(x: 0, y: -800, width: 1200, height: 800), .bottomLeft)?.origin, CGPoint(x: 18, y: 968))
        let small = CGRect(x: -300, y: 100, width: 400, height: 140)
        XCTAssertEqual(place(small, .topLeft), CGRect(x: -282, y: 694, width: 184, height: 88))
        XCTAssertNil(place(small, .topLeft, .unknown))
        XCTAssertNil(place(main.insetBy(dx: 0, dy: 1), .topLeft, .unknown))
        XCTAssertNil(place(main, .topLeft, .excluded))
        XCTAssertNil(place(main, .off))
        XCTAssertNil(place(CGRect(x: 0, y: 0, width: 219, height: 500), .topLeft))
        XCTAssertNil(place(.infinite, .topLeft))
    }
}

extension OverlayTests {
    @MainActor
    func testOffscreenRows() throws {
        let view = OverlayView(frame: CGRect(x: 0, y: 0, width: 184, height: 352))
        let names = ["Mira", "Ellis", "Indigo the Incredibly Long Name", "Rowan", "Nova", "Ash", "Kit", "Ori"]
        let colors: [[UInt8]] = [[245, 175, 90], [174, 159, 255], [101, 193, 230], [0, 0, 0],
                                 [237, 130, 131], [108, 199, 173], [252, 206, 117], [150, 169, 234]]
        view.members = names.enumerated().map { i, name in
            var data = Data()
            for y in 0..<32 {
                for x in 0..<32 {
                    let eye = (11...15).contains(y) && (abs(x - 10) < 2 || abs(x - 21) < 2)
                    let smile = (19...20).contains(y) && abs(x - 16) < 4
                    data.append(contentsOf: eye || smile ? [35, 29, 47] : colors[i])
                    data.append(255)
                }
            }
            return OverlayMember(id: i + 1, name: name, muted: i == 1, speaking: i == 0, avatar: i == 3 ? nil : data)
        }
        for (scale, theme) in [(1, "light"), (1, "dark"), (2, "light"), (2, "dark")] {
            let w = 220 * scale, h = 388 * scale
            let cg = try XCTUnwrap(CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                             space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                             bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
            let old = NSGraphicsContext.current
            NSGraphicsContext.current = NSGraphicsContext(cgContext: cg, flipped: true)
            cg.saveGState()
            cg.translateBy(x: CGFloat(18 * scale), y: CGFloat(h - 18 * scale))
            cg.scaleBy(x: CGFloat(scale), y: -CGFloat(scale))
            view.draw(view.bounds)
            cg.restoreGState()
            NSGraphicsContext.current = old
            let data = try XCTUnwrap(cg.data).assumingMemoryBound(to: UInt8.self)
            func pixel(_ x: Int, _ y: Int) -> [UInt8] {
                let p = ((y + 18) * w + x + 18) * scale * 4
                return (0...3).map { data[p + $0] }
            }
            XCTAssertEqual(pixel(0, 0), [0, 0, 0, 0])
            XCTAssertEqual(pixel(39, 22), [77, 212, 138, 255])
            XCTAssertNotEqual(pixel(39, 66), pixel(39, 22))
            XCTAssertEqual(pixel(22, 22), colors[0] + [255])
            XCTAssertTrue((49..<83).contains { pixel($0, 22)[1] > 170 })
            guard let dir = ProcessInfo.processInfo.environment["NOISE_OVERLAY_PNG"] else { continue }
            cg.setBlendMode(.destinationOver)
            cg.setFillColor(gray: theme == "light" ? 0.96 : 0.12, alpha: 1)
            cg.fill(CGRect(x: 0, y: 0, width: w, height: h))
            let rep = NSBitmapImageRep(cgImage: try XCTUnwrap(cg.makeImage()))
            let png = try XCTUnwrap(rep.representation(using: .png, properties: [:]))
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent("overlay-\(theme)-\(scale)x.png"))
        }
    }
}
