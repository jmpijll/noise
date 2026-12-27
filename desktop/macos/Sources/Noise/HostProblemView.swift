import AppKit

/// Covers a server's page while it cannot load.
@MainActor
final class HostProblemView: NSView {
    var retry: () -> Void = {}
    private let label = NSTextField(wrappingLabelWithString: "")
    private lazy var button = NSButton(title: "", target: self, action: #selector(again))

    init() {
        super.init(frame: .zero)
        label.alignment = .center
        let stack = NSStackView(views: [label, button])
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

    func show(_ problem: PageProblem) {
        if label.stringValue != problem.text { label.stringValue = problem.text }
        if button.title != problem.action { button.title = problem.action }
    }

    @objc private func again() { retry() }
}
