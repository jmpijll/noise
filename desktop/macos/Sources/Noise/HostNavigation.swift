import Foundation

/// How an open server's page follows a link to itself.
enum HostLinkStep: Equatable {
    /// Only the fragment differs: the page and its call stay.
    case fragment(String)
    case load
    /// Loading would end a call or share, so the page only comes to the front.
    case frontOnly

    static func decide(current: URL?, target: URL, ready: Bool, busy: Bool) -> HostLinkStep {
        if ready, let current, let fragment = target.fragment(percentEncoded: true), !fragment.isEmpty,
           document(current) == document(target) { return .fragment(fragment) }
        return busy ? .frontOnly : .load
    }

    private static func document(_ url: URL) -> String { String(url.absoluteString.prefix { $0 != "#" }) }
}

/// Where a page may go. The main frame never leaves its server.
enum HostNavigation: Equatable {
    case allow
    case cancel
    case download
    case browser(URL)
    case server(ServerAddress)

    enum Target { case main, sub, new }

    static func decide(_ url: URL?, origin: ServerOrigin, target: Target, download: Bool, userAction: Bool,
                       saved: (ServerOrigin) -> Bool) -> HostNavigation {
        guard let url, let scheme = url.scheme?.lowercased() else { return .cancel }
        let own = ServerOrigin(url: url) == origin
        // A blob URL carries its creator's origin: blob:https://host/uuid.
        let ownBlob = scheme == "blob" && ServerOrigin(url: URL(string: String(url.absoluteString.dropFirst(5)))) == origin
        if download { return own || ownBlob || scheme == "data" ? .download : .cancel }
        switch target {
        case .main where own: return .allow
        case .sub: return own || ownBlob || ["https", "about", "data"].contains(scheme) ? .allow : .cancel
        default: break
        }
        guard userAction else { return .cancel }
        if let address = ServerAddress(url.absoluteString, allowClientLink: true),
           address.origin == origin || saved(address.origin) { return .server(address) }
        return ["https", "http", "mailto"].contains(scheme) ? .browser(url) : .cancel
    }
}
