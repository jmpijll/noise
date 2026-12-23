import AppKit
import CoreAudio

/// One instance per saved origin. Session changes and navigation tear down the whole share.
@MainActor
final class MacServices {
    private let origin: URL
    private let emit: ([String: Any]) -> Void
    private let isIdle: () -> Bool
    private let isInstalling: () -> Bool
    private let beginInstall: () -> Bool
    private let endInstall: () -> Void
    private let changed: () -> Void
    private let updater = MacUpdater()
    private var transaction: MacShareTransaction?
    private var locked = false

    init(origin: URL, emit: @escaping ([String: Any]) -> Void, isIdle: @escaping () -> Bool,
         isInstalling: @escaping () -> Bool = { false },
         beginInstall: (() -> Bool)? = nil,
         endInstall: @escaping () -> Void = {},
         changed: @escaping () -> Void) {
        self.origin = origin
        self.emit = emit
        self.isIdle = isIdle
        self.isInstalling = isInstalling
        self.beginInstall = beginInstall ?? isIdle
        self.endInstall = endInstall
        self.changed = changed
    }

    var active: Bool { transaction != nil }
    var paused: Bool { transaction?.paused ?? false }
    var canResume: Bool { !locked && transaction?.canResume == true }
    var screen: Bool { transaction?.screen ?? false }
    var title: String { transaction?.title ?? "" }
    var audio: String { transaction?.audio ?? "off" }
    var muted: Bool { transaction?.muted ?? false }

    func handle(_ method: String, _ payload: [String: Any]) async throws -> Any {
        switch method {
        case "outputName": return Self.outputName()
        case "checkUpdate":
            if let version = try await updater.check() { return ["version": version] }
            return NSNull()
        case "installUpdate":
            guard !locked, !isInstalling(), isIdle(), let version = payload["version"] as? String else { throw MacRequestError.busy }
            try await updater.install(
                version: version,
                isIdle: { [weak self] in
                    guard let self else { return false }
                    return !self.locked && !self.isInstalling() && self.isIdle()
                },
                beginInstall: { [weak self] in
                    guard let self, !self.locked else { return false }
                    return self.beginInstall()
                },
                endInstall: { [weak self] in
                    self?.endInstall()
                }
            )
        case "shareStart":
            guard !locked, !isInstalling(), !active else { throw MacRequestError.busy }
            let request = try ShareRequest(origin: origin, payload: payload)
            let share = MacShareTransaction(request: request, emit: emit, changed: changed)
            share.onEnd = { [weak self, weak share] in
                guard let self, self.transaction === share else { return }
                self.transaction = nil
                self.changed()
            }
            transaction = share
            do { try share.begin() }
            catch { share.finish("cancelled"); throw error }
            changed()
            return ["shareId": share.id]
        case "shareStop":
            if let start = payload["startId"] as? String, transaction?.request.startID == start { stop() }
        case "shareChange":
            guard !locked, let share = transaction, share.request.startID == payload["startId"] as? String,
                  share.revision == payload["sourceRevision"] as? Int,
                  let action = payload["change"] as? String,
                  action != "mute" || (payload["muted"] as? Bool) == share.muted
            else { throw MacRequestError.inactive }
            try share.change(action)
        default: throw MacRequestError.request
        }
        return true
    }

    func lock() {
        locked = true
        transaction?.lock()
    }
    func unlock() {
        locked = false
        transaction?.unlock()
    }
    func stop() { transaction?.finish("ended") }
    func change(_ action: String) {
        guard !locked else { return }
        try? transaction?.change(action)
    }

    // Reading the default output must never change routing for other apps.
    static func outputName() -> String {
        var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultOutputDevice,
            mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var device = AudioDeviceID(kAudioObjectUnknown)
        var bytes = UInt32(MemoryLayout.size(ofValue: device))
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &bytes, &device) == noErr,
              device != kAudioObjectUnknown else { return "" }
        address.mSelector = kAudioObjectPropertyName
        var name: Unmanaged<CFString>?
        bytes = UInt32(MemoryLayout.size(ofValue: name))
        guard AudioObjectGetPropertyData(device, &address, 0, nil, &bytes, &name) == noErr,
              let name else { return "" }
        return name.takeRetainedValue() as String
    }
}
