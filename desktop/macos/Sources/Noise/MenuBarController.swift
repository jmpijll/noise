import AppKit

/// The Noise item in the menu bar.
@MainActor
final class MenuBarController: NSObject, NSMenuDelegate {
    struct State: Equatable {
        var call = HostCallState.idle
        var share: HostShareState?
        var servers: [MenuServerItem] = []
        var unread: Bool { servers.contains { $0.hasUnread || $0.unreadCount > 0 } }
        var count: Int { servers.reduce(0) { $0 + $1.unreadCount } }
        /// Changes with the server or its document: older menu items do nothing.
        var owner = ""
    }

    var choose: (MenuCommand, _ owner: String) -> Void = { _, _ in }
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private let menu = NSMenu()
    private var state = State()
    private var badge: MenuBadge?
    private var unread = false
    private var drawn: [MenuEntry] = []
    private var drawnOwner = ""
    private var isOpen = false
    private let notice = NSPopover()
    private var noticeText: HostCloseNotice?

    override init() {
        super.init()
        menu.delegate = self
        menu.autoenablesItems = false
        item.menu = menu
        notice.behavior = .transient
        update(State())
    }

    func update(_ next: State) {
        state = next
        if badge != next.call.badge || unread != next.unread {
            badge = next.call.badge
            unread = next.unread
            item.button?.image = MenuIcon.image(next.call.badge, unread: unread)
        }
        let words = next.call.connected ? "Noise, \(next.call.place), \(next.call.words)" : "Noise"
        let activity = next.count > 0 ? ", \(next.count) unread" : unread ? ", unread" : ""
        let label = words + activity + (next.share.map { $0.paused ? ", sharing paused" : ", sharing" } ?? "")
        if item.button?.toolTip != label {
            item.button?.toolTip = label
            item.button?.setAccessibilityLabel(label)
        }
        if isOpen { updateFirstLine() }
        if notice.isShown {
            if next.call.connected { showNotice() } else { notice.close() }
        }
    }

    func owns(_ menu: NSMenu) -> Bool { menu === self.menu }

    /// Called before each opening, so changes made while it was open show next time.
    func menuNeedsUpdate(_ menu: NSMenu) { if menu === self.menu, !isOpen { rebuild() } }
    func menuWillOpen(_ menu: NSMenu) { if menu === self.menu { isOpen = true } }
    func menuDidClose(_ menu: NSMenu) { if menu === self.menu { isOpen = false } }

    private var entries: [MenuEntry] { MenuModel.entries(call: state.call, share: state.share, servers: state.servers) }

    /// Rebuilding an open menu would close its submenu and move the highlight.
    private func updateFirstLine() {
        guard state.owner == drawnOwner, let first = menu.items.first,
              let title = MenuModel.openLabel(drawn: drawn, next: entries) else { return }
        first.title = title
        drawn[0] = .label(title)
    }

    private func rebuild() {
        let entries = entries
        guard entries != drawn || state.owner != drawnOwner || menu.items.isEmpty else { return }
        fill(menu, entries)
        drawn = entries
        drawnOwner = state.owner
    }

    private func fill(_ menu: NSMenu, _ entries: [MenuEntry]) {
        menu.removeAllItems()
        for entry in entries {
            switch entry {
            case .separator: menu.addItem(.separator())
            case .label(let title):
                let label = NSMenuItem(title: title, action: nil, keyEquivalent: "")
                label.isEnabled = false
                menu.addItem(label)
            case .action(let title, let command, let enabled, let checked):
                let row = NSMenuItem(title: title, action: #selector(chosen(_:)), keyEquivalent: "")
                row.target = self
                row.isEnabled = enabled
                row.state = checked ? .on : .off
                row.representedObject = Choice(command: command, owner: state.owner)
                menu.addItem(row)
            case .submenu(let title, let entries):
                let row = NSMenuItem(title: title, action: nil, keyEquivalent: "")
                let child = NSMenu(title: title)
                child.autoenablesItems = false
                fill(child, entries)
                row.submenu = child
                menu.addItem(row)
            }
        }
    }

    private final class Choice: NSObject {
        let command: MenuCommand
        let owner: String
        init(command: MenuCommand, owner: String) { self.command = command; self.owner = owner }
    }

    @objc private func chosen(_ sender: NSMenuItem) {
        guard let choice = sender.representedObject as? Choice else { return }
        choose(choice.command, choice.owner)
    }

    // MARK: First close during a call (W165)

    /// False when the menu bar item is not on screen to point at.
    @discardableResult
    func showNotice() -> Bool {
        guard state.call.connected, let button = item.button, button.window != nil else { return false }
        let text = HostCloseNotice(call: state.call, share: state.share)
        guard text != noticeText || !notice.isShown else { return true }
        noticeText = text
        let owner = state.owner
        let muted = state.call.muted
        notice.contentViewController = HostCloseNoticeController(text: text, open: { [weak self] in
            self?.notice.close()
            self?.choose(.open, owner)
        }, toggle: { [weak self] in self?.choose(.setMuted(!muted), owner) })
        if !notice.isShown { notice.show(relativeTo: button.bounds, of: button, preferredEdge: .minY) }
        return true
    }
}
