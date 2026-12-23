import Foundation

struct NotificationRequest: Decodable, Equatable {
    var title: String?
    var body: String?
    var channelId: Int64
    var silent: Bool?
    var kind: String
}

struct NotificationContent: Equatable {
    var title: String
    var body: String
}

/// What a Noise banner may say (W175) and when it stays away (W176).
enum NotificationPolicy {
    static func content(_ note: NotificationRequest, server: String, sharingScreen: Bool) -> NotificationContent? {
        guard ["dm", "invite", "other"].contains(note.kind) else { return nil }
        if suppressed(kind: note.kind, sharingScreen: sharingScreen) { return nil }
        let title = HostText.line(note.title, 80)
        var body = HostText.line(note.body, 200)
        // Only the sender: anything else could be message text.
        if note.kind == "dm",
           body.range(of: "^(New message|You were mentioned) from .{1,80}$", options: .regularExpression) == nil {
            body = "New direct message"
        }
        if body.isEmpty { body = note.kind == "invite" ? "New voice invite" : "New activity" }
        return NotificationContent(title: title.isEmpty ? server : title, body: body)
    }

    static func suppressed(kind: String, sharingScreen: Bool) -> Bool {
        sharingScreen && (kind == "dm" || kind == "invite")
    }
}

enum HostText {
    /// One line of page text, without control or direction override characters.
    static func line(_ text: String?, _ limit: Int) -> String {
        let scalars = (text ?? "").unicodeScalars.map { scalar -> Character in
            let code = scalar.value
            let hidden = code < 0x20 || (0x7F...0x9F).contains(code) || (0x2028...0x202E).contains(code) || (0x2066...0x2069).contains(code)
            return hidden ? " " : Character(scalar)
        }
        return String(String(scalars).trimmingCharacters(in: .whitespaces).prefix(limit))
    }
}
