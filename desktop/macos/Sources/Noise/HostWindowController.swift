import AppKit

@MainActor
final class HostWindowController: NSObject, NSWindowDelegate {
    let window: NSWindow
    let bar = HostServerBar()
    let launcher = HostLauncherView()
    let problem = HostProblemView()
    /// The window was closed. Noise keeps running (W165).
    var closed: () -> Void = {}
    private let content = NSView()
    private weak var current: NSView?
    private var closingFullScreen = false
    private var waitingAlerts: [NSAlert] = []

    override init() {
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1180, height: 760),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        window.title = "Noise"
        window.minSize = NSSize(width: 820, height: 560)
        window.collectionBehavior = .fullScreenPrimary
        window.tabbingMode = .disallowed
        window.contentView = content
        window.delegate = self
        window.addTitlebarAccessoryViewController(bar)
        window.center()
        window.setFrameAutosaveName("NoiseMain")
    }

    func bringToFront() {
        NSApp.activate(ignoringOtherApps: true)
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
    }

    /// Shows one view. The others stay loaded.
    func show(_ view: NSView, problem issue: PageProblem?, title: String) {
        window.title = title
        add(view)
        if current !== view {
            bar.isHidden = view === launcher
            window.titleVisibility = view === launcher ? .hidden : .visible
            content.subviews.forEach { $0.isHidden = $0 !== view }
            // Its Return and Escape buttons must not act behind a page.
            if view !== launcher { launcher.removeFromSuperview() }
            current = view
            if view === launcher { launcher.focus() } else { window.makeFirstResponder(view) }
        }
        guard let issue else {
            if problem.superview != nil {
                problem.removeFromSuperview()
                view.isHidden = false
                if view === launcher { launcher.focus() } else { window.makeFirstResponder(view) }
            }
            return
        }
        problem.show(issue)
        add(problem)
        problem.isHidden = false
        view.isHidden = true
    }

    private func add(_ view: NSView) {
        guard view.superview !== content else { return }
        // WebKit holds the page in its own window during a full-screen stream.
        // Taking it back would empty that window.
        guard view.window == nil || view.window === window else { return }
        view.frame = content.bounds
        view.autoresizingMask = [.width, .height]
        content.addSubview(view)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if window.styleMask.contains(.fullScreen) {
            // Hiding a full-screen window leaves an empty space behind.
            closingFullScreen = true
            window.toggleFullScreen(nil)
        } else {
            hide()
        }
        return false
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        guard closingFullScreen else { return }
        closingFullScreen = false
        hide()
    }

    /// Shows an alert once this window has the keyboard, so it never takes focus.
    func presentWhenKey(_ alert: NSAlert) {
        waitingAlerts.append(alert)
        presentWaiting()
    }

    func windowDidBecomeKey(_ notification: Notification) { presentWaitingSoon() }
    func windowDidEndSheet(_ notification: Notification) { presentWaitingSoon() }

    /// After AppKit has finished changing the key window or its sheet.
    private func presentWaitingSoon() {
        DispatchQueue.main.async { [weak self] in self?.presentWaiting() }
    }

    private func presentWaiting() {
        guard !waitingAlerts.isEmpty, NSApp.isActive, window.isKeyWindow, window.attachedSheet == nil else { return }
        waitingAlerts.removeFirst().beginSheetModal(for: window, completionHandler: nil)
    }

    private func hide() {
        window.orderOut(nil)
        closed()
    }
}

/// Remembered page zoom for WebKit server views (W198). Pinch stays off.
struct HostZoom: Equatable {
    static let steps: [Double] = [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0]
    static let defaultFactor: Double = 1.0
    static let minFactor: Double = 0.8
    static let maxFactor: Double = 2.0
    static let defaultsKey = "noise.pageZoom.v1"

    private(set) var factor: Double

    init(factor: Double = Self.defaultFactor) {
        self.factor = Self.clamped(factor)
    }

    init(defaults: UserDefaults) {
        let raw: Double?
        if let number = defaults.object(forKey: Self.defaultsKey) as? NSNumber,
           CFGetTypeID(number) != CFBooleanGetTypeID() {
            raw = number.doubleValue
        } else {
            raw = nil
        }
        self.init(factor: raw ?? Self.defaultFactor)
    }

    static func clamped(_ value: Double) -> Double {
        guard value.isFinite else { return defaultFactor }
        return min(maxFactor, max(minFactor, value))
    }

    var canZoomIn: Bool { factor < Self.maxFactor - 0.001 }
    var canZoomOut: Bool { factor > Self.minFactor + 0.001 }
    var canReset: Bool { abs(factor - Self.defaultFactor) > 0.001 }

    @discardableResult
    mutating func zoomIn() -> Bool {
        guard let next = Self.steps.first(where: { $0 > factor + 0.001 }) else { return false }
        factor = next
        return true
    }

    @discardableResult
    mutating func zoomOut() -> Bool {
        guard let next = Self.steps.last(where: { $0 < factor - 0.001 }) else { return false }
        factor = next
        return true
    }

    @discardableResult
    mutating func reset() -> Bool {
        guard canReset else { return false }
        factor = Self.defaultFactor
        return true
    }

    func save(to defaults: UserDefaults) {
        defaults.set(factor, forKey: Self.defaultsKey)
    }
}
