import Foundation

/// The mute shortcut (W167). `key` is a KeyboardEvent.code, such as KeyM.
struct HotkeyBinding: Codable, Equatable {
    var key = ""
    var modifiers: [String] = []
    /// Chosen by the user: works in any app during calls.
    var global = false

    static let off = HotkeyBinding()

    init(key: String = "", modifiers: [String] = [], global: Bool = false) {
        self.key = key
        self.modifiers = modifiers
        self.global = global
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        key = try values.decode(String.self, forKey: .key)
        modifiers = try values.decodeIfPresent([String].self, forKey: .modifiers) ?? []
        global = try values.decodeIfPresent(Bool.self, forKey: .global) ?? false
    }

    var isOff: Bool { key.isEmpty }

    /// The binding in canonical form, or why it cannot be used.
    func checked() throws -> HotkeyBinding {
        if key.isEmpty { return .off }
        guard Self.keyCodes[key] != nil else { throw MacBridgeError("That key can’t be used") }
        guard modifiers.allSatisfy({ Self.modifierBits[$0] != nil }) else { throw MacBridgeError("Unknown modifier") }
        let kept = Self.order.filter(modifiers.contains)
        let functionKey = key.range(of: "^F[0-9]+$", options: .regularExpression) != nil
        guard functionKey || kept.contains(where: { $0 != "shift" }) else {
            throw MacBridgeError("Add Command, Option or Control")
        }
        if kept == ["command"], Self.reserved.contains(key) { throw MacBridgeError("macOS uses that shortcut") }
        return HotkeyBinding(key: key, modifiers: kept, global: global)
    }

    var keyCode: UInt32? { Self.keyCodes[key] }
    /// Carbon's modifier mask.
    var carbonModifiers: UInt32 { modifiers.reduce(0) { $0 | (Self.modifierBits[$1] ?? 0) } }

    /// Whether macOS should hold the shortcut now. While the call's own page
    /// is in front, that page handles the key.
    func registers(connected: Bool, noiseInFront: Bool, callShown: Bool) -> Bool {
        guard !isOff, connected else { return false }
        return noiseInFront ? !callShown : global
    }

    private static let order = ["control", "option", "shift", "command"]
    private static let modifierBits: [String: UInt32] = ["command": 1 << 8, "shift": 1 << 9, "option": 1 << 11, "control": 1 << 12]
    private static let reserved: Set<String> = ["KeyQ", "KeyW", "KeyH", "KeyM", "KeyC", "KeyV", "KeyX", "KeyA", "KeyZ", "Tab", "Space", "Comma", "Backquote"]
    /// KeyboardEvent.code to macOS virtual key codes (HIToolbox/Events.h).
    private static let keyCodes: [String: UInt32] = [
        "KeyA": 0, "KeyS": 1, "KeyD": 2, "KeyF": 3, "KeyH": 4, "KeyG": 5, "KeyZ": 6, "KeyX": 7, "KeyC": 8, "KeyV": 9,
        "IntlBackslash": 10, "KeyB": 11, "KeyQ": 12, "KeyW": 13, "KeyE": 14, "KeyR": 15, "KeyY": 16, "KeyT": 17,
        "Digit1": 18, "Digit2": 19, "Digit3": 20, "Digit4": 21, "Digit6": 22, "Digit5": 23, "Equal": 24, "Digit9": 25,
        "Digit7": 26, "Minus": 27, "Digit8": 28, "Digit0": 29, "BracketRight": 30, "KeyO": 31, "KeyU": 32,
        "BracketLeft": 33, "KeyI": 34, "KeyP": 35, "Enter": 36, "KeyL": 37, "KeyJ": 38, "Quote": 39, "KeyK": 40,
        "Semicolon": 41, "Backslash": 42, "Comma": 43, "Slash": 44, "KeyN": 45, "KeyM": 46, "Period": 47, "Tab": 48,
        "Space": 49, "Backquote": 50, "Backspace": 51,
        "NumpadDecimal": 65, "NumpadMultiply": 67, "NumpadAdd": 69, "NumpadDivide": 75, "NumpadEnter": 76,
        "NumpadSubtract": 78, "NumpadEqual": 81, "Numpad0": 82, "Numpad1": 83, "Numpad2": 84, "Numpad3": 85,
        "Numpad4": 86, "Numpad5": 87, "Numpad6": 88, "Numpad7": 89, "Numpad8": 91, "Numpad9": 92,
        "F5": 96, "F6": 97, "F7": 98, "F3": 99, "F8": 100, "F9": 101, "F11": 103, "F13": 105, "F16": 106, "F14": 107,
        "F10": 109, "F12": 111, "F15": 113, "Home": 115, "PageUp": 116, "Delete": 117, "F4": 118, "End": 119,
        "F2": 120, "PageDown": 121, "F1": 122, "ArrowLeft": 123, "ArrowRight": 124, "ArrowDown": 125, "ArrowUp": 126,
        "F17": 64, "F18": 79, "F19": 80, "F20": 90,
    ]
}

enum VoiceShortcut: String, CaseIterable {
    case mute, deafen, ptt

    init(payload: [String: Any]) throws {
        if payload["action"] == nil { self = .mute; return }
        guard let raw = payload["action"] as? String, let action = Self(rawValue: raw) else {
            throw MacBridgeError("Unknown shortcut")
        }
        self = action
    }

    var storeKey: String { "noise.\(rawValue)Hotkey.v1" }
    var initial: HotkeyBinding { self == .mute ? .init(key: "KeyM", modifiers: ["shift", "command"]) : .off }

    func check(_ next: HotkeyBinding, against bindings: [Self: HotkeyBinding]) throws {
        guard !next.isOff else { return }
        for (action, other) in bindings where action != self && next.key == other.key && next.modifiers == other.modifiers {
            throw MacBridgeError("Another Noise shortcut uses these keys")
        }
    }
}

/// Ignore repeated presses, including repeats after a lost-release timeout.
struct KeyLatch {
    private var held = Set<VoiceShortcut>()
    mutating func edge(_ action: VoiceShortcut, down: Bool) -> Bool {
        down ? held.insert(action).inserted : held.remove(action) != nil
    }
}

struct TalkHold {
    static let limit: TimeInterval = 30
    let id: UUID
    let document: Int?
    let deadline: TimeInterval
    /// The visit that owns the key-up listener, nil for a native shortcut.
    private let sourceVisit: UUID?

    init?(call: HostCallState, voice: ServerOrigin, document: Int?,
          source: (origin: ServerOrigin, visit: UUID)? = nil, now: TimeInterval) {
        guard source?.origin != voice, let id = call.talkTarget else { return nil }
        self.id = id
        self.document = document
        deadline = now + Self.limit
        sourceVisit = source?.visit
    }

    func owned(by visit: UUID?) -> Bool { sourceVisit == visit }

    func valid(_ current: UUID?, document: Int?, now: TimeInterval) -> Bool {
        current == id && document == self.document && now < deadline
    }
}

/// One instance per document. A release has its own ticket since successive
/// presses in the same call share a pttId. Only the first release arms a timer.
enum TalkDelivery: Equatable {
    case idle, pressed(UUID), waiting(UUID), stopping(UUID)

    mutating func press(_ call: UUID) -> Bool {
        guard self == .idle else { return false }
        self = .pressed(call)
        return true
    }

    mutating func release(_ call: UUID) -> UUID? {
        guard self == .pressed(call) else { return nil }
        let ticket = UUID()
        self = .waiting(ticket)
        return ticket
    }

    mutating func acknowledge(_ ticket: UUID) {
        if self == .waiting(ticket) { self = .idle }
    }

    mutating func beginStop(_ ticket: UUID) -> Bool {
        guard self == .waiting(ticket) else { return false }
        self = .stopping(ticket)
        return true
    }

    mutating func stopped(_ ticket: UUID) {
        if self == .stopping(ticket) { self = .idle }
    }
}
