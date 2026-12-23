import AppKit
import WebKit

/// Connects the open servers to the window, menu bar, shortcut,
/// notifications and lifecycle.
@MainActor
final class HostCoordinator: NSObject, HostPageDelegate {
    private let defaults: UserDefaults
    private let store: ServerStore
    private let sessions: KeychainSessions
    private let notifications: NotificationController
    private let hotkey: HotkeyController
    private let menuBar = MenuBarController()
    private let window = HostWindowController()
    private var lifecycle: LifecycleMonitor?
    private var servers = ServerPages()
    private var pages: [ServerOrigin: HostPage] = [:]
    private var userAction = HostUserAction()
    private var locked = false
    private var installing = false
    private var quitting = false
    /// When a server last had the call, so a dropped call can reconnect.
    private var lastCall: (origin: ServerOrigin, ended: TimeInterval)?
    /// Short-lived grant for explicit Listen-only mic activation from hotkey or menu bar.
    private var micActivation: (origin: ServerOrigin, at: TimeInterval)?
    private var activity: NSObjectProtocol?
    private var toldBusy = false
    private var expiry: Timer?
    private var eventMonitor: Any?
    private static let closeNoticeKey = "noise.closeNotice.shown"

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        store = ServerStore(defaults: defaults)
        sessions = KeychainSessions(defaults: defaults)
        notifications = NotificationController(defaults: defaults)
        hotkey = HotkeyController(defaults: defaults)
        super.init()
    }

    func start() {
        menuBar.choose = { [weak self] in self?.choose($0, owner: $1) }
        hotkey.pressed = { [weak self] in self?.hotkeyPressed() }
        notifications.sharingScreen = { [weak self] in self?.isSharingScreen ?? false }
        notifications.opened = { [weak self] in self?.openNotification(origin: $0, channelId: $1) }
        window.closed = { [weak self] in self?.windowClosed() }
        window.launcher.connect = { [weak self] in self?.open($0) }
        window.launcher.back = { [weak self] in self?.goBack() }
        window.problem.retry = { [weak self] in
            self?.shownPage?.load()
            self?.refresh()
        }
        window.bar.select = { [weak self] in self?.show($0) }
        window.bar.remove = { [weak self] in self?.confirmRemoval($0) }
        window.bar.add = { [weak self] in self?.showLauncher() }
        lifecycle = LifecycleMonitor { [weak self] in self?.lifecycleChanged($0) }
        // A <select> in the page opens a macOS menu, whose clicks no monitor sees.
        NotificationCenter.default.addObserver(self, selector: #selector(menuClosed(_:)), name: NSMenu.didEndTrackingNotification, object: nil)
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp, .rightMouseDown, .keyDown]) { [weak self] event in
            let allow = MainActor.assumeIsolated { () -> Bool in
                guard let self else { return true }
                if self.installing { return false }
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
    private var isSharingScreen: Bool { pages.values.contains { $0.services.active && $0.services.screen && !$0.services.paused } }

    func open(_ address: ServerAddress) {
        guard !quitting, !installing else { return }
        guard store.add(address.origin) else {
            window.launcher.show("Remove a server before adding another.")
            return
        }
        show(address.origin, invite: address.invite == nil ? nil : address.page)
    }

    func show(_ origin: ServerOrigin, invite: URL? = nil) {
        guard !quitting, !installing, store.server(origin.key) != nil else { return }
        let closing = servers.show(origin) { self.pages[$0]?.isBusy ?? false }
        for old in closing { pages.removeValue(forKey: old)?.close() }
        store.setLast(origin)
        if let page = pages[origin] {
            if let invite { page.load(invite) }
        } else {
            let page = HostPage(origin: origin, delegate: self)
            pages[origin] = page
            if locked { page.services.lock() }
            page.load(invite)
        }
        refresh()
    }

    func showLauncher() {
        guard !quitting, !installing else { return }
        window.launcher.prepare(canGoBack: store.last != nil)
        servers.showLauncher()
        refresh()
        window.bringToFront()
    }

    private func goBack() { if let last = store.last { show(last) } }

    func reload() {
        guard !installing, let page = shownPage, !page.isBusy else { return }
        page.load()
        refresh()
    }

    /// Reloading ends a call, so the menu item is off during one.
    var canReload: Bool { !installing && (shownPage.map { !$0.isBusy } ?? false) }

    func confirmRemoval(_ origin: ServerOrigin) {
        guard !installing, let server = store.server(origin.key) else { return }
        let alert = NSAlert()
        alert.messageText = "Remove \(server.name)?"
        alert.informativeText = (pages[origin]?.isBusy == true ? "This ends your call and screen share there. " : "")
            + "Noise forgets the sign-in saved on this Mac."
        alert.addButton(withTitle: "Remove").hasDestructiveAction = true
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window.window) { [weak self] answer in
            if answer == .alertFirstButtonReturn { self?.remove(origin) }
        }
    }

    private func remove(_ origin: ServerOrigin) {
        let wasShown = servers.shown == origin
        pages.removeValue(forKey: origin)?.close()
        servers.close(origin)
        store.remove(origin)
        Task {
            do { _ = try await sessions.clear(origin, token: nil) } catch {
                let alert = NSAlert()
                alert.messageText = "Couldn’t remove the saved sign-in"
                alert.informativeText = "Keychain is unavailable. Noise won’t use that sign-in again."
                alert.beginSheetModal(for: window.window, completionHandler: nil)
            }
        }
        if wasShown { showLauncher() } else { refresh() }
    }

    // MARK: Bridge

    func page(_ page: HostPage, handle call: MacBridgeCall) async throws -> Any {
        let origin = page.origin
        guard pages[origin] === page, !quitting else { throw MacBridgeError("Inactive server") }
        if call.method.needsShown, servers.shown != origin { throw MacBridgeError("Inactive server") }
        if call.method.needsUnlocked, locked { throw MacBridgeError("Unlock your Mac first") }
        if call.method.needsUserAction(change: call.payload["change"] as? String, global: call.payload["global"] as? Bool ?? true),
           !userAction.use(origin, now: ProcessInfo.processInfo.systemUptime) {
            throw MacBridgeError("Choose this from Noise")
        }
        switch call.method {
        case .openLauncher:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            showLauncher()
            return true
        case .saveSession:
            let session = try call.string("session")
            guard let saved = await sessions.save(origin, session) else { throw MacBridgeError("Invalid session") }
            store.sessionSaved(origin, saved)
            refresh()
            return saved.kept
        case .loadSession:
            guard let session = try await sessions.load(origin) else { return NSNull() }
            return session
        case .clearSession, .discardExpiredSession:
            let token = call.payload["token"] as? String
            if call.method == .discardExpiredSession, token?.isEmpty != false { return false }
            if call.method == .clearSession { page.didSignOut() }
            // Rejects when Keychain still holds the entry.
            let cleared = try await sessions.clear(origin, token: token)
            store.sessionCleared(origin, cleared)
            refresh()
            switch cleared {
            case .nothing: return false
            case .launch: return "launch"
            case .saved: return true
            }
        case .signedIn:
            store.setLocked(origin, false)
            page.didSignIn()
            page.send(activityEvent)
            page.send(notificationsEvent)
            refresh()
            return true
        case .sessionExpired:
            store.setLocked(origin, true)
            page.didSignOut()
            page.services.stop()
            refresh()
            return true
        case .callState:
            callChanged(page, try call.decode(HostCallState.self))
            return true
        case .clearMedia:
            page.services.stop()
            callChanged(page, .idle)
            return true
        case .notify:
            notifications.post(try call.decode(NotificationRequest.self), origin: origin, server: store.server(origin.key)?.name ?? origin.host)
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
        case .hotkey:
            try hotkey.set(try call.decode(HotkeyBinding.self))
            return Self.json(hotkey.binding)
        case .getHotkey:
            return Self.json(hotkey.binding)
        case .installUpdate:
            guard !installing, pageIsIdle() else { throw MacBridgeError("End your call and screen share first") }
        case .shareStart:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
            if let other = pages.values.first(where: { $0 !== page && $0.services.active }) {
                throw MacBridgeError("Stop sharing on \(store.server(other.origin.key)?.name ?? other.origin.host) first")
            }
        case .shareChange:
            guard !installing else { throw MacBridgeError("Noise is installing an update") }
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
        guard pages[page.origin] === page else { return false }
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

    func pageIsIdle() -> Bool { !installing && !quitting && !pages.values.contains(where: \.isBusy) }

    func pageIsInstalling() -> Bool { installing }

    func beginInstallingUpdate() -> Bool {
        guard !quitting, !locked, !installing, pageIsIdle() else { return false }
        installing = true
        lastCall = nil
        micActivation = nil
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
        userAction.record(page.origin, at: event.timestamp)
    }

    @objc private func menuClosed(_ notification: Notification) {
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
            if change != "mute", change != "resume" { reveal(page) }
            page.services.change(change)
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

    private func hotkeyPressed() {
        guard !locked, !installing, let page = voicePage, page.call.canToggle, !page.call.deafened else { return }
        if page.call.listening {
            micActivation = (page.origin, ProcessInfo.processInfo.systemUptime)
        }
        page.sendAction("toggle-mute")
    }

    func activeChanged() { refresh() }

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
            micActivation = nil
            userAction.clear()
            pages.values.forEach { $0.services.lock() }
        case .unlock:
            locked = false
            pages.values.forEach { $0.services.unlock() }
        case .sleep, .wake:
            pages.values.forEach { $0.send(["type": step == .sleep ? "sleep" : "wake"]) }
        }
        refresh()
    }

    func bringToFront() { window.bringToFront() }

    private func windowClosed() {
        guard voicePage != nil, !defaults.bool(forKey: Self.closeNoticeKey) else { return }
        if menuBar.showNotice() { defaults.set(true, forKey: Self.closeNoticeKey) }
    }

    /// Ends every share and call. True when a page needs a moment to leave.
    func prepareToQuit() -> Bool {
        quitting = true
        let calls = pages.values.filter(\.call.connected)
        pages.values.forEach { $0.services.stop() }
        calls.forEach { $0.sendAction("leave-call") }
        return !calls.isEmpty
    }

    func finishQuit() {
        pages.values.forEach { $0.close() }
        pages = [:]
    }

    // MARK: Drawing

    private func refresh() {
        guard !quitting else { return }
        let page = menuPage
        menuBar.update(.init(call: page?.call ?? .idle, share: page?.share, owner: owner(page)))
        hotkey.setWanted(!installing && hotkey.binding.registers(connected: voicePage != nil, noiseInFront: NSApp.isActive,
                                                  callShown: servers.shown == servers.voice))
        let now = Date()
        window.bar.update(store.servers.compactMap { server -> HostServerBar.Item? in
            guard let origin = ServerAddress(server.origin)?.origin else { return nil }
            let open = pages[origin]
            return HostServerBar.Item(origin: origin, name: server.name, shown: servers.shown == origin, locked: server.needsSignIn(at: now),
                         inCall: open?.call.connected ?? false, sharing: open?.services.active ?? false)
        })
        if let shown = shownPage {
            window.show(shown.webView, problem: shown.problem, title: store.server(shown.origin.key)?.name ?? "Noise")
        } else {
            window.show(window.launcher, problem: nil, title: "Noise")
        }
        let busy = !pageIsIdle()
        keepAwake(busy)
        if busy != toldBusy {
            toldBusy = busy
            broadcast(activityEvent)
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
