import CryptoKit
import Foundation
import Security

/// One protected item keeps the key and its anti-replay history together.
/// A concurrent first link uses add only. Later saves require the exact revision.
protocol IdentityBackend: Sendable {
    func read(access: KeychainAccess) throws -> Data?
    func save(_ bytes: Data, revision: UUID, replacing: UUID?, access: KeychainAccess, current: () -> Bool) throws
}

/// Use the same non-syncing login keychain as saved sign-ins.
struct IdentityKeychain: IdentityBackend {
    static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "Noise ID",
         kSecAttrAccount as String: "identity.v1",
         kSecAttrSynchronizable as String: false]
    }

    func read(access: KeychainAccess) throws -> Data? {
        var match = Self.query
        match[kSecReturnData as String] = true
        match[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = try KeychainGate.shared.perform(match, access: access) {
            SecItemCopyMatching($0 as CFDictionary, &item)
        }
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let bytes = item as? Data else { throw KeychainUnavailable(status: status) }
        return bytes
    }

    static func attributes(_ bytes: Data, revision: UUID) -> [String: Any] {
        [kSecAttrGeneric as String: Data(revision.uuidString.utf8),
         kSecValueData as String: bytes]
    }

    func save(_ bytes: Data, revision: UUID, replacing: UUID?, access: KeychainAccess, current: () -> Bool) throws {
        var match = Self.query
        let changes = Self.attributes(bytes, revision: revision)
        if let replacing {
            match[kSecAttrGeneric as String] = Data(replacing.uuidString.utf8)
        } else {
            match.merge(changes) { _, value in value }
        }
        let status = try KeychainGate.shared.perform(match, access: access) { query in
            guard current() else { throw MacBridgeError("Inactive server") }
            return replacing == nil ? SecItemAdd(query as CFDictionary, nil)
                : SecItemUpdate(query as CFDictionary, changes as CFDictionary)
        }
        guard status == errSecSuccess else { throw MacBridgeError("Couldn’t save your Noise ID. Try again.") }
    }
}

struct IdentityRecord: Codable, Sendable {
    struct Link: Codable, Equatable {
        let pin: Data
        let member: Int64
    }

    struct Challenge: Codable {
        let nonce: Data
        let issued: Int64
    }

    struct Route: Codable, Equatable {
        let pair: Data
        let pin: Data
        let channel: Int64
        let epoch: Int64
    }

    var revision = UUID()
    private let seed: Data
    let publicKey: Data
    var links: [String: Link] = [:]
    var challenges: [String: [Challenge]] = [:]
    var routes: [Route] = []

    init(key: Curve25519.Signing.PrivateKey = .init()) {
        seed = key.rawRepresentation
        publicKey = key.publicKey.rawRepresentation
    }

    func signingKey() throws -> Curve25519.Signing.PrivateKey {
        guard let key = try? Curve25519.Signing.PrivateKey(rawRepresentation: seed),
              key.publicKey.rawRepresentation == publicKey else { throw MacBridgeError("Could not load local Noise ID.") }
        return key
    }

    var publicFields: [String: Any] {
        ["publicKey": IdentityWire.base64(publicKey), "fingerprint": IdentityWire.fingerprint(publicKey)]
    }

    func checkOwner(_ pin: Data, origin: String) throws {
        guard !links.contains(where: { $0.key != origin && $0.value.pin == pin }) else {
            throw MacBridgeError("This server is linked at another address. Remove that address before linking here.")
        }
    }

    mutating func record(_ route: Route) {
        if let index = routes.firstIndex(where: { $0.pair == route.pair }) {
            routes[index] = route
        } else {
            routes.append(route)
            if routes.count > 512 { routes.removeFirst() }
        }
    }
}

/// All Security framework calls stay off the UI thread, including launcher reads.
actor IdentityVault {
    private let backend: IdentityBackend

    init(backend: IdentityBackend = IdentityKeychain()) {
        self.backend = backend
    }

    func load(access: KeychainAccess = .automatic) throws -> IdentityRecord? {
        guard var bytes = try backend.read(access: access) else { return nil }
        defer { bytes.resetBytes(in: bytes.indices) }
        guard let record = try? PropertyListDecoder().decode(IdentityRecord.self, from: bytes) else {
            throw MacBridgeError("Could not load local Noise ID.")
        }
        _ = try record.signingKey()
        return record
    }

    func save(_ record: IdentityRecord, replacing: UUID?, access: KeychainAccess = .automatic,
              current: @MainActor @Sendable () -> Bool) throws {
        var updated = record
        updated.revision = UUID()
        var bytes = try PropertyListEncoder().encode(updated)
        defer { bytes.resetBytes(in: bytes.indices) }
        try backend.save(bytes, revision: updated.revision, replacing: replacing, access: access) {
            DispatchQueue.main.sync { current() }
        }
    }

    func clear(_ origin: String, current: @MainActor @Sendable () -> Bool) throws {
        guard var record = try load(), record.links.removeValue(forKey: origin) != nil else { return }
        try save(record, replacing: record.revision, current: current)
    }
}
