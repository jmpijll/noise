import CryptoKit
import Foundation

protocol KeychainBackend {
    /// Nil when there is no entry. Throws when Keychain cannot say.
    func read(_ account: String, access: KeychainAccess) throws -> Data?
    /// Check at the point of mutation, including after any blocking work.
    func write(_ account: String, _ data: Data, ifCurrent: () -> Bool) throws
    func delete(_ account: String) throws
    func silentUpdate(_ account: String, _ bytes: Data) throws
}

extension KeychainBackend {
    func silentUpdate(_ account: String, _ bytes: Data) throws {
        try write(account, bytes, ifCurrent: { true })
    }
}

struct KeychainUnavailable: LocalizedError, Equatable {
    var status: Int32 = 0
    var errorDescription: String? { "Keychain unavailable" }
}

/// The page's sign-in for each server (W183, W184). The JSON is the page's:
/// only its token, pin and deadline are looked at. Not thread safe;
/// `KeychainSessions` runs it on one queue.
final class KeychainSessionVault {
    static let maxLength = 8192
    static let week: Double = 7 * 24 * 60 * 60 * 1000

    struct Saved: Equatable {
        /// False when this sign-in lasts for this launch at most.
        var kept: Bool
        var expiresAt: Double?
    }

    enum Cleared: Equatable {
        /// No sign-in here, or another account's.
        case nothing
        /// Only a sign-in made during an outage. Keychain is as it was.
        case launch
        case saved
    }

    /// A sign-out of whatever account an unreadable entry holds.
    private static let anyToken = "*"

    private let backend: KeychainBackend
    private let digest: (String) -> String
    private let now: () -> Double
    /// Servers whose entry could not be read. It is left as it is.
    private var outage = Set<String>()
    /// Sign-ins made during an outage. Never written anywhere.
    private var memory: [String: String] = [:]
    /// Sign-outs Keychain refused: server to token digest. That token is never restored.
    private var signedOut: [String: String]
    private let saveSignedOut: ([String: String]) -> Void
    /// Removed servers (`ServerStore.registration`). A late save for one is refused.
    private var removed = Set<Int>()

    init(backend: KeychainBackend, digest: @escaping (String) -> String,
         signedOut: [String: String] = [:], saveSignedOut: @escaping ([String: String]) -> Void = { _ in },
         now: @escaping () -> Double = { Date().timeIntervalSince1970 * 1000 }) {
        self.backend = backend
        self.digest = digest
        self.signedOut = signedOut
        self.saveSignedOut = saveSignedOut
        self.now = now
    }

    func load(_ origin: String, access: KeychainAccess = .automatic) throws -> String? {
        if let session = memory[origin] { return session }
        let entry: String?
        do { entry = try read(origin, access: access) } catch {
            outage.insert(origin)
            throw error
        }
        outage.remove(origin)
        guard let entry, let token = Self.token(entry) else { return nil }
        if let out = signedOut[origin], out == Self.anyToken || out == digest(token) {
            if (try? backend.delete(origin)) != nil { forgetSignOut(origin) }
            return nil
        }
        guard var fields = Self.fields(entry), fields.removeValue(forKey: Self.shellKey) != nil else { return entry }
        return try String(decoding: JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys]), as: UTF8.self)
    }

    /// Keep a native-only random AES key inside the existing local password
    /// item. Never accept this field from a page or return it to one.
    private static let shellKey = "_noiseOfflineKey"
    private static func newKey() -> String {
        SymmetricKey(size: .bits256).withUnsafeBytes { Data($0).base64EncodedString() }
    }

    /// A legacy saved sign-in can acquire its key on first preparation. This
    /// uses update only and runs on the same queue as sign-out and removal.
    func offline(_ origin: String, preparing: Bool) throws -> OfflineSession? {
        guard memory[origin] == nil, !outage.contains(origin),
              let data = try backend.read(origin, access: .automatic),
              var entry = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let token = entry["token"] as? String, !token.isEmpty, token.utf8.count <= Self.maxLength,
              let pin = (entry["pin"] as? String)?.lowercased(), OfflineManifest.hex(pin, count: 64),
              let deadline = Self.finitePositiveNumber(entry["expiresAt"]), deadline > now(),
              signedOut[origin] != Self.anyToken, signedOut[origin] != digest(token) else { return nil }
        if preparing, entry[Self.shellKey] == nil {
            entry[Self.shellKey] = Self.newKey()
            try backend.silentUpdate(origin, JSONSerialization.data(withJSONObject: entry, options: [.sortedKeys]))
        }
        guard let value = entry[Self.shellKey] as? String, let key = Data(base64Encoded: value), key.count == 32
        else { return nil }
        return OfflineSession(token: token, pin: pin, expires: deadline, key: SymmetricKey(data: key))
    }

    /// Nil when `session` is not a session.
    func save(_ origin: String, _ session: String, ifCurrent: () -> Bool = { true }) -> Saved? {
        guard session.utf8.count <= Self.maxLength, var fields = Self.fields(session),
              let token = fields["token"] as? String, !token.isEmpty,
              let pin = fields["pin"] as? String,
              pin.range(of: "^[A-Fa-f0-9]{64}$", options: .regularExpression) != nil else { return nil }
        guard ifCurrent() else { return nil }
        var previous: String?
        var canWrite = memory[origin] == nil && !outage.contains(origin)
        if canWrite {
            // Read first: an entry that cannot be read must not be replaced.
            do { previous = try read(origin) } catch { canWrite = false }
        } else {
            previous = memory[origin]
        }
        let oldDeadline: Double?
        if let previous, let old = Self.fields(previous), old["token"] as? String == token {
            oldDeadline = Self.finitePositiveNumber(old["expiresAt"])
        } else {
            oldDeadline = nil
        }
        var expiresAt: Double? = nil
        if let rawExpiry = fields["expiresAt"], !(rawExpiry is NSNull) {
            guard let parsed = Self.finitePositiveNumber(rawExpiry) else { return nil }
            var deadline = min(parsed, now() + Self.week)
            // Saving the same sign-in again never extends it.
            if let oldDeadline { deadline = min(deadline, oldDeadline) }
            if deadline != parsed { fields["expiresAt"] = deadline }
            expiresAt = deadline
        } else if let oldDeadline {
            // Re-saving the same token without expiresAt never strips its existing deadline.
            fields["expiresAt"] = oldDeadline
            expiresAt = oldDeadline
        }
        fields.removeValue(forKey: Self.shellKey)
        guard let data = try? JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys]),
              let text = String(data: data, encoding: .utf8) else { return nil }
        guard ifCurrent() else { return nil }
        if canWrite {
            let old = previous.flatMap(Self.fields)
            let samePin = (old?["pin"] as? String)?.lowercased() == pin.lowercased()
            let prior = samePin ? old?[Self.shellKey] as? String : nil
            fields[Self.shellKey] = prior ?? Self.newKey()
        }
        if canWrite, let protected = try? JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys]),
           (try? backend.write(origin, protected, ifCurrent: ifCurrent)) != nil {
            // The final check inside write authorized this mutation. A
            // subsequent sign-out runs on this same queue and wins.
            forgetSignOut(origin)
            return Saved(kept: true, expiresAt: expiresAt)
        }
        // An invalidated write is not a launch-only sign-in either.
        guard ifCurrent() else { return nil }
        outage.insert(origin)
        memory[origin] = text
        return Saved(kept: false, expiresAt: expiresAt)
    }

    /// Also nil when that registration was removed, however late the save runs.
    func save(_ origin: String, _ session: String, registration: Int, ifCurrent: () -> Bool = { true }) -> Saved? {
        removed.contains(registration) ? nil : save(origin, session, ifCurrent: ifCurrent)
    }

    /// Forgets a removed server's sign-in. Throws like `clear`.
    func remove(_ origin: String, registration: Int) throws {
        removed.insert(registration)
        // A sign-in made during an outage hides the entry Keychain may still hold.
        if try clear(origin, token: nil) == .launch { _ = try clear(origin, token: nil) }
    }

    /// Sign-out. With a token, another account's sign-in stays. Throws when
    /// Keychain still holds the entry, which is then never restored.
    func clear(_ origin: String, token: String?) throws -> Cleared {
        if let session = memory[origin] {
            guard token == nil || Self.token(session) == token else { return .nothing }
            memory[origin] = nil
            // The next sign-in asks Keychain again. `save` reads before it writes.
            outage.remove(origin)
            return .launch
        }
        let entry: String?
        do { entry = try read(origin) } catch {
            rememberSignOut(origin, token.map(digest) ?? Self.anyToken)
            throw error
        }
        guard let entry else { return .nothing }
        let kept = Self.token(entry)
        guard token == nil || kept == token else { return .nothing }
        do { try backend.delete(origin) } catch {
            rememberSignOut(origin, kept.map(digest) ?? Self.anyToken)
            throw error
        }
        forgetSignOut(origin)
        return .saved
    }

    private func read(_ origin: String, access: KeychainAccess = .automatic) throws -> String? {
        try backend.read(origin, access: access).flatMap { String(data: $0, encoding: .utf8) }
    }

    private func rememberSignOut(_ origin: String, _ mark: String) {
        signedOut[origin] = mark
        saveSignedOut(signedOut)
    }

    private func forgetSignOut(_ origin: String) {
        if signedOut.removeValue(forKey: origin) != nil { saveSignedOut(signedOut) }
    }

    private static func fields(_ session: String) -> [String: Any]? {
        (try? JSONSerialization.jsonObject(with: Data(session.utf8))) as? [String: Any]
    }

    private static func token(_ session: String) -> String? { fields(session)?["token"] as? String }

    private static func finitePositiveNumber(_ value: Any?) -> Double? {
        guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
        let double = number.doubleValue
        return double.isFinite && double > 0 ? double : nil
    }
}
