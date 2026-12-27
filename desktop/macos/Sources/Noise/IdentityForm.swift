import AppKit

/// The app owns the secure fields. The file pickers stay native and the
/// final replacement decision still compares both complete fingerprints.
@MainActor
final class IdentityForm: LauncherFieldGroup {
    enum Purpose {
        case backup
        case restore(String)
        case replace(String, String)
    }

    private let titleLabel: NSTextField
    private let warning: NSTextField
    private let issue: NSTextField
    private let file: NSTextField?
    let inputs: [NSSecureTextField]
    let cancel: LauncherButton
    let proceed: LauncherButton
    let another: LauncherButton?
    var finish: (NSApplication.ModalResponse) -> Void = { _ in }
    var initial: NSView { inputs.first ?? cancel as NSView }

    init(_ purpose: Purpose, style: LauncherStyle, error: String = "") {
        let title: String, action: String, note: String
        let fields: [String]
        switch purpose {
        case .backup:
            title = "Back up your Noise ID"
            action = "Save backup…"
            note = "A forgotten passphrase can’t be recovered."
            fields = ["Passphrase (at least 12 characters)", "Confirm passphrase"]
            file = nil
            another = nil
        case .restore(let name):
            title = "Restore your Noise ID"
            action = "Restore"
            note = ""
            fields = ["Passphrase"]
            file = style.caption(name, font: style.font(13))
            another = LauncherButton("Choose another…", .quiet, style)
        case .replace(let from, let to):
            title = "Replace the Noise ID on this Mac?"
            action = "Replace ID"
            note = "Restoring replaces your current Noise ID. You’ll need a backup to get it back."
            fields = []
            file = style.caption("On this Mac\n\(IdentityWire.display(from))\n\nIn the backup\n\(IdentityWire.display(to))",
                                 font: .monospacedSystemFont(ofSize: 13, weight: .regular))
            another = nil
        }
        inputs = fields.map { label in
            let field = NSSecureTextField()
            style.textField(field, placeholder: label)
            return field
        }
        titleLabel = style.caption(title, font: style.font(18, 700), color: LauncherStyle.text)
        warning = style.caption(note, font: style.font(13))
        issue = style.caption(error, font: style.font(13), color: LauncherStyle.red)
        let replacing = fields.isEmpty
        cancel = LauncherButton(replacing ? "Keep current ID" : "Cancel", .secondary, style)
        proceed = LauncherButton(action, .primary, style)
        super.init(frame: CGRect(x: 0, y: 0, width: 424, height: 0))

        func place(_ view: NSView, y: CGFloat, height: CGFloat) {
            view.frame = CGRect(x: 24, y: y, width: 376, height: height)
            addSubview(view)
        }
        place(titleLabel, y: 20, height: 26)
        var y: CGFloat = 58
        if let file {
            if fields.isEmpty {
                place(file, y: y, height: 122)
                y += 132
            } else {
                file.lineBreakMode = .byTruncatingMiddle
                file.maximumNumberOfLines = 1
                file.toolTip = file.stringValue
                place(file, y: y, height: 20)
                y += 30
            }
        }
        for field in inputs {
            place(field, y: y, height: 40)
            field.frame = field.frame.insetBy(dx: 10, dy: 10)
            field.target = self
            field.action = #selector(enter(_:))
            y += 48
        }
        if !note.isEmpty {
            let height: CGFloat = replacing ? 38 : 20
            place(warning, y: y + 2, height: height)
            y += height + 2
        }
        place(issue, y: y + 2, height: 20)
        issue.isHidden = error.isEmpty
        if !issue.isHidden { y += 22 }
        y += 14
        let width: CGFloat = inputs.count == 2 ? 126 : 108
        proceed.frame = CGRect(x: 400 - width, y: y, width: width, height: 34)
        let cancelWidth: CGFloat = replacing ? 136 : 84
        cancel.frame = CGRect(x: proceed.frame.minX - cancelWidth - 8, y: y, width: cancelWidth, height: 34)
        addSubview(cancel)
        addSubview(proceed)
        if let another {
            another.frame = CGRect(x: 16, y: y, width: 122, height: 34)
            another.run = { [weak self] in self?.finish(.continue) }
            addSubview(another)
        }
        frame.size.height = y + 56
        cancel.run = { [weak self] in self?.finish(.cancel) }
        proceed.run = { [weak self] in self?.submit() }
        cancel.keyEquivalent = "\u{1b}"
        var tab: [NSView] = inputs
        if let another { tab.append(another) }
        tab += [cancel, proceed]
        for (i, view) in tab.enumerated() { view.nextKeyView = tab[(i + 1) % tab.count] }
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    func clear() { inputs.forEach { $0.stringValue = "" } }

    @objc private func enter(_ sender: NSSecureTextField) {
        if sender === inputs.first, inputs.count == 2 { window?.makeFirstResponder(inputs[1]) }
        else { submit() }
    }

    private func submit() {
        if inputs.count == 2 {
            do {
                try IdentityRecovery.validate(inputs[0].stringValue, confirmation: inputs[1].stringValue)
            } catch {
                showError(IdentitySheet.message(error, saving: true))
                window?.makeFirstResponder(inputs[(error as? BackupError) == .mismatch ? 1 : 0])
                return
            }
        } else if inputs.first?.stringValue.isEmpty == true {
            showError("Enter the passphrase for this backup.")
            window?.makeFirstResponder(inputs.first)
            return
        }
        finish(.OK)
    }

    // Keep the secure editor and the other field in place on a typo.
    private func showError(_ message: String) {
        issue.stringValue = message
        if issue.isHidden {
            issue.isHidden = false
            for button in [cancel, proceed, another].compactMap({ $0 }) { button.frame.origin.y += 22 }
            let size = CGSize(width: frame.width, height: frame.height + 22)
            if let window { window.setContentSize(size) } else { frame.size = size }
        }
        if window != nil {
            NSAccessibility.post(element: self, notification: .announcementRequested, userInfo: [
                .announcement: message, .priority: NSAccessibilityPriorityLevel.high.rawValue
            ])
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        LauncherStyle.background.setFill()
        bounds.fill()
        for field in inputs {
            LauncherStyle.fill(field.frame.insetBy(dx: -10, dy: -10), LauncherStyle.raised, stroke: LauncherStyle.border)
        }
    }
}
