import CryptoKit
import XCTest
@testable import Noise

enum OfflineFixture {
    static let version = "0123456789abcdef"
    static let origin = ServerAddress("https://a.example")!.origin
    static let other = ServerAddress("https://b.example:8080")!.origin
    static let policy = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' blob: https:; media-src blob:; connect-src 'self'; manifest-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    static let session = OfflineSession(token: "synthetic-only-token", pin: String(repeating: "a", count: 64),
                                        expires: 4_000_000_000_000, key: SymmetricKey(size: .bits256))
    static let assets: [String: Data] = [
        "/client/": """
            <!doctype html><html><head><meta name="noise-build" content="\(version)">
            <link rel="stylesheet" href="/client/v/\(version)/client/tokens.css">
            <script>window.blocked=true</script></head><body>
            <script src="/client/v/\(version)/client/shell.js" defer></script>
            <script type="module" src="/client/v/\(version)/client/app.mjs"></script>
            </body></html>
            """,
        "/client/tokens.css": "body {color:rgb(1,2,3)}",
        "/client/shell.js": "window.classic=true;",
        "/client/app.mjs": """
            import {say} from './sub.mjs';
            import {view} from '../offline.mjs';
            window.result = say + (await import('./lazy.mjs')).lazy + view;
            window.meta = import.meta.url;
            window.probeVoice = async () => (await import('./voice-ns.mjs')).probe();
            window.webkit.messageHandlers.probe.postMessage('modules ready');
            """,
        "/client/voice-ns.mjs": """
            async function fetchBuffer(url) { return (await fetch(url)).arrayBuffer(); }
            export async function probe(baseUrl = import.meta.url) {
              const ctx = new OfflineAudioContext(1,128,48000);
              await ctx.audioWorklet.addModule(new URL('./voice-ns-worklet.js', baseUrl).href);
              const model = await fetchBuffer(new URL('./fastenhancer-tiny.bin', baseUrl).href);
              if (model.byteLength !== 3) throw Error('missing weights');
              for (const kind of ['simd','scalar']) {
                const f = './fastenhancer-tiny-' + kind + '.wasm';
                await WebAssembly.compile(await fetchBuffer(new URL(f,baseUrl).href));
              }
              return 'worklet and models ok';
            }
            """,
        "/client/voice-ns-worklet.js": "registerProcessor('synth',class extends AudioWorkletProcessor {process(){return false}})",
        "/client/fastenhancer-tiny.bin": "123",
        "/client/fastenhancer-tiny-simd.wasm": "\0asm\u{01}\0\0\0",
        "/client/fastenhancer-tiny-scalar.wasm": "\0asm\u{01}\0\0\0",
        "/client/sub.mjs": "export const say = 'static';",
        "/client/lazy.mjs": "export const lazy = '-dynamic';",
        "/offline.mjs": "export const view = '-offline';"
    ].mapValues { Data($0.utf8) }

    static func shell(_ data: [String: Data] = assets, csp: String = policy) -> OfflineShell {
        let manifest = OfflineManifest(version: version, files: data.keys.sorted(), hashes: data.mapValues(OfflineManifest.digest))
        return OfflineShell(manifest: manifest, assets: data, csp: csp)
    }

    static func directory(_ test: XCTestCase) -> OfflineFiles {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        test.addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return OfflineFiles(directory: dir)
    }
}

final class OfflineTests: XCTestCase {
    private let a = OfflineFixture.origin, b = OfflineFixture.other
    private let auth = OfflineFixture.session, version = OfflineFixture.version

    func testManifestRejectsAliasesMissingHashesAndNonStaticPaths() throws {
        let allowed = ["/client/", "/offline.mjs", "/client/vendor/mediabunny.min.mjs", "/client/voice-ns-worklet.js",
                       "/client/fastenhancer-tiny.bin", "/client/fastenhancer-tiny-simd.wasm", "/client/icon.svg",
                       "/client/themes.js", "/client/a.css", "/client/Mono_1.woff2"]
        for path in allowed { XCTAssertNotNil(OfflineManifest.mime(path), path) }
        for path in ["/api/v1/request", "/client/sw.js", "/client/version.json", "/client//a.mjs",
                     "/client/../offline.mjs", "/client/%2e%2e/offline.mjs", "/client/foo\\bar.css",
                     "/client/a.css#q", "/client/a.css?q", "/client/a.css\n", "https://b.example/a.css",
                     "//b.example/client/a.mjs", "/client/foo.html", "/client/f.bin", "/client/a.wasm"] {
            XCTAssertNil(OfflineManifest.mime(path), path)
        }
        let good = OfflineFixture.shell().manifest
        func invalid(_ names: [String], _ hashes: [String: String], _ build: String = OfflineFixture.version) {
            XCTAssertThrowsError(try OfflineManifest(version: build, files: names, hashes: hashes).validate())
        }
        invalid(good.files + [good.files[0]], good.hashes)
        invalid(good.files, [:])
        invalid(good.files, good.hashes.merging(["/other": auth.pin]) { $1 })
        invalid(good.files.filter { $0 != "/client/" }, good.hashes.filter { $0.key != "/client/" })
        invalid(good.files, good.hashes.mapValues { $0.uppercased() })
        for bad in ["", version.uppercased(), version + "0", "0123456789abcdeg", "0123456789abcde\n"] {
            invalid(good.files, good.hashes, bad)
        }
        let line = try JSONEncoder().encode(good)
        for extra in ["", ";run()", ";\n", "; "] {
            XCTAssertThrowsError(try OfflineManifest.parse(Data("self.NOISE_SHELL = ".utf8) + line + Data(extra.utf8)))
        }
    }

    func testSizesCountsAndTime() async throws {
        let extra = (0..<190).map { "/client/m\($0).mjs" }
        let all = ["/client/", "/client/app.mjs"] + extra
        let hashes = Dictionary(uniqueKeysWithValues: all.map { ($0, auth.pin) })
        try OfflineManifest(version: version, files: all, hashes: hashes).validate()
        let many = all + ["/client/last.mjs"]
        XCTAssertThrowsError(try OfflineManifest(version: version, files: many,
            hashes: hashes.merging([many.last!: auth.pin]) { $1 }).validate())
        let full = Data(repeating: 97, count: 8 * 1024 * 1024)
        let page = "/client/", app = "/client/app.mjs", css = "/client/tokens.css"
        let maximum = [page: full, app: full, css: full]
        try OfflineFixture.shell(maximum).validate()
        XCTAssertThrowsError(try OfflineFixture.shell(maximum.merging(["/offline.mjs": Data([1])]) { $1 }).validate())
        XCTAssertThrowsError(try OfflineFixture.shell([page: full + Data([1]), app: Data([2])]).validate())
        var now = 5.0
        do {
            _ = try await OfflineDownload(origin: a, session: auth).fetch(now: { now }) { request, _, _ in
                now += 90
                return try self.good(request)
            }
            XCTFail("Accepted slow batch")
        } catch { XCTAssertEqual(error as? OfflineError, .invalid) }
    }

    func testIncompleteDamagedWrongBuildAndUnsafePolicy() throws {
        let good = OfflineFixture.shell()
        for bad in [Data(), Data("modified".utf8), nil] {
            var files = good.assets
            files["/client/sub.mjs"] = bad
            XCTAssertThrowsError(try OfflineShell(manifest: good.manifest, assets: files, csp: good.csp).document())
        }
        var files = good.assets
        files["/client/sub.mjs"] = nil
        XCTAssertThrowsError(try OfflineFixture.shell(files).document())
        files = good.assets
        files["/client/"] = Data(try good.text("/client/").replacingOccurrences(of: version, with: "abcdef0123456789").utf8)
        XCTAssertThrowsError(try OfflineFixture.shell(files).document())
        let page = try good.text("/client/")
        for bad in [page.replacingOccurrences(of: #"name="noise-build""#, with: #"name="other""#),
                    page.replacingOccurrences(of: "<head>", with: #"<head><meta name="noise-build" content="other">"#),
                    page.replacingOccurrences(of: version, with: "bad", range: page.range(of: version))] {
            var changed = good.assets
            changed["/client/"] = Data(bad.utf8)
            XCTAssertThrowsError(try OfflineFixture.shell(changed).document())
        }
        for policy in ["", good.csp + "; script-src data:", good.csp + "; SCRIPT-SRC-ATTR 'unsafe-inline'",
                       good.csp + "; script-src-elem 'unsafe-inline'",
                       good.csp.replacingOccurrences(of: "'wasm-unsafe-eval'", with: "'unsafe-inline'"),
                       good.csp.replacingOccurrences(of: "connect-src 'self'", with: "connect-src *")] {
            XCTAssertThrowsError(try OfflineFixture.shell(csp: policy).document())
        }
        let document = try good.document()
        XCTAssertTrue(document.policy.contains("connect-src 'self';"))
        XCTAssertTrue(document.policy.contains("frame-ancestors 'none'"))
        XCTAssertTrue(document.policy.contains("'sha256-"))
        let scripts = try XCTUnwrap(document.policy.components(separatedBy: ";").first { $0.contains("script-src") })
        XCTAssertFalse(scripts.contains("unsafe-inline"))
        XCTAssertFalse(scripts.contains("data:"))
        XCTAssertEqual(document.response(for: a)?.url, a.page)
    }

    /// Build the same asset URLs as the server. Keep this a static test:
    /// no application page, real accounts, JavaScript execution or network.
    func testRepositoryShell() throws {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        let folder = root.appendingPathComponent("src/web")
        let rust = try String(contentsOf: folder.appendingPathComponent("assets.rs"), encoding: .utf8)
        let list = try NSRegularExpression(pattern: #"\(\s*"(/[^"]+)",\s*"([^"]+)",\s*include_bytes!\("([^"]+)"\)"#)
        var files = [String: Data]()
        for match in list.matches(in: rust, range: NSRange(rust.startIndex..., in: rust)) {
            func field(_ index: Int) -> String { (rust as NSString).substring(with: match.range(at: index)) }
            let path = field(1)
            XCTAssertEqual(OfflineManifest.mime(path), field(2).components(separatedBy: ";").first, path)
            files[path] = try Data(contentsOf: folder.appendingPathComponent(field(3)))
        }
        XCTAssertGreaterThan(files.count, 65)
        var page = try OfflineFixture.shell(files).text("/client/")
        for path in files.keys where path != "/client/" {
            page = page.replacingOccurrences(of: "\"\(path)\"", with: "\"/client/v/\(version)\(path)\"")
        }
        page = page.replacingOccurrences(of: #"<meta name="noise-build" content="">"#,
                                         with: #"<meta name="noise-build" content="\#(version)">"#)
        files["/client/"] = Data(page.utf8)
        let inline = try XCTUnwrap(page.components(separatedBy: "<script>").dropFirst().first?.components(separatedBy: "</script>").first)
        let hash = Data(SHA256.hash(data: Data(inline.utf8))).base64EncodedString()
        let csp = try XCTUnwrap(rust.components(separatedBy: #"const CLIENT_CSP: &str = ""#).dropFirst().first?
            .components(separatedBy: "\"").first).replacingOccurrences(of: "{fallback}", with: "'sha256-\(hash)'")
        let document = try OfflineFixture.shell(files, csp: csp).document()
        let html = String(decoding: document.html, as: UTF8.self)
        XCTAssertTrue(document.policy.contains(hash))
        XCTAssertTrue(html.contains("data:font/woff2;base64,"))
        XCTAssertTrue(html.contains("data:image/svg+xml;base64,"))
        let map = try XCTUnwrap(html.components(separatedBy: #"<script type="importmap">"#).dropFirst().first?
            .components(separatedBy: "</script>").first)
        let imports = try XCTUnwrap(try JSONDecoder().decode([String: [String: String]].self, from: Data(map.utf8))["imports"])
        XCTAssertEqual(imports.count, files.keys.filter { $0.hasSuffix(".mjs") }.count)
        // A new literal import must resolve in the generated map, including
        // absolute or bare specifiers that the relative-path rewriter skips.
        let literal = try NSRegularExpression(pattern: #"\b(?:from\s*|import\s*(?:\(\s*)?)['"]([@a-zA-Z0-9_./:+?&=%#-]+)['"]"#)
        for (name, value) in imports {
            let code = String(decoding: try XCTUnwrap(Data(base64Encoded: String(value.dropFirst("data:text/javascript;base64,".count)))), as: UTF8.self)
            XCTAssertFalse(code.contains("import.meta.url"), name)
            for match in literal.matches(in: code, range: NSRange(code.startIndex..., in: code)) {
                let key = (code as NSString).substring(with: match.range(at: 1))
                XCTAssertNotNil(imports[key], "\(name) imports missing \(key)")
            }
            if name == "@noise/client/voice-ns.mjs" {
                XCTAssertTrue(code.contains("URL.createObjectURL(new Blob([__bytes("))
                for path in files.keys where path.hasSuffix(".wasm") || path.hasSuffix(".bin") {
                    XCTAssertTrue(code.contains("'/client/v/\(version)\(path)'"))
                }
            }
        }
        print("Static client", files.count, "assets,", imports.count, "modules,", document.html.count, "bytes")
    }

    func testProvisionalConnectionFailuresOnly() {
        var gate = OfflineNavigation()
        gate.begin(URLRequest(url: a.page), origin: a)
        let offline = URLError(.notConnectedToInternet) as NSError
        let eligible: Set<Int> = [-1001, -1003, -1004, -1005, -1006, -1009]
        for code in (-1300 ... -900) {
            XCTAssertEqual(gate.permits(NSError(domain: NSURLErrorDomain, code: code), origin: a), eligible.contains(code),
                           "URL error \(code)")
        }
        XCTAssertFalse(gate.permits(NSError(domain: "other", code: -1001), origin: a))
        for code in [-999, -1200, -1201, -1202, -1203, -1204, -1205, -1206] {
            let nested = NSError(domain: "kCFErrorDomainCFNetwork", code: code)
            let cause = NSError(domain: NSURLErrorDomain, code: -1004, userInfo: [NSUnderlyingErrorKey: nested])
            let error = NSError(domain: NSURLErrorDomain, code: -1005, userInfo: [NSUnderlyingErrorKey: cause])
            XCTAssertFalse(gate.permits(error, origin: a))
        }
        let tls = NSError(domain: NSOSStatusErrorDomain, code: -9807)
        for details in [[NSUnderlyingErrorKey: tls] as [String: Any], [NSURLErrorFailingURLPeerTrustErrorKey: "trust"],
                        [NSMultipleUnderlyingErrorsKey: [tls]]] {
            XCTAssertFalse(gate.permits(NSError(domain: NSURLErrorDomain, code: -1005, userInfo: details), origin: a))
        }
        for item in [NSURLErrorFailingURLErrorKey: b.page, NSURLErrorFailingURLStringErrorKey: b.page.absoluteString] as [String: Any] {
            XCTAssertFalse(gate.permits(NSError(domain: NSURLErrorDomain, code: -1004, userInfo: [item.key: item.value]), origin: a))
        }
        for status in [200, 301, 401, 403, 404, 409, 500, 502, 503, 504] {
            let http = HTTPURLResponse(url: a.page, statusCode: status, httpVersion: nil, headerFields: nil)!
            XCTAssertFalse(gate.permits(NSError(domain: NSURLErrorDomain, code: -1005, userInfo: ["response": http]), origin: a))
        }
        gate.reject() // redirect, cancellation, response or commit
        XCTAssertFalse(gate.permits(offline, origin: a))
        let invite = URL(string: a.page.absoluteString + "#" + auth.pin + "." + String(repeating: "b", count: 44))!
        for url in [invite, a.url, b.page, URL(string: a.key + "/client/?a")!, URL(string: a.key + "/client/#dms")!] {
            gate.begin(URLRequest(url: url), origin: a)
            XCTAssertFalse(gate.permits(offline, origin: a))
        }
        gate.begin(URLRequest(url: a.page), origin: a, opening: invite)
        XCTAssertFalse(gate.permits(offline, origin: a))
        gate.begin(URLRequest(url: a.page), origin: a, simulated: true)
        XCTAssertFalse(gate.permits(offline, origin: a))
        var request = URLRequest(url: a.page)
        request.httpMethod = "POST"
        gate.begin(request, origin: a)
        XCTAssertFalse(gate.permits(offline, origin: a))
    }

    func testBuildHintContract() throws {
        let script = MacBridgeScript.source(origin: a)
        XCTAssertTrue(MacBridgeScript.features.contains("offlineClient"))
        var action = HostUserAction()
        let call = try MacBridgeCall(body: ["method": "cacheOfflineClient", "payload": #"{"build":"0123456789abcdef"}"#])
        XCTAssertNoThrow(try call.authorize(from: a, shown: b, voice: nil, locked: false, userAction: &action, now: 1))
        XCTAssertThrowsError(try call.authorize(from: a, shown: a, voice: nil, locked: true, userAction: &action, now: 1))
        XCTAssertTrue(script.contains("cacheOfflineClient: build => request('cacheOfflineClient', { build })"))
        func hint(_ json: String) throws -> String {
            try MacBridgeCall(body: ["method": "cacheOfflineClient", "payload": json]).offlineBuild()
        }
        XCTAssertEqual(try hint(#"{"build":"0123456789abcdef"}"#), version)
        for raw in [#"{"build":"0123456789ABCDEF"}"#, #"{"build":"0123456789abcdef","url":"other"}"#,
                    "{}", #"{"build":true}"#, #"{"build":1e300}"#] { XCTAssertThrowsError(try hint(raw)) }
    }

    private func good(_ request: URLRequest) throws -> OfflineDownload.Reply {
        let url = try XCTUnwrap(request.url)
        let shell = OfflineFixture.shell()
        var headers = [String: String]()
        let data: Data
        switch url.path(percentEncoded: true) {
        case "/api/v1/request":
            headers["Content-Type"] = "application/json"
            data = Data(#"{"ok":true,"result":{"server_pin":"\#(auth.pin)","username":"discard-me"}}"#.utf8)
        case "/client/sw.js":
            headers["Content-Type"] = "text/javascript; charset=utf-8"
            data = try Data("self.NOISE_SHELL = ".utf8) + JSONEncoder().encode(shell.manifest) + Data(";".utf8)
        default:
            let path = try XCTUnwrap(shell.manifest.files.first { url.absoluteString == a.key + shell.manifest.address($0) })
            headers["Content-Type"] = OfflineManifest.mime(path)
            if path == "/client/" { headers["Content-Security-Policy"] = shell.csp }
            data = try XCTUnwrap(shell.assets[path])
        }
        let response = try XCTUnwrap(HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: headers))
        return .init(response: response, data: data)
    }

    func testDownloadIsIsolatedAndOnlyFirstRequestCarriesSession() async throws {
        let config = OfflineDownload.configuration()
        XCTAssertNil(config.httpCookieStorage)
        XCTAssertNil(config.urlCredentialStorage)
        XCTAssertNil(config.urlCache)
        XCTAssertFalse(config.httpShouldSetCookies)
        var requests = [URLRequest]()
        let shell = try await OfflineDownload(origin: a, session: auth).fetch { request, limit, line in
            requests.append(request)
            XCTAssertEqual(ServerOrigin(url: request.url), self.a)
            XCTAssertNil(request.value(forHTTPHeaderField: "Cookie"))
            XCTAssertFalse(request.httpShouldHandleCookies)
            XCTAssertEqual(request.cachePolicy, .reloadIgnoringLocalAndRemoteCacheData)
            if requests.count == 1 {
                XCTAssertEqual(request.httpMethod, "POST")
                XCTAssertEqual(request.url?.path, "/api/v1/request")
                XCTAssertEqual(request.value(forHTTPHeaderField: "X-Noise-Server-Pin"), self.auth.pin)
                let json = try JSONSerialization.jsonObject(with: XCTUnwrap(request.httpBody)) as? [String: Any]
                XCTAssertEqual(json?["session"] as? String, self.auth.token)
                XCTAssertEqual(((json?["request"] as? [String: Any])?["command"] as? [String: String])?["op"], "whoami")
            } else {
                XCTAssertEqual(request.httpMethod, "GET")
                XCTAssertNil(request.httpBody)
                XCTAssertNil(request.value(forHTTPHeaderField: "X-Noise-Server-Pin"))
                XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
                XCTAssertFalse(request.url!.absoluteString.contains(self.auth.token))
                XCTAssertEqual(line, requests.count == 2)
                XCTAssertLessThanOrEqual(limit, 8 * 1024 * 1024)
            }
            return try self.good(request)
        }
        XCTAssertEqual(requests.count, OfflineFixture.assets.count + 2)
        XCTAssertEqual(shell.assets, OfflineFixture.assets)
        let archived = try JSONEncoder().encode(shell)
        for field in [auth.token, "discard-me", "server_pin"] { XCTAssertNil(archived.range(of: Data(field.utf8))) }
    }

    func testWhoamiRefusalsWrongPinAndNonBooleanOK() throws {
        let bad = String(repeating: "c", count: 64)
        for reason in ["unauthenticated", "member_removed", "server_identity_changed", "forbidden"] {
            let json = Data(#"{"ok":false,"error":"\#(reason)"}"#.utf8)
            XCTAssertThrowsError(try OfflineDownload.checkAccount(json, pin: auth.pin)) {
                XCTAssertEqual($0 as? OfflineError, .refused)
            }
        }
        for ok in ["true", "false"] {
            let mismatch = Data(#"{"ok":\#(ok),"result":{"server_pin":"\#(bad)"}}"#.utf8)
            XCTAssertThrowsError(try OfflineDownload.checkAccount(mismatch, pin: auth.pin)) {
                XCTAssertEqual($0 as? OfflineError, .refused)
            }
        }
        for value in ["1", "false", "null", "1e300"] {
            let data = Data(#"{"ok":\#(value),"result":{"server_pin":"\#(auth.pin)"}}"#.utf8)
            XCTAssertThrowsError(try OfflineDownload.checkAccount(data, pin: auth.pin))
        }
    }

    func testStatusRedirectAndTypeChecksStopBeforeAnyOtherRequest() async throws {
        for status in [301, 307, 401, 403, 409, 500, 502, 503, 200] {
            var calls = 0
            do {
                _ = try await OfflineDownload(origin: a, session: auth).fetch { request, _, _ in
                    calls += 1
                    let response = HTTPURLResponse(url: self.a.url.appendingPathComponent("api/v1/request"),
                        statusCode: status, httpVersion: nil, headerFields: ["Content-Type": "text/plain"])!
                    return .init(response: response, data: try self.good(request).data)
                }
                XCTFail("Accepted \(status)")
            } catch {
                XCTAssertEqual(error as? OfflineError, [401, 403, 409].contains(status) ? .refused : .invalid)
                XCTAssertEqual(calls, 1)
            }
        }
        var calls = 0
        do {
            _ = try await OfflineDownload(origin: a, session: auth).fetch { request, _, _ in
                calls += 1
                let reply = try self.good(request)
                if calls > 1 { return reply }
                return .init(response: HTTPURLResponse(url: self.b.page, statusCode: 200, httpVersion: nil,
                                                       headerFields: ["Content-Type": "application/json"])!, data: reply.data)
            }
            XCTFail("Redirected")
        } catch { XCTAssertEqual(error as? OfflineError, .invalid) }
        XCTAssertEqual(calls, 1)
    }
}

/// Exercise URLSession's delegate and cancellation paths without a socket.
private final class OfflineStream: URLProtocol {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        guard let url = request.url else { return }
        let status = url.path == "/refused" ? 401 : 200
        let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        if url.path == "/hang" { return }
        for chunk in ["abc", "d", "\nself.evil();"] {
            client?.urlProtocol(self, didLoad: Data(chunk.utf8))
        }
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

final class OfflineReaderTests: XCTestCase {
    func testStreamingLimitsAndFirstLineCancellation() async throws {
        let config = OfflineDownload.configuration()
        config.protocolClasses = [OfflineStream.self]
        let reader = OfflineReader()
        let http = URLSession(configuration: config, delegate: reader, delegateQueue: nil)
        defer { http.invalidateAndCancel() }
        func read(_ path: String, _ limit: Int, line: Bool = false) async throws -> Data {
            let url = OfflineFixture.origin.url.appendingPathComponent(path)
            let request = URLRequest(url: url, timeoutInterval: path == "hang" ? 0.1 : 5)
            return try await reader.read(http, request, limit: limit, firstLine: line).data
        }
        let first = try await read("sw.js", 4, line: true)
        XCTAssertEqual(first, Data("abcd".utf8))
        let all = try await read("asset", 64)
        XCTAssertEqual(all, Data("abcd\nself.evil();".utf8))
        for (path, line) in [("sw.js", true), ("asset", false), ("refused", false)] {
            do {
                _ = try await read(path, 3, line: line)
                XCTFail("Accepted \(path)")
            } catch { XCTAssertEqual(error as? OfflineError, path == "refused" ? .refused : .invalid) }
        }
        do {
            _ = try await read("hang", 32)
            XCTFail("Kept waiting past the batch deadline")
        } catch { XCTAssertTrue([URLError.cancelled, .timedOut].contains((error as? URLError)?.code)) }
        let cancelled = Task { try await read("hang", 32) }
        cancelled.cancel()
        do {
            _ = try await cancelled.value
            XCTFail("Ignored task cancellation")
        } catch { XCTAssertEqual((error as? URLError)?.code, .cancelled) }
    }

    func testReaderNeverFollowsRedirects() async throws {
        let reader = OfflineReader()
        let origin = OfflineFixture.origin
        let http = URLSession(configuration: OfflineDownload.configuration())
        defer { http.invalidateAndCancel() }
        let task = http.dataTask(with: origin.page)
        for status in [301, 302, 303, 307, 308] {
            for target in [origin.page, OfflineFixture.other.page] {
                let response = HTTPURLResponse(url: origin.page, statusCode: status, httpVersion: nil,
                                               headerFields: ["Location": target.absoluteString])!
                let redirect = await withCheckedContinuation { continuation in
                    reader.urlSession(http, task: task, willPerformHTTPRedirection: response, newRequest: URLRequest(url: target)) {
                        continuation.resume(returning: $0)
                    }
                }
                XCTAssertNil(redirect)
            }
        }
    }
}
