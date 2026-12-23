import Foundation

struct SavedServer: Codable, Equatable {
    var origin: String
    var name: String
    /// The kept sign-in's deadline (milliseconds), so a server whose page is
    /// closed can still show its lock. The credential itself is in Keychain.
    var sessionExpiresAt: Double?
    var locked = false
    /// The deadline of a sign-in Keychain could not keep (W184), infinite
    /// without one. Never written, so the next launch sees the kept state.
    var launchExpiresAt: Double?

    private enum CodingKeys: String, CodingKey { case origin, name, sessionExpiresAt, locked }

    var deadline: Double? { launchExpiresAt ?? sessionExpiresAt }

    func needsSignIn(at now: Date) -> Bool {
        (launchExpiresAt == nil && locked) || deadline.map { $0 <= now.timeIntervalSince1970 * 1000 } ?? false
    }
}

/// The saved servers and the one shown last. Invites and credentials are never kept here.
final class ServerStore {
    static let limit = 40

    private struct Contents: Codable {
        var servers: [SavedServer] = []
        var last: String?
    }

    private var contents: Contents
    private let write: (Data) -> Void

    init(read: () -> Data?, write: @escaping (Data) -> Void) {
        self.write = write
        var kept = read().flatMap { try? JSONDecoder().decode(Contents.self, from: $0) } ?? Contents()
        var seen = Set<String>()
        kept.servers = Array(kept.servers.filter {
            ServerAddress($0.origin)?.origin.key == $0.origin && seen.insert($0.origin).inserted
        }.prefix(Self.limit))
        contents = kept
    }

    convenience init(defaults: UserDefaults) {
        let key = "noise.servers.v1"
        self.init(read: { defaults.data(forKey: key) }, write: { defaults.set($0, forKey: key) })
    }

    var servers: [SavedServer] { contents.servers }
    var last: ServerOrigin? {
        contents.last.flatMap { key in server(key) == nil ? nil : ServerAddress(key)?.origin }
    }

    func server(_ key: String) -> SavedServer? { contents.servers.first { $0.origin == key } }

    /// False when the list is full.
    func add(_ origin: ServerOrigin) -> Bool {
        if server(origin.key) != nil { return true }
        guard contents.servers.count < Self.limit else { return false }
        contents.servers.append(SavedServer(origin: origin.key, name: origin.host))
        save()
        return true
    }

    func remove(_ origin: ServerOrigin) {
        contents.servers.removeAll { $0.origin == origin.key }
        if contents.last == origin.key { contents.last = nil }
        save()
    }

    func setLast(_ origin: ServerOrigin) {
        contents.last = origin.key
        save()
    }

    func setLocked(_ origin: ServerOrigin, _ locked: Bool) {
        update(origin) {
            // A sign-in for this launch says nothing about the kept one.
            if !locked, $0.launchExpiresAt != nil { return }
            $0.launchExpiresAt = nil
            $0.locked = locked
            // A sign-in without its own deadline must not inherit a passed one.
            if !locked, $0.needsSignIn(at: Date()) { $0.sessionExpiresAt = nil }
        }
    }

    func sessionSaved(_ origin: ServerOrigin, _ saved: KeychainSessionVault.Saved) {
        update(origin) {
            if saved.kept {
                $0.launchExpiresAt = nil
                $0.sessionExpiresAt = saved.expiresAt
            } else {
                $0.launchExpiresAt = saved.expiresAt ?? .infinity
            }
        }
    }

    func sessionCleared(_ origin: ServerOrigin, _ cleared: KeychainSessionVault.Cleared) {
        update(origin) {
            if cleared != .nothing { $0.launchExpiresAt = nil }
            if cleared == .saved { $0.sessionExpiresAt = nil }
        }
    }

    /// The next deadline that would add a lock.
    func nextExpiry(after now: Date) -> Date? {
        servers.filter { !$0.needsSignIn(at: now) }.compactMap(\.deadline).filter(\.isFinite).min()
            .map { Date(timeIntervalSince1970: $0 / 1000) }
    }

    private func update(_ origin: ServerOrigin, _ change: (inout SavedServer) -> Void) {
        guard let at = contents.servers.firstIndex(where: { $0.origin == origin.key }) else { return }
        let before = contents.servers[at]
        change(&contents.servers[at])
        if contents.servers[at] != before { save() }
    }

    private func save() {
        if let data = try? JSONEncoder().encode(contents) { write(data) }
    }
}
