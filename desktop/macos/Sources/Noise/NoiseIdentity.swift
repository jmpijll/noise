import CryptoKit
import Foundation

/// A server can learn the public identity only through an approved link to
/// this account. The launcher has its own native-only read.
@MainActor
final class NoiseIdentity {
    typealias Current = @MainActor @Sendable () -> Bool

    private struct Pending {
        let visit: UUID
        let account: IdentityAccount
        let proof: [String: Any]
        let message: Data
        let expires: Double

        func matches(_ payload: [String: Any], key: Data) throws -> Bool {
            let aliases = ["publicKey": "public_key", "serverPin": "server_pin",
                           "memberId": "member_id", "issuedAt": "issued_at"]
            for (name, value) in proof where name != "pendingCommit" {
                var raw = payload[name]
                if let alias = aliases[name], let other = payload[alias] {
                    guard raw == nil else { return false }
                    raw = other
                }
                if let text = value as? String {
                    guard raw as? String == text else { return false }
                } else if try IdentityWire.number(raw) != value as? Int64 { return false }
            }
            guard proof["publicKey"] as? String == IdentityWire.base64(key) else { return false }
            let signature = try IdentityWire.decode(proof["signature"], length: 64)
            return try Curve25519.Signing.PublicKey(rawRepresentation: key).isValidSignature(signature, for: message)
        }
    }

    private let vault: IdentityVault
    private let now: @MainActor @Sendable () -> Double
    private var pending: [String: Pending] = [:]
    private var busy = false
    // A cancelled sheet may have gone away during an authorized write.
    private(set) var restoredFingerprint: String?

    func acknowledgedRestore(_ fingerprint: String) {
        if restoredFingerprint == fingerprint { restoredFingerprint = nil }
    }

    init(vault: IdentityVault = IdentityVault(),
         now: @escaping @MainActor @Sendable () -> Double = { Date().timeIntervalSince1970 }) {
        self.vault = vault
        self.now = now
    }

    func getLocalIdentity() async throws -> [String: Any] {
        guard let record = try await vault.load() else { return ["exists": false] }
        var result = record.publicFields
        result["exists"] = true
        return result
    }

    func exportRequest(passphrase: String, current: Current) async throws -> BackupRequest {
        guard let record = try await vault.load(access: .interactive) else { throw BackupError.noIdentity }
        guard current() else { throw CancellationError() }
        var keys = Data(capacity: 64)
        defer { keys.resetBytes(in: keys.indices) }
        keys.append(try record.signingKey().rawRepresentation)
        keys.append(record.publicKey)
        return try BackupRequest(.export, passphrase: passphrase, body: keys)
    }

    /// Keep replay protection across replacement. Only links and uncommitted
    /// approvals belong to the outgoing key. A repeat restore is a no-op.
    func install(_ incoming: IdentityRecord, current: @escaping Current,
                 confirm: (String, String) async -> Bool) async throws -> String {
        guard !busy else { throw BackupError.restoreFailed }
        busy = true
        defer { busy = false }
        let old = try await vault.load(access: .interactive)
        guard current() else { throw CancellationError() }
        let fingerprint = IdentityWire.fingerprint(incoming.publicKey)
        var record = incoming
        if let old {
            if old.publicKey == incoming.publicKey { return fingerprint }
            guard await confirm(IdentityWire.fingerprint(old.publicKey), fingerprint) else { throw CancellationError() }
            record.routes = old.routes
            record.challenges = old.challenges
        }
        guard current(), try await vault.load(access: .interactive)?.revision == old?.revision, current() else {
            throw BackupError.restoreFailed
        }
        try await vault.save(record, replacing: old?.revision, access: .interactive, current: current)
        pending.removeAll()
        restoredFingerprint = fingerprint
        return fingerprint
    }

    func clear(_ origin: String, current: Current = { true }) async throws {
        pending[origin] = nil
        try await vault.clear(origin, current: current)
    }

    func handle(_ call: MacBridgeCall, origin: String, visit: UUID, current: @escaping Current,
                session: () async throws -> String?, confirm: (IdentityApproval) async -> Bool) async throws -> Any {
        let inactive = MacBridgeError("Inactive server")
        guard current() else { throw inactive }
        if call.method == .getIdentityStatus {
            let raw = call.payload["memberId"]
            let member = raw == nil || raw is NSNull ? nil : try IdentityWire.number(raw)
            var reply: [String: Any] = ["available": true, "origin": origin, "bound": false]
            guard let account = try? IdentityAccount(await session()), member == nil || member == account.member,
                  let record = try? await vault.load(), let link = record.links[origin],
                  link.member == account.member, link.pin == account.pin,
                  (try? record.checkOwner(link.pin, origin: origin)) != nil else { return reply }
            guard current(), now() < account.expires else { throw inactive }
            reply["bound"] = true
            reply["serverPin"] = IdentityWire.hex(link.pin)
            reply["memberId"] = link.member
            return reply.merging(record.publicFields) { _, value in value }
        }

        guard !busy else { throw MacBridgeError("Finish the current Noise ID request first.") }
        busy = true
        defer { busy = false }
        if call.method == .clearIdentityBinding {
            try await clear(origin, current: current)
            return true
        }

        let ticket = call.method == .commitIdentityBinding ? pending.removeValue(forKey: origin) : nil
        let account = try IdentityAccount(await session())
        let loaded = try await vault.load(access: call.keychainAccess)
        let start = now()
        guard current(), (0...Double(IdentityWire.maxInteger)).contains(start), start < account.expires
        else { throw inactive }
        let link = IdentityRecord.Link(pin: account.pin, member: account.member)
        if call.method == .commitIdentityBinding {
            guard let ticket, ticket.visit == visit, ticket.account == account, start < ticket.expires,
                  var record = loaded, try ticket.matches(call.payload, key: record.publicKey) else {
                throw MacBridgeError("No matching Noise ID link to confirm.")
            }
            try record.checkOwner(account.pin, origin: origin)
            record.links[origin] = link
            let valid: Current = { [now] in current() && now() < ticket.expires }
            try await vault.save(record, replacing: record.revision, current: valid)
            guard valid() else { throw inactive }
            var reply = record.publicFields
            reply["committed"] = true
            reply["bound"] = true
            reply["serverPin"] = IdentityWire.hex(link.pin)
            reply["origin"] = origin
            reply["memberId"] = link.member
            return reply
        }

        guard call.method == .signIdentityBind || (call.method == .signDmRoute && loaded != nil) else {
            throw MacBridgeError("Noise ID is not linked to this server.")
        }
        // Only a successful lookup returning "not found" permits a first key.
        var record = loaded ?? IdentityRecord()
        let approval = try IdentityApproval.prepare(call, origin: origin, account: account, record: record,
                                                    now: Int64(start))
        let expires = min(account.expires, Double(approval.expires))
        let valid: Current = { [now] in current() && (start..<expires).contains(now()) }
        guard await confirm(approval) else { throw MacBridgeError("Cancelled") }
        // After the sheet, refresh both stores. No suspension between the
        // final document/clock check and signing the exact bytes shown.
        guard try await vault.load(access: .interactive)?.revision == loaded?.revision,
              try IdentityAccount(await session()) == account, valid() else { throw inactive }
        let signature = try record.signingKey().signature(for: approval.message)
        var result = approval.fields
        result["signature"] = IdentityWire.base64(signature)
        switch approval.operation {
        case .bind(let challenge, let deferred):
            var used = record.challenges[origin, default: []].filter { $0.issued >= challenge.issued - 600 }
            used.append(challenge)
            record.challenges[origin] = Array(used.suffix(64))
            if !deferred { record.links[origin] = link }
        case .route(let route):
            record.record(route)
        }
        // A signature never leaves if its history could not be persisted.
        try await vault.save(record, replacing: loaded?.revision, access: .interactive, current: valid)
        guard valid() else { throw inactive }
        if case .bind(_, let deferred) = approval.operation {
            pending = pending.filter { $0.value.expires > start }
            pending[origin] = deferred ? Pending(visit: visit, account: account, proof: result,
                                                  message: approval.message, expires: expires) : nil
        }
        return result
    }
}
