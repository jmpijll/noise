import Carbon.HIToolbox
import Foundation

/// Register only the chosen combinations. No keyboard monitor or event tap.
@MainActor
final class HotkeyController {
    var event: (VoiceShortcut, Bool) -> Void = { _, _ in }
    private(set) var bindings: [VoiceShortcut: HotkeyBinding] = [:]
    private let defaults: UserDefaults
    private var keys: [VoiceShortcut: (id: UInt32, ref: EventHotKeyRef)] = [:]
    private var handler: EventHandlerRef?
    private var wanted = Set<VoiceShortcut>()
    private var latch = KeyLatch()
    private var serial: UInt32 = 0
    private static let signature: OSType = 0x4E4F_4953 // NOIS

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        for action in VoiceShortcut.allCases {
            bindings[action] = defaults.data(forKey: action.storeKey)
                .flatMap { try? JSONDecoder().decode(HotkeyBinding.self, from: $0) }
                .flatMap { try? $0.checked() } ?? action.initial
        }
    }

    func set(_ requested: HotkeyBinding, for action: VoiceShortcut) throws {
        let next = try requested.checked()
        try action.check(next, against: bindings)
        unregister(action)
        if next.global, !register(action, next) {
            sync()
            throw MacBridgeError("Another app uses that shortcut")
        }
        bindings[action] = next
        defaults.set(try JSONEncoder().encode(next), forKey: action.storeKey)
        sync()
    }

    func sync(connected: Bool, front: Bool, shown: Bool, talk: Bool) {
        wanted = Set(bindings.compactMap { action, binding in
            let active = action == .ptt ? connected && talk && binding.global
                : binding.registers(connected: connected, noiseInFront: front, callShown: shown)
            return active ? action : nil
        })
        sync()
    }

    private func sync() {
        for (action, binding) in bindings {
            if !wanted.contains(action) || binding.isOff { unregister(action) }
            else if keys[action] == nil { _ = register(action, binding) }
        }
    }

    private func register(_ action: VoiceShortcut, _ binding: HotkeyBinding) -> Bool {
        guard let code = binding.keyCode, installHandler() else { return false }
        serial &+= 1
        let id = EventHotKeyID(signature: Self.signature, id: serial)
        var ref: EventHotKeyRef?
        guard RegisterEventHotKey(code, binding.carbonModifiers, id, GetApplicationEventTarget(), 0, &ref) == noErr,
              let ref else { return false }
        keys[action] = (serial, ref)
        return true
    }

    private func unregister(_ action: VoiceShortcut) {
        guard let key = keys.removeValue(forKey: action) else { return }
        UnregisterEventHotKey(key.ref)
        if latch.edge(action, down: false) { event(action, false) }
    }

    private func handle(_ key: EventHotKeyID, down: Bool) -> OSStatus {
        guard key.signature == Self.signature, let action = keys.first(where: { $0.value.id == key.id })?.key
        else { return OSStatus(eventNotHandledErr) }
        if latch.edge(action, down: down) { event(action, down) }
        return noErr
    }

    private func installHandler() -> Bool {
        if handler != nil { return true }
        var kinds = [kEventHotKeyPressed, kEventHotKeyReleased].map {
            EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32($0))
        }
        return InstallEventHandler(GetApplicationEventTarget(), { _, event, context in
            guard let context, let event else { return OSStatus(eventNotHandledErr) }
            var key = EventHotKeyID()
            guard GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                    nil, MemoryLayout.size(ofValue: key), nil, &key) == noErr else { return OSStatus(eventNotHandledErr) }
            let controller = Unmanaged<HotkeyController>.fromOpaque(context).takeUnretainedValue()
            let down = GetEventKind(event) == kEventHotKeyPressed
            return MainActor.assumeIsolated { controller.handle(key, down: down) }
        }, 2, &kinds, Unmanaged.passUnretained(self).toOpaque(), &handler) == noErr
    }
}
