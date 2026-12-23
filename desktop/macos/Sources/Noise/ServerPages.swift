import Foundation

/// Which servers are open, which is shown and which has the call. Holds the
/// rules without any web view.
struct ServerPages {
    static let maxOpen = 5

    /// Open servers, the one shown least recently first.
    private(set) var open: [ServerOrigin] = []
    /// Nil while the Add server screen is shown.
    private(set) var shown: ServerOrigin?
    private(set) var voice: ServerOrigin?

    /// Shows a server and returns the ones to close. A server with a call or
    /// share is never closed to make room.
    mutating func show(_ origin: ServerOrigin, busy: (ServerOrigin) -> Bool) -> [ServerOrigin] {
        open.removeAll { $0 == origin }
        open.append(origin)
        shown = origin
        var closed: [ServerOrigin] = []
        while open.count > Self.maxOpen,
              let idle = open.first(where: { $0 != origin && $0 != voice && !busy($0) }) {
            open.removeAll { $0 == idle }
            closed.append(idle)
        }
        return closed
    }

    mutating func showLauncher() { shown = nil }

    mutating func close(_ origin: ServerOrigin) {
        open.removeAll { $0 == origin }
        if shown == origin { shown = nil }
        if voice == origin { voice = nil }
    }

    /// One call at a time. Returns the server that must leave its call: the
    /// previous one when the shown server joins, or the caller itself when a
    /// server in the background tries to take over.
    mutating func callChanged(_ origin: ServerOrigin, connected: Bool) -> ServerOrigin? {
        guard connected else {
            if voice == origin { voice = nil }
            return nil
        }
        guard let current = voice, current != origin else {
            voice = origin
            return nil
        }
        guard shown == origin else { return origin }
        voice = origin
        return current
    }
}
