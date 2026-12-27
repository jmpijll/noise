import Foundation

/// Per main-frame navigation. Only an unredirected GET of the exact entry
/// URL can fall back, and only before the first response or commit.
struct OfflineNavigation {
    private(set) var eligible = false

    mutating func begin(_ request: URLRequest?, origin: ServerOrigin, opening: URL? = nil, simulated: Bool = false) {
        eligible = !simulated && origin.url.scheme == "https" && request?.httpMethod == "GET"
            && request?.url?.absoluteString == origin.page.absoluteString
            && (opening == nil || opening?.absoluteString == origin.page.absoluteString)
    }

    mutating func reject() { eligible = false }

    func permits(_ error: NSError, origin: ServerOrigin) -> Bool {
        guard eligible, PageRecovery.transient(error) else { return false }
        var cause: NSError? = error
        for _ in 0..<8 {
            guard let item = cause else { return true }
            if item.domain == NSURLErrorDomain || item.domain == "kCFErrorDomainCFNetwork" {
                guard PageRecovery.transient(NSError(domain: NSURLErrorDomain, code: item.code)) else { return false }
            }
            guard item.domain != NSOSStatusErrorDomain,
                  item.userInfo[NSURLErrorFailingURLPeerTrustErrorKey] == nil,
                  item.userInfo[NSMultipleUnderlyingErrorsKey] == nil,
                  !item.userInfo.values.contains(where: { $0 is HTTPURLResponse }) else { return false }
            if let url = item.userInfo[NSURLErrorFailingURLErrorKey] as? URL,
               url.absoluteString != origin.page.absoluteString { return false }
            if let url = item.userInfo[NSURLErrorFailingURLStringErrorKey] as? String,
               url != origin.page.absoluteString { return false }
            cause = item.userInfo[NSUnderlyingErrorKey] as? NSError
        }
        return false
    }
}
