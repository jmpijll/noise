import CryptoKit
import Foundation
import Security

/// Generic password items in the login keychain, one per server origin.
/// This Mac only: never synced through iCloud.
struct KeychainItems: KeychainBackend {
    let service: String

    func read(_ account: String, access: KeychainAccess) throws -> Data? {
        var query = base(account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var found: CFTypeRef?
        let status = try KeychainGate.shared.perform(query, access: access) {
            SecItemCopyMatching($0 as CFDictionary, &found)
        }
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = found as? Data else { throw KeychainUnavailable(status: status) }
        return data
    }

    func silentUpdate(_ account: String, _ bytes: Data) throws {
        let status = try KeychainGate.shared.perform(base(account)) {
            SecItemUpdate($0 as CFDictionary, [kSecValueData as String: bytes] as CFDictionary)
        }
        guard status == errSecSuccess else { throw KeychainUnavailable(status: status) }
    }

    func write(_ account: String, _ data: Data, ifCurrent: () -> Bool) throws {
        let status = try KeychainGate.shared.perform(base(account)) { query in
            guard ifCurrent() else { throw CancellationError() }
            let update = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
            guard update == errSecItemNotFound else { return update }
            var item = query
            item[kSecValueData as String] = data
            item[kSecAttrLabel as String] = "Noise sign-in"
            guard ifCurrent() else { throw CancellationError() }
            return SecItemAdd(item as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeychainUnavailable(status: status) }
    }

    func delete(_ account: String) throws {
        let status = try KeychainGate.shared.perform(base(account)) { SecItemDelete($0 as CFDictionary) }
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeychainUnavailable(status: status) }
    }

    private func base(_ account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: service,
         kSecAttrAccount as String: account]
    }
}

/// Keychain can wait for a macOS prompt, so it never runs on the main thread.
/// One queue keeps a sign-out and a newer sign-in in order.
final class KeychainSessions: @unchecked Sendable {
    private let queue = DispatchQueue(label: "noise.keychain")
    private let vault: KeychainSessionVault

    init(vault: KeychainSessionVault) { self.vault = vault }

    init(defaults: UserDefaults = .standard) {
        let key = "noise.signedOut.v1"
        vault = KeychainSessionVault(
            backend: KeychainItems(service: "Noise session"),
            digest: { SHA256.hash(data: Data($0.utf8)).map { String(format: "%02x", $0) }.joined() },
            signedOut: defaults.dictionary(forKey: key) as? [String: String] ?? [:],
            saveSignedOut: { defaults.set($0, forKey: key) })
    }

    func load(_ origin: ServerOrigin, access: KeychainAccess = .automatic) async throws -> String? {
        try await withCheckedThrowingContinuation { done in
            queue.async { done.resume(with: Result { try self.vault.load(origin.key, access: access) }) }
        }
    }

    func offline(_ origin: ServerOrigin, preparing: Bool) async throws -> OfflineSession? {
        try await withCheckedThrowingContinuation { done in
            queue.async { done.resume(with: Result { try self.vault.offline(origin.key, preparing: preparing) }) }
        }
    }

    func save(_ origin: ServerOrigin, _ session: String, registration: Int,
              ifCurrent: (@MainActor @Sendable () -> Bool)? = nil) async -> KeychainSessionVault.Saved? {
        await withCheckedContinuation { done in
            queue.async {
                // The caller awaits asynchronously. Only the identity check runs
                // on main, never a Keychain call or a wait for a Keychain prompt.
                let saved = self.vault.save(origin.key, session, registration: registration) {
                    guard let ifCurrent else { return true }
                    return DispatchQueue.main.sync { ifCurrent() }
                }
                done.resume(returning: saved)
            }
        }
    }

    func remove(_ origin: ServerOrigin, registration: Int) async throws {
        try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
            queue.async { done.resume(with: Result { try self.vault.remove(origin.key, registration: registration) }) }
        }
    }

    func clear(_ origin: ServerOrigin, token: String?) async throws -> KeychainSessionVault.Cleared {
        try await withCheckedThrowingContinuation { done in
            queue.async { done.resume(with: Result { try self.vault.clear(origin.key, token: token) }) }
        }
    }
}
