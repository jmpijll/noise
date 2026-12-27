import CryptoKit
import Foundation

/// The fixed byte layouts in cross_dm.rs. No page-supplied bytes are signed directly.
enum IdentityWire {
    static let maxInteger: Int64 = 9_007_199_254_740_991

    static func hex(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    /// Match the eight groups in the Windows confirmation, without truncation.
    static func display(_ hex: String) -> String {
        var result = ""
        for (index, digit) in hex.uppercased().enumerated() {
            if index > 0 && index % 8 == 0 { result += index == 32 ? "\n" : " " }
            result.append(digit)
        }
        return result
    }

    static func pin(_ raw: String?) throws -> Data {
        guard let raw, raw.utf8.count == 64, raw.utf8.allSatisfy({
            (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0)
        }) else { throw MacBridgeError("Server pin mismatch") }
        var result = Data()
        var bytes = raw[...]
        while !bytes.isEmpty {
            guard let byte = UInt8(bytes.prefix(2), radix: 16) else { throw MacBridgeError("Server pin mismatch") }
            result.append(byte)
            bytes = bytes.dropFirst(2)
        }
        return result
    }

    static func base64(_ data: Data) -> String {
        data.base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    static func decode(_ value: Any?, length: Int = 32) throws -> Data {
        guard let text = value as? String, text.utf8.count == (length * 8 + 5) / 6 else {
            throw MacBridgeError("Invalid Noise ID data")
        }
        let padded = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
            + String(repeating: "=", count: (4 - text.utf8.count % 4) % 4)
        guard let data = Data(base64Encoded: padded), data.count == length, base64(data) == text else {
            throw MacBridgeError("Invalid Noise ID data")
        }
        return data
    }

    static func number(_ value: Any?) throws -> Int64 {
        guard let n = value as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
              let i = Int64(n.stringValue), (1...maxInteger).contains(i) else {
            throw MacBridgeError("Invalid Noise ID number")
        }
        return i
    }

    static func label(_ value: Any?) throws -> String {
        guard let raw = value as? String else { throw MacBridgeError("Invalid account label") }
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard (1...80).contains(text.unicodeScalars.count), !text.unicodeScalars.contains(where: {
            $0.properties.isBidiControl || $0.properties.generalCategory == .control || CharacterSet.newlines.contains($0)
        }) else { throw MacBridgeError("Invalid account label") }
        return text
    }

    static func fingerprint(_ key: Data) -> String {
        hex(Data(SHA256.hash(data: Data("noise/identity-key/v1\0".utf8) + key)))
    }

    static func pair(_ own: Data, _ peer: Data) throws -> Data {
        guard own != peer else { throw MacBridgeError("Invalid peer public key") }
        let keys = own.lexicographicallyPrecedes(peer) ? own + peer : peer + own
        return Data(SHA256.hash(data: Data("noise/dm-pair/v1\0".utf8) + keys))
    }

    private static func bigEndian<T: FixedWidthInteger>(_ number: T) -> Data {
        withUnsafeBytes(of: number.bigEndian) { Data($0) }
    }

    static func binding(pin: Data, origin: String, member: Int64, key: Data, challenge: Data, issued: Int64) -> Data {
        var bytes = Data("noise/identity-bind/v2\0".utf8) + pin
        bytes += bigEndian(UInt32(origin.utf8.count))
        bytes += Data(origin.utf8)
        bytes += bigEndian(member)
        bytes += key
        bytes += challenge
        bytes += bigEndian(issued)
        return bytes
    }

    static func route(pair: Data, pin: Data, channel: Int64, epoch: Int64) -> Data {
        var bytes = Data("noise/dm-route/v1\0".utf8) + pair + pin
        bytes += bigEndian(channel)
        bytes += bigEndian(epoch)
        return bytes
    }
}

/// A session snapshot for comparison only. Never copy a token into the identity record.
struct IdentityAccount: Equatable, Sendable {
    let pin: Data
    let member: Int64
    let expires: Double
    private let tokenHash: Data

    init(_ raw: String?) throws {
        guard let raw, let fields = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any],
              let token = fields["token"] as? String, (1...4096).contains(token.utf8.count),
              let expiry = fields["expiresAt"] as? NSNumber, CFGetTypeID(expiry) != CFBooleanGetTypeID(),
              expiry.doubleValue.isFinite else { throw MacBridgeError("Sign in to this server before using your Noise ID.") }
        expires = expiry.doubleValue / 1000
        member = try IdentityWire.number(fields["memberId"])
        pin = try IdentityWire.pin(fields["pin"] as? String)
        tokenHash = Data(SHA256.hash(data: Data(token.utf8)))
    }
}
