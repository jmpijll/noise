import WebKit

@MainActor
protocol MacBridgeDelegate: AnyObject {
    func bridge(_ call: MacBridgeCall) async throws -> Any
}

/// Accepts messages only from the main frame of one server's own origin, in
/// its own web view. Replies go to the document that asked.
@MainActor
final class MacBridge: NSObject, WKScriptMessageHandlerWithReply {
    private let origin: ServerOrigin
    private weak var webView: WKWebView?
    private weak var delegate: MacBridgeDelegate?

    init(origin: ServerOrigin, delegate: MacBridgeDelegate) {
        self.origin = origin
        self.delegate = delegate
    }

    /// The content controller keeps this object, which holds the page weakly.
    func attach(to webView: WKWebView) {
        self.webView = webView
        let content = webView.configuration.userContentController
        content.addScriptMessageHandler(self, contentWorld: .page, name: MacBridgeScript.handler)
        content.addUserScript(WKUserScript(source: MacBridgeScript.source(origin: origin), injectionTime: .atDocumentStart,
                                           forMainFrameOnly: true, in: .page))
    }

    func detach() {
        webView?.configuration.userContentController.removeAllScriptMessageHandlers()
        webView?.configuration.userContentController.removeAllUserScripts()
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) async -> (Any?, String?) {
        let sender = message.frameInfo.securityOrigin
        guard message.name == MacBridgeScript.handler, message.frameInfo.isMainFrame,
              let webView, message.webView === webView,
              ServerOrigin(scheme: sender.protocol, host: sender.host, port: sender.port) == origin,
              ServerOrigin(url: webView.url) == origin, let delegate else { return (nil, "Inactive server") }
        do {
            return (try await delegate.bridge(MacBridgeCall(body: message.body)), nil)
        } catch {
            return (nil, error.localizedDescription)
        }
    }
}
