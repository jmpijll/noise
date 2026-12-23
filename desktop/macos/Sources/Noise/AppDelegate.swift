import AppKit

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private let host = HostCoordinator()
    private lazy var menu = MenuMain(host: host)

    func applicationDidFinishLaunching(_ notification: Notification) {
        menu.install()
        host.start()
    }

    /// Closing the window keeps the call (W165). Only Quit ends it.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        host.bringToFront()
        return false
    }

    func applicationDidBecomeActive(_ notification: Notification) { host.activeChanged() }
    func applicationDidResignActive(_ notification: Notification) { host.activeChanged() }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard host.prepareToQuit() else { return .terminateNow }
        // Let the page tell its server. Closing the web view ends the call regardless.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { sender.reply(toApplicationShouldTerminate: true) }
        return .terminateLater
    }

    func applicationWillTerminate(_ notification: Notification) { host.finishQuit() }
}
