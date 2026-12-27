import AppKit
import XCTest
@testable import Noise

@MainActor
final class LauncherRenderTests: XCTestCase {
    // Render the actual controls directly. No application, window or screen capture.
    private func render(_ view: NSView, name: String, dark: Bool = true, scale: Int = 2) throws {
        XCTAssertNil(view.window)
        let appearance = try XCTUnwrap(NSAppearance(named: dark ? .darkAqua : .aqua))
        view.appearance = appearance
        view.layoutSubtreeIfNeeded()
        guard let dir = ProcessInfo.processInfo.environment["NOISE_LAUNCHER_PNG"] else { return }
        let w = Int(view.bounds.width) * scale, h = Int(view.bounds.height) * scale
        let cg = try XCTUnwrap(CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                         space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                         bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        cg.setFillColor(gray: dark ? 0.12 : 0.97, alpha: 1)
        cg.fill(CGRect(x: 0, y: 0, width: w, height: h))
        cg.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
        let old = NSGraphicsContext.current
        defer { NSGraphicsContext.current = old }
        func paint(_ node: NSView, flipped: Bool) {
            guard !node.isHidden, !node.bounds.isEmpty else { return }
            cg.saveGState()
            if node !== view { cg.translateBy(x: node.frame.minX, y: node.frame.minY) }
            if node.isFlipped != flipped {
                cg.translateBy(x: 0, y: node.bounds.height)
                cg.scaleBy(x: 1, y: -1)
            }
            cg.translateBy(x: -node.bounds.minX, y: -node.bounds.minY)
            cg.clip(to: node.bounds)
            NSGraphicsContext.current = NSGraphicsContext(cgContext: cg, flipped: node.isFlipped)
            node.draw(node.bounds)
            for child in node.subviews { paint(child, flipped: node.isFlipped) }
            cg.restoreGState()
        }
        appearance.performAsCurrentDrawingAppearance { paint(view, flipped: false) }
        let bitmap = NSBitmapImageRep(cgImage: try XCTUnwrap(cg.makeImage()))
        let png = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name + ".png"))
        XCTAssertNil(view.window)
    }

    private var style: LauncherStyle {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        return LauncherStyle(font: root.appendingPathComponent("assets/fonts/figtree/Figtree-Variable.woff2"),
                             mark: root.appendingPathComponent("assets/wordmark.svg"))
    }

    private func servers(_ count: Int) -> [LauncherServer] {
        let names = ["After Hours", "LAN Club", "Sunday Racers"]
        let hosts = ["afterhours.example", "lan.example", "sundayracers.example"]
        return (0..<count).map { i in
            let name = i < 3 ? names[i] : "Sunday Racers " + String(repeating: "Very long name ", count: 4) + "\(i)"
            let host = i < 3 ? hosts[i] : "server-\(i).example"
            let item = HostServerBar.Item(origin: ServerAddress(host)!.origin, name: name, shown: false, locked: i == 4,
                                          inCall: i == 0, sharing: i == 3, activity: HostUnread(dms: i == 1 ? 7 : 0))
            return LauncherServer(item: item, unavailable: i == 5)
        }
    }

    func testLauncher() throws {
        let style = style
        XCTAssertTrue(style.font(14).familyName?.contains("Figtree") == true)
        XCTAssertNotNil(style.mark)
        let view = HostLauncherView(style: style, version: "2.3.0")
        view.frame = CGRect(x: 0, y: 0, width: 820, height: 520)
        view.prepare(canGoBack: true)
        view.update(servers(3), busy: true)
        try render(view, name: "launcher", scale: 1)
        try render(view, name: "launcher-retina")
        try render(view, name: "launcher-light", dark: false, scale: 1)
        XCTAssertEqual(view.rows.count, 3)
        XCTAssertEqual(view.rows.first?.frame.width, 397)
        XCTAssertFalse(view.disclosure.expanded)
        view.setIdentity(LauncherIdentity(fingerprint: String(repeating: "0123abcd", count: 8), receipt: String(repeating: "0123abcd", count: 8)))
        XCTAssertTrue(view.disclosure.expanded)
        view.updateState = .available("2.3.1")
        view.frame.size.height = 584
        try render(view, name: "expanded", scale: 1)
        view.prepare(canGoBack: false)
        view.updateState = .idle
        view.update([], busy: false)
        try render(view, name: "empty", scale: 1)
        view.frame.size = CGSize(width: 440, height: 490)
        view.update(servers(40), busy: true)
        try render(view, name: "long", scale: 1)
        XCTAssertEqual(view.rows.count, 40)
        XCTAssertGreaterThan(view.field.frame.minY, try XCTUnwrap(view.rows.last).frame.maxY)
    }

    func testRowsPreserveIdentityFocusOrderAndAccessibleState() throws {
        let view = HostLauncherView(style: style, version: "2.3.0")
        view.frame.size = CGSize(width: 440, height: 490)
        XCTAssertTrue(view.initial === view.field)
        var list = servers(6)
        list[0].item.activity = HostUnread(mentions: 3)
        view.update(list, busy: true)
        view.layoutSubtreeIfNeeded()
        let row = view.rows[0]
        XCTAssertTrue(view.initial === row)
        let parent = try XCTUnwrap(view.field.superview)
        let padded = CGPoint(x: view.field.frame.minX - 6, y: view.field.frame.midY)
        XCTAssertTrue(parent.hitTest(parent.convert(padded, to: parent.superview)) === view.field)
        XCTAssertTrue(row.nextKeyView === row.more)
        XCTAssertTrue(row.more.nextKeyView === view.rows[1])
        XCTAssertTrue(view.rows.last?.more.nextKeyView === view.field)
        XCTAssertEqual(row.server.initials, "AH")
        XCTAssertEqual(view.rows.map(\.server.status), [.call, .count("7"), .quiet, .sharing, .locked, .retry])
        XCTAssertEqual(row.accessibilityLabel(), "After Hours, 3 unread, in voice, afterhours.example")
        XCTAssertTrue(row.more.accessibilityLabel()?.contains("After Hours") == true)
        var selected: ServerOrigin?
        view.select = { selected = $0 }
        view.field.stringValue = "typed.example"
        list[1].item.activity = HostUnread(dms: 100)
        list[2].item.activity = HostUnread(unread: true)
        view.update(list, busy: true)
        XCTAssertEqual(view.rows[1].server.status, .count("99+"))
        XCTAssertEqual(view.rows[2].server.status, .dot)
        view.update(Array(list.reversed()), busy: true)
        XCTAssertTrue(row === view.rows.last)
        XCTAssertEqual(view.field.stringValue, "typed.example")
        row.run()
        XCTAssertEqual(selected, list[0].item.origin)
        XCTAssertTrue(view.field.stringValue.isEmpty)
        view.update([], busy: false)
        XCTAssertNil(row.superview)
        XCTAssertNil(row.more.superview)
        XCTAssertTrue(view.initial === view.field)
    }

    func testOpenInviteAndEscape() throws {
        let view = HostLauncherView(style: style, version: "2.3.0")
        var address: ServerAddress?
        view.connect = { address = $0 }
        view.prepare(canGoBack: true)
        view.field.stringValue = "http://invalid.example"
        view.go.run()
        XCTAssertNil(address)
        let token = String(repeating: "a", count: 64) + "." + String(repeating: "B", count: 43)
        view.field.stringValue = "https://lan.example/#" + token
        view.go.run()
        XCTAssertEqual(address?.invite, token)
        XCTAssertEqual(address?.origin.host, "lan.example")
        XCTAssertTrue(view.field.stringValue.isEmpty)
        var returned = false
        view.back = { returned = true }
        let escape = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
            timestamp: 0, windowNumber: 0, context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}",
            isARepeat: false, keyCode: 53))
        XCTAssertTrue(view.performKeyEquivalent(with: escape))
        XCTAssertTrue(returned)
        returned = false
        view.prepare(canGoBack: false)
        XCTAssertFalse(view.performKeyEquivalent(with: escape))
        XCTAssertFalse(returned)
    }

    func testIdentityAttentionAndUpdateAvailability() {
        let view = HostLauncherView(style: style, version: "")
        let fingerprint = String(repeating: "1234abcd", count: 8)
        XCTAssertFalse(LauncherIdentity().canBackUp)
        view.setIdentity(LauncherIdentity(fingerprint: fingerprint))
        XCTAssertFalse(view.disclosure.expanded)
        view.setIdentity(LauncherIdentity(unavailable: true))
        XCTAssertTrue(view.disclosure.expanded)
        XCTAssertTrue(view.disclosure.isAccessibilityExpanded())
        view.disclosure.run()
        XCTAssertFalse(view.disclosure.expanded)
        var acknowledged: String?
        view.acknowledge = { acknowledged = $0 }
        view.setIdentity(LauncherIdentity(fingerprint: fingerprint, receipt: fingerprint))
        XCTAssertTrue(view.disclosure.expanded)
        XCTAssertNil(acknowledged)
        view.disclosure.run()
        XCTAssertEqual(acknowledged, fingerprint)
        XCTAssertFalse(view.disclosure.expanded)
        let update = LauncherUpdate.available("2.3.1")
        XCTAssertTrue(update.message(busy: true).contains("Finish your call"))
        XCTAssertFalse(update.canAct(busy: true))
        XCTAssertTrue(update.canAct(busy: false))
        XCTAssertFalse(LauncherUpdate.installing.canAct(busy: false))
        XCTAssertFalse(LauncherUpdate.checking.canAct(busy: false))
        XCTAssertTrue(LauncherUpdate.failed("Try again.").canAct(busy: false))
    }

    func testSecureFieldsKeepEditsOnMismatchAndClearOnExit() throws {
        let backup = IdentityForm(.backup, style: style)
        var reply: NSApplication.ModalResponse?
        backup.finish = { reply = $0 }
        backup.inputs[0].stringValue = "Only a test phrase"
        backup.inputs[1].stringValue = "Mistyped"
        backup.proceed.run()
        XCTAssertNil(reply)
        XCTAssertEqual(backup.inputs[0].stringValue, "Only a test phrase")
        try render(backup, name: "mismatch")
        backup.inputs[1].stringValue = backup.inputs[0].stringValue
        backup.proceed.run()
        XCTAssertEqual(reply, .OK)
        backup.clear()
        XCTAssertTrue(backup.inputs.allSatisfy { $0.stringValue.isEmpty })
        let restore = IdentityForm(.restore("LAN Club.noiseid"), style: style)
        reply = nil
        restore.finish = { reply = $0 }
        restore.proceed.run()
        XCTAssertNil(reply)
        restore.another?.run()
        XCTAssertEqual(reply, .continue)
        restore.cancel.run()
        XCTAssertEqual(reply, .cancel)
    }

    func testCompactIdentityForms() throws {
        let style = style
        let backup = IdentityForm(.backup, style: style)
        XCTAssertEqual(backup.inputs.count, 2)
        XCTAssertTrue(backup.initial === backup.inputs[0])
        try render(backup, name: "backup")
        backup.inputs.forEach { $0.stringValue = "synthetic" }
        backup.clear()
        XCTAssertTrue(backup.inputs.allSatisfy { $0.stringValue.isEmpty })
        let restore = IdentityForm(.restore("After Hours.noiseid"), style: style)
        XCTAssertEqual(restore.inputs.count, 1)
        XCTAssertNotNil(restore.another)
        try render(restore, name: "restore")
        let replace = IdentityForm(.replace(String(repeating: "1234abcd", count: 8),
                                            String(repeating: "5678efab", count: 8)), style: style)
        XCTAssertTrue(replace.inputs.isEmpty)
        XCTAssertTrue(replace.initial === replace.cancel)
        XCTAssertTrue(replace.proceed.keyEquivalent.isEmpty)
        try render(replace, name: "replace")
    }
}
