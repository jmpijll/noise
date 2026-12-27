import CryptoKit
import Foundation

/// A confirmation describes an immutable, typed operation. The only possible
/// signing inputs are generated here, before presenting that confirmation.
struct IdentityApproval {
    enum Operation {
        case bind(IdentityRecord.Challenge, deferred: Bool)
        case route(IdentityRecord.Route)
    }

    let title: String
    let body: String
    let button: String
    let expires: Int64
    let operation: Operation
    let message: Data
    let fields: [String: Any]

    private init(title: String, body: String, button: String, expires: Int64,
                 operation: Operation, message: Data, fields: [String: Any]) {
        self.title = title
        self.body = body
        self.button = button
        self.expires = expires
        self.operation = operation
        self.message = message
        self.fields = fields
    }

    static func prepare(_ call: MacBridgeCall, origin: String, account: IdentityAccount,
                        record: IdentityRecord, now: Int64) throws -> IdentityApproval {
        let p = call.payload
        guard origin.utf8.count <= 256, p["origin"] == nil || p["origin"] as? String == origin else {
            throw MacBridgeError("Origin mismatch")
        }
        let member = try IdentityWire.number(p["memberId"])
        guard member == account.member else { throw MacBridgeError("Sign in to this account first.") }
        let pin = account.pin
        let pinHex = IdentityWire.hex(pin)
        let own = record.publicKey
        var fields = record.publicFields
        let existing = record.links[origin]

        if call.method == .signIdentityBind {
            struct Options: Decodable { let replace, deferCommit: Bool? }
            let options = try call.decode(Options.self)
            guard try IdentityWire.pin(p["serverPin"] as? String) == pin else {
                throw MacBridgeError("Server pin mismatch")
            }
            let label = try IdentityWire.label(p["accountLabel"])
            let nonce = try IdentityWire.decode(p["challenge"])
            var expires = now + 300
            if let raw = p["expiresAt"], !(raw is NSNull) {
                let end = try IdentityWire.number(raw)
                guard end > now, end <= now + 3600 else { throw MacBridgeError("Invalid or expired challenge") }
                expires = min(end, expires)
            }
            guard record.challenges[origin]?.contains(where: { $0.issued >= now - 600 && $0.nonce == nonce }) != true
            else { throw MacBridgeError("Challenge already used") }
            try record.checkOwner(pin, origin: origin)
            var title = "Link Noise ID to this server?"
            var effect = ""
            if let existing, existing.pin != pin {
                title = "Server pin changed. Relink Noise ID?"
                effect = "Linked pin\n\(IdentityWire.display(IdentityWire.hex(existing.pin)))\nOnly continue if the owner confirmed the change.\n\n"
            } else if let existing, existing.member != member {
                guard options.replace == true else { throw MacBridgeError("Wrong account for this server's Noise ID binding.") }
                effect = "Replaces the local link for member #\(existing.member).\n\n"
            }
            let body = """
            \(origin)
            \(label) (member #\(member))

            \(effect)Server pin
            \(IdentityWire.display(pinHex))

            Your Noise ID
            \(IdentityWire.display(IdentityWire.fingerprint(own)))

            Servers you link can tell these accounts belong to the same Noise ID. Only this server and your DM contacts on it will see this Noise ID.
            """
            let deferred = options.deferCommit == true
            fields["origin"] = origin
            fields["serverPin"] = pinHex
            fields["memberId"] = member
            fields["challenge"] = IdentityWire.base64(nonce)
            fields["issuedAt"] = now
            fields["pendingCommit"] = deferred
            return IdentityApproval(title: title, body: body, button: "Link Noise ID", expires: expires,
                operation: .bind(.init(nonce: nonce, issued: now), deferred: deferred),
                message: IdentityWire.binding(pin: pin, origin: origin, member: member, key: own,
                                              challenge: nonce, issued: now), fields: fields)
        }

        guard call.method == .signDmRoute, let action = p["action"] as? String,
              action == "propose" || action == "accept" else { throw MacBridgeError("Invalid route action") }
        guard let existing, existing.pin == pin else { throw MacBridgeError("Noise ID is not linked to this server.") }
        guard existing.member == member else { throw MacBridgeError("Wrong account for this server's Noise ID binding.") }
        try record.checkOwner(pin, origin: origin)
        guard try IdentityWire.pin(p["canonicalServerPin"] as? String) == pin else {
            throw MacBridgeError("DM home must be this server.")
        }
        let peer = try IdentityWire.decode(p["peerPublicKey"])
        let fingerprint = IdentityWire.fingerprint(peer)
        guard p["peerFingerprint"] as? String == fingerprint else { throw MacBridgeError("Peer fingerprint mismatch") }
        let pair = try IdentityWire.pair(own, peer)
        guard try IdentityWire.pin(p["pairId"] as? String) == pair else { throw MacBridgeError("Pair ID mismatch") }
        let channel = try IdentityWire.number(p["canonicalChannelId"])
        var epoch = try IdentityWire.number(p["epoch"])
        let last = record.routes.first { $0.pair == pair }
        guard epoch - 65_536 <= (last?.epoch ?? 0) else { throw MacBridgeError("Route epoch too far ahead") }
        if let last, epoch < last.epoch || (epoch == last.epoch && (last.channel != channel || last.pin != pin)) {
            guard action == "propose", last.epoch < IdentityWire.maxInteger else {
                throw MacBridgeError("Route epoch already signed")
            }
            epoch = last.epoch + 1
        }
        let bytes = IdentityWire.route(pair: pair, pin: pin, channel: channel, epoch: epoch)
        if action == "accept" {
            let signature = try IdentityWire.decode(p["proposerSignature"], length: 64)
            guard let key = try? Curve25519.Signing.PublicKey(rawRepresentation: peer),
                  key.isValidSignature(signature, for: bytes) else { throw MacBridgeError("Invalid proposer signature") }
        } else if let signature = p["proposerSignature"], !(signature is NSNull) {
            throw MacBridgeError("Invalid proposer signature")
        }
        var peerName = ""
        if let raw = p["peerLabel"], !(raw is NSNull),
           (raw as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) != "" {
            peerName = try IdentityWire.label(raw) + "\n"
        }
        let verb = action == "accept" ? "Accept" : "Propose"
        let body = """
        \(origin)
        Member #\(member) · DM #\(channel) · Revision \(epoch)

        DM home pin
        \(IdentityWire.display(pinHex))

        Peer Noise ID
        \(peerName)\(IdentityWire.display(fingerprint))

        Once both of you sign, active DMs between these two Noise IDs will use this home server. Other servers stay read-only until cleared.
        """
        fields["action"] = action
        fields["pairId"] = IdentityWire.hex(pair)
        fields["canonicalServerPin"] = pinHex
        fields["canonicalChannelId"] = channel
        fields["epoch"] = epoch
        return IdentityApproval(title: "\(verb) this server as your shared DM home?", body: body,
            button: "\(verb) DM home", expires: now + 300,
            operation: .route(.init(pair: pair, pin: pin, channel: channel, epoch: epoch)),
            message: bytes, fields: fields)
    }
}
