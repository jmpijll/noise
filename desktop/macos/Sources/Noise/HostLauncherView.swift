import AppKit

/// W245. A single scrolling column keeps every action reachable at the
/// server limit and when the window is shorter than the expanded identity.
@MainActor
final class HostLauncherView: NSView, NSTextFieldDelegate {
    var connect: (ServerAddress) -> Void = { _ in }
    var select: (ServerOrigin) -> Void = { _ in }
    var remove: (ServerOrigin) -> Void = { _ in }
    var back: () -> Void = {}
    var acknowledge: (String) -> Void = { _ in }
    var identity: (IdentitySheet.Action) -> Void = { _ in }
    var checkUpdate: (LauncherUpdate) -> Void = { _ in }
    private var canGoBack = false
    private let style: LauncherStyle
    private let scroll = NSScrollView()
    private let column = LauncherColumn()
    private let mark = NSImageView()
    private let status: NSTextField
    let go: LauncherButton
    private let version: NSTextField
    private let update: LauncherButton
    private let updateMessage: NSTextField
    private let detail: NSTextField
    private let copy: LauncherButton
    private let backup: LauncherButton
    private let restore: LauncherButton
    private(set) var rows: [LauncherServerButton] = []
    let field = NSTextField()
    let disclosure: LauncherButton
    private var localID = LauncherIdentity()
    private var busy = false
    var updateState = LauncherUpdate.idle { didSet { showUpdate() } }

    convenience init() {
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""
        self.init(style: .shared, version: version)
    }

    init(style: LauncherStyle, version: String) {
        self.style = style
        status = style.caption("", font: style.font(13), color: LauncherStyle.red)
        go = LauncherButton("Open", .primary, style)
        disclosure = LauncherButton("Noise ID", .disclosure, style)
        detail = style.caption("", font: style.font(13))
        copy = LauncherButton("Copy", .secondary, style)
        backup = LauncherButton("Back up…", .secondary, style)
        restore = LauncherButton("Restore…", .secondary, style)
        self.version = style.caption(version.isEmpty ? "" : "v\(version)", font: style.font(12), color: LauncherStyle.meta)
        update = LauncherButton(updateState.button, .quiet, style)
        updateMessage = style.caption("", font: style.font(13))
        super.init(frame: .zero)
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.documentView = column
        addSubview(scroll)
        mark.image = style.mark
        mark.contentTintColor = LauncherStyle.markInk
        mark.imageScaling = .scaleProportionallyUpOrDown
        mark.setAccessibilityLabel("Noise")
        style.textField(field, placeholder: "Server address or invite link")
        field.target = self
        field.action = #selector(submit)
        field.delegate = self
        go.run = { [weak self] in self?.submit() }
        disclosure.setAccessibilityRole(.disclosureTriangle)
        disclosure.run = { [weak self] in
            guard let self else { return }
            if self.disclosure.expanded, let receipt = self.localID.receipt {
                self.acknowledge(receipt)
                self.localID.receipt = nil
                self.detail.stringValue = self.localID.detail
            }
            self.expand(!self.disclosure.expanded)
            self.layoutSubtreeIfNeeded()
            if !self.column.identityBox.isEmpty {
                self.column.scrollToVisible(self.column.identityBox.insetBy(dx: 0, dy: -8))
            }
        }
        backup.run = { [weak self] in self?.identity(.backup) }
        restore.run = { [weak self] in self?.identity(.restore) }
        copy.run = { [weak self] in
            guard let fingerprint = self?.localID.fingerprint else { return }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(fingerprint, forType: .string)
        }
        copy.setAccessibilityLabel("Copy Noise ID fingerprint")
        update.run = { [weak self] in
            guard let self, self.updateState.canAct(busy: self.busy) else { return }
            self.checkUpdate(self.updateState)
        }
        for control in [mark, field, go, status, disclosure, detail, copy, backup, restore, self.version, update, updateMessage] {
            column.addSubview(control)
        }
        show(nil)
        showUpdate()
        setIdentity(LauncherIdentity())
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    func prepare(canGoBack: Bool) {
        self.canGoBack = canGoBack
        show(nil)
        expand(false)
        setIdentity(LauncherIdentity())
        column.scroll(.zero)
    }

    func update(_ servers: [LauncherServer], busy: Bool) {
        if self.busy != busy { self.busy = busy; showUpdate() }
        if servers.map(\.item.origin) == rows.map(\.server.item.origin) {
            for (row, server) in zip(rows, servers) { row.server = server }
            return
        }
        // Keep surviving rows and the editor intact across live changes.
        let prior = Dictionary(uniqueKeysWithValues: rows.map { ($0.server.item.origin, $0) })
        let focused = rows.firstIndex { row in
            guard let window else { return false }
            return window.firstResponder === row || window.firstResponder === row.more
        }
        let next = servers.map { server -> LauncherServerButton in
            let origin = server.item.origin
            if let row = prior[origin] { row.server = server; return row }
            let row = LauncherServerButton(server, style: style)
            row.run = { [weak self] in
                self?.field.stringValue = ""
                self?.select(origin)
            }
            row.remove = { [weak self] in self?.remove($0) }
            column.addSubview(row)
            column.addSubview(row.more)
            return row
        }
        for row in rows where !next.contains(row) {
            row.removeFromSuperview()
            row.more.removeFromSuperview()
        }
        let lostFocus = focused.map { !next.contains(rows[$0]) } ?? false
        rows = next
        needsLayout = true
        if let focused, lostFocus {
            layoutSubtreeIfNeeded()
            window?.makeFirstResponder(rows.isEmpty ? field : rows[min(focused, rows.count - 1)])
        }
    }

    var initial: NSView { rows.first ?? field as NSView }

    func focus() {
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(initial)
    }

    func show(_ problem: String?) {
        status.stringValue = problem ?? ""
        status.isHidden = problem == nil
        needsLayout = true
        if let problem { announce(problem) }
    }

    func setIdentity(_ value: LauncherIdentity) {
        localID = value
        detail.stringValue = value.detail
        detail.font = value.fingerprint == nil && value.receipt == nil
            ? style.font(13) : .monospacedSystemFont(ofSize: 12, weight: .regular)
        copy.isEnabled = value.fingerprint != nil
        backup.isEnabled = value.canBackUp
        expand(disclosure.expanded || value.needsAttention)
        if value.needsAttention { announce(value.detail) }
    }

    private func expand(_ value: Bool) {
        disclosure.expanded = value
        disclosure.setAccessibilityExpanded(value)
        for control in [detail, copy, backup, restore] { control.isHidden = !value }
        copy.isHidden = !value || !copy.isEnabled
        backup.isHidden = !value || !backup.isEnabled
        needsLayout = true
    }

    private func showUpdate() {
        update.title = updateState.button
        update.setAccessibilityLabel(update.title)
        update.isEnabled = updateState.canAct(busy: busy)
        updateMessage.stringValue = updateState.message(busy: busy)
        updateMessage.isHidden = updateMessage.stringValue.isEmpty
        needsLayout = true
        if !updateMessage.isHidden { announce(updateMessage.stringValue) }
    }

    private func announce(_ message: String) {
        guard let window, window.isKeyWindow else { return }
        NSAccessibility.post(element: self, notification: .announcementRequested, userInfo: [
            .announcement: message, .priority: NSAccessibilityPriorityLevel.medium.rawValue
        ])
    }

    @objc private func submit() {
        guard let address = ServerAddress(field.stringValue, allowClientLink: true) else {
            show("Enter an HTTPS server address or a Noise web invite.")
            return
        }
        // An invite is a secret. It does not stay in the field.
        field.stringValue = ""
        connect(address)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.keyCode == 53, canGoBack, window?.attachedSheet == nil,
           (field.currentEditor() as? NSTextView)?.hasMarkedText() != true {
            field.stringValue = ""
            back()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }

    func controlTextDidBeginEditing(_ obj: Notification) {
        column.scrollToVisible(column.input.insetBy(dx: 0, dy: -8))
    }

    func controlTextDidChange(_ obj: Notification) {
        if !status.isHidden { show(nil) }
    }

    override func layout() {
        super.layout()
        scroll.frame = bounds
        let size = scroll.contentSize
        guard size.width >= 180, size.height > 0 else { return }
        let w = min(440, max(0, size.width - 32))
        let x = floor((size.width - w) / 2)
        func height(_ label: NSTextField, width: CGFloat) -> CGFloat {
            guard !label.isHidden else { return 0 }
            let limit = CGSize(width: max(1, width), height: 10000)
            return ceil(label.cell?.cellSize(forBounds: CGRect(origin: .zero, size: limit)).height ?? 18) + 2
        }
        let problem = height(status, width: w)
        let updateHeight = height(updateMessage, width: w)
        let rowsHeight = CGFloat(rows.count) * 62
        let infoHeight = height(detail, width: w - 32)
        let identityHeight: CGFloat = disclosure.expanded ? 46 + infoHeight + 54 : 46
        let total = 24 + 22 + (rows.isEmpty ? 0 : rowsHeight + 16) + 40 + (problem > 0 ? problem + 6 : 0)
            + 16 + identityHeight + 12 + 28 + updateHeight
        let h = max(size.height, total + (size.height < total + 48 ? 16 : 48))
        column.frame = CGRect(x: 0, y: 0, width: size.width, height: h)
        var y = floor((h - total) / 2)
        mark.frame = CGRect(x: x, y: y, width: 86, height: 24)
        y += 46
        column.list = CGRect(x: x, y: y, width: w, height: rowsHeight)
        var tab: [NSView] = []
        for row in rows {
            row.frame = CGRect(x: x + 1, y: y + 1, width: max(0, w - 43), height: 60)
            row.more.frame = CGRect(x: x + w - 40, y: y + 15, width: 32, height: 32)
            tab += [row, row.more]
            y += 62
        }
        if !rows.isEmpty { y += 16 }
        column.input = CGRect(x: x, y: y, width: max(0, w - 84), height: 40)
        field.frame = column.input.insetBy(dx: 10, dy: 10)
        go.frame = CGRect(x: x + w - 76, y: y, width: 76, height: 40)
        y += 40
        status.frame = CGRect(x: x, y: y + 6, width: w, height: problem)
        y += 16 + (problem > 0 ? problem + 6 : 0)
        column.identityBox = CGRect(x: x, y: y, width: w, height: identityHeight)
        disclosure.frame = CGRect(x: x + 1, y: y + 1, width: w - 2, height: 44)
        detail.frame = CGRect(x: x + 16, y: y + 46, width: w - 32, height: infoHeight)
        y += identityHeight
        let actions = [copy, backup, restore].filter { !$0.isHidden }
        for (index, button) in actions.enumerated() {
            let width = min(100, floor((w - 48) / CGFloat(actions.count)))
            button.frame = CGRect(x: x + 16 + CGFloat(index) * (width + 8), y: y - 42, width: width, height: 30)
        }
        y += 12
        version.frame = CGRect(x: x, y: y + 7, width: w - 140, height: 19)
        let width = ceil((update.title as NSString).size(withAttributes: [.font: style.font(12, 600)]).width) + 14
        update.frame = CGRect(x: x + w - width + 6, y: y, width: width, height: 28)
        updateMessage.frame = CGRect(x: x, y: y + 28, width: w, height: updateHeight)
        tab += [field, go, disclosure]
        tab += actions
        tab.append(update)
        for (i, view) in tab.enumerated() { view.nextKeyView = tab[(i + 1) % tab.count] }
        column.needsDisplay = true
    }
}

@MainActor
private final class LauncherColumn: LauncherFieldGroup {
    var list = CGRect.zero
    var identityBox = CGRect.zero
    var input = CGRect.zero

    override func draw(_ dirtyRect: NSRect) {
        LauncherStyle.background.setFill()
        bounds.fill()
        if !list.isEmpty {
            LauncherStyle.fill(list, LauncherStyle.raised, radius: 12, stroke: LauncherStyle.line)
            LauncherStyle.line.setFill()
            for y in stride(from: list.minY + 62, to: list.maxY, by: 62) {
                CGRect(x: list.minX + 14, y: y, width: list.width - 28, height: 1).fill()
            }
        }
        LauncherStyle.fill(input, LauncherStyle.raised, stroke: LauncherStyle.border)
        LauncherStyle.fill(identityBox, LauncherStyle.raised, radius: 10, stroke: LauncherStyle.line)
    }
}
