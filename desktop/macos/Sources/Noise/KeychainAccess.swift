import Foundation
import LocalAuthentication
import Security

enum KeychainAccess: Sendable { case automatic, interactive }

protocol KeychainInteraction {
    func get(_ allowed: inout DarwinBoolean) -> OSStatus
    func set(_ allowed: Bool) -> OSStatus
}

/// SecItem defaults to the file-based login keychain (Apple TN3137).
/// SecItem.h explicitly limits the LAContext no-UI behavior to data
/// protection items. Keep the two legacy calls confined to this adapter.
private struct LoginKeychainInteraction: KeychainInteraction {
    @available(macOS, deprecated: 10.10)
    func get(_ allowed: inout DarwinBoolean) -> OSStatus {
        SecKeychainGetUserInteractionAllowed(&allowed)
    }

    @available(macOS, deprecated: 10.10)
    func set(_ allowed: Bool) -> OSStatus {
        SecKeychainSetUserInteractionAllowed(allowed)
    }
}

/// Both vaults use this gate, including explicit requests, since the legacy
/// interaction switch is shared. Never suspend or leave the calling thread
/// between saving the switch and restoring it.
final class KeychainGate: @unchecked Sendable {
    static let shared = KeychainGate(LoginKeychainInteraction())
    private let lock = NSLock()
    private let interaction: KeychainInteraction

    init(_ interaction: KeychainInteraction) { self.interaction = interaction }

    func perform(_ query: [String: Any], access: KeychainAccess = .automatic,
                 _ operation: ([String: Any]) throws -> OSStatus) throws -> OSStatus {
        lock.lock()
        defer { lock.unlock() }
        if access == .interactive { return try operation(query) }

        var previous = DarwinBoolean(false)
        let status = interaction.get(&previous)
        guard status == errSecSuccess else { throw KeychainUnavailable(status: status) }
        if previous.boolValue {
            let disable = interaction.set(false)
            guard disable == errSecSuccess else { throw KeychainUnavailable(status: disable) }
        }
        defer { if previous.boolValue { _ = interaction.set(true) } }

        var silent = query
        let context = LAContext()
        context.interactionNotAllowed = true
        silent[kSecUseAuthenticationContext as String] = context
        return try operation(silent)
    }
}
