import CryptoKit
import Foundation
import Security

/// Generic password items in the login keychain, one per server origin.
/// This Mac only: never synced through iCloud.
struct KeychainItems: KeychainBackend {
    let service: String

    func read(_ account: String) throws -> Data? {
        var query = base(account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var found: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &found)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = found as? Data else { throw KeychainUnavailable(status: status) }
        return data
    }

    func write(_ account: String, _ data: Data) throws {
        var status = SecItemUpdate(base(account) as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecItemNotFound {
            var item = base(account)
            item[kSecValueData as String] = data
            item[kSecAttrLabel as String] = "Noise sign-in"
            status = SecItemAdd(item as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeychainUnavailable(status: status) }
    }

    func delete(_ account: String) throws {
        let status = SecItemDelete(base(account) as CFDictionary)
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

    init(defaults: UserDefaults = .standard) {
        let key = "noise.signedOut.v1"
        vault = KeychainSessionVault(
            backend: KeychainItems(service: "Noise session"),
            digest: { SHA256.hash(data: Data($0.utf8)).map { String(format: "%02x", $0) }.joined() },
            signedOut: defaults.dictionary(forKey: key) as? [String: String] ?? [:],
            saveSignedOut: { defaults.set($0, forKey: key) })
    }

    func load(_ origin: ServerOrigin) async throws -> String? {
        try await withCheckedThrowingContinuation { done in
            queue.async { done.resume(with: Result { try self.vault.load(origin.key) }) }
        }
    }

    func save(_ origin: ServerOrigin, _ session: String) async -> KeychainSessionVault.Saved? {
        await withCheckedContinuation { done in
            queue.async { done.resume(returning: self.vault.save(origin.key, session)) }
        }
    }

    func clear(_ origin: ServerOrigin, token: String?) async throws -> KeychainSessionVault.Cleared {
        try await withCheckedThrowingContinuation { done in
            queue.async { done.resume(with: Result { try self.vault.clear(origin.key, token: token) }) }
        }
    }
}
