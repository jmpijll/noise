import ServiceManagement

/// The system is the source of truth, including changes in System Settings.
/// Reading the setting must never register anything.
enum LoginItem: String {
    case off, enabled, requiresApproval, unavailable

    init(_ status: SMAppService.Status) {
        switch status {
        case .notRegistered: self = .off
        case .enabled: self = .enabled
        case .requiresApproval: self = .requiresApproval
        default: self = .unavailable
        }
    }

    var event: [String: String] { ["type": "startAtLogin", "state": rawValue] }

    static func handle(_ payload: [String: Any],
                       read: () -> LoginItem = { LoginItem(SMAppService.mainApp.status) },
                       write: (Bool) throws -> Void = { enabled in
                           if enabled { try SMAppService.mainApp.register() }
                           else { try SMAppService.mainApp.unregister() }
                       }) throws -> LoginItem {
        let current = read()
        guard !payload.isEmpty else { return current }
        guard payload.count == 1, let value = payload["enabled"] as? NSNumber,
              CFGetTypeID(value) == CFBooleanGetTypeID() else { throw MacBridgeError("Invalid request") }
        guard current != .unavailable, value.boolValue != (current != .off) else { return current }
        do { try write(value.boolValue) }
        catch {
            if value.boolValue && read() == .requiresApproval { return .requiresApproval }
            throw MacBridgeError("Couldn’t change Start at login. Try again.")
        }
        return read()
    }
}
