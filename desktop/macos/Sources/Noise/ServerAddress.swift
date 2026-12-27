import Foundation

/// A Noise server's web origin: HTTPS, or HTTP on this Mac only.
struct ServerOrigin: Hashable, Sendable {
    /// `scheme://host[:port]`, as `location.origin` spells it.
    let key: String

    var url: URL { URL(string: key)! }
    var page: URL { URL(string: key + "/client/")! }
    var host: String { String(key[key.range(of: "://")!.upperBound...]) }

    init?(scheme: String?, host: String?, port: Int?) {
        guard let scheme = scheme?.lowercased(), var host = host?.lowercased() else { return nil }
        if host.hasPrefix("["), host.hasSuffix("]") { host = String(host.dropFirst().dropLast()) }
        let ipv6 = host.contains(":")
        guard !host.isEmpty, ipv6 ? host.allSatisfy({ $0.isHexDigit || $0 == ":" || $0 == "." })
            : host.utf8.allSatisfy({ Self.hostBytes.contains($0) }) else { return nil }
        guard scheme == "https" || (scheme == "http" && Self.isLoopback(host)) else { return nil }
        let fallback = scheme == "https" ? 443 : 80
        // WKSecurityOrigin reports the default port as 0.
        let port = port == nil || port == 0 ? fallback : port!
        guard (1...65535).contains(port) else { return nil }
        let name = ipv6 ? "[\(host)]" : host
        let key = "\(scheme)://\(name)" + (port == fallback ? "" : ":\(port)")
        guard URL(string: key + "/client/") != nil else { return nil }
        self.key = key
    }

    init?(url: URL?) {
        guard let url, let parts = URLComponents(url: url, resolvingAgainstBaseURL: true),
              parts.user == nil, parts.password == nil, parts.port != 0 else { return nil }
        self.init(scheme: parts.scheme, host: parts.host, port: parts.port)
    }

    static func isLoopback(_ host: String) -> Bool {
        if host == "localhost" || host == "::1" { return true }
        let octets = host.split(separator: ".", omittingEmptySubsequences: false)
        return octets.count == 4 && octets[0] == "127" && octets.allSatisfy { UInt8($0) != nil }
    }

    private static let hostBytes = Set("abcdefghijklmnopqrstuvwxyz0123456789.-".utf8)
}

/// What someone typed or pasted: a server address, a web invite, or a saved-server client link.
struct ServerAddress: Equatable {
    let origin: ServerOrigin
    /// The invite's `<pin>.<token>` (optionally followed by `~<room>`). Loaded once in that server's page and never saved.
    let invite: String?
    /// A saved-server client link fragment (`c=...`, `m=...`, `dms`, `dm-home=...`). Loaded once and never saved.
    let clientLink: String?

    var fragment: String? { invite ?? clientLink }
    var page: URL { fragment.flatMap { URL(string: origin.key + "/client/#" + $0) } ?? origin.page }

    init?(_ raw: String, allowClientLink: Bool = false) {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, text.utf8.count <= 2048,
              !text.unicodeScalars.contains(where: { CharacterSet.whitespacesAndNewlines.contains($0) }) else { return nil }
        let full: String
        if text.contains("://") {
            full = text
        } else {
            let authority = String(text.prefix { !"/?#".contains($0) }).lowercased()
            let host = authority.hasPrefix("[")
                ? String(authority.dropFirst().prefix { $0 != "]" })
                : String(authority.prefix { $0 != ":" })
            full = (ServerOrigin.isLoopback(host) ? "http://" : "https://") + text
        }
        guard let parts = URLComponents(string: full), parts.user == nil, parts.password == nil,
              parts.port != 0, parts.query == nil, ["", "/", "/client", "/client/"].contains(parts.path),
              let origin = ServerOrigin(scheme: parts.scheme, host: parts.host, port: parts.port) else { return nil }
        self.origin = origin
        if let fragment = parts.percentEncodedFragment, !fragment.isEmpty {
            if Self.isInviteFragment(fragment) {
                invite = fragment
                clientLink = nil
            } else if allowClientLink, Self.isClientLinkFragment(fragment) {
                invite = nil
                clientLink = fragment
            } else {
                return nil
            }
        } else {
            invite = nil
            clientLink = nil
        }
    }

    private static func isInviteFragment(_ fragment: String) -> Bool {
        fragment.range(of: "^[A-Fa-f0-9]{64}\\.[A-Za-z0-9_-]{43,128}(?:~[1-9][0-9]{0,15})?$", options: .regularExpression) != nil
    }

    private static func isClientLinkFragment(_ fragment: String) -> Bool {
        if fragment == "dms" { return true }
        if fragment.range(of: "^c=[0-9]{1,16}$", options: .regularExpression) != nil { return true }
        if fragment.range(of: "^m=[0-9]{1,16}\\.[0-9]{1,16}(?:\\.[0-9]{1,16})?$", options: .regularExpression) != nil { return true }
        return fragment.range(of: "^dm-home=[0-9a-f]{64}\\.[0-9]{1,15}\\.[0-9a-f]{64}$", options: .regularExpression) != nil
    }
}
