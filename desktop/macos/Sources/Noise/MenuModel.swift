import Foundation

enum MenuBadge: Equatable { case none, quiet, speaking, muted, deafened }

/// Each command carries the state it was drawn for, so a menu left open
/// cannot do the opposite of its label.
enum MenuCommand: Equatable {
    case setMuted(Bool)
    case setDeafened(Bool)
    case selectInput(String, live: Bool)
    case selectOutput(String)
    case devices
    case share
    case change(String)
    case stopSharing
    case leave
    case open
    case quit
}

indirect enum MenuEntry: Equatable {
    case separator
    case label(String)
    case action(String, MenuCommand, enabled: Bool = true, checked: Bool = false)
    case submenu(String, [MenuEntry])
}

enum MenuModel {
    /// The Noise menu in the menu bar (W164, W166, W172, W180, W181).
    static func entries(call: HostCallState, share: HostShareState?) -> [MenuEntry] {
        var menu: [MenuEntry] = []
        if call.connected {
            menu.append(.label([call.place, call.words, share?.paused == true ? "Sharing paused" : ""].filter { !$0.isEmpty }.joined(separator: " · ")))
            menu.append(.separator)
            let micOff = call.muted || call.listening || call.deafened
            menu.append(.action(micOff ? "Unmute Microphone" : "Mute Microphone", .setMuted(!micOff), enabled: call.canToggle && !call.deafened))
            menu.append(.action(call.deafened ? "Undeafen" : "Deafen", .setDeafened(!call.deafened)))
            menu.append(.submenu("Audio Devices", devices(call)))
            menu.append(.separator)
        }
        if let share {
            let title = share.title.isEmpty ? "Screen" : share.title
            if share.canResume { menu.append(.action("Resume \(title)", .change("resume"))) }
            var controls: [MenuEntry] = [
                .action("Change Source…", .change("source")),
                .action("Change Audio…", .change("audio")),
                .action("Quality…", .change("quality")),
            ]
            if share.audio != "off" {
                controls.append(.action(share.muted ? "Unmute Stream Audio" : "Mute Stream Audio", .change("mute")))
            }
            menu.append(.submenu("Sharing · \(title)", controls))
            menu.append(.action("Stop Sharing", .stopSharing))
            menu.append(.separator)
        } else if call.connected {
            menu.append(.action("Share Screen…", .share))
            menu.append(.separator)
        }
        if call.connected {
            menu.append(.action("Leave Call", .leave))
            menu.append(.separator)
        }
        menu.append(.action("Open Noise", .open))
        menu.append(.action("Quit Noise", .quit))
        return menu
    }

    private static func devices(_ call: HostCallState) -> [MenuEntry] {
        var menu: [MenuEntry] = [.label("Microphone")]
        menu += call.inputs.map { device -> MenuEntry in
            let current = device.id == call.input
            return .action(call.live && !current ? "Switch live to \(device.name)" : device.name,
                           .selectInput(device.id, live: call.live), checked: current)
        }
        if call.inputs.isEmpty { menu.append(.label("No microphone")) }
        menu += [.separator, .label("Output")]
        menu += call.outputs.map { MenuEntry.action($0.name, .selectOutput($0.id), checked: $0.id == call.output) }
        if call.outputs.isEmpty { menu.append(.label("System default")) }
        return menu + [.separator, .action("Voice & Audio…", .devices)]
    }

    /// The page event for a command, or nil when the call has changed since
    /// the menu was drawn.
    static func event(_ command: MenuCommand, call: HostCallState) -> [String: Any]? {
        guard call.connected else { return nil }
        func action(_ name: String, _ id: String? = nil) -> [String: Any] {
            var event: [String: Any] = ["type": "action", "action": name]
            if let id { event["id"] = id }
            return event
        }
        switch command {
        case .setMuted(let muted):
            let micOff = call.muted || call.listening || call.deafened
            return call.canToggle && !call.deafened && micOff != muted ? action("toggle-mute") : nil
        case .setDeafened(let deafened): return call.deafened != deafened ? action("toggle-deafen") : nil
        case .selectInput(let id, let live):
            guard call.live == live, id != call.input, call.inputs.contains(where: { $0.id == id }) else { return nil }
            return action("select-input", id)
        case .selectOutput(let id):
            guard id != call.output, call.outputs.contains(where: { $0.id == id }) else { return nil }
            return action("select-output", id)
        case .devices: return action("devices")
        case .share: return action("share")
        case .leave: return action("leave-call")
        case .change, .stopSharing, .open, .quit: return nil
        }
    }
}
