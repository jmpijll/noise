import Foundation

/// One real click or key press in a server's page, or a choice in the Noise
/// menu. AppKit reports it, so page script cannot fake one. It counts once.
struct HostUserAction {
    static let lifetime: TimeInterval = 5
    private var origin: ServerOrigin?
    private var at: TimeInterval = 0
    private var key = false

    mutating func record(_ origin: ServerOrigin, at time: TimeInterval, key: Bool = false) {
        self.origin = origin
        self.key = key
        at = time
    }

    func isRecent(_ origin: ServerOrigin, now: TimeInterval) -> Bool {
        self.origin == origin && now >= at && now - at <= Self.lifetime
    }

    /// `needsKey`: only a key press counts, never a click.
    mutating func use(_ origin: ServerOrigin, now: TimeInterval, needsKey: Bool = false) -> Bool {
        guard isRecent(origin, now: now), key || !needsKey else { return false }
        self.origin = nil
        return true
    }

    mutating func clear() { origin = nil }
}

/// Whether the shown page has the keyboard. `key` and `inNoiseWindow` describe
/// the window holding that page's own web view. For a full-screen stream that
/// is the window WebKit made for it. No other key window counts.
enum HostFront {
    static func accepts(active: Bool, hidden: Bool, key: Bool, inNoiseWindow: Bool, fullScreen: Bool) -> Bool {
        active && !hidden && key && (inNoiseWindow || fullScreen)
    }
}
