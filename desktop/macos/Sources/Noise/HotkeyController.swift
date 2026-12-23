import Carbon.HIToolbox
import Foundation

/// The system-wide shortcut through RegisterEventHotKey, which needs no
/// Accessibility or Input Monitoring permission.
@MainActor
final class HotkeyController {
    var pressed: () -> Void = {}
    private(set) var binding: HotkeyBinding
    private let defaults: UserDefaults
    private var hotKey: EventHotKeyRef?
    private var registered: HotkeyBinding?
    private var handler: EventHandlerRef?
    private var wanted = false
    private static let storeKey = "noise.muteHotkey.v1"
    private static let signature: OSType = 0x4E4F_4953 // NOIS

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        binding = defaults.data(forKey: Self.storeKey)
            .flatMap { try? JSONDecoder().decode(HotkeyBinding.self, from: $0) }
            .flatMap { try? $0.checked() } ?? .off
    }

    /// Saves the shortcut, or throws and keeps the old one.
    func set(_ requested: HotkeyBinding) throws {
        let next = try requested.checked()
        unregister()
        if !next.isOff, next.global {
            // Another app may hold these keys. Find out now, not mid-game.
            guard register(next) else {
                sync()
                throw MacBridgeError("Another app uses that shortcut")
            }
            unregister()
        }
        binding = next
        defaults.set(try? JSONEncoder().encode(next), forKey: Self.storeKey)
        sync()
    }

    func setWanted(_ wanted: Bool) {
        guard wanted != self.wanted else { return }
        self.wanted = wanted
        sync()
    }

    private func sync() {
        if !wanted || registered != binding { unregister() }
        if wanted, hotKey == nil, !binding.isOff { _ = register(binding) }
    }

    private func register(_ binding: HotkeyBinding) -> Bool {
        guard let code = binding.keyCode, installHandler() else { return false }
        let id = EventHotKeyID(signature: Self.signature, id: 1)
        let status = RegisterEventHotKey(code, binding.carbonModifiers, id, GetApplicationEventTarget(), 0, &hotKey)
        guard status == noErr, hotKey != nil else {
            hotKey = nil
            return false
        }
        registered = binding
        return true
    }

    private func unregister() {
        if let hotKey { UnregisterEventHotKey(hotKey) }
        hotKey = nil
        registered = nil
    }

    private func installHandler() -> Bool {
        if handler != nil { return true }
        var kind = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        // Carbon calls back on the main thread. The controller lives as long as the app.
        return InstallEventHandler(GetApplicationEventTarget(), { _, _, context in
            guard let context else { return OSStatus(eventNotHandledErr) }
            let controller = Unmanaged<HotkeyController>.fromOpaque(context).takeUnretainedValue()
            MainActor.assumeIsolated { if controller.hotKey != nil { controller.pressed() } }
            return noErr
        }, 1, &kind, Unmanaged.passUnretained(self).toOpaque(), &handler) == noErr
    }
}
