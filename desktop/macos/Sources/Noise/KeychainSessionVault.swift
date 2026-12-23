import Foundation

protocol KeychainBackend {
    /// Nil when there is no entry. Throws when Keychain cannot say.
    func read(_ account: String) throws -> Data?
    func write(_ account: String, _ data: Data) throws
    func delete(_ account: String) throws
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

    init(backend: KeychainBackend, digest: @escaping (String) -> String,
         signedOut: [String: String] = [:], saveSignedOut: @escaping ([String: String]) -> Void = { _ in },
         now: @escaping () -> Double = { Date().timeIntervalSince1970 * 1000 }) {
        self.backend = backend
        self.digest = digest
        self.signedOut = signedOut
        self.saveSignedOut = saveSignedOut
        self.now = now
    }

    func load(_ origin: String) throws -> String? {
        if let session = memory[origin] { return session }
        let entry: String?
        do { entry = try read(origin) } catch {
            outage.insert(origin)
            throw error
        }
        outage.remove(origin)
        guard let entry, let token = Self.token(entry) else { return nil }
        if let out = signedOut[origin], out == Self.anyToken || out == digest(token) {
            if (try? backend.delete(origin)) != nil { forgetSignOut(origin) }
            return nil
        }
        return entry
    }

    /// Nil when `session` is not a session.
    func save(_ origin: String, _ session: String) -> Saved? {
        guard session.utf8.count <= Self.maxLength, var fields = Self.fields(session),
              let token = fields["token"] as? String, !token.isEmpty,
              let pin = fields["pin"] as? String,
              pin.range(of: "^[A-Fa-f0-9]{64}$", options: .regularExpression) != nil else { return nil }
        var previous: String?
        if memory[origin] == nil, !outage.contains(origin) {
            // Read first: an entry that cannot be read must not be replaced.
            do { previous = try read(origin) } catch { outage.insert(origin) }
        } else {
            previous = memory[origin]
        }
        var expiresAt = (fields["expiresAt"] as? NSNumber)?.doubleValue
        if var deadline = expiresAt {
            deadline = min(deadline, now() + Self.week)
            // Saving the same sign-in again never extends it.
            if let previous, let old = Self.fields(previous), old["token"] as? String == token,
               let oldDeadline = (old["expiresAt"] as? NSNumber)?.doubleValue {
                deadline = min(deadline, oldDeadline)
            }
            if deadline != expiresAt { fields["expiresAt"] = deadline }
            expiresAt = deadline
        }
        guard let data = try? JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys]),
              let text = String(data: data, encoding: .utf8) else { return nil }
        if memory[origin] == nil, !outage.contains(origin), (try? backend.write(origin, data)) != nil {
            forgetSignOut(origin)
            return Saved(kept: true, expiresAt: expiresAt)
        }
        outage.insert(origin)
        memory[origin] = text
        return Saved(kept: false, expiresAt: expiresAt)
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

    private func read(_ origin: String) throws -> String? {
        try backend.read(origin).flatMap { String(data: $0, encoding: .utf8) }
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
}
