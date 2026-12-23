import AppKit

struct HostCloseNotice: Equatable {
    var title: String
    var text: String
    /// Nil when the page does not allow the microphone to change.
    var toggle: String?

    init(call: HostCallState, share: HostShareState?) {
        title = "Still in \(call.place)"
        if call.live {
            text = "Your mic is on. People in \(call.place) can still hear you."
        } else if call.deafened {
            text = "You’re deafened. Open Noise from the menu bar."
        } else if call.listening {
            text = "You’re listening only. Open Noise from the menu bar."
        } else if call.muted {
            text = "Your mic is muted. Open Noise from the menu bar."
        } else {
            text = "Your mic isn’t sending. Open Noise from the menu bar."
        }
        if let share { text += share.paused ? " Your screen share is paused." : " Your screen share continues." }
        toggle = call.canToggle && !call.deafened && !call.listening ? (call.muted ? "Unmute" : "Mute") : nil
    }
}

@MainActor
final class HostCloseNoticeController: NSViewController {
    private let text: HostCloseNotice
    private let open: () -> Void
    private let toggle: () -> Void

    init(text: HostCloseNotice, open: @escaping () -> Void, toggle: @escaping () -> Void) {
        self.text = text
        self.open = open
        self.toggle = toggle
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    override func loadView() {
        let title = NSTextField(labelWithString: text.title)
        title.font = .boldSystemFont(ofSize: NSFont.systemFontSize)
        let detail = NSTextField(wrappingLabelWithString: text.text)
        detail.textColor = .secondaryLabelColor
        detail.preferredMaxLayoutWidth = 260
        var buttons = [NSButton(title: "Open Noise", target: self, action: #selector(openNoise))]
        if let toggle = text.toggle { buttons.append(NSButton(title: toggle, target: self, action: #selector(toggleMute))) }
        let stack = NSStackView(views: [title, detail, NSStackView(views: buttons)])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.edgeInsets = NSEdgeInsets(top: 14, left: 16, bottom: 14, right: 16)
        view = stack
    }

    @objc private func openNoise() { open() }
    @objc private func toggleMute() { toggle() }
}
