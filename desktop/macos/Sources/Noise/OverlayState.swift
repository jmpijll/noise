import Foundation

enum OverlayCorner: String, CaseIterable {
    case off, topLeft = "top-left", topRight = "top-right", bottomLeft = "bottom-left", bottomRight = "bottom-right"

    private static let key = "noise.gameOverlay"

    static func saved(in defaults: UserDefaults) -> Self {
        defaults.string(forKey: key).flatMap(Self.init(rawValue:)) ?? .off
    }

    func save(to defaults: UserDefaults) { defaults.set(rawValue, forKey: Self.key) }

    static func setting(_ payload: [String: Any]) throws -> Self {
        guard payload.count == 1, let text = payload["corner"] as? String, let value = Self(rawValue: text) else {
            throw MacBridgeError("Invalid overlay position")
        }
        return value
    }
}

struct OverlayMember: Equatable {
    let id: Int
    let name: String
    let muted: Bool
    let speaking: Bool
    let avatar: Data?

    static let limit = 8

    static func roster(_ payload: [String: Any], previous: [Self]) throws -> [Self] {
        let invalid = MacBridgeError("Invalid overlay members")
        guard payload.count == 1, let rows = payload["members"] as? [[String: Any]], rows.count <= limit else { throw invalid }
        var members: [Self] = []
        for row in rows {
            // NSNumber bridges 0 and 1 to Bool. Accept only real JSON booleans
            // and positive, lossless JavaScript integers. Never cast a Double to Int.
            guard row.count == (row["avatar"] == nil ? 4 : 5),
                  let number = row["id"] as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
                  let id = Int(number.stringValue), (1...9_007_199_254_740_991).contains(id),
                  !members.contains(where: { $0.id == id }),
                  let name = row["name"] as? String, name.unicodeScalars.count <= 48,
                  !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  !name.unicodeScalars.contains(where: {
                      $0.properties.generalCategory == .control || $0.properties.isBidiControl || CharacterSet.newlines.contains($0)
                  }),
                  let muted = row["muted"] as? NSNumber, CFGetTypeID(muted) == CFBooleanGetTypeID(),
                  let speaking = row["speaking"] as? NSNumber, CFGetTypeID(speaking) == CFBooleanGetTypeID()
            else { throw invalid }

            var avatar = previous.first { $0.id == id }?.avatar
            if let raw = row["avatar"] {
                guard let text = raw as? String else { throw invalid }
                avatar = nil
                if !text.isEmpty {
                    guard text.utf8.count == 5464, let data = Data(base64Encoded: text),
                          data.count == 32 * 32 * 4, data.base64EncodedString() == text else { throw invalid }
                    avatar = data
                }
            }
            members.append(Self(id: id, name: name, muted: muted.boolValue,
                                speaking: speaking.boolValue && !muted.boolValue, avatar: avatar))
        }
        return members
    }
}

/// One roster per call. Only a valid, nonempty report renews the lease.
struct OverlayState {
    var corner: OverlayCorner {
        didSet { if corner == .off { clear() } }
    }
    private(set) var owner: ServerOrigin?
    private(set) var members: [OverlayMember] = []
    private var expires: TimeInterval = 0

    init(corner: OverlayCorner) { self.corner = corner }

    mutating func clear() {
        owner = nil
        members = []
        expires = 0
    }

    mutating func report(_ payload: [String: Any], from origin: ServerOrigin, now: TimeInterval) throws {
        guard corner != .off else { return }
        let previous = owner == origin && now < expires ? members : []
        let next = try OverlayMember.roster(payload, previous: previous)
        guard !next.isEmpty else { return clear() }
        owner = origin
        members = next
        expires = now + 16
    }

    mutating func nextWake(now: TimeInterval, sharingDisplay: Bool) -> TimeInterval? {
        guard owner != nil, now < expires else { clear(); return nil }
        return sharingDisplay ? expires - now : min(0.4, expires - now)
    }
}
