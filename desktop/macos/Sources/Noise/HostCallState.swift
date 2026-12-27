import Foundation

struct HostDevice: Decodable, Equatable {
    /// Opaque and valid for one device list. Handed back unchanged.
    var id: String
    var name: String
}

/// What the page says about its call.
struct HostCallState: Decodable, Equatable {
    var connected = false
    /// A pending join or reconnect blocks installation without taking voice ownership.
    var busy = false
    var isBusy: Bool { connected || busy }
    var room = ""
    var status = ""
    var muted = false
    var deafened = false
    var listening = false
    var speaking = false
    var pttId: UUID?
    var talkTarget: UUID? {
        connected && !muted && !listening && !deafened && canToggle ? pttId : nil
    }
    /// A working microphone is sending now.
    var live = false
    var canToggle = true
    var activating = false
    var inputs: [HostDevice] = []
    var outputs: [HostDevice] = []
    var input: String?
    var output: String?

    static let idle = HostCallState()

    init() {}

    private enum Key: String, CodingKey {
        case connected, busy, pttId, room, status, muted, deafened, listening, speaking, live, canToggle, activating, inputs, outputs, input, output
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: Key.self)
        func flag(_ key: Key, _ fallback: Bool = false) throws -> Bool { try values.decodeIfPresent(Bool.self, forKey: key) ?? fallback }
        func devices(_ key: Key) throws -> [HostDevice] {
            try (values.decodeIfPresent([HostDevice].self, forKey: key) ?? []).prefix(64).map {
                HostDevice(id: $0.id, name: HostText.line($0.name, 80))
            }
        }
        connected = try values.decode(Bool.self, forKey: .connected)
        busy = values.contains(.busy) ? try values.decode(Bool.self, forKey: .busy) : false
        // Disconnected clears the live call fields, even during a join.
        guard connected else { return }
        room = HostText.line(try values.decodeIfPresent(String.self, forKey: .room), 60)
        status = HostText.line(try values.decodeIfPresent(String.self, forKey: .status), 60)
        pttId = try values.decodeIfPresent(UUID.self, forKey: .pttId)
        muted = try flag(.muted)
        deafened = try flag(.deafened)
        listening = try flag(.listening)
        speaking = try flag(.speaking)
        live = try flag(.live) && !muted && !deafened && !listening
        canToggle = try flag(.canToggle, true) && !deafened
        activating = try flag(.activating) && listening && !deafened
        inputs = try devices(.inputs)
        outputs = try devices(.outputs)
        input = try values.decodeIfPresent(String.self, forKey: .input)
        output = try values.decodeIfPresent(String.self, forKey: .output)
    }

    var place: String { room.isEmpty ? "Voice call" : room }

    var badge: MenuBadge {
        if !connected { return .none }
        if deafened { return .deafened }
        if muted || !live { return .muted }
        return speaking ? .speaking : .quiet
    }

    /// The state in words (W163).
    var words: String {
        if !status.isEmpty { return status }
        if deafened { return "Deafened" }
        if listening { return "Listening only" }
        if muted { return "Muted" }
        if !live { return "Mic off" }
        return speaking ? "Speaking" : "Mic on"
    }
}

/// A share as the menu shows it.
struct HostShareState: Equatable {
    var title = ""
    var paused = false
    var canResume = false
    var audio = "off"
    var muted = false
}

/// Pure microphone-capture authorization policy for ``HostCoordinator``.
/// Blocks capture during update installation, quit, Mac lock, and unauthorized
/// background Listen-only states.
enum HostCapturePolicy {
    static let reconnectWindow: TimeInterval = 120
    static let micActivationWindow: TimeInterval = 5

    static func mayCapture(
        origin: ServerOrigin,
        quitting: Bool,
        installing: Bool,
        locked: Bool,
        shown: ServerOrigin?,
        voice: ServerOrigin?,
        call: HostCallState,
        lastCall: (origin: ServerOrigin, ended: TimeInterval)?,
        micActivation: (origin: ServerOrigin, at: TimeInterval)?,
        requestedAt: TimeInterval? = nil,
        now: TimeInterval
    ) -> Bool {
        guard !quitting, !installing, !locked else { return false }
        if voice == origin {
            if call.listening {
                guard call.canToggle || call.activating, !call.deafened else { return false }
                if shown == origin { return true }
                if let micActivation, micActivation.origin == origin {
                    // Bound the start of the request, allowing the system
                    // permission sheet itself to outlast the five seconds.
                    let age = (requestedAt ?? now) - micActivation.at
                    return age >= 0 && age < micActivationWindow
                }
                return false
            }
            return true
        }
        if shown == origin { return true }
        // A call that dropped in the background may reconnect for two minutes,
        // provided it actually used a microphone (not Listen only).
        guard voice == nil, let lastCall, lastCall.origin == origin else { return false }
        let elapsed = now - lastCall.ended
        return elapsed >= 0 && elapsed < reconnectWindow
    }

    static func shouldRecordReconnect(
        previousCall: HostCallState,
        nextConnected: Bool,
        wasVoiceOwner: Bool
    ) -> Bool {
        previousCall.connected && !nextConnected && wasVoiceOwner && !previousCall.listening
    }
}
