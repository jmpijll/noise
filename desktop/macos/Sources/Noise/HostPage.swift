import AppKit
import AVFoundation
import WebKit

@MainActor
protocol HostPageDelegate: AnyObject {
    func page(_ page: HostPage, handle call: MacBridgeCall) async throws -> Any
    /// The page's document, call, share or loading state changed.
    func pageChanged(_ page: HostPage)
    func releaseTalk(from visit: UUID)
    func pageMayCapture(_ page: HostPage, requestedAt: TimeInterval) -> Bool
    func pageHasUserAction(_ page: HostPage) -> Bool
    func canRecover(_ page: HostPage) -> Bool
    func offlineDocument(_ page: HostPage) async -> OfflineDocument?
    func offlineRefused(_ page: HostPage)
    func pageIsIdle() -> Bool
    func pageIsInstalling() -> Bool
    func beginInstallingUpdate() -> Bool
    func endInstallingUpdate()
    func isSaved(_ origin: ServerOrigin) -> Bool
    func open(_ address: ServerAddress)
}

enum PageDialog {
    case alert, confirm

    var buttons: [(title: String, key: String)] {
        switch self {
        case .alert: return [("Close", "\r")]
        case .confirm: return [("Cancel", "\r"), ("Continue", "")]
        }
    }

    func approved(_ response: NSApplication.ModalResponse) -> Bool {
        self == .confirm && response == .alertSecondButtonReturn
    }
}

/// One open server: its web view, bridge and share services.
@MainActor
final class HostPage: NSObject, MacBridgeDelegate, WKNavigationDelegate, WKUIDelegate, WKDownloadDelegate {
    let origin: ServerOrigin
    /// The stay in the server list this page was opened for.
    let registration: Int
    let webView: WKWebView
    var call = HostCallState.idle
    /// Nil until this document has reported.
    var unread: HostUnread?
    /// The page was told to leave its call and has a moment to do so.
    var isLeaving = false
    /// Counts documents, so late work for an old one is dropped.
    private(set) var document = 0
    /// Why the server's page is not showing.
    private(set) var problem: PageProblem?
    private(set) var services: MacServices!
    private weak var delegate: HostPageDelegate?
    private let log: DesktopLog
    private var bridge: MacBridge!
    private(set) var signedIn = false
    // A previous visit stays invalid even after switching back or unlocking.
    var accountVisit = UUID() {
        didSet { delegate?.releaseTalk(from: oldValue) }
    }
    var guestID: Int? { didSet { accountVisit = UUID() } }
    private var waiting: [[String: Any]] = []
    private var downloads = Set<WKDownload>()
    private var watchdog = PageWatchdog()
    private var heartbeat: Timer?
    private var loadingSince: TimeInterval?
    private var recovery = PageRecovery()
    private var deferredRetry: Int?
    private var opening: URL?
    private var navigation: WKNavigation?
    private var nextRequest: URLRequest?
    private var candidate = OfflineNavigation()
    private var simulated: WKNavigation?
    private var reading: Task<Void, Never>?

    var showingOffline: Bool { simulated != nil }
    var isBusy: Bool { call.isBusy || services.active }
    // A pending join in a lost document must not suppress network recovery.
    private var hasMedia: Bool { call.connected || services.active }

    var share: HostShareState? {
        guard services.active else { return nil }
        return HostShareState(title: HostText.line(services.title, 60), paused: services.paused, canResume: services.canResume,
                              audio: services.audio, muted: services.muted)
    }

    init(origin: ServerOrigin, registration: Int, delegate: HostPageDelegate,
         dataStore: WKWebsiteDataStore? = nil, log: DesktopLog = .shared) {
        self.log = log
        self.origin = origin
        self.registration = registration
        self.delegate = delegate
        let configuration = WKWebViewConfiguration()
        if let dataStore { configuration.websiteDataStore = dataStore }
        configuration.mediaTypesRequiringUserActionForPlayback = []
        configuration.preferences.isElementFullscreenEnabled = true
        configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
        // An open server stays online, and in its call, while hidden.
        configuration.preferences.inactiveSchedulingPolicy = .none
        webView = HostWebView(frame: NSRect(x: 0, y: 0, width: 1100, height: 720), configuration: configuration)
        super.init()
        services = MacServices(
            origin: origin.url,
            emit: { [weak self] event in self?.send(event) },
            isIdle: { [weak self] in self?.delegate?.pageIsIdle() ?? false },
            isInstalling: { [weak self] in self?.delegate?.pageIsInstalling() ?? false },
            beginInstall: { [weak self] in self?.delegate?.beginInstallingUpdate() ?? false },
            endInstall: { [weak self] in self?.delegate?.endInstallingUpdate() },
            changed: { [weak self] in
                guard let self else { return }
                self.delegate?.pageChanged(self)
            })
        bridge = MacBridge(origin: origin, delegate: self)
        bridge.attach(to: webView)
        webView.navigationDelegate = self
        webView.uiDelegate = self
        webView.allowsBackForwardNavigationGestures = false
        webView.allowsMagnification = false
        heartbeat = Timer.scheduledTimer(withTimeInterval: 10, repeats: true) { [weak self] timer in
            MainActor.assumeIsolated {
                guard let self else { timer.invalidate(); return }
                self.checkPage()
            }
        }
        #if DEBUG
        webView.isInspectable = true
        #endif
    }

    func load(_ url: URL? = nil) {
        guard !isBusy else { return }
        recovery.navigate(reset: true)
        opening = url ?? opening ?? origin.page
        problem = nil
        loadNetwork()
    }

    private func loadNetwork() {
        reading?.cancel()
        let request = URLRequest(url: opening ?? origin.page, cachePolicy: .reloadIgnoringLocalCacheData)
        nextRequest = request
        navigation = webView.load(request)
    }

    /// Follows a link to this server. A call or share is never ended for it.
    func follow(_ target: URL) {
        let ready = document > 0 && problem == nil && (isBusy || !webView.isLoading)
        switch HostLinkStep.decide(current: webView.url, target: target, ready: ready, busy: isBusy) {
        case .fragment(let fragment):
            let asked = document
            webView.callAsyncJavaScript(MacBridgeScript.follow, arguments: ["origin": origin.key, "fragment": fragment],
                                        in: nil, in: .page) { [weak self] result in
                guard case .failure = result, let self, asked == self.document, !self.isBusy else { return }
                self.load(target)
            }
        case .load: load(target)
        case .frontOnly: break
        }
    }

    func setPageZoom(_ factor: Double) {
        webView.pageZoom = CGFloat(HostZoom.clamped(factor))
    }

    /// Stops capture in WebKit itself, whatever the page does.
    func stopMicrophone() { webView.setMicrophoneCaptureState(.none, completionHandler: nil) }

    func close() {
        accountVisit = UUID()
        reading?.cancel()
        talkDelivery = .idle
        recovery.navigate()
        delegate = nil
        heartbeat?.invalidate()
        services.stop()
        stopMicrophone()
        bridge.detach()
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        // Ends the document and its call now, even if something still holds the view.
        webView.loadHTMLString("", baseURL: nil)
        webView.removeFromSuperview()
    }

    // MARK: Events

    func send(_ event: [String: Any]) {
        guard ServerOrigin(url: webView.url) == origin else { return }
        webView.callAsyncJavaScript(MacBridgeScript.dispatch, arguments: ["origin": origin.key, "detail": event],
                                    in: nil, in: .page, completionHandler: nil)
    }

    private var talkDelivery = TalkDelivery.idle

    @discardableResult
    func sendTalk(_ id: UUID, down: Bool) -> Bool {
        let release: UUID?
        if down {
            guard talkDelivery.press(id) else { return false }
            release = nil
        } else {
            guard let ticket = talkDelivery.release(id) else { return false }
            release = ticket
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
                guard let self, self.talkDelivery.beginStop(ticket) else { return }
                self.webView.setMicrophoneCaptureState(.none) { [weak self] in
                    self?.talkDelivery.stopped(ticket)
                }
            }
        }
        let detail: [String: Any] = ["type": "ptt", "pttId": id.uuidString.lowercased(), "pressed": down,
                                     "expiresAt": (Date().timeIntervalSince1970 + TalkHold.limit) * 1000]
        webView.callAsyncJavaScript(MacBridgeScript.talk, arguments: ["origin": origin.key, "detail": detail],
                                    in: nil, in: .page) { [weak self] result in
            if let release, case .success(let ack) = result, ack as? Bool == true {
                self?.talkDelivery.acknowledge(release)
            }
        }
        return true
    }

    func sendAction(_ action: String) { send(["type": "action", "action": action]) }

    /// Waits until the page has signed in and can open the conversation.
    func sendWhenSignedIn(_ event: [String: Any]) {
        if signedIn { send(event) } else { waiting = [event] }
    }

    func didSignIn() {
        signedIn = true
        waiting.forEach(send)
        waiting = []
    }

    func didSignOut() {
        signedIn = false
        call.busy = false
        guestID = nil
        unread = nil
    }

    func bridge(_ call: MacBridgeCall) async throws -> Any {
        guard let delegate else { throw MacBridgeError("Inactive server") }
        let asked = document
        let value = try await delegate.page(self, handle: call)
        guard asked == document else { throw MacBridgeError("Inactive server") }
        return value
    }

    /// The document went away, and its call and share with it.
    private func reset() {
        document += 1
        talkDelivery = .idle
        didSignOut()
        call = .idle
        services.stop()
        delegate?.pageChanged(self)
    }

    private func fail(_ problem: PageProblem) {
        self.problem = problem
        delegate?.pageChanged(self)
    }

    private func loadFailed(_ message: String, transient: Bool) {
        log.record(.unreachable)
        guard let failure = recovery.failure(message, host: origin.host, transient: transient, busy: hasMedia) else { return }
        fail(failure.problem)
        if let delay = failure.delay { retry(after: delay) }
    }

    private func retry(after seconds: Int) {
        let ticket = recovery.epoch
        DispatchQueue.main.asyncAfter(deadline: .now() + .seconds(seconds)) { [weak self] in
            self?.retryIfIdle(ticket)
        }
    }

    private func retryIfIdle(_ ticket: Int) {
        deferredRetry = nil
        guard ticket == recovery.epoch else { return }
        guard delegate?.canRecover(self) == true else { deferredRetry = ticket; return }
        switch recovery.take(ticket, busy: hasMedia) {
        case nil: return
        case .notify:
            // The page owns reauthentication, sync and the outbox. Never
            // navigate away from drafts or a live call on reconnect.
            send(["type": "retryConnection"])
            scheduleQuietRetry()
        case .reload:
            log.record(.retry)
            loadNetwork()
        }
    }

    private func scheduleQuietRetry() {
        if let delay = recovery.retry(transient: true, busy: hasMedia, action: .notify) { retry(after: delay) }
    }

    // MARK: Navigation

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        let target: HostNavigation.Target = action.targetFrame.map { $0.isMainFrame ? .main : .sub } ?? .new
        let policy = perform(decide(action.request.url, target, download: action.shouldPerformDownload))
        if target == .main {
            reading?.cancel()
            candidate.reject()
            nextRequest = policy == .allow ? action.request : nil
        }
        return policy
    }

    private func decide(_ url: URL?, _ target: HostNavigation.Target, download: Bool) -> HostNavigation {
        guard let delegate else { return .cancel }
        return HostNavigation.decide(url, origin: origin, target: target, download: download,
                                     userAction: delegate.pageHasUserAction(self), saved: delegate.isSaved)
    }

    private func perform(_ decision: HostNavigation) -> WKNavigationActionPolicy {
        switch decision {
        case .allow: return .allow
        case .download: return .download
        case .cancel: break
        case .browser(let url): NSWorkspace.shared.open(url)
        case .server(let address): delegate?.open(address)
        }
        return .cancel
    }

    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse) async -> WKNavigationResponsePolicy {
        let http = response.response as? HTTPURLResponse
        if response.isForMainFrame {
            candidate.reject()
            guard ServerOrigin(url: response.response.url) == origin else { return .cancel }
            if let status = http?.statusCode, status >= 400 {
                if [401, 403, 409].contains(status) { delegate?.offlineRefused(self) }
                loadFailed(status >= 500 ? "\(origin.host) isn’t answering right now." : "\(origin.host) doesn’t offer Noise in a browser.",
                           transient: PageRecovery.transient(status))
                return .cancel
            }
        }
        let attachment = http?.value(forHTTPHeaderField: "Content-Disposition")?.lowercased().hasPrefix("attachment") ?? false
        return attachment || !response.canShowMIMEType ? .download : .allow
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        accountVisit = UUID()
        if call.busy {
            call.busy = false
            delegate?.pageChanged(self)
        }
        reading?.cancel()
        candidate.begin(nextRequest, origin: origin, opening: opening, simulated: navigation === simulated)
        nextRequest = nil
        self.navigation = navigation
        if navigation !== simulated { simulated = nil }
        watchdog.reset()
        loadingSince = ProcessInfo.processInfo.systemUptime
        recovery.navigate()
    }

    func webView(_ webView: WKWebView, didReceiveServerRedirectForProvisionalNavigation navigation: WKNavigation!) {
        if navigation === self.navigation { candidate.reject() }
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        candidate.reject()
        opening = nil
        problem = nil
        reset()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        guard let navigation, navigation === self.navigation, !hasMedia,
              candidate.permits(error as NSError, origin: origin), delegate?.canRecover(self) == true
        else { failed(navigation, error); return }
        let epoch = recovery.epoch
        reading = Task { [weak self] in
            guard let self else { return }
            let saved = await delegate?.offlineDocument(self)
            guard !Task.isCancelled, self.navigation === navigation, recovery.epoch == epoch,
                  candidate.eligible, !hasMedia else { return }
            candidate.reject()
            guard let saved, let response = saved.response(for: origin), delegate?.canRecover(self) == true
            else { failed(navigation, error); return }
            let load = webView.loadSimulatedRequest(URLRequest(url: origin.page),
                                                    response: response, responseData: saved.html)
            simulated = load
            self.navigation = load
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        failed(navigation, error)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard navigation === self.navigation else { return }
        recovery.navigate(reset: true)
        if let simulated, navigation === simulated { scheduleQuietRetry() }
    }

    private func failed(_ navigation: WKNavigation?, _ error: Error) {
        guard navigation === self.navigation else { return }
        let error = error as NSError
        // Cancelled, or stopped by the policy above.
        if error.domain == NSURLErrorDomain && error.code == NSURLErrorCancelled { return }
        if error.domain == "WebKitErrorDomain" && error.code == 102 { return }
        loadFailed("Can’t reach \(origin.host). \(error.localizedDescription)", transient: PageRecovery.transient(error))
    }

    private func checkPage() {
        let now = ProcessInfo.processInfo.systemUptime
        let loading = webView.isLoading && now - (loadingSince ?? now) < 30
        if let deferredRetry { retryIfIdle(deferredRetry); return }
        let blocked = loading || (problem != nil && !webView.isLoading) || delegate?.canRecover(self) != true
            || webView.window?.attachedSheet != nil || NSApp.modalWindow != nil
        switch watchdog.tick(now: now, blocked: blocked) {
        case .wait: break
        case .probe(let id):
            webView.callAsyncJavaScript("return true", arguments: [:], in: nil, in: .defaultClient) { [weak self] result in
                if case .success = result { self?.watchdog.answered(id) }
            }
        case .stalled: watchdogStalled()
        }
    }

    func watchdogStalled() {
        accountVisit = UUID()
        log.record(.stalled)
        // JavaScript can stall while the WebRTC call still works.
        if !hasMedia { recoverPage() }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        reading?.cancel()
        simulated = nil
        log.record(.terminated)
        reset()
        // A failed navigation retains its own retry policy, including TLS refusals.
        if problem == nil || webView.isLoading { recoverPage() }
    }

    private func recoverPage() {
        recovery.navigate()
        guard let delay = watchdog.restart(now: ProcessInfo.processInfo.systemUptime, busy: hasMedia) else {
            log.record(.exhausted)
            fail(PageProblem(text: "Noise stopped responding."))
            return
        }
        log.record(.recovering)
        fail(PageProblem(text: "Reconnecting…"))
        retry(after: delay)
    }

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for action: WKNavigationAction,
                 windowFeatures: WKWindowFeatures) -> WKWebView? {
        _ = perform(decide(action.request.url, .new, download: false))
        return nil
    }

    // MARK: Microphone

    func webView(_ webView: WKWebView, decideMediaCapturePermissionsFor origin: WKSecurityOrigin, initiatedBy frame: WKFrameInfo,
                 type: WKMediaCaptureType) async -> WKPermissionDecision {
        let requestedAt = ProcessInfo.processInfo.systemUptime
        guard type == .microphone, frame.isMainFrame,
              ServerOrigin(scheme: origin.protocol, host: origin.host, port: origin.port) == self.origin,
              delegate?.pageMayCapture(self, requestedAt: requestedAt) == true else { return .deny }
        let asked = document
        guard await AVCaptureDevice.requestAccess(for: .audio) else { return .deny }
        // The macOS prompt can outlast the page or a server switch.
        return asked == document && delegate?.pageMayCapture(self, requestedAt: requestedAt) == true ? .grant : .deny
    }

    // MARK: Dialogs and files

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo) async {
        _ = await ask(message, dialog: .alert, frame: frame)
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo) async -> Bool {
        await ask(message, dialog: .confirm, frame: frame)
    }

    private func ask(_ message: String, dialog: PageDialog, frame: WKFrameInfo) async -> Bool {
        guard frame.isMainFrame, let window = webView.window, window.isVisible, !webView.isHidden else { return false }
        let alert = NSAlert()
        alert.messageText = origin.host
        alert.informativeText = String(message.prefix(1000))
        for button in dialog.buttons {
            alert.addButton(withTitle: button.title).keyEquivalent = button.key
        }
        return dialog.approved(await alert.beginSheetModal(for: window))
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters, initiatedByFrame frame: WKFrameInfo) async -> [URL]? {
        guard frame.isMainFrame, let window = webView.window, window.isVisible, !webView.isHidden else { return nil }
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.canChooseDirectories = parameters.allowsDirectories
        panel.canChooseFiles = true
        return await panel.beginSheetModal(for: window) == .OK ? panel.urls : nil
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) { keep(download) }
    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) { keep(download) }

    private func keep(_ download: WKDownload) {
        download.delegate = self
        downloads.insert(download)
    }

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse, suggestedFilename: String) async -> URL? {
        guard let window = webView.window, window.isVisible, !webView.isHidden else { return nil }
        let panel = NSSavePanel()
        panel.nameFieldStringValue = suggestedFilename
        guard await panel.beginSheetModal(for: window) == .OK, let url = panel.url else { return nil }
        // The panel already asked before replacing. WebKit will not overwrite.
        try? FileManager.default.removeItem(at: url)
        return url
    }

    func downloadDidFinish(_ download: WKDownload) { downloads.remove(download) }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        downloads.remove(download)
        let error = error as NSError
        guard error.code != NSURLErrorCancelled, let window = webView.window, window.isVisible else { return }
        NSAlert(error: error).beginSheetModal(for: window, completionHandler: nil)
    }
}

/// Web view subclass that keeps the system text menu (spelling, Writing Tools, Paste)
/// in editable fields while hiding WebKit's menu elsewhere (W199). The page has its
/// own menu with Copy for selected text.
@MainActor
final class HostWebView: WKWebView {
    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        super.willOpenMenu(menu, with: event)
        HostContextMenu.filter(menu)
    }
}

@MainActor
enum HostContextMenu {
    private static let blockedIdentifiers: Set<String> = [
        "WKMenuItemIdentifierReload",
        "WKMenuItemIdentifierGoBack",
        "WKMenuItemIdentifierGoForward",
        "WKMenuItemIdentifierStop",
        "WKMenuItemIdentifierOpenFrameInNewWindow",
        "WKMenuItemIdentifierOpenLink",
        "WKMenuItemIdentifierOpenLinkInNewWindow",
        "WKMenuItemIdentifierDownloadLinkedFile",
        "WKMenuItemIdentifierOpenImageInNewWindow",
        "WKMenuItemIdentifierDownloadImage",
        "WKMenuItemIdentifierInspectElement",
    ]

    static func filter(_ menu: NSMenu) {
        guard isTextFieldMenu(menu) else {
            menu.removeAllItems()
            return
        }
        for item in menu.items {
            if let id = item.identifier?.rawValue, blockedIdentifiers.contains(id) {
                menu.removeItem(item)
            }
        }
        trimSeparators(menu)
    }

    /// WebKit always puts Paste in the menu of an editable field, and nowhere
    /// else. Selected plain text also gets Copy and Writing Tools.
    static func isTextFieldMenu(_ menu: NSMenu) -> Bool {
        menu.items.contains { $0.identifier?.rawValue == "WKMenuItemIdentifierPaste" || $0.action == #selector(NSText.paste(_:)) }
    }

    private static func trimSeparators(_ menu: NSMenu) {
        var previousWasSeparator = true
        for item in menu.items {
            if item.isSeparatorItem {
                if previousWasSeparator {
                    menu.removeItem(item)
                } else {
                    previousWasSeparator = true
                }
            } else {
                previousWasSeparator = false
            }
        }
        while let last = menu.items.last, last.isSeparatorItem {
            menu.removeItem(last)
        }
    }
}
