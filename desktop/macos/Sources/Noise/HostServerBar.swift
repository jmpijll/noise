import AppKit

/// The saved servers in the title bar. A lock marks one that needs a new sign-in (W185).
@MainActor
final class HostServerBar: NSTitlebarAccessoryViewController {
    struct Item: Equatable {
        var origin: ServerOrigin
        var name: String
        var shown: Bool
        var locked: Bool
        var inCall: Bool
        var sharing: Bool

        var symbol: String? { locked ? "lock.fill" : sharing ? "rectangle.on.rectangle" : inCall ? "speaker.wave.2.fill" : nil }
        var label: String {
            [name, locked ? "sign-in required" : "", inCall ? "in voice" : "", sharing ? "sharing screen" : ""].filter { !$0.isEmpty }.joined(separator: ", ")
        }
        var initials: String {
            let parts = name.split(separator: ".")
            let word = parts.count > 2 && ["noise", "app", "www"].contains(parts[0]) ? parts[1] : parts.first ?? "?"
            return word.prefix(2).uppercased()
        }
    }

    var select: (ServerOrigin) -> Void = { _ in }
    var remove: (ServerOrigin) -> Void = { _ in }
    var add: () -> Void = {}
    private let stack = NSStackView()
    private var items: [Item] = []

    init() {
        super.init(nibName: nil, bundle: nil)
        layoutAttribute = .trailing
        stack.orientation = .horizontal
        stack.spacing = 4
        stack.edgeInsets = NSEdgeInsets(top: 0, left: 8, bottom: 0, right: 8)
        view = stack
        rebuild()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    func update(_ next: [Item]) {
        guard next != items else { return }
        let sameServers = next.map(\.origin) == items.map(\.origin)
        items = next
        // Changing a state in place keeps keyboard focus where it is.
        if sameServers { for (button, item) in zip(buttons, items) { draw(button, item) } } else { rebuild() }
        resize()
    }

    private var buttons: [NSButton] { stack.arrangedSubviews.dropLast().compactMap { $0 as? NSButton } }

    private func rebuild() {
        stack.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for (index, item) in items.enumerated() {
            let button = NSButton(title: "", target: self, action: #selector(chosen(_:)))
            button.tag = index
            button.bezelStyle = .accessoryBarAction
            button.setButtonType(.pushOnPushOff)
            button.imagePosition = .imageLeading
            let menu = NSMenu()
            let row = NSMenuItem(title: "Remove Server…", action: #selector(removed(_:)), keyEquivalent: "")
            row.target = self
            row.tag = index
            menu.addItem(row)
            button.menu = menu
            draw(button, item)
            stack.addArrangedSubview(button)
        }
        let plus = NSButton(image: NSImage(systemSymbolName: "plus", accessibilityDescription: "Add server")!, target: self, action: #selector(added))
        plus.bezelStyle = .accessoryBarAction
        plus.toolTip = "Add server"
        stack.addArrangedSubview(plus)
        resize()
    }

    private func draw(_ button: NSButton, _ item: Item) {
        button.title = item.initials
        button.image = item.symbol.flatMap { NSImage(systemSymbolName: $0, accessibilityDescription: nil) }
        button.state = item.shown ? .on : .off
        button.toolTip = item.label
        button.setAccessibilityLabel(item.label)
    }

    private func resize() { stack.setFrameSize(NSSize(width: stack.fittingSize.width, height: 28)) }

    @objc private func chosen(_ sender: NSButton) {
        guard items.indices.contains(sender.tag) else { return }
        // The click toggled it. The next update sets what is shown.
        sender.state = items[sender.tag].shown ? .on : .off
        select(items[sender.tag].origin)
    }

    @objc private func removed(_ sender: NSMenuItem) {
        if items.indices.contains(sender.tag) { remove(items[sender.tag].origin) }
    }

    @objc private func added() { add() }
}
