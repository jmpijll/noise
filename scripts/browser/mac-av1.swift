// Standalone WKWebView with the same origin-bound JavaScript bridge as Noise.
// No capture permissions, media credentials, server session or external URLs.
import WebKit

@main @MainActor
final class Probe: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
    static func main() {
        _ = NSApplication.shared
        let url = URL(string: CommandLine.arguments[1])!
        let origin = ServerOrigin(url: url)!
        let probe = Probe()
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.inactiveSchedulingPolicy = .none
        config.mediaTypesRequiringUserActionForPlayback = []
        config.userContentController.add(probe, name: MacBridgeScript.handler)
        config.userContentController.addUserScript(WKUserScript(source: MacBridgeScript.source(origin: origin),
            injectionTime: .atDocumentStart, forMainFrameOnly: true))
        let view = WKWebView(frame: NSRect(x: 0, y: 0, width: 640, height: 360), configuration: config)
        view.navigationDelegate = probe
        view.load(URLRequest(url: url))
        withExtendedLifetime(view) { RunLoop.main.run() }
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        fatalError("The decoder probe must not make any bridge requests")
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        webView.callAsyncJavaScript("""
            const { run } = await import('/probe.mjs');
            return JSON.stringify(await run(loopback));
            """, arguments: ["loopback": CommandLine.arguments.contains("--rtc")], in: nil, in: .page) { result in
            do {
                let json = try result.get() as! String
                print(json)
                let details = try JSONSerialization.jsonObject(with: Data(json.utf8)) as! [String: Any]
                if CommandLine.arguments.contains("--rtc") {
                    for key in ["loopback", "hevcLoopback"] {
                        guard (details[key] as? [String: Any])?["ok"] as? Bool == true else { exit(1) }
                    }
                }
                if CommandLine.arguments.contains("--require-av1") && details["verified"] as? Bool != true {
                    exit(1)
                }
                exit(0)
            } catch {
                print("WKWebView AV1 probe failed", error)
                exit(1)
            }
        }
    }
}
