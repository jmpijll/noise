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

    override init() {
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1180, height: 760),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        window.title = "Noise"
        window.minSize = NSSize(width: 480, height: 480)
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
    func show(_ view: NSView, problem text: String?, title: String) {
        window.title = title
        add(view)
        if current !== view {
            content.subviews.forEach { $0.isHidden = $0 !== view }
            // Its Return and Escape buttons must not act behind a page.
            if view !== launcher { launcher.removeFromSuperview() }
            current = view
            if view === launcher { launcher.focus() } else { window.makeFirstResponder(view) }
        }
        guard let text else {
            if problem.superview != nil {
                problem.removeFromSuperview()
                view.isHidden = false
                window.makeFirstResponder(view)
            }
            return
        }
        problem.show(text)
        add(problem)
        problem.isHidden = false
        view.isHidden = true
    }

    private func add(_ view: NSView) {
        guard view.superview !== content else { return }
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

    private func hide() {
        window.orderOut(nil)
        closed()
    }
}
