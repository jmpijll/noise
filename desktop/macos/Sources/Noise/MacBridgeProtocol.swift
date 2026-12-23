import Foundation
import VideoToolbox

struct MacBridgeError: LocalizedError, Equatable {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

/// Every method a server page can call. Anything else is refused.
enum MacBridgeMethod: String, CaseIterable {
    case saveSession, loadSession, clearSession, discardExpiredSession
    case signedIn, sessionExpired, callState, clearMedia
    case notify, notificationState, notificationsOff, requestNotifications
    case hotkey, getHotkey
    case checkUpdate, installUpdate
    case shareStart, shareStop, shareChange, outputName, openLauncher

    /// Only the server on screen, never one in the background.
    var needsShown: Bool {
        switch self {
        case .notificationState, .notificationsOff, .requestNotifications, .hotkey, .checkUpdate, .installUpdate, .shareStart, .shareChange, .openLauncher: true
        default: false
        }
    }

    /// Refused while the Mac is locked or asleep. Stopping always works.
    var needsUnlocked: Bool {
        switch self {
        case .shareStart, .shareChange, .hotkey, .requestNotifications, .installUpdate, .openLauncher: true
        default: false
        }
    }

    /// Needs a real click or key press in that page, seen by AppKit.
    func needsUserAction(change: String?, global: Bool = true) -> Bool {
        switch self {
        case .shareStart, .requestNotifications, .installUpdate, .openLauncher: true
        // Turning off background use needs no click.
        case .hotkey: global
        // Only these can neither send more nor open a picker.
        case .shareChange: !["dismiss", "review"].contains(change)
        default: false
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

    func decode<T: Decodable>(_ type: T.Type) throws -> T {
        do { return try JSONDecoder().decode(type, from: data) } catch { throw MacBridgeError("Invalid request") }
    }

    func string(_ key: String) throws -> String {
        guard let value = payload[key] as? String, !value.isEmpty else { throw MacBridgeError("Invalid request") }
        return value
    }
}

enum MacBridgeScript {
    static let handler = "noise"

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
            av1HardwareDecode: \(VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1)),
            hevcHardwareDecode: \(VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC))
          });
          fixed('__noiseDesktop', {
            saveSession: session => request('saveSession', { session: JSON.stringify(session || {}) }),
            loadSession: () => request('loadSession').then(session => session ? JSON.parse(session) : null),
            clearSession: token => request('clearSession', typeof token === 'string' && token ? { token } : {}),
            discardExpiredSession: token => request('discardExpiredSession', { token: typeof token === 'string' ? token : '' }),
          });
        })();
        """
    }

    /// Body for callAsyncJavaScript, with `origin` and `detail` as arguments.
    static let dispatch = """
        if (location.origin === origin) window.dispatchEvent(new CustomEvent('noise-mac', { detail }));
        """

    private static func quoted(_ text: String) -> String {
        String(data: (try? JSONEncoder().encode(text)) ?? Data("\"\"".utf8), encoding: .utf8)!
    }
}
