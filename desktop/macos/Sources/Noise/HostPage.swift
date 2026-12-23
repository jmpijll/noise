import AVFoundation
import WebKit

@MainActor
protocol HostPageDelegate: AnyObject {
    func page(_ page: HostPage, handle call: MacBridgeCall) async throws -> Any
    /// The page's document, call, share or loading state changed.
    func pageChanged(_ page: HostPage)
    func pageMayCapture(_ page: HostPage, requestedAt: TimeInterval) -> Bool
    func pageHasUserAction(_ page: HostPage) -> Bool
    func pageIsIdle() -> Bool
    func pageIsInstalling() -> Bool
    func beginInstallingUpdate() -> Bool
    func endInstallingUpdate()
    func isSaved(_ origin: ServerOrigin) -> Bool
    func open(_ address: ServerAddress)
}

/// One open server: its web view, bridge and share services.
@MainActor
final class HostPage: NSObject, MacBridgeDelegate, WKNavigationDelegate, WKUIDelegate, WKDownloadDelegate {
    let origin: ServerOrigin
    let webView: WKWebView
    var call = HostCallState.idle
    /// Counts documents, so late work for an old one is dropped.
    private(set) var document = 0
    /// Why the server's page is not showing.
    private(set) var problem: String?
    private(set) var services: MacServices!
    private weak var delegate: HostPageDelegate?
    private var bridge: MacBridge!
    private var signedIn = false
    private var waiting: [[String: Any]] = []
    private var downloads = Set<WKDownload>()
    private var lastCrash: Date?

    var isBusy: Bool { call.connected || services.active }

    var share: HostShareState? {
        guard services.active else { return nil }
        return HostShareState(title: HostText.line(services.title, 60), paused: services.paused, canResume: services.canResume,
                              audio: services.audio, muted: services.muted)
    }

    init(origin: ServerOrigin, delegate: HostPageDelegate) {
        self.origin = origin
        self.delegate = delegate
        let configuration = WKWebViewConfiguration()
        configuration.mediaTypesRequiringUserActionForPlayback = []
        configuration.preferences.isElementFullscreenEnabled = true
        configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
        // An open server stays online, and in its call, while hidden.
        configuration.preferences.inactiveSchedulingPolicy = .none
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 1100, height: 720), configuration: configuration)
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
        #if DEBUG
        webView.isInspectable = true
        #endif
    }

    func load(_ url: URL? = nil) {
        problem = nil
        webView.load(URLRequest(url: url ?? origin.page))
    }

    func close() {
        services.stop()
        bridge.detach()
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        webView.stopLoading()
        webView.removeFromSuperview()
    }

    // MARK: Events

    func send(_ event: [String: Any]) {
        guard ServerOrigin(url: webView.url) == origin else { return }
        webView.callAsyncJavaScript(MacBridgeScript.dispatch, arguments: ["origin": origin.key, "detail": event],
                                    in: nil, in: .page, completionHandler: nil)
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

    func didSignOut() { signedIn = false }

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
        signedIn = false
        call = .idle
        services.stop()
        delegate?.pageChanged(self)
    }

    private func fail(_ text: String) {
        problem = text
        delegate?.pageChanged(self)
    }

    // MARK: Navigation

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        let target: HostNavigation.Target = action.targetFrame.map { $0.isMainFrame ? .main : .sub } ?? .new
        return perform(decide(action.request.url, target, download: action.shouldPerformDownload))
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
            guard ServerOrigin(url: response.response.url) == origin else { return .cancel }
            if let status = http?.statusCode, status >= 400 {
                fail(status >= 500 ? "\(origin.host) isn’t answering right now." : "\(origin.host) doesn’t offer Noise in a browser.")
                return .cancel
            }
        }
        let attachment = http?.value(forHTTPHeaderField: "Content-Disposition")?.lowercased().hasPrefix("attachment") ?? false
        return attachment || !response.canShowMIMEType ? .download : .allow
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        problem = nil
        reset()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        let error = error as NSError
        // Cancelled, or stopped by the policy above.
        if error.domain == NSURLErrorDomain && error.code == NSURLErrorCancelled { return }
        if error.domain == "WebKitErrorDomain" && error.code == 102 { return }
        fail("Can’t reach \(origin.host). \(error.localizedDescription)")
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        reset()
        let now = Date()
        defer { lastCrash = now }
        if let lastCrash, now.timeIntervalSince(lastCrash) < 30 {
            fail("\(origin.host) stopped unexpectedly.")
        } else {
            load()
        }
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
        _ = await ask(message, buttons: ["OK"], frame: frame)
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo) async -> Bool {
        await ask(message, buttons: ["OK", "Cancel"], frame: frame)
    }

    private func ask(_ message: String, buttons: [String], frame: WKFrameInfo) async -> Bool {
        guard frame.isMainFrame, let window = webView.window, window.isVisible, !webView.isHidden else { return false }
        let alert = NSAlert()
        alert.messageText = origin.host
        alert.informativeText = String(message.prefix(1000))
        buttons.forEach { alert.addButton(withTitle: $0) }
        return await alert.beginSheetModal(for: window) == .alertFirstButtonReturn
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
