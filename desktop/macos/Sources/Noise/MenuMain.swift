import AppKit

/// The app's main menu. Edit supplies the usual text shortcuts to the page.
@MainActor
final class MenuMain: NSObject, NSMenuDelegate, NSMenuItemValidation {
    private let host: HostCoordinator
    private let servers = NSMenu(title: "Server")

    init(host: HostCoordinator) {
        self.host = host
        super.init()
        servers.delegate = self
    }

    func install() {
        DesktopLog.shared.record(.started)
        let main = NSMenu()
        let app = NSMenu(title: "Noise")
        add(app, "About Noise", #selector(NSApplication.orderFrontStandardAboutPanel(_:)))
        app.addItem(.separator())
        add(app, "Settings…", #selector(openSettings), ",").target = self
        app.addItem(.separator())
        add(app, "Hide Noise", #selector(NSApplication.hide(_:)), "h")
        add(app, "Hide others", #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option])
        add(app, "Show all", #selector(NSApplication.unhideAllApplications(_:)))
        app.addItem(.separator())
        add(app, "Quit Noise", #selector(NSApplication.terminate(_:)), "q")

        let edit = NSMenu(title: "Edit")
        add(edit, "Undo", Selector(("undo:")), "z")
        add(edit, "Redo", Selector(("redo:")), "z", [.command, .shift])
        edit.addItem(.separator())
        add(edit, "Cut", #selector(NSText.cut(_:)), "x")
        add(edit, "Copy", #selector(NSText.copy(_:)), "c")
        add(edit, "Paste", #selector(NSText.paste(_:)), "v")
        add(edit, "Select all", #selector(NSText.selectAll(_:)), "a")

        let view = NSMenu(title: "View")
        add(view, "Reload", #selector(reload), "r").target = self
        view.addItem(.separator())
        add(view, "Actual size", #selector(resetZoom), "0").target = self
        add(view, "Zoom in", #selector(zoomIn), "+").target = self
        add(view, "Zoom out", #selector(zoomOut), "-").target = self
        view.addItem(.separator())
        add(view, "Enter full screen", #selector(NSWindow.toggleFullScreen(_:)), "f", [.command, .control])

        let window = NSMenu(title: "Window")
        add(window, "Minimize", #selector(NSWindow.performMiniaturize(_:)), "m")
        add(window, "Zoom", #selector(NSWindow.performZoom(_:)))
        add(window, "Close", #selector(NSWindow.performClose(_:)), "w")

        let help = NSMenu(title: "Help")
        add(help, "Noise help", #selector(openHelp)).target = self
        add(help, "Show log in Finder", #selector(showLog)).target = self

        for menu in [app, edit, view, servers, window, help] {
            let item = NSMenuItem(title: menu.title, action: nil, keyEquivalent: "")
            item.submenu = menu
            main.addItem(item)
        }
        NSApp.mainMenu = main
        NSApp.windowsMenu = window
        NSApp.helpMenu = help
        menuNeedsUpdate(servers)
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        guard menu === servers else { return }
        menu.removeAllItems()
        for (index, server) in host.savedServers.enumerated() {
            let clean = HostText.line(server.name, 80)
            let name = clean.isEmpty ? server.origin : clean
            let title = server.needsSignIn(at: Date()) ? "\(name) (sign-in required)" : name
            let item = add(menu, title, #selector(show(_:)), index < 9 ? String(index + 1) : "")
            item.target = self
            item.representedObject = server.origin
            item.state = host.shownOrigin?.key == server.origin ? .on : .off
        }
        if !menu.items.isEmpty { menu.addItem(.separator()) }
        add(menu, "Add server…", #selector(addServer), "n").target = self
        add(menu, "Remove server…", #selector(removeServer)).target = self
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(openSettings): host.canOpenSettings
        case #selector(reload): host.canReload
        case #selector(zoomIn): host.canZoomIn
        case #selector(zoomOut): host.canZoomOut
        case #selector(resetZoom): host.canResetZoom
        case #selector(removeServer): host.shownOrigin != nil
        default: true
        }
    }

    @discardableResult
    private func add(_ menu: NSMenu, _ title: String, _ action: Selector, _ key: String = "",
                     _ modifiers: NSEvent.ModifierFlags = .command) -> NSMenuItem {
        let item = menu.addItem(withTitle: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = modifiers
        return item
    }

    @objc private func openSettings() { host.openSettings() }
    @objc private func reload() { host.reload() }
    @objc private func zoomIn() { host.zoomIn() }
    @objc private func zoomOut() { host.zoomOut() }
    @objc private func resetZoom() { host.resetZoom() }
    @objc private func addServer() { host.showLauncher() }
    @objc private func showLog() {
        NSWorkspace.shared.activateFileViewerSelecting([DesktopLog.shared.file])
    }

    @objc private func openHelp() {
        if let url = URL(string: "https://github.com/jmpijll/noise") {
            NSWorkspace.shared.open(url)
        }
    }

    @objc private func removeServer() {
        guard let origin = host.shownOrigin else { return }
        host.bringToFront()
        host.confirmRemoval(origin)
    }

    @objc private func show(_ sender: NSMenuItem) {
        guard let key = sender.representedObject as? String, let origin = ServerAddress(key)?.origin else { return }
        host.show(origin)
        host.bringToFront()
    }
}
