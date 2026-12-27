import AppKit

/// The row and its menu are separate tab stops. The menu retains the origin,
/// never a list index that could change while it is open.
@MainActor
final class LauncherServerButton: LauncherButton {
    var server: LauncherServer {
        didSet {
            guard oldValue != server else { return }
            updateLabel()
            needsDisplay = true
        }
    }
    let more: LauncherButton
    var remove: (ServerOrigin) -> Void = { _ in }

    init(_ server: LauncherServer, style: LauncherStyle) {
        self.server = server
        more = LauncherButton("More", .more, style)
        super.init(server.item.name, .row, style)
        more.run = { [weak self] in self?.showMenu() }
        updateLabel()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    private func updateLabel() {
        title = server.item.name
        toolTip = server.label
        setAccessibilityLabel(server.label)
        more.toolTip = "More options for \(server.item.name)"
        more.setAccessibilityLabel("More options for \(server.item.name), \(server.item.origin.host)")
    }

    private func showMenu() {
        let menu = NSMenu()
        let action = menu.addItem(withTitle: "Remove server…", action: #selector(removeServer), keyEquivalent: "")
        action.target = self
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: more.bounds.maxY), in: more)
    }

    @objc private func removeServer() { remove(server.item.origin) }

    override func drawContent(_ over: Bool) {
        let tile = CGRect(x: 12, y: bounds.midY - 18, width: 36, height: 36)
        let palette = [LauncherStyle.accent, LauncherStyle.blue, LauncherStyle.green]
        let index = server.item.origin.host.utf8.reduce(0) { ($0 * 31 + Int($1)) % palette.count }
        let tint = palette[index]
        LauncherStyle.fill(tile, tint.withAlphaComponent(0.13), radius: 9)
        LauncherStyle.label(server.initials, in: tile, font: style.font(14, 700), color: tint, align: .center)

        var end = bounds.maxX - 6
        switch server.status {
        case .quiet: break
        case .count(let value):
            let width = CGFloat(max(20, value.count * 7 + 10))
            let rect = CGRect(x: end - width, y: bounds.midY - 10, width: width, height: 20)
            LauncherStyle.fill(rect, LauncherStyle.live, radius: 10)
            LauncherStyle.label(value, in: rect, font: style.font(12, 700), color: .white, align: .center)
            end = rect.minX - 8
        case .dot:
            LauncherStyle.fill(CGRect(x: end - 9, y: bounds.midY - 4, width: 8, height: 8), LauncherStyle.live, radius: 4)
            end -= 18
        case .call, .sharing, .locked, .retry:
            let info: (String, String, NSColor)
            switch server.status {
            case .call: info = ("speaker.wave.2.fill", "In call", LauncherStyle.green)
            case .sharing: info = ("rectangle.on.rectangle", "Sharing", LauncherStyle.green)
            case .locked: info = ("lock.fill", "Sign in", LauncherStyle.secondary)
            default: info = ("exclamationmark.circle", "Unreachable", LauncherStyle.red)
            }
            let font = style.font(13, 600)
            let width = ceil((info.1 as NSString).size(withAttributes: [.font: font]).width) + 2
            end -= width
            LauncherStyle.label(info.1, in: CGRect(x: end, y: 0, width: width, height: bounds.height), font: font, color: info.2)
            LauncherStyle.symbol(info.0, CGRect(x: end - 21, y: bounds.midY - 8, width: 16, height: 16), info.2)
            end -= 30
        }

        let line = CGRect(x: 60, y: bounds.midY - 19, width: max(0, end - 60), height: 19)
        LauncherStyle.label(server.item.name, in: line, font: style.font(15, 650), color: LauncherStyle.text)
        LauncherStyle.label(server.item.origin.host, in: line.offsetBy(dx: 0, dy: 19), font: style.font(13),
                            color: LauncherStyle.secondary, truncation: .byTruncatingMiddle)
    }
}
