import AppKit
import AVFoundation
import WebKit

/// Connects the open servers to the window, menu bar, shortcut,
/// notifications and lifecycle.
@MainActor
final class HostCoordinator: NSObject, HostPageDelegate {
    private let defaults: UserDefaults
    private let store: ServerStore
    private let sessions: KeychainSessions
    private lazy var offline = OfflineClients(credentials: { [sessions] origin, preparing in
        try await sessions.offline(origin, preparing: preparing)
    })
    private let identities = NoiseIdentity()
    private var identitySheet: IdentitySheet?
    private var readingID: Task<Void, Never>?
    private let notifications: NotificationController
    private let hotkey: HotkeyController
    private let overlay: GameOverlay
    private let menuBar = MenuBarController()
    private let window = HostWindowController()
    private var zoom: HostZoom
    private var lifecycle: LifecycleMonitor?
    private var servers = ServerPages()
    private var pages: [ServerOrigin: HostPage] = [:]
    private var userAction = HostUserAction()
    private var loginItem: LoginItem?
    private var updateHints = UpdateHints()
    private var locked = false
    private var installing = false
    private var quitting = false
    /// When a server last had the call, so a dropped call can reconnect.
    private var lastCall: (origin: ServerOrigin, ended: TimeInterval)?
    /// Short-lived grant for explicit Listen-only mic activation from hotkey or menu bar.
    private var micActivation: (origin: ServerOrigin, at: TimeInterval)?
    private var talk: (HostPage, TalkHold)?
    /// An open menu takes the key-up that would release push-to-talk.
    private var menuTracking = false
    private var keptUnread = HostKeptUnread()
    private var activity: NSObjectProtocol?
    private var toldBusy = false
    private var toldServers: [HostServerSummary] = []
    private var expiry: Timer?
    private var eventMonitor: Any?
    private static let closeNoticeKey = "noise.closeNotice.shown"

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        store = ServerStore(defaults: defaults)
        sessions = KeychainSessions(defaults: defaults)
        notifications = NotificationController(defaults: defaults)
        hotkey = HotkeyController(defaults: defaults)
        overlay = GameOverlay(corner: .saved(in: defaults))
        zoom = HostZoom(defaults: defaults)
        super.init()
    }

    func start() {
        menuBar.choose = { [weak self] in self?.choose($0, owner: $1) }
        hotkey.event = { [weak self] in self?.shortcut($0, down: $1) }
        notifications.sharingScreen = { [weak self] in self?.isSharingScreen ?? false }
        notifications.opened = { [weak self] in self?.openNotification(origin: $0, channelId: $1) }
        window.closed = { [weak self] in self?.windowClosed() }
        window.launcher.connect = { [weak self] in self?.open($0) }
        window.launcher.back = { [weak self] in self?.goBack() }
        window.launcher.select = { [weak self] in self?.show($0) }
        window.launcher.remove = { [weak self] in self?.confirmRemoval($0) }
        window.launcher.identity = { [weak self] action in Task { await self?.showIdentity(action) } }
        window.launcher.acknowledge = { [weak self] in self?.identities.acknowledgedRestore($0) }
        window.launcher.checkUpdate = { [weak self] state in Task { await self?.launcherUpdate(state) } }
        window.problem.retry = { [weak self] in
            self?.shownPage?.load()
            self?.refresh()
        }
        window.bar.select = { [weak self] in self?.show($0) }
        window.bar.remove = { [weak self] in self?.confirmRemoval($0) }
        window.bar.add = { [weak self] in self?.showLauncher() }
        lifecycle = LifecycleMonitor { [weak self] in self?.lifecycleChanged($0) }
        // Any window: a full-screen stream has its own.
        NotificationCenter.default.addObserver(self, selector: #selector(windowResignedKey), name: NSWindow.didResignKeyNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(menuOpened), name: NSMenu.didBeginTrackingNotification, object: nil)
        // A <select> in the page opens a macOS menu, whose clicks no monitor sees.
        NotificationCenter.default.addObserver(self, selector: #selector(menuClosed(_:)), name: NSMenu.didEndTrackingNotification, object: nil)
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp, .rightMouseDown, .keyDown]) { [weak self] event in
            let allow = MainActor.assumeIsolated { () -> Bool in
                guard let self else { return true }
                if self.installing { return false }
                if event.type == .keyDown, self.handleZoomShortcut(event) { return false }
                if event.type != .rightMouseDown { self.record(event) }
                return true
            }
            return allow ? event : nil
        }
        if let last = store.last { show(last) } else { showLauncher() }
        window.bringToFront()
    }

    // MARK: Servers

    var savedServers: [SavedServer] { store.servers }
    var shownOrigin: ServerOrigin? { servers.shown }
    private var shownPage: HostPage? { servers.shown.flatMap { pages[$0] } }
    private var voicePage: HostPage? { servers.voice.flatMap { pages[$0] } }
    private var isSharingScreen: Bool { pages.values.contains { $0.services.redactsNotifications } }

    func open(_ address: ServerAddress) {
        guard !quitting, !installing else { return }
        if address.clientLink != nil, !isSaved(address.origin) {
            window.launcher.show("Enter an HTTPS server address or a Noise web invite.")
            return
        }
        guard store.add(address.origin) else {
            window.launcher.show("Remove a server before adding another.")
            return
        }
        show(address.origin, target: address.fragment == nil ? nil : address.page)
    }

    func show(_ origin: ServerOrigin, target: URL? = nil) {
        guard !quitting, !installing, let registration = store.registration(origin) else { return }
        identitySheet?.cancel()
        if servers.shown != origin {
            shownPage?.accountVisit = UUID()
            releaseTalk()
        }
        let closing = servers.show(origin) { self.pages[$0]?.isBusy ?? false }
        for old in closing {
            guard let page = pages.removeValue(forKey: old) else { continue }
            if isRegistered(page) { keptUnread.keep(old, reported: page.unread) }
            page.close()
        }
        pruneRemovedPages()
        store.setLast(origin)
        if let page = pages[origin], !isRegistered(page) {
            // The server was removed and added again. The old page stays out.
            pages[origin] = nil
            _ = servers.callChanged(origin, connected: false)
            page.close()
        }
        if let page = pages[origin] {
            if let target { page.follow(target) }
        } else {
            let page = HostPage(origin: origin, registration: registration, delegate: self)
            page.setPageZoom(zoom.factor)
            pages[origin] = page
            if locked { page.services.lock() }
            page.load(target)
        }
        refresh()
    }

    func showLauncher(bringToFront: Bool = true) {
        guard !quitting, !installing else { return }
        releaseTalk()
        window.launcher.prepare(canGoBack: store.last != nil)
        shownPage?.accountVisit = UUID()
        servers.showLauncher()
        pruneRemovedPages()
        refresh()
        if bringToFront { window.bringToFront() }
        readLauncherIdentity()
    }

    private func pruneRemovedPages() {
        let removed = pages.values.filter { $0.origin != servers.shown && !isRegistered($0) }.map(\.origin)
        for old in removed {
            pages.removeValue(forKey: old)?.close()
            servers.close(old)
        }
    }

    private func goBack() { if let last = store.last { show(last) } }

    func reload() {
        guard !installing, let page = shownPage, !page.isBusy else { return }
        page.load()
        refresh()
    }

    /// Reloading ends a call, so the menu item is off during one.
    var canReload: Bool { !installing && (shownPage.map { !$0.isBusy } ?? false) }
    var canOpenSettings: Bool { !installing && shownPage != nil && shownPage?.problem == nil }
    var canZoomIn: Bool { !installing && shownPage != nil && zoom.canZoomIn }
    var canZoomOut: Bool { !installing && shownPage != nil && zoom.canZoomOut }
    var canResetZoom: Bool { !installing && shownPage != nil && zoom.canReset }

    func zoomIn() {
        guard canZoomIn, zoom.zoomIn() else { return }
        applyZoom()
    }

    func zoomOut() {
        guard canZoomOut, zoom.zoomOut() else { return }
        applyZoom()
    }

    func resetZoom() {
        guard canResetZoom, zoom.reset() else { return }
        applyZoom()
    }

    private func applyZoom() {
        zoom.save(to: defaults)
        pages.values.forEach { $0.setPageZoom(zoom.factor) }
    }

    private func handleZoomShortcut(_ event: NSEvent) -> Bool {
        guard !installing, !locked, let page = shownPage, !page.webView.isHidden,
              let frame = page.webView.window, event.window === frame, frame.isKeyWindow, frame.attachedSheet == nil else {
            return false
        }
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        // Unshifted Cmd+= zooms in alongside View > Zoom in (Cmd++).
        if flags == .command, event.charactersIgnoringModifiers == "=" {
            zoomIn()
            return true
        }
        return false
    }

    func openSettings() {
        guard canOpenSettings, let page = shownPage else { return }
        window.bringToFront()
        page.sendAction("settings")
    }

    func confirmRemoval(_ origin: ServerOrigin) {
        guard !installing, store.server(origin.key) != nil else { return }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Remove \(store.displayName(origin))?"
        alert.informativeText = (pages[origin]?.isBusy == true ? "This ends your call or screen share there. " : "")
            + "Noise forgets the sign-in saved on this Mac."
        // design: confirm (W104) — Escape cancels. Return does nothing, so it cannot remove.
        alert.addButton(withTitle: "Cancel")
        let remove = alert.addButton(withTitle: "Remove")
        remove.hasDestructiveAction = true
        remove.keyEquivalent = ""
        alert.beginSheetModal(for: window.window) { [weak self] answer in
            if answer == .alertSecondButtonReturn { self?.remove(origin) }
        }
    }

    private func remove(_ origin: ServerOrigin) {
        releaseTalk()
        let wasShown = servers.shown == origin
        pages.removeValue(forKey: origin)?.close()
        servers.close(origin)
        forget(origin)
        if wasShown { showLauncher() } else { refresh() }
    }

    /// Takes a server and its sign-in off this Mac. Keychain can wait for a
    /// macOS prompt, so a failure is shown later.
    private func forget(_ origin: ServerOrigin) {
        guard let registration = store.registration(origin) else { return }
        keptUnread.clear(origin)
        offline.clear(origin)
        store.remove(origin)
        Task {
            async let unlink: Void = identities.clear(origin.key)
            do { try await sessions.remove(origin, registration: registration) } catch {
                let alert = NSAlert()
                alert.messageText = "Couldn’t remove the saved sign-in"
                alert.informativeText = "Keychain is unavailable. Noise won’t use that sign-in again."
                alert.addButton(withTitle: "Close")
                window.presentWhenKey(alert)
            }
            do { try await unlink } catch { showUnlinkError() }
        }
    }

    private func showUnlinkError() {
        let alert = NSAlert()
        alert.messageText = "Couldn’t remove the local Noise ID link"
        alert.informativeText = "Keychain is unavailable. Try again after unlocking it."
        alert.addButton(withTitle: "Close")
        window.presentWhenKey(alert)
    }

    /// False once the page's server was removed, even if it was added again.
    private func isRegistered(_ page: HostPage) -> Bool { store.registration(page.origin) == page.registration }

    private var overlayVoice: ServerOrigin? {
        guard !locked, let page = voicePage, page.call.connected, page.signedIn, !page.isLeaving,
              isRegistered(page) else { return nil }
        return page.origin
    }

    private var sharingDisplay: Bool { pages.values.contains { $0.services.blocksGameOverlay } }

    // MARK: Bridge

    /// The server may have been removed while its page stays up to explain why.
    static func reportCall(_ call: HostCallState, registered: Bool, update: (HostCallState) -> Void,
                           leave: () -> Void, disconnected: () -> Void) {
        if registered { update(call) }
        else if call.connected { leave() }
        else { disconnected() }
    }

    static func loadSession(current: () -> Bool, read: () async throws -> String?) async throws -> String? {
        guard current() else { return nil }
        do {
            let session = try await read()
            return current() ? session : nil
        } catch {
            guard current() else { return nil }
            throw error
        }
    }

    /// The vault already authorized and completed this write. A switch
    /// does not undo it. Never apply it to a removed/re-added server.
    private func recordSave(_ saved: KeychainSessionVault.Saved, _ json: String, from page: HostPage) throws {
        guard isRegistered(page) else { throw MacBridgeError("Inactive server") }
        store.sessionSaved(page.origin, saved)
        if !quitting { offline.sessionSaved(page.origin, saved: saved, json: json) }
        refresh()
    }

    private func guestContext(_ page: HostPage) -> GuestContext {
        GuestContext(visit: page.accountVisit, document: page.document, registration: store.registration(page.origin),
                     member: page.signedIn ? page.guestID : nil, shown: shownPage === page, locked: locked, quitting: quitting)
    }

    private func readLauncherIdentity() {
        readingID?.cancel()
        guard servers.shown == nil, !quitting, !locked else { return }
        readingID = Task { [weak self] in
            guard let self else { return }
            let info = try? await identities.getLocalIdentity()
            guard !Task.isCancelled, !locked, !quitting, servers.shown == nil else { return }
            window.launcher.setIdentity(LauncherIdentity(fingerprint: info?["fingerprint"] as? String,
                                                        unavailable: info == nil, receipt: identities.restoredFingerprint))
        }
    }

    private func launcherUpdate(_ state: LauncherUpdate) async {
        let launcher = window.launcher
        guard state == launcher.updateState, state.canAct(busy: !pageIsIdle()), servers.shown == nil,
              !locked, !installing, !quitting, window.window.isKeyWindow, identitySheet == nil else { return }
        let updater = MacUpdater()
        do {
            if case .available(let version) = state {
                launcher.updateState = .installing
                try await updater.install(version: version, isIdle: { [weak self] in
                    guard let self else { return false }
                    return !self.locked && self.pageIsIdle()
                }, beginInstall: { [weak self] in self?.beginInstallingUpdate() == true },
                endInstall: { [weak self] in self?.endInstallingUpdate() })
            } else {
                launcher.updateState = .checking
                launcher.updateState = try await updater.check().map(LauncherUpdate.available) ?? .current
            }
        } catch MacUpdateError.cancelled {
            launcher.updateState = state
        } catch MacUpdateError.busy {
            launcher.updateState = state
        } catch {
            launcher.updateState = .failed(error.localizedDescription)
        }
    }

    private func showIdentity(_ action: IdentitySheet.Action) async {
        guard !locked, !installing, !quitting, servers.shown == nil, NSApp.isActive,
              window.window.isKeyWindow, window.window.attachedSheet == nil, identitySheet == nil else { return }
        let sheet = IdentitySheet(parent: window.window, identity: identities)
        identitySheet = sheet
        defer { identitySheet = nil; readLauncherIdentity() }
        await sheet.present(action)
    }

    private func identityRequest(_ call: MacBridgeCall, from page: HostPage) async throws -> Any {
        let origin = page.origin, visit = page.accountVisit, document = page.document
        let current: NoiseIdentity.Current = { [weak self, weak page] in
            guard let self, let page else { return false }
            return self.shownPage === page && self.pageIsFront && self.isRegistered(page)
                && !self.locked && !self.installing && !self.quitting
                && page.document == document && page.accountVisit == visit && page.problem == nil
                && !page.webView.isLoading && ServerOrigin(url: page.webView.url) == origin
        }
        return try await identities.handle(call, origin: origin.key, visit: visit, current: current) {
            guard current(), page.signedIn, page.guestID == nil else { return nil }
            return try await sessions.load(origin, access: call.keychainAccess)
        } confirm: { approval in
            guard current(), let frame = page.webView.window, frame.attachedSheet == nil else { return false }
            let alert = NSAlert()
            alert.messageText = approval.title
            alert.informativeText = approval.body
            alert.addButton(withTitle: "Cancel").keyEquivalent = "\r"
            alert.addButton(withTitle: approval.button).keyEquivalent = ""
            return await alert.beginSheetModal(for: frame) == .alertSecondButtonReturn
        }
    }

    func page(_ page: HostPage, handle call: MacBridgeCall) async throws -> Any {
        let origin = page.origin
        guard pages[origin] === page, !quitting else { throw MacBridgeError("Inactive server") }
        try call.authorize(from: origin, shown: servers.shown, voice: call.method == .reportGameOverlay ? overlayVoice : nil,
                           locked: locked, userAction: &userAction, now: ProcessInfo.processInfo.systemUptime)
        switch call.method {
        case .openLauncher:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            showLauncher()
            return true
        case .getIdentityStatus, .signIdentityBind, .commitIdentityBinding, .signDmRoute, .clearIdentityBinding:
            return try await identityRequest(call, from: page)
        case .cacheOfflineClient:
            guard canRecover(page), store.server(origin.key)?.needsSignIn(at: Date()) == false else {
                throw MacBridgeError("Inactive server")
            }
            offline.prepare(origin, build: try call.offlineBuild())
            return true
        case .upgradeGuest:
            let guest = guestContext(page)
            guard isRegistered(page), guest.canUpgrade else { throw MacBridgeError("Inactive server") }
            let session = try call.guestSession(member: guest.member)
            let current: @MainActor @Sendable () -> Bool = { [weak self, weak page] in
                guard let self, let page else { return false }
                return guest == self.guestContext(page)
            }
            offline.stop(origin)
            let saved = await sessions.save(origin, session, registration: page.registration, ifCurrent: current)
            guard let saved, let expiry = saved.expiresAt else { throw MacBridgeError("Inactive server") }
            try recordSave(saved, session, from: page)
            if page.document == guest.document, page.guestID == guest.member { page.guestID = nil }
            return ["kept": saved.kept, "expiresAt": expiry] as [String: Any]
        case .saveSession:
            let session = try call.string("session")
            guard isRegistered(page) else { throw MacBridgeError("Inactive server") }
            page.accountVisit = UUID()
            // A removal meanwhile deletes the entry, or the vault refuses this save.
            offline.stop(origin)
            let saved = await sessions.save(origin, session, registration: page.registration)
            guard let saved else { throw MacBridgeError("Invalid session") }
            try recordSave(saved, session, from: page)
            return saved.kept
        case .loadSession:
            let access = try call.keychainAccess
            if access == .interactive {
                guard pageIsFront, !installing, !page.webView.isLoading, !page.signedIn else {
                    throw MacBridgeError("Inactive server")
                }
            }
            let document = page.document
            guard let session = try await Self.loadSession(current: {
                pages[origin] === page && page.document == document && isRegistered(page) && !quitting
            }, read: { try await sessions.load(origin, access: access) }) else { return NSNull() }
            return session
        case .clearSession, .discardExpiredSession:
            let token = call.payload["token"] as? String
            if call.method == .discardExpiredSession, token?.isEmpty != false { return false }
            if call.method == .clearSession { signedOut(page) } else { page.accountVisit = UUID() }
            // Rejects when Keychain still holds the entry.
            offline.stop(origin)
            let cleared: KeychainSessionVault.Cleared
            do { cleared = try await sessions.clear(origin, token: token) }
            catch { offline.clear(origin); throw error }
            if cleared != .nothing || token == nil { offline.clear(origin) }
            store.sessionCleared(origin, cleared)
            refresh()
            if call.method == .clearSession, cleared != .nothing {
                do { try await identities.clear(origin.key) } catch { showUnlinkError() }
            }
            switch cleared {
            case .nothing: return false
            case .launch: return "launch"
            case .saved: return true
            }
        case .signedIn:
            guard isRegistered(page) else { throw MacBridgeError("Inactive server") }
            page.guestID = try call.guestMemberID()
            if let name = call.payload["serverName"] as? String { store.setName(name, for: origin) }
            store.setLocked(origin, false)
            page.didSignIn()
            if !page.showingOffline, isRegistered(page), store.server(origin.key)?.sessionExpiresAt != nil {
                offline.prepareIfMissing(origin)
            }
            page.send(activityEvent)
            page.send(notificationsEvent)
            refresh()
            return true
        case .sessionExpired:
            offline.clear(origin)
            store.setLocked(origin, true)
            page.services.stop()
            signedOut(page)
            return true
        case .callState:
            Self.reportCall(try call.decode(HostCallState.self), registered: isRegistered(page),
                            update: { callChanged(page, $0) }, leave: { endCall(page) }) {
                // Acknowledge only this page's departure, without granting reconnect.
                page.call = .idle
                pageChanged(page)
            }
            return true
        case .servers:
            return serverSummaries().map(\.dictionary)
        case .openServer:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            let raw = try call.string("url")
            guard let address = ServerAddress(raw, allowClientLink: true), isSaved(address.origin) else {
                throw MacBridgeError("Unknown server")
            }
            show(address.origin, target: address.fragment == nil ? nil : address.page)
            return true
        case .removeServer:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            let requested = try call.string("origin")
            guard requested == origin.key else { throw MacBridgeError("Inactive server") }
            return removeSelf(page)
        case .startAtLogin:
            guard isRegistered(page), !installing else { throw MacBridgeError("Inactive server") }
            let state = try LoginItem.handle(call.payload)
            loginItem = state
            if !call.payload.isEmpty { broadcast(state.event) }
            return state.rawValue
        case .gameOverlay:
            if !call.payload.isEmpty {
                let corner = try OverlayCorner.setting(call.payload)
                corner.save(to: defaults)
                overlay.configure(corner)
                broadcast(["type": "gameOverlay", "corner": corner.rawValue])
            }
            return overlay.corner.rawValue
        case .reportGameOverlay:
            try overlay.report(call.payload, from: origin, sharingDisplay: sharingDisplay)
            return true
        case .reportUnread:
            let next = try HostUnread(payload: call.payload)
            if page.unread != next {
                page.unread = next
                keptUnread.clear(origin)
                refresh()
            }
            return true
        case .voiceKey:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            let key = try HostVoiceKey(payload: call.payload)
            switch key {
            case .ptt(false):
                releaseTalk(from: page.accountVisit)
                return true
            case .ptt(true):
                guard pageIsFront, !menuTracking, page.signedIn, isRegistered(page), !page.webView.isLoading,
                      page.problem == nil, let voice = voicePage else { return false }
                return pressTalk(on: voice, from: page)
            case .toggleMute:
                guard pageIsFront,
                      let voice = voicePage, voice.origin != origin,
                      voice.call.connected, voice.call.canToggle, !voice.call.deafened else { return false }
                if voice.call.listening {
                    micActivation = (voice.origin, ProcessInfo.processInfo.systemUptime)
                }
                voice.sendAction("toggle-mute")
                return true
            case .toggleDeafen:
                guard pageIsFront,
                      let voice = voicePage, voice.origin != origin,
                      voice.call.connected else { return false }
                voice.sendAction("toggle-deafen")
                return true
            }
        case .switchLiveInput:
            guard !installing else { throw MacBridgeError("Noise is installing an update.") }
            let id = try call.string("id")
            // design: mic (W181, W197) — apply the same live-state and device-list
            // checks as the menu bar command.
            guard servers.voice == origin,
                  MenuModel.event(.selectInput(id, live: true), call: page.call) != nil else {
                throw MacBridgeError("Your microphone isn’t live or the device list changed.")
            }
            return true
        case .notify:
            notifications.post(try call.decode(NotificationRequest.self), origin: origin, server: store.displayName(origin))
            return true
        case .notificationState:
            return notifications.state(offer: call.payload["offer"] as? Bool == true)
        case .notificationsOff:
            notifications.turnOff()
            broadcast(notificationsEvent)
            return true
        case .requestNotifications:
            let enabled = await notifications.enable()
            broadcast(notificationsEvent)
            return enabled
        case .hotkey, .getHotkey:
            let action = try VoiceShortcut(payload: call.payload)
            if call.method == .hotkey {
                guard isRegistered(page), !installing else { throw MacBridgeError("Inactive server") }
                try hotkey.set(try call.decode(HotkeyBinding.self), for: action)
                refresh()
                broadcast(["type": "hotkey", "action": action.rawValue])
            }
            return Self.json(hotkey.bindings[action] ?? .off)
        case .installUpdate:
            guard !installing, pageIsIdle() else { throw MacBridgeError("Finish your call or share before updating.") }
        case .shareStart:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            if let other = pages.values.first(where: { $0 !== page && $0.services.active }) {
                throw MacBridgeError("Stop sharing on \(store.displayName(other.origin)) first")
            }
        case .shareChange:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
        case .updateHint:
            guard !installing, isRegistered(page) else { throw MacBridgeError("Inactive server") }
            let current = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
            guard try updateHints.take(call.payload, current: current, now: ProcessInfo.processInfo.systemUptime)
            else { return NSNull() }
            return try await page.services.handle("checkUpdate", [:])
        case .checkUpdate:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
        case .shareStop, .outputName:
            break
        }
        return try await page.services.handle(call.method.rawValue, call.payload)
    }

    // Every open server hears these, so an update prompt or a settings change
    // on one matches the others.
    private var activityEvent: [String: Any] { ["type": "activity", "busy": !pageIsIdle()] }
    private var notificationsEvent: [String: Any] { ["type": "notifications", "enabled": notifications.isEnabled] }
    private func broadcast(_ event: [String: Any]) { pages.values.forEach { $0.send(event) } }

    private static func json(_ binding: HotkeyBinding) -> [String: Any] {
        ["key": binding.key, "modifiers": binding.modifiers, "global": binding.global]
    }

    private func serverSummaries() -> [HostServerSummary] {
        store.servers.compactMap { server -> HostServerSummary? in
            guard let origin = ServerAddress(server.origin)?.origin else { return nil }
            let open = pages[origin], unread = unread(origin)
            let label = HostText.line(server.name, 80)
            return HostServerSummary(
                origin: server.origin,
                name: label.isEmpty ? origin.host : label,
                dms: unread.dms,
                mentions: unread.mentions,
                voice: servers.voice == origin,
                sharing: open?.services.active ?? false
            )
        }
    }

    private func unread(_ origin: ServerOrigin) -> HostUnread { keptUnread.count(origin, reported: pages[origin]?.unread) }

    /// Clears the count at once. Keychain may still fail or wait.
    private func signedOut(_ page: HostPage) {
        page.didSignOut()
        keptUnread.clear(page.origin)
        refresh()
    }

    /// The shown page has the keyboard, in Noise's window or WebKit's
    /// full-screen window for that same page.
    private var pageIsFront: Bool {
        guard let view = shownPage?.webView, let frame = view.window else { return false }
        return HostFront.accepts(active: NSApp.isActive, hidden: view.isHidden, key: frame.isKeyWindow,
                                 inNoiseWindow: frame === window.window, fullScreen: view.fullscreenState == .inFullscreen)
    }

    /// The server put the user out. A page on screen stays to say why, without
    /// its call, share or microphone.
    private func removeSelf(_ page: HostPage) -> Bool {
        guard isRegistered(page) else { return false }
        releaseTalk()
        forget(page.origin)
        page.unread = nil
        if servers.shown == page.origin {
            page.services.stop()
            endCall(page)
        } else {
            discard(page)
        }
        refresh()
        return true
    }

    /// Ends a removed server's call. The menu keeps its controls until the page
    /// says it has left. A page that does not leave in time is closed.
    private func endCall(_ page: HostPage) {
        page.stopMicrophone()
        page.sendAction("leave-call")
        guard !page.isLeaving else { return }
        page.isLeaving = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self, weak page] in
            guard let self, let page else { return }
            page.isLeaving = false
            guard !self.quitting, self.pages[page.origin] === page else { return }
            // A capture that was just starting may have missed the first stop.
            page.stopMicrophone()
            guard page.call.connected else { return }
            let wasShown = self.servers.shown == page.origin
            self.discard(page)
            if wasShown { self.showLauncher(bringToFront: false) }
            self.refresh()
        }
    }

    private func discard(_ page: HostPage) {
        pages[page.origin] = nil
        servers.close(page.origin)
        page.close()
    }

    private func callChanged(_ page: HostPage, _ call: HostCallState) {
        if HostCapturePolicy.shouldRecordReconnect(
            previousCall: page.call,
            nextConnected: call.connected,
            wasVoiceOwner: servers.voice == page.origin
        ) {
            lastCall = (page.origin, ProcessInfo.processInfo.systemUptime)
        }
        if (!call.connected || !call.listening), micActivation?.origin == page.origin {
            micActivation = nil
        }
        let connectionChanged = page.call.connected != call.connected
        page.call = call
        // Each report asks again until the page that must leave has left.
        if connectionChanged || (call.connected && servers.voice != page.origin),
           let leaving = servers.callChanged(page.origin, connected: call.connected) {
            pages[leaving]?.sendAction("leave-call")
            pages[leaving]?.services.stop()
            if leaving != page.origin {
                page.send(["type": "voice-moved", "from": store.displayName(leaving)])
            }
        }
        refresh()
    }

    // MARK: Pages

    func pageChanged(_ page: HostPage) {
        guard pages[page.origin] === page else { return }
        if !page.call.connected, servers.voice == page.origin { _ = servers.callChanged(page.origin, connected: false) }
        refresh()
    }

    func pageMayCapture(_ page: HostPage, requestedAt: TimeInterval) -> Bool {
        guard pages[page.origin] === page, isRegistered(page) else { return false }
        return HostCapturePolicy.mayCapture(
            origin: page.origin,
            quitting: quitting,
            installing: installing,
            locked: locked,
            shown: servers.shown,
            voice: servers.voice,
            call: page.call,
            lastCall: lastCall,
            micActivation: micActivation,
            requestedAt: requestedAt,
            now: ProcessInfo.processInfo.systemUptime
        )
    }

    func pageHasUserAction(_ page: HostPage) -> Bool {
        !installing && servers.shown == page.origin && !locked && userAction.isRecent(page.origin, now: ProcessInfo.processInfo.systemUptime)
    }

    func offlineDocument(_ page: HostPage) async -> OfflineDocument? {
        func allowed() -> Bool {
            canRecover(page) && store.server(page.origin.key)?.needsSignIn(at: Date()) == false
        }
        guard allowed() else { return nil }
        let result = await offline.document(page.origin)
        return allowed() ? result : nil
    }

    func offlineRefused(_ page: HostPage) {
        if pages[page.origin] === page, isRegistered(page) { offline.clear(page.origin) }
    }

    func canRecover(_ page: HostPage) -> Bool {
        pages[page.origin] === page && isRegistered(page) && !quitting && !installing && !locked
    }

    func pageIsIdle() -> Bool { !installing && !quitting && !pages.values.contains(where: \.isBusy) }

    func pageIsInstalling() -> Bool { installing }

    func beginInstallingUpdate() -> Bool {
        guard !quitting, !locked, !installing, pageIsIdle() else { return false }
        installing = true
        identitySheet?.cancel()
        lastCall = nil
        micActivation = nil
        releaseTalk()
        userAction.clear()
        refresh()
        return true
    }

    func endInstallingUpdate() {
        guard installing else { return }
        installing = false
        refresh()
    }

    func isSaved(_ origin: ServerOrigin) -> Bool { store.server(origin.key) != nil }

    private func record(_ event: NSEvent) {
        // WebKit moves the page to its own window for a full-screen stream.
        guard !locked, NSApp.isActive, let page = shownPage, !page.webView.isHidden, let frame = page.webView.window,
              event.window === frame, frame.isKeyWindow, frame.attachedSheet == nil else { return }
        if event.type == .keyDown {
            guard !event.isARepeat, let focus = frame.firstResponder as? NSView, focus.isDescendant(of: page.webView) else { return }
        } else {
            guard page.webView.bounds.contains(page.webView.convert(event.locationInWindow, from: nil)) else { return }
        }
        userAction.record(page.origin, at: event.timestamp, key: event.type == .keyDown)
    }

    @objc private func windowResignedKey() { releaseTalk() }

    @objc private func menuOpened() {
        menuTracking = true
        releaseTalk()
        // The shown page may hold its own call open. It gets no key-up either.
        if servers.voice == servers.shown { voicePage?.send(["type": "ptt", "pressed": false]) }
    }

    @objc private func menuClosed(_ notification: Notification) {
        menuTracking = false
        guard !locked, NSApp.isActive, let menu = notification.object as? NSMenu, menu !== NSApp.mainMenu, !menuBar.owns(menu),
              let page = shownPage, !page.webView.isHidden, let frame = page.webView.window, frame.isKeyWindow, frame.attachedSheet == nil,
              let focus = frame.firstResponder as? NSView, focus.isDescendant(of: page.webView) else { return }
        userAction.record(page.origin, at: ProcessInfo.processInfo.systemUptime)
    }

    // MARK: Menu bar and shortcut

    private var menuPage: HostPage? { voicePage ?? pages.values.first { $0.services.active } }

    private func owner(_ page: HostPage?) -> String { page.map { "\($0.origin.key)#\($0.document)" } ?? "" }

    private func choose(_ command: MenuCommand, owner drawn: String) {
        switch command {
        case .switchServer(let origin):
            guard !installing, isSaved(origin) else { return }
            show(origin)
            window.bringToFront()
            return
        case .addServer:
            guard !installing else { return }
            showLauncher()
            return
        case .open:
            window.bringToFront()
            return
        case .quit:
            guard !installing else { return }
            NSApp.terminate(nil)
            return
        default:
            break
        }
        guard !installing, let page = menuPage, owner(page) == drawn else { return }
        switch command {
        case .stopSharing:
            page.services.stop()
        case .change(let change):
            guard !locked, page.services.active, change != "resume" || page.services.canResume else { return }
            // Pickers and reviews open over the call's own server.
            if change != "resume" { reveal(page) }
            page.services.change(change)
        case .setShareMuted(let muted):
            // "mute" switches, so an old menu must not switch it back.
            guard !locked, page.services.active, page.services.muted != muted else { return }
            page.services.change("mute")
        default:
            guard let event = MenuModel.event(command, call: page.call) else { return }
            if case .setMuted(false) = command, page.call.listening {
                micActivation = (page.origin, ProcessInfo.processInfo.systemUptime)
            }
            if command == .share || command == .devices {
                reveal(page)
                userAction.record(page.origin, at: ProcessInfo.processInfo.systemUptime)
            }
            page.send(event)
        }
    }

    private func reveal(_ page: HostPage) {
        show(page.origin)
        window.bringToFront()
    }

    private func pressTalk(on page: HostPage, from source: HostPage? = nil) -> Bool {
        guard overlayVoice == page.origin, talk == nil,
              let hold = TalkHold(call: page.call, voice: page.origin, document: shownPage?.document,
                                  source: source.map { ($0.origin, $0.accountVisit) },
                                  now: ProcessInfo.processInfo.systemUptime),
              page.sendTalk(hold.id, down: true) else { return false }
        talk = (page, hold)
        DispatchQueue.main.asyncAfter(deadline: .now() + TalkHold.limit) { [weak self] in
            if self?.talk?.1.deadline == hold.deadline { self?.releaseTalk() }
        }
        return true
    }

    func releaseTalk(from visit: UUID) {
        if talk?.1.owned(by: visit) == true { releaseTalk() }
    }

    private func releaseTalk() {
        guard let (page, hold) = talk else { return }
        talk = nil
        page.sendTalk(hold.id, down: false)
    }

    private func shortcut(_ action: VoiceShortcut, down: Bool) {
        if action == .ptt && !down {
            if talk?.1.owned(by: nil) == true { releaseTalk() }
            return
        }
        guard down, !menuTracking, !installing, !quitting, overlayVoice != nil, let page = voicePage else { return }
        switch action {
        case .ptt: _ = pressTalk(on: page)
        case .deafen: page.sendAction("toggle-deafen")
        case .mute:
            guard page.call.canToggle, !page.call.deafened else { return }
            if page.call.listening {
                guard AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else { return }
                micActivation = (page.origin, ProcessInfo.processInfo.systemUptime)
            }
            page.sendAction("toggle-mute")
        }
    }

    func activeChanged() {
        if !NSApp.isActive {
            shownPage?.accountVisit = UUID()
            releaseTalk()
        } else if !locked, loginItem != nil, let state = try? LoginItem.handle([:]), state != loginItem {
            loginItem = state
            broadcast(state.event)
        }
        refresh()
    }

    // MARK: Notifications

    private func openNotification(origin key: String, channelId: Int64) {
        guard !installing, let origin = ServerAddress(key)?.origin, isSaved(origin) else { return }
        show(origin)
        window.bringToFront()
        pages[origin]?.sendWhenSignedIn(["type": "notification", "channelId": NSNumber(value: channelId)])
    }

    // MARK: Lifecycle

    private func lifecycleChanged(_ step: LifecycleState.Step) {
        switch step {
        case .lock:
            locked = true
            identitySheet?.cancel()
            shownPage?.accountVisit = UUID()
            overlay.clear()
            micActivation = nil
            releaseTalk()
            userAction.clear()
            pages.values.forEach { $0.services.lock() }
        case .unlock:
            locked = false
            pages.values.forEach { $0.services.unlock() }
            readLauncherIdentity()
        case .sleep, .wake:
            if step == .sleep { identitySheet?.cancel(); overlay.clear(); releaseTalk() }
            pages.values.forEach { $0.send(["type": step == .sleep ? "sleep" : "wake"]) }
        }
        refresh()
    }

    func bringToFront() { window.bringToFront() }

    private func windowClosed() {
        identitySheet?.cancel()
        releaseTalk()
        guard voicePage != nil, !defaults.bool(forKey: Self.closeNoticeKey) else { return }
        if menuBar.showNotice() { defaults.set(true, forKey: Self.closeNoticeKey) }
    }

    /// Ends every share and call. True when a page needs a moment to leave.
    func prepareToQuit() -> Bool {
        quitting = true
        offline.stopAll()
        identitySheet?.cancel()
        hotkey.sync(connected: false, front: false, shown: false, talk: false)
        overlay.clear()
        releaseTalk()
        NSApp.dockTile.badgeLabel = nil
        let calls = pages.values.filter(\.call.connected)
        pages.values.forEach { $0.services.stop() }
        calls.forEach { $0.sendAction("leave-call") }
        return !calls.isEmpty
    }

    func finishQuit() {
        identitySheet?.cancel()
        overlay.clear()
        NSApp.dockTile.badgeLabel = nil
        pages.values.forEach { $0.close() }
        pages = [:]
    }

    // MARK: Drawing

    private func refresh() {
        guard !quitting else { return }
        if overlay.active { overlay.reconcile(voice: overlayVoice, sharingDisplay: sharingDisplay) }
        let now = Date()
        for server in store.servers where server.needsSignIn(at: now) {
            if let origin = ServerAddress(server.origin)?.origin {
                keptUnread.clear(origin)
                if let deadline = server.deadline, deadline <= now.timeIntervalSince1970 * 1000 { offline.expire(origin) }
            }
        }
        let page = menuPage
        let menuServers = store.servers.compactMap { server -> MenuServerItem? in
            guard let origin = ServerAddress(server.origin)?.origin else { return nil }
            let open = pages[origin]
            return MenuServerItem(
                origin: origin,
                name: store.displayName(origin),
                shown: servers.shown == origin,
                locked: server.needsSignIn(at: now),
                inCall: open?.call.connected ?? false,
                unreadCount: unread(origin).total,
                hasUnread: unread(origin).hasActivity
            )
        }
        let menu = MenuBarController.State(call: page?.call ?? .idle, share: page?.share,
                                           servers: menuServers, owner: owner(page))
        menuBar.update(menu)
        let enabled = !installing && overlayVoice != nil
        if let (owner, hold) = talk,
           !enabled || owner !== voicePage || !hold.valid(owner.call.talkTarget, document: shownPage?.document,
                                                        now: ProcessInfo.processInfo.systemUptime) { releaseTalk() }
        hotkey.sync(connected: enabled, front: NSApp.isActive, shown: servers.shown == servers.voice,
                    talk: voicePage?.call.talkTarget != nil)
        let items = store.servers.compactMap { server -> HostServerBar.Item? in
            guard let origin = ServerAddress(server.origin)?.origin else { return nil }
            let open = pages[origin]
            return HostServerBar.Item(
                origin: origin,
                name: store.displayName(origin),
                shown: servers.shown == origin,
                locked: server.needsSignIn(at: now),
                inCall: open?.call.connected ?? false,
                sharing: open?.services.active ?? false,
                activity: unread(origin)
            )
        }
        window.bar.update(items)
        let dockBadge = DockBadge.label(count: menu.count)
        if NSApp.dockTile.badgeLabel != dockBadge {
            NSApp.dockTile.badgeLabel = dockBadge
        }
        if let shown = shownPage {
            window.show(shown.webView, problem: shown.problem, title: store.displayName(shown.origin))
        } else {
            window.launcher.update(items.map {
                LauncherServer(item: $0, unavailable: pages[$0.origin]?.problem != nil)
            }, busy: !pageIsIdle())
            window.show(window.launcher, problem: nil, title: "Noise")
        }
        let busy = !pageIsIdle()
        keepAwake(busy)
        if busy != toldBusy {
            toldBusy = busy
            broadcast(activityEvent)
        }
        let summaries = serverSummaries()
        if summaries != toldServers {
            toldServers = summaries
            broadcast(["type": "servers", "servers": summaries.map(\.dictionary)])
        }
        scheduleExpiry(now)
    }

    /// App Nap would slow a call whose window is closed.
    private func keepAwake(_ busy: Bool) {
        if busy, activity == nil {
            activity = ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep, reason: "Noise call or screen share")
        } else if !busy, let current = activity {
            ProcessInfo.processInfo.endActivity(current)
            activity = nil
        }
    }

    private func scheduleExpiry(_ now: Date) {
        let next = store.nextExpiry(after: now)
        guard next != expiry?.fireDate else { return }
        expiry?.invalidate()
        expiry = next.map { date in
            let timer = Timer(fire: date, interval: 0, repeats: false) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.expiry = nil
                    self?.refresh()
                }
            }
            RunLoop.main.add(timer, forMode: .common)
            return timer
        }
    }
}
