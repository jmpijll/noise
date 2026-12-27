import Foundation
import VideoToolbox

struct MacBridgeError: LocalizedError, Equatable {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

/// Every method a server page can call. Anything else is refused.
enum MacBridgeMethod: String, CaseIterable {
    case saveSession, loadSession, clearSession, discardExpiredSession, cacheOfflineClient
    case getIdentityStatus, signIdentityBind, commitIdentityBinding, signDmRoute, clearIdentityBinding
    case signedIn, sessionExpired, callState, upgradeGuest
    case servers, openServer, removeServer, reportUnread, voiceKey, switchLiveInput
    case notify, notificationState, notificationsOff, requestNotifications
    case hotkey, getHotkey, startAtLogin
    case gameOverlay, reportGameOverlay
    case checkUpdate, updateHint, installUpdate
    case shareStart, shareStop, shareChange, outputName, openLauncher

    // removeServer needs neither the screen, an unlocked Mac nor a click: the
    // page sends it when its server kicks or bans the user, also in the
    // background. A page can only remove its own server.

    /// Only the server on screen, never one in the background.
    var needsShown: Bool {
        switch self {
        case .getIdentityStatus, .signIdentityBind, .commitIdentityBinding, .signDmRoute, .clearIdentityBinding: true
        case .gameOverlay, .upgradeGuest, .startAtLogin, .updateHint: true
        case .openServer, .voiceKey, .switchLiveInput, .notificationState, .notificationsOff, .requestNotifications, .hotkey, .checkUpdate, .installUpdate, .shareStart, .shareChange, .openLauncher: true
        default: false
        }
    }

    /// Refused while the Mac is locked or asleep. Stopping always works.
    var needsUnlocked: Bool {
        switch self {
        case .getIdentityStatus, .signIdentityBind, .commitIdentityBinding, .signDmRoute, .clearIdentityBinding: true
        case .cacheOfflineClient, .gameOverlay, .reportGameOverlay, .upgradeGuest, .startAtLogin, .updateHint: true
        case .openServer, .voiceKey, .switchLiveInput, .shareStart, .shareChange, .hotkey, .requestNotifications, .installUpdate, .openLauncher: true
        default: false
        }
    }

    /// Needs a real click or key press in that page, seen by AppKit.
    func needsUserAction(change: String?, global: Bool = true, ptt: Bool? = nil) -> Bool {
        switch self {
        case .signIdentityBind, .signDmRoute: true
        case .gameOverlay, .startAtLogin: true
        case .openServer, .switchLiveInput, .shareStart, .requestNotifications, .installUpdate, .openLauncher: true
        // Releasing push-to-talk never opens a microphone.
        case .voiceKey: ptt != false
        // Turning off background use needs no click.
        case .hotkey: global
        // Only these can neither send more nor open a picker.
        case .shareChange: !["dismiss", "review"].contains(change)
        default: false
        }
    }
}

struct HostUnread: Equatable {
    static let maxCount = 99_999
    static let zero = HostUnread()

    var dms = 0
    var mentions = 0
    var unread = false

    var total: Int { dms + mentions }
    var hasActivity: Bool { total > 0 || unread }

    init(dms: Int = 0, mentions: Int = 0, unread: Bool = false) {
        self.dms = max(0, min(Self.maxCount, dms))
        self.mentions = max(0, min(Self.maxCount, mentions))
        self.unread = unread
    }

    init(payload: [String: Any]) throws {
        func count(_ key: String) throws -> Int {
            guard let raw = payload[key] else { return 0 }
            guard let number = raw as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else {
                throw MacBridgeError("Invalid request")
            }
            let value = number.doubleValue
            guard value.isFinite, value >= 0 else { throw MacBridgeError("Invalid request") }
            // Clamp first: Int(_:) traps on a Double it cannot hold.
            return Int(min(Double(Self.maxCount), value))
        }
        let dms = try count("dms")
        let mentions = try count("mentions")
        let unread: Bool
        if let raw = payload["unread"] {
            guard let number = raw as? NSNumber, CFGetTypeID(number) == CFBooleanGetTypeID() else {
                throw MacBridgeError("Invalid request")
            }
            unread = number.boolValue
        } else {
            unread = false
        }
        self.init(dms: dms, mentions: mentions, unread: unread)
    }
}

/// The last count of a server whose idle page was closed to make room.
struct HostKeptUnread {
    private var counts: [ServerOrigin: HostUnread] = [:]

    /// What an open page reported wins.
    func count(_ origin: ServerOrigin, reported: HostUnread?) -> HostUnread { reported ?? counts[origin] ?? .zero }

    /// A page closed before it reported leaves the older count.
    mutating func keep(_ origin: ServerOrigin, reported: HostUnread?) {
        if let reported { counts[origin] = reported }
    }

    mutating func clear(_ origin: ServerOrigin) { counts[origin] = nil }
}

/// Public cross-server summary shared with other saved servers (C03, D03, D14).
/// Never exposes tokens, pins, lock state, channels or message text.
struct HostServerSummary: Equatable {
    var origin: String
    var name: String
    var dms: Int
    var mentions: Int
    var voice: Bool
    var sharing: Bool

    var dictionary: [String: Any] {
        ["origin": origin, "name": name, "dms": dms, "mentions": mentions, "voice": voice, "sharing": sharing]
    }
}

/// Cross-server voice key forwarded from the front page to the voice server (A06).
enum HostVoiceKey: Equatable {
    case toggleMute
    case toggleDeafen
    case ptt(Bool)

    init(payload: [String: Any]) throws {
        let hasPtt = payload["ptt"] != nil
        let hasAction = payload["action"] != nil
        guard hasPtt != hasAction else { throw MacBridgeError("Invalid request") }
        if let raw = payload["ptt"] {
            guard let number = raw as? NSNumber, CFGetTypeID(number) == CFBooleanGetTypeID() else {
                throw MacBridgeError("Invalid request")
            }
            self = .ptt(number.boolValue)
            return
        }
        switch payload["action"] as? String {
        case "toggle-mute": self = .toggleMute
        case "toggle-deafen": self = .toggleDeafen
        default: throw MacBridgeError("Invalid request")
        }
    }
}

struct MacBridgeCall {
    static let maxLength = 64 * 1024

    let method: MacBridgeMethod
    let payload: [String: Any]
    private let data: Data

    init(body: Any) throws {
        guard let body = body as? [String: Any], let name = body["method"] as? String,
              let method = MacBridgeMethod(rawValue: name) else { throw MacBridgeError("Unknown method") }
        guard let text = body["payload"] as? String, text.utf8.count <= Self.maxLength,
              let payload = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any] else {
            throw MacBridgeError("Invalid request")
        }
        self.method = method
        self.payload = payload
        data = Data(text.utf8)
    }

    var keychainAccess: KeychainAccess {
        get throws {
            if method == .signIdentityBind || method == .signDmRoute { return .interactive }
            guard method == .loadSession, !payload.isEmpty else { return .automatic }
            guard payload.count == 1, let retry = payload["retry"] as? NSNumber,
                  CFGetTypeID(retry) == CFBooleanGetTypeID() else { throw MacBridgeError("Invalid request") }
            return retry.boolValue ? .interactive : .automatic
        }
    }

    func authorize(from origin: ServerOrigin, shown: ServerOrigin?, voice: ServerOrigin?, locked: Bool,
                   userAction: inout HostUserAction, now: TimeInterval) throws {
        if method == .loadSession {
            if try keychainAccess == .interactive {
                guard shown == origin, !locked, userAction.use(origin, now: now) else {
                    throw MacBridgeError("Choose this from Noise")
                }
            }
            return
        }
        if method == .gameOverlay && payload.isEmpty { return }
        if method.needsShown && shown != origin { throw MacBridgeError("Inactive server") }
        if method.needsUnlocked && locked { throw MacBridgeError("Unlock your Mac first") }
        if method == .startAtLogin && payload.isEmpty { return }
        if method == .reportGameOverlay && voice != origin { throw MacBridgeError("Inactive call") }
        let ptt = (payload["ptt"] as? NSNumber).flatMap {
            CFGetTypeID($0) == CFBooleanGetTypeID() ? $0.boolValue : nil
        }
        if method.needsUserAction(change: payload["change"] as? String, global: payload["global"] as? Bool ?? true, ptt: ptt),
           // A click on one server’s page never works the call on another.
           !userAction.use(origin, now: now, needsKey: method == .voiceKey) {
            throw MacBridgeError("Choose this from Noise")
        }
    }

    func decode<T: Decodable>(_ type: T.Type) throws -> T {
        do { return try JSONDecoder().decode(type, from: data) } catch { throw MacBridgeError("Invalid request") }
    }

    func offlineBuild() throws -> String {
        let value = try string("build")
        guard payload.count == 1, OfflineManifest.hex(value, count: 16) else { throw MacBridgeError("Invalid build") }
        return value
    }

    func string(_ key: String) throws -> String {
        guard let value = payload[key] as? String, !value.isEmpty else { throw MacBridgeError("Invalid request") }
        return value
    }
}

enum MacBridgeScript {
    static let handler = "noise"
    static let features: [String] = ["servers", "voiceKey", "liveInputSwitch", "gameOverlay", "voiceHotkeys", "sharePreview", "shareOnPick", "upgradeGuest", "startAtLogin", "updateHint", "noiseId", "offlineClient"]

    /// Installed at document start in the main frame of the server's own origin.
    static func source(origin: ServerOrigin) -> String {
        """
        (() => {
          if (window !== window.top || location.origin !== \(quoted(origin.key)) || window.noiseMac) return;
          const port = window.webkit.messageHandlers.\(handler);
          const request = (method, payload = {}) => {
            try { return port.postMessage({ method: String(method), payload: JSON.stringify(payload ?? {}) }); }
            catch (error) { return Promise.reject(error); }
          };
          const fixed = (name, value) => Object.defineProperty(window, name, { value: Object.freeze(value) });
          fixed('noiseMac', { request,
            features: Object.freeze(\(quotedList(Self.features))),
            av1HardwareDecode: \(VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1)),
            hevcHardwareDecode: \(VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC))
          });
          fixed('__noiseDesktop', {
            getIdentityStatus: opts => request('getIdentityStatus', opts || {}),
            signIdentityBind: req => request('signIdentityBind', req || {}),
            commitIdentityBinding: proof => request('commitIdentityBinding', proof || {}),
            signDmRoute: req => request('signDmRoute', req || {}),
            clearIdentityBinding: () => request('clearIdentityBinding'),
            cacheOfflineClient: build => request('cacheOfflineClient', { build }),
            saveSession: session => request('saveSession', { session: JSON.stringify(session || {}) }),
            loadSession: (retry = false) => request('loadSession', { retry }).then(session => session ? JSON.parse(session) : null),
            clearSession: token => request('clearSession', typeof token === 'string' && token ? { token } : {}),
            discardExpiredSession: token => request('discardExpiredSession', { token: typeof token === 'string' ? token : '' }),
          });
        })();
        """
    }

    /// Only a synchronous release acknowledgement cancels the WebKit fallback.
    static let talk = """
        if (location.origin !== origin || (detail.pressed && Date.now() >= detail.expiresAt)) return false;
        return !window.dispatchEvent(new CustomEvent('noise-mac', { detail, cancelable: true }));
        """

    /// Body for callAsyncJavaScript, with `origin` and `detail` as arguments.
    static let dispatch = """
        if (location.origin === origin) window.dispatchEvent(new CustomEvent('noise-mac', { detail }));
        """

    /// Body for callAsyncJavaScript, with `origin` and `fragment` as arguments.
    /// The page reads a changed fragment itself, without a reload.
    static let follow = """
        if (location.origin !== origin) throw new Error('Inactive server');
        location.hash = fragment;
        return true;
        """

    private static func quoted(_ text: String) -> String {
        String(data: (try? JSONEncoder().encode(text)) ?? Data("\"\"".utf8), encoding: .utf8)!
    }

    private static func quotedList(_ values: [String]) -> String {
        String(data: (try? JSONEncoder().encode(values)) ?? Data("[]".utf8), encoding: .utf8)!
    }
}

extension MacBridgeCall {
    func guestMemberID() throws -> Int? {
        guard payload["guestMemberId"] != nil else { return nil }
        struct Guest: Decodable { let guestMemberId: Int }
        let member = try decode(Guest.self).guestMemberId
        guard (1...9_007_199_254_740_991).contains(member) else { throw MacBridgeError("Invalid account") }
        return member
    }

    /// An upgrade keeps the guest's server token. Only account metadata
    /// crosses into the saved session. Never persist the recovery code.
    func guestSession(member: Int?, now: Double = Date().timeIntervalSince1970 * 1000) throws -> String {
        struct Account: Decodable { let token, pin, username: String; let memberId: Int }
        let account = try decode(Account.self)
        guard payload.count == 4, account.memberId == member, (1...9_007_199_254_740_991).contains(account.memberId),
              (1...4096).contains(account.token.utf8.count), account.pin.utf8.count == 64,
              account.pin.allSatisfy({ $0.isASCII && $0.isHexDigit }),
              (1...256).contains(account.username.utf8.count),
              account.username.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw MacBridgeError("Invalid account")
        }
        var fields = payload
        fields["createdAt"] = now.rounded(.down)
        fields["expiresAt"] = now.rounded(.down) + KeychainSessionVault.week
        return String(decoding: try JSONSerialization.data(withJSONObject: fields), as: UTF8.self)
    }
}

/// Captured on sign-in upgrade and compared again at each possible commit.
struct GuestContext: Equatable, Sendable {
    var visit: UUID
    var document: Int
    var registration: Int?
    var member: Int?
    var shown: Bool
    var locked: Bool
    var quitting: Bool

    var canUpgrade: Bool { shown && !locked && !quitting && member != nil && registration != nil }
}
