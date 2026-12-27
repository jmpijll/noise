import Foundation

struct LauncherServer: Equatable {
    var item: HostServerBar.Item
    var unavailable: Bool

    enum Status: Equatable {
        case call, sharing, locked, retry, count(String), dot, quiet
    }
    var status: Status {
        if item.sharing { return .sharing }
        if item.inCall { return .call }
        if item.locked { return .locked }
        if unavailable { return .retry }
        if let number = DockBadge.label(count: item.activity.total) { return .count(number) }
        return item.activity.hasActivity ? .dot : .quiet
    }

    var initials: String {
        let words = item.name.split(whereSeparator: \.isWhitespace)
        if words.count < 2 { return item.initials }
        return words.prefix(2).map { String($0.prefix(1)) }.joined().uppercased()
    }

    var label: String {
        [item.label, item.name == item.origin.host ? "" : item.origin.host, unavailable ? "unreachable" : ""]
            .filter { !$0.isEmpty }.joined(separator: ", ")
    }
}

enum LauncherUpdate: Equatable {
    case idle, checking, current, available(String), installing, failed(String)

    var button: String {
        switch self {
        case .available: "Review update"
        case .checking: "Checking…"
        case .installing: "Updating…"
        default: "Check for updates"
        }
    }

    func message(busy: Bool) -> String {
        switch self {
        case .current: "Noise is up to date."
        case .available(let version): "Noise \(version) is available." + (busy ? " Finish your call or share before updating." : "")
        case .failed(let reason): reason
        default: ""
        }
    }

    func canAct(busy: Bool) -> Bool {
        switch self {
        case .checking, .installing: false
        case .available: !busy
        default: true
        }
    }
}

struct LauncherIdentity: Equatable {
    var fingerprint: String?
    var unavailable = false
    var receipt: String?

    var needsAttention: Bool { unavailable || receipt != nil }
    var canBackUp: Bool { fingerprint != nil || unavailable }
    var detail: String {
        var lines: [String] = []
        if let receipt { lines.append("Noise ID restored.\n" + IdentityWire.display(receipt)) }
        if let fingerprint, fingerprint != receipt { lines.append(IdentityWire.display(fingerprint)) }
        if unavailable { lines.append("Couldn’t read your Noise ID from Keychain.") }
        else if fingerprint == nil { lines.append("Link your first account to create a Noise ID.") }
        return lines.joined(separator: "\n")
    }
}
