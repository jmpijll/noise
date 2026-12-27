import CryptoKit
import WebKit
import XCTest
@testable import Noise

/// Disposable HTTPS on 127.0.0.1 only. The WebView and test downloader
/// accept exactly one ephemeral leaf here, without changing any trust store.
private final class FixtureTrust: NSObject, URLSessionDelegate {
    let port: Int
    let certificate: Data

    init(port: Int, certificate: Data) {
        self.port = port
        self.certificate = certificate
    }

    func authenticate(_ challenge: URLAuthenticationChallenge) -> (URLSession.AuthChallengeDisposition, URLCredential?) {
        let space = challenge.protectionSpace
        guard space.host == "127.0.0.1", space.port == port, let trust = space.serverTrust,
              let leaf = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first,
              SecCertificateCopyData(leaf) as Data == certificate else { return (.cancelAuthenticationChallenge, nil) }
        return (.useCredential, URLCredential(trust: trust))
    }

    func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge)
        async -> (URLSession.AuthChallengeDisposition, URLCredential?) { authenticate(challenge) }

    func download(_ origin: ServerOrigin, _ auth: OfflineSession) async throws -> OfflineShell {
        let http = URLSession(configuration: OfflineDownload.configuration(), delegate: self, delegateQueue: nil)
        defer { http.invalidateAndCancel() }
        return try await OfflineDownload(origin: origin, session: auth).fetch { request, _, line in
            let (bytes, response) = try await http.data(for: request)
            let data = line ? bytes.prefix(while: { $0 != 10 }) : bytes
            return .init(response: try XCTUnwrap(response as? HTTPURLResponse), data: Data(data))
        }
    }
}

@MainActor
private final class OfflineHost: NSObject, WKNavigationDelegate, WKScriptMessageHandler, MacBridgeDelegate {
    private let process = Process(), input = Pipe(), output = Pipe()
    private let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    private(set) var trust: FixtureTrust!
    private(set) var port = 0
    var origin: String { "https://127.0.0.1:\(port)" }
    var page: URL { URL(string: origin + "/client/")! }
    var messages = [String]()
    var failure: NSError?
    var completed: WKNavigation?
    var finished = false
    // didFinish can precede even the start of a large mapped module.
    var ready: Bool { finished && messages.contains("modules ready") }
    var build: String?
    var candidate = OfflineNavigation()

    func bridge(_ call: MacBridgeCall) async throws -> Any {
        guard call.method == .cacheOfflineClient else { throw OfflineError.invalid }
        build = try call.offlineBuild()
        return true
    }

    func start() throws {
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false)
        // Exercise large data-module URLs and a multi-megabyte import
        // map without executing any of the application's own scripts.
        var fixtures = OfflineFixture.assets
        for path in ["/client/sub.mjs", "/client/lazy.mjs", "/client/app.mjs", "/offline.mjs"] {
            fixtures[path]?.append(Data(repeating: 32, count: 1_100_000))
        }
        let shell = OfflineFixture.shell(fixtures)
        var routes = [String: [String]]()
        for (path, data) in shell.assets {
            routes[shell.manifest.address(path)] = [try XCTUnwrap(OfflineManifest.mime(path)), data.base64EncodedString(), shell.csp]
        }
        let worker = try Data("self.NOISE_SHELL = ".utf8) + JSONEncoder().encode(shell.manifest) + Data(";\n// test only".utf8)
        routes["/client/sw.js"] = ["text/javascript", worker.base64EncodedString(), ""]
        try JSONEncoder().encode(routes).write(to: dir.appendingPathComponent("routes.json"))
        process.executableURL = URL(fileURLWithPath: "/usr/bin/python3")
        process.arguments = ["-I", "-u", "-c", Self.server]
        process.standardInput = input
        process.standardOutput = output
        process.currentDirectoryURL = dir
        process.environment = ["HOME": dir.path, "RANDFILE": dir.appendingPathComponent(".rnd").path]
        try process.run()
        let started = try reply()
        port = try XCTUnwrap(Int(started))
        trust = try FixtureTrust(port: port, certificate: Data(contentsOf: dir.appendingPathComponent("leaf.der")))
    }

    private func reply() throws -> String {
        let handle = output.fileHandleForReading
        var item = pollfd(fd: handle.fileDescriptor, events: Int16(POLLIN), revents: 0)
        guard poll(&item, 1, 15000) == 1 else { throw URLError(.timedOut) }
        let bytes = handle.availableData
        guard !bytes.isEmpty else { throw URLError(.cannotConnectToHost) }
        return String(decoding: bytes, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    func online(_ enable: Bool) throws {
        try input.fileHandleForWriting.write(contentsOf: Data((enable ? "start\n" : "stop\n").utf8))
        XCTAssertEqual(try reply(), enable ? "up" : "down")
    }

    func close() {
        try? input.fileHandleForWriting.close()
        if process.isRunning { process.terminate(); process.waitUntilExit() }
        try? FileManager.default.removeItem(at: dir)
    }

    func webView(_ view: WKWebView, respondTo challenge: URLAuthenticationChallenge)
        async -> (URLSession.AuthChallengeDisposition, URLCredential?) {
        trust.authenticate(challenge)
    }

    func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        guard action.targetFrame?.isMainFrame == true, let site = ServerOrigin(url: page),
              ServerOrigin(url: action.request.url) == site else { return .cancel }
        candidate.begin(action.request, origin: site)
        return .allow
    }

    func webView(_ view: WKWebView, didReceiveServerRedirectForProvisionalNavigation navigation: WKNavigation!) {
        candidate.reject()
    }

    func webView(_ view: WKWebView, decidePolicyFor response: WKNavigationResponse) async -> WKNavigationResponsePolicy {
        if response.isForMainFrame { candidate.reject() }
        return .allow
    }

    func webView(_ view: WKWebView, didFinish navigation: WKNavigation!) {
        completed = navigation
        finished = true
    }

    func webView(_ view: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        failure = error as NSError
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        let site = message.frameInfo.securityOrigin
        XCTAssertTrue(message.frameInfo.isMainFrame)
        XCTAssertEqual(site.protocol, "https")
        XCTAssertEqual(site.host, "127.0.0.1")
        XCTAssertEqual(site.port, port)
        messages.append(message.body as? String ?? "")
    }

    private static let server = #"""
    import base64, http.server, json, os, ssl, subprocess, sys, threading
    os.umask(0o077)
    open('test.cnf','w').write('[req]\ndistinguished_name=dn\nx509_extensions=ext\n[dn]\n[ext]\nsubjectAltName=IP:127.0.0.1\n')
    subprocess.run(['/usr/bin/openssl','req','-x509','-newkey','rsa:2048','-sha256','-nodes','-days','1',
        '-config','test.cnf','-subj','/CN=127.0.0.1','-keyout','key','-out','cert'],check=True,timeout=10,stderr=subprocess.DEVNULL)
    open('leaf.der','wb').write(ssl.PEM_cert_to_DER_cert(open('cert').read()))
    ctx=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain('cert','key')
    routes=json.load(open('routes.json'))
    class Request(http.server.BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_POST(self):
            request=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            if (self.path!='/api/v1/request' or request.get('session')!='synthetic-only-token' or
                request.get('request')!={'area':'account','command':{'op':'whoami'}} or
                self.headers.get('X-Noise-Server-Pin')!='a'*64):
                return self.send_error(403)
            self.send_bytes('application/json',json.dumps({'ok':True,'result':{'server_pin':'a'*64}}).encode())
        def do_GET(self):
            if self.headers.get('X-Noise-Server-Pin') or self.headers.get('Cookie'): return self.send_error(403)
            if self.path=='/again': return self.send_bytes('text/plain',b'returned')
            if self.path not in routes: return self.send_error(404)
            mime,data,csp=routes[self.path]
            self.send_bytes(mime,base64.b64decode(data),csp if self.path=='/client/' else None)
        def send_bytes(self,mime,data,csp=None):
            self.send_response(200)
            self.send_header('Content-Type',mime)
            if csp: self.send_header('Content-Security-Policy',csp)
            self.send_header('Cache-Control','no-store')
            self.send_header('Content-Length',str(len(data)))
            self.end_headers()
            self.wfile.write(data)
    def start(port):
        server=http.server.ThreadingHTTPServer(('127.0.0.1',port),Request)
        server.socket=ctx.wrap_socket(server.socket,server_side=True)
        threading.Thread(target=server.serve_forever,args=(.01,),daemon=True).start()
        return server
    server=start(0)
    port=server.server_port
    print(port)
    for line in sys.stdin:
        if line.strip()=='stop':
            server.shutdown()
            server.server_close()
            print('down')
        else:
            server=start(port)
            print('up')
    """#
}

@MainActor
final class OfflineWebKitTests: XCTestCase {
    private func waitFor(_ test: () -> Bool) async throws {
        for _ in 0..<300 {
            if test() { return }
            try await Task.sleep(for: .milliseconds(30))
        }
        throw URLError(.timedOut)
    }

    func testColdStart() async throws {
        let host = OfflineHost()
        defer { host.close() }
        try host.start()
        let store = WKWebsiteDataStore.nonPersistent()
        let origin = try XCTUnwrap(ServerOrigin(url: host.page))
        let files = OfflineFixture.directory(self)
        // The shipping downloader must reject this same TLS endpoint.
        do {
            _ = try await OfflineDownload.network(origin, OfflineFixture.session)
            XCTFail("Accepted the synthetic leaf through normal trust")
        } catch {
            let error = error as NSError
            XCTAssertEqual(error.domain, NSURLErrorDomain)
            XCTAssertTrue((-1206 ... -1200).contains(error.code))
            print("TLS rejected by normal trust", error.code)
        }
        let trust = try XCTUnwrap(host.trust)
        func cache() -> OfflineClients {
            OfflineClients(files: files, credentials: { _, _ in OfflineFixture.session }, download: trust.download)
        }
        func makeView() -> WKWebView {
            let config = WKWebViewConfiguration()
            config.websiteDataStore = store
            config.preferences.inactiveSchedulingPolicy = .none
            config.userContentController.add(host, name: "probe")
            config.userContentController.addUserScript(WKUserScript(source: """
                window.injected = true;
                document.addEventListener('securitypolicyviolation',e=>window.webkit.messageHandlers.probe.postMessage(e.violatedDirective+' '+e.blockedURI));
                window.webkit.messageHandlers.probe.postMessage(location.origin);
                """, injectionTime: .atDocumentStart, forMainFrameOnly: true))
            let view = WKWebView(frame: .zero, configuration: config)
            view.navigationDelegate = host
            XCTAssertNil(view.window)
            return view
        }
        let open = """
            const db = await new Promise((resolve,reject) => {
              const r = indexedDB.open('synthetic',1);
              r.onupgradeneeded = () => r.result.createObjectStore('outbox');
              r.onsuccess = () => resolve(r.result);
              r.onerror = () => reject(r.error);
            });
            """
        do {
            let live = makeView()
            live.load(URLRequest(url: host.page))
            try await waitFor { host.ready || host.failure != nil }
            XCTAssertNil(host.failure)
            _ = try await live.callAsyncJavaScript(open + """
                const tx = db.transaction('outbox','readwrite');
                tx.objectStore('outbox').put('queued', 'one');
                await new Promise((resolve,reject)=>{tx.oncomplete=resolve;tx.onerror=reject;});
                db.close(); return true;
                """, arguments: [:], contentWorld: .page)
            XCTAssertEqual(host.messages.first, host.origin)
            await cache().prepare(origin)?.value
            print("ONLINE HTTPS, IndexedDB committed and encrypted shell staged")
        }
        try host.online(false)
        host.finished = false
        host.messages = []
        let view = makeView()
        let bridge = MacBridge(origin: origin, delegate: host)
        bridge.attach(to: view)
        defer { bridge.detach() }
        let request = URLRequest(url: host.page, cachePolicy: .reloadIgnoringLocalCacheData)
        view.load(request)
        try await waitFor { host.failure != nil || host.finished }
        print("PROVISIONAL", host.failure?.domain ?? "", host.failure?.code ?? 0)
        XCTAssertFalse(host.finished)
        let failure = try XCTUnwrap(host.failure)
        XCTAssertTrue(host.candidate.permits(failure, origin: origin))
        let document = await cache().document(origin)
        let saved = try XCTUnwrap(document)
        let response = try XCTUnwrap(saved.response(for: origin))
        let simulated = try XCTUnwrap(view.loadSimulatedRequest(request, response: response, responseData: saved.html))
        try await waitFor { host.ready }
        XCTAssertTrue(host.completed === simulated)
        print("Simulated document bytes", saved.html.count)
        let result = try await view.callAsyncJavaScript(open + """
            const row = await new Promise((resolve,reject) => {
              const r=db.transaction('outbox').objectStore('outbox').get('one');
              r.onsuccess=()=>resolve(r.result); r.onerror=()=>reject(r.error);
            });
            db.close();
            const accepted = await window.__noiseDesktop.cacheOfflineClient('0123456789abcdef');
            return [location.origin, isSecureContext, row, !!window.injected, !!window.blocked,
              window.result || '', getComputedStyle(document.body).color, !!window.classic,
              window.meta, accepted].join('|');
            """, arguments: [:], contentWorld: .page)
        print("SIMULATED", result ?? "nil", host.messages)
        XCTAssertEqual(result as? String, host.origin + "|true|queued|true|false|static-dynamic-offline|rgb(1, 2, 3)|true|"
                       + host.origin + "/client/v/0123456789abcdef/client/app.mjs|true")
        XCTAssertEqual(host.build, OfflineFixture.version)
        XCTAssertEqual(host.messages.first, host.origin)
        let media = try await view.callAsyncJavaScript("""
            const u = s => URL.createObjectURL(new Blob([s],{type:'text/javascript'}));
            const test = [];
            try { test.push(await window.probeVoice()); } catch(e) { test.push(String(e)) }
            try { const w = new Worker(u("postMessage('worker ok')"));
                  test.push(await new Promise(resolve=>{w.onmessage=e=>resolve(e.data);w.onerror=()=>resolve('worker failed');setTimeout(()=>resolve('timeout'),1200);}));
                  w.terminate(); } catch(e) {test.push(String(e))}
            return test;
            """, contentWorld: .page)
        print("SCRIPT", media ?? "nil")
        XCTAssertEqual(media as? [String], ["worklet and models ok", "worker ok"])
        try host.online(true)
        let fetched = try await view.callAsyncJavaScript("return await (await fetch('/again')).text()", arguments: [:], contentWorld: .page)
        XCTAssertEqual(fetched as? String, "returned")
        print("RECONNECTED", fetched ?? "nil")
        let worker = try await view.callAsyncJavaScript("""
            if(!navigator.serviceWorker) return "unavailable";
            try { const r = await navigator.serviceWorker.register('/client/sw.js');
                  await r.unregister(); return 'registered'; } catch (e) {return String(e)}
            """, contentWorld: .page)
        print("SERVICE", worker ?? "nil")
        host.finished = false
        host.failure = nil
        host.messages = []
        view.reload()
        try await waitFor { host.ready || host.failure != nil }
        XCTAssertNil(host.failure)
        let network = try await view.evaluateJavaScript("document.querySelector('script[type=importmap]') === null && !!window.classic")
        XCTAssertEqual(network as? Bool, true)
        XCTAssertNil(view.window)
    }
}

/// A real windowless HostPage with isolated website data, synthetic origin
/// and a private log. Never create a coordinator, launcher or Keychain.
@MainActor
private final class PageProbe: HostPageDelegate {
    var releases = [UUID]()
    var reads = 0
    var retries = 0

    func page(_ page: HostPage, handle call: MacBridgeCall) async throws -> Any {
        guard call.method == .servers else { throw MacBridgeError("Unexpected call") }
        retries += 1
        return []
    }

    func offlineDocument(_ page: HostPage) async -> OfflineDocument? {
        reads += 1
        let script = """
            window.addEventListener('noise-mac', ({detail}) => {
              if (detail.type === 'retryConnection') window.noiseMac.request('servers');
            });
            """
        let digest = Data(SHA256.hash(data: Data(script.utf8))).base64EncodedString()
        return OfflineDocument(html: Data("<script>\(script)</script>".utf8),
                               policy: "default-src 'none'; script-src 'sha256-\(digest)'")
    }

    func releaseTalk(from visit: UUID) { releases.append(visit) }
    func pageChanged(_ page: HostPage) {}
    func pageMayCapture(_ page: HostPage, requestedAt: TimeInterval) -> Bool { false }
    func pageHasUserAction(_ page: HostPage) -> Bool { false }
    func canRecover(_ page: HostPage) -> Bool { true }
    func offlineRefused(_ page: HostPage) {}
    func pageIsIdle() -> Bool { true }
    func pageIsInstalling() -> Bool { false }
    func beginInstallingUpdate() -> Bool { false }
    func endInstallingUpdate() {}
    func isSaved(_ origin: ServerOrigin) -> Bool { false }
    func open(_ address: ServerAddress) { XCTFail("Unexpected navigation") }
}

extension OfflineWebKitTests {
    func testSourceVisitReleasesTalkAndClearsPendingJoin() throws {
        let probe = PageProbe()
        let page = HostPage(origin: OfflineFixture.origin, registration: 1, delegate: probe,
                            dataStore: .nonPersistent(), log: DesktopLog(folder: OfflineFixture.directory(self).directory))
        XCTAssertNil(page.webView.window)
        func check(_ operation: () -> Void, line: UInt = #line) {
            let source = page.accountVisit
            probe.releases = []
            operation()
            XCTAssertEqual(probe.releases, [source], line: line)
            XCTAssertNotEqual(page.accountVisit, source, line: line)
        }
        page.didSignIn()
        page.call.busy = true
        XCTAssertTrue(page.isBusy)
        check { page.didSignOut() } // clearSession and sessionExpired
        XCTAssertFalse(page.isBusy)
        page.didSignIn()
        check { page.accountVisit = UUID() } // Mac lock
        page.call.busy = true
        check { page.webView(page.webView, didStartProvisionalNavigation: nil) }
        XCTAssertFalse(page.isBusy)
        page.call.connected = true
        check { page.watchdogStalled() }
        XCTAssertTrue(page.call.connected)
        page.call.busy = true
        check { page.webViewWebContentProcessDidTerminate(page.webView) }
        XCTAssertFalse(page.isBusy)
        check { page.close() }
    }

    func testQuietRetryThenWatchdogReloadsOfflineDocument() async throws {
        let host = OfflineHost()
        defer { host.close() }
        try host.start()
        try host.online(false)
        let origin = try XCTUnwrap(ServerOrigin(url: host.page))
        let probe = PageProbe()
        let page = HostPage(origin: origin, registration: 1, delegate: probe,
                            dataStore: .nonPersistent(), log: DesktopLog(folder: OfflineFixture.directory(self).directory))
        defer { page.close() }
        XCTAssertNil(page.webView.window)
        page.load()
        try await waitFor { page.showingOffline && page.document == 1 }
        page.call.busy = true
        try await waitFor { probe.retries == 1 }
        XCTAssertEqual(probe.reads, 1)
        XCTAssertEqual(page.document, 1)
        page.watchdogStalled()
        try await waitFor { page.showingOffline && page.document == 2 }
        XCTAssertEqual(probe.reads, 2)
        XCTAssertNil(page.problem)
        XCTAssertFalse(page.isBusy)
        XCTAssertNil(page.webView.window)
    }
}
