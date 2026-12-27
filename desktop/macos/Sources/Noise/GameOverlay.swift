import AppKit

@MainActor
private final class OverlayPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    let overlay = OverlayView()

    init(frame: CGRect) {
        super.init(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        animationBehavior = .none
        ignoresMouseEvents = true
        hidesOnDeactivate = false
        isExcludedFromWindowsMenu = true
        sharingType = .none
        level = .statusBar
        collectionBehavior = [.canJoinAllSpaces, .canJoinAllApplications, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        contentView = overlay
    }
}

@MainActor
final class GameOverlay: NSObject {
    private var state: OverlayState
    private var panel: OverlayPanel?
    private var timer: Timer?
    private var sharingDisplay = false
    var corner: OverlayCorner { state.corner }
    var active: Bool { state.owner != nil }
    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    init(corner: OverlayCorner) { state = OverlayState(corner: corner) }

    func configure(_ corner: OverlayCorner) {
        state.corner = corner
        if timer != nil { wake() }
    }

    func report(_ payload: [String: Any], from origin: ServerOrigin, sharingDisplay: Bool) throws {
        guard corner != .off else { return }
        let count = state.members.count
        try state.report(payload, from: origin, now: now)
        if count != state.members.count || sharingDisplay != self.sharingDisplay {
            self.sharingDisplay = sharingDisplay
            wake()
        } else {
            panel?.overlay.members = state.members
        }
    }

    func reconcile(voice: ServerOrigin?, sharingDisplay: Bool) {
        if state.owner != voice { clear() }
        else if self.sharingDisplay != sharingDisplay {
            self.sharingDisplay = sharingDisplay
            wake()
        }
    }

    func clear() {
        guard timer != nil else { return }
        state.clear()
        timer?.invalidate()
        timer = nil
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        hide()
    }

    @objc private func hide() {
        panel?.orderOut(nil)
        panel = nil
    }

    private func wake() {
        guard let delay = state.nextWake(now: now, sharingDisplay: sharingDisplay) else { return clear() }
        if timer == nil {
            let center = NSWorkspace.shared.notificationCenter
            for name in [NSWorkspace.didActivateApplicationNotification, NSWorkspace.activeSpaceDidChangeNotification] {
                center.addObserver(self, selector: #selector(hide), name: name, object: nil)
            }
        }
        timer?.invalidate()
        let next = Timer(timeInterval: delay, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.wake() }
        }
        timer = next
        RunLoop.main.add(next, forMode: .common)
        guard !sharingDisplay, let frame = placement() else { return hide() }
        let window = panel ?? OverlayPanel(frame: frame)
        if window.frame != frame { window.setFrame(frame, display: false) }
        window.overlay.members = state.members
        if !window.isVisible { window.orderFrontRegardless() }
        panel = window
    }

    private func placement() -> CGRect? {
        guard let app = NSWorkspace.shared.frontmostApplication, !app.isHidden, !app.isTerminated,
              app.processIdentifier != getpid(), let path = app.executableURL?.path else { return nil }
        let pid = app.processIdentifier
        let kind = GameRules.classify(bundle: app.bundleIdentifier, executable: path, pid: pid)
        guard kind != .excluded,
              let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
                as? [[String: Any]],
              let window = list.first(where: {
                  ($0[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == pid &&
                  ($0[kCGWindowLayer as String] as? Int) == 0 && ($0[kCGWindowAlpha as String] as? Double ?? 0) > 0
              }), let bounds = CaptureObservation.windowFrame(window) else { return nil }
        let screens = NSScreen.screens.map { OverlayScreen(frame: $0.frame, visible: $0.visibleFrame, insets: $0.safeAreaInsets) }
        return OverlayScreen.placement(quartz: bounds, screens: screens, kind: kind, corner: corner, count: state.members.count)
    }
}
