import Foundation

/// One real click or key press in a server's page, or a choice in the Noise
/// menu. AppKit reports it, so page script cannot fake one. It counts once.
struct HostUserAction {
    static let lifetime: TimeInterval = 5
    private var origin: ServerOrigin?
    private var at: TimeInterval = 0

    mutating func record(_ origin: ServerOrigin, at time: TimeInterval) {
        self.origin = origin
        at = time
    }

    func isRecent(_ origin: ServerOrigin, now: TimeInterval) -> Bool {
        self.origin == origin && now >= at && now - at <= Self.lifetime
    }

    mutating func use(_ origin: ServerOrigin, now: TimeInterval) -> Bool {
        guard isRecent(origin, now: now) else { return false }
        self.origin = nil
        return true
    }

    mutating func clear() { origin = nil }
}
