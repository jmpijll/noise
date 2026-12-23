import AppKit

/// Add a server, or go back to one. Also shows why a server did not load.
@MainActor
final class HostLauncherView: NSView, NSTextFieldDelegate {
    var connect: (ServerAddress) -> Void = { _ in }
    var back: () -> Void = {}
    private let field = NSTextField()
    private let status = NSTextField(wrappingLabelWithString: "")
    private let backButton = NSButton()

    init() {
        super.init(frame: .zero)
        let title = NSTextField(labelWithString: "Connect to a server")
        title.font = .systemFont(ofSize: 22, weight: .semibold)
        let hint = NSTextField(wrappingLabelWithString: "Enter the server’s address or paste a web invite.")
        hint.textColor = .secondaryLabelColor
        field.placeholderString = "noise.example.org"
        field.setAccessibilityLabel("Server address or invite")
        field.target = self
        field.action = #selector(submit)
        field.cell?.sendsActionOnEndEditing = false
        status.textColor = .systemRed
        status.isHidden = true
        let go = NSButton(title: "Connect", target: self, action: #selector(submit))
        go.keyEquivalent = "\r"
        backButton.title = "Back"
        backButton.bezelStyle = .rounded
        backButton.target = self
        backButton.action = #selector(goBack)
        backButton.keyEquivalent = "\u{1b}"
        let stack = NSStackView(views: [title, hint, field, status, NSStackView(views: [go, backButton])])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: centerXAnchor),
            stack.centerYAnchor.constraint(equalTo: centerYAnchor),
            stack.widthAnchor.constraint(equalToConstant: 360),
            field.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    func prepare(canGoBack: Bool) {
        backButton.isHidden = !canGoBack
        show(nil)
    }

    func focus() { window?.makeFirstResponder(field) }

    func show(_ problem: String?) {
        status.stringValue = problem ?? ""
        status.isHidden = problem == nil
    }

    @objc private func submit() {
        guard let address = ServerAddress(field.stringValue) else {
            show("Enter an HTTPS server address or a Noise web invite.")
            return
        }
        // An invite is a secret. It does not stay in the field.
        field.stringValue = ""
        connect(address)
    }

    @objc private func goBack() { back() }
}

/// Covers a server's page while it cannot load.
@MainActor
final class HostProblemView: NSView {
    var retry: () -> Void = {}
    private let label = NSTextField(wrappingLabelWithString: "")

    init() {
        super.init(frame: .zero)
        label.alignment = .center
        let stack = NSStackView(views: [label, NSButton(title: "Try Again", target: self, action: #selector(again))])
        stack.orientation = .vertical
        stack.spacing = 14
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: centerXAnchor),
            stack.centerYAnchor.constraint(equalTo: centerYAnchor),
            stack.widthAnchor.constraint(equalToConstant: 380),
        ])
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    func show(_ text: String) { if label.stringValue != text { label.stringValue = text } }

    @objc private func again() { retry() }
}
