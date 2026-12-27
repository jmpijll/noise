import Foundation

/// One sequential batch per server. The bearer goes into the pinned whoami
/// body only. Never copy a URL or a header from a response into a request.
struct OfflineDownload {
    struct Reply {
        let response: HTTPURLResponse
        let data: Data
    }
    typealias Read = (URLRequest, Int, Bool) async throws -> Reply

    let origin: ServerOrigin
    let session: OfflineSession

    static func network(_ origin: ServerOrigin, _ session: OfflineSession) async throws -> OfflineShell {
        let reader = OfflineReader()
        let http = URLSession(configuration: configuration(), delegate: reader, delegateQueue: nil)
        defer { http.invalidateAndCancel() }
        return try await OfflineDownload(origin: origin, session: session).fetch { request, limit, line in
            try await reader.read(http, request, limit: limit, firstLine: line)
        }
    }

    static func configuration() -> URLSessionConfiguration {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.httpShouldSetCookies = false
        config.urlCredentialStorage = nil
        config.requestCachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        config.timeoutIntervalForResource = 90
        config.waitsForConnectivity = false
        return config
    }

    func fetch(now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }, read: Read) async throws -> OfflineShell {
        guard origin.url.scheme == "https", session.valid() else { throw OfflineError.invalid }
        let deadline = now() + 90
        func get(_ path: String, _ mime: String, _ limit: Int, line: Bool = false, account: Bool = false) async throws -> Reply {
            try Task.checkCancellation()
            let remainingTime = deadline - now()
            guard let url = URL(string: origin.key + path), limit > 0, remainingTime > 0 else { throw OfflineError.invalid }
            var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalAndRemoteCacheData,
                                     timeoutInterval: remainingTime)
            request.httpShouldHandleCookies = false
            request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
            if account {
                request.httpMethod = "POST"
                request.setValue(session.pin, forHTTPHeaderField: "X-Noise-Server-Pin")
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.httpBody = try JSONSerialization.data(withJSONObject: [
                    "session": session.token, "request": ["area": "account", "command": ["op": "whoami"]] as [String: Any]
                ])
            }
            let reply = try await read(request, limit, line)
            try Task.checkCancellation()
            let response = reply.response
            guard response.url == url else { throw OfflineError.invalid }
            if [401, 403, 409].contains(response.statusCode) { throw OfflineError.refused }
            guard now() < deadline, reply.data.count <= limit else { throw OfflineError.invalid }
            if account || response.mimeType == "application/json" {
                try Self.checkAccount(reply.data, pin: session.pin)
            }
            guard response.statusCode == 200, response.mimeType?.lowercased() == mime else { throw OfflineError.invalid }
            return reply
        }

        _ = try await get("/api/v1/request", "application/json", 512 * 1024, account: true)
        let line = try await get("/client/sw.js", "text/javascript", OfflineManifest.maxLine, line: true)
        let manifest = try OfflineManifest.parse(line.data)
        var remaining = OfflineManifest.maxTotal, assets = [String: Data](), csp = ""
        for path in manifest.files {
            guard let mime = OfflineManifest.mime(path) else { throw OfflineError.invalid }
            let reply = try await get(manifest.address(path), mime, min(remaining, OfflineManifest.maxFile))
            try manifest.check(reply.data, path: path, remaining: remaining)
            if path == OfflineManifest.page {
                guard let policy = reply.response.value(forHTTPHeaderField: "Content-Security-Policy") else {
                    throw OfflineError.invalid
                }
                csp = policy
            }
            assets[path] = reply.data
            remaining -= reply.data.count
        }
        guard now() < deadline, session.valid() else { throw OfflineError.invalid }
        return OfflineShell(manifest: manifest, assets: assets, csp: csp)
    }

    static func checkAccount(_ data: Data, pin: String) throws {
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { throw OfflineError.invalid }
        if let reason = object["error"] as? String,
           ["unauthenticated", "member_removed", "server_identity_changed", "forbidden"].contains(reason) {
            throw OfflineError.refused
        }
        guard let who = object["result"] as? [String: Any], let seen = who["server_pin"] as? String
        else { throw OfflineError.invalid }
        guard seen.lowercased() == pin else { throw OfflineError.refused }
        guard let ok = object["ok"] as? NSNumber, CFGetTypeID(ok) == CFBooleanGetTypeID(), ok.boolValue
        else { throw OfflineError.invalid }
    }
}

/// The default delegate queue is serial. Start the next request only after
/// didComplete. Bound the decoded bytes even for gzip and chunked responses.
final class OfflineReader: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private var done: CheckedContinuation<OfflineDownload.Reply, Error>?
    private var limit = 0
    private var line = false
    private var completeLine = false
    private var failure: OfflineError?
    private var data = Data()

    func read(_ http: URLSession, _ request: URLRequest, limit: Int, firstLine: Bool) async throws -> OfflineDownload.Reply {
        let task = http.dataTask(with: request)
        // URLRequest's timeout is an inactivity limit. Bound a slow stream
        // by the time left in the entire batch, too.
        let cutoff = DispatchWorkItem { [weak task] in task?.cancel() }
        defer { cutoff.cancel() }
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                self.limit = limit
                line = firstLine
                completeLine = false
                failure = nil
                data = Data()
                done = continuation
                task.resume()
                DispatchQueue.global().asyncAfter(deadline: .now() + request.timeoutInterval, execute: cutoff)
                if Task.isCancelled { task.cancel() }
            }
        } onCancel: {
            // A cancellation before the continuation is installed is picked
            // up by the check just after resume.
            if task.state != .suspended { task.cancel() }
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        failure = .invalid
        completionHandler(nil)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        let trust = challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust
        if let status = ((challenge.failureResponse ?? task.response) as? HTTPURLResponse)?.statusCode,
           [401, 403, 409].contains(status) {
            failure = .refused
        }
        completionHandler(trust ? .performDefaultHandling : .cancelAuthenticationChallenge, nil)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
                    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        if let http = response as? HTTPURLResponse, [401, 403, 409].contains(http.statusCode) { failure = .refused }
        if !line && response.expectedContentLength > limit && failure == nil { failure = .invalid }
        completionHandler(failure == nil ? .allow : .cancel)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive chunk: Data) {
        guard failure == nil, !completeLine else { return }
        let end = line ? chunk.firstIndex(of: 10) : nil
        let part = chunk[..<(end ?? chunk.endIndex)]
        guard part.count <= limit - data.count else { failure = .invalid; dataTask.cancel(); return }
        data.append(part)
        if end != nil { completeLine = true; dataTask.cancel() }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        let continuation = done
        done = nil
        if let failure { continuation?.resume(throwing: failure) }
        else if let error, !completeLine { continuation?.resume(throwing: error) }
        else if let response = task.response as? HTTPURLResponse {
            continuation?.resume(returning: OfflineDownload.Reply(response: response, data: data))
        } else { continuation?.resume(throwing: OfflineError.invalid) }
    }
}
