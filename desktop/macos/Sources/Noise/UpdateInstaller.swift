import AppKit
import CryptoKit
import Darwin
import Foundation

internal typealias UpdateMetadataResponse = (statusCode: Int, data: Data)
internal typealias UpdateDownloadResult = (bytesWritten: Int64, sha256Hex: String)

/// Metadata and file download transport abstraction for testability.
internal protocol UpdateTransport: Sendable {
    func fetchJSON(from url: URL, userAgent: String, maxBytes: Int) async throws -> UpdateMetadataResponse
    func downloadFile(
        from url: URL,
        to destinationURL: URL,
        userAgent: String,
        expectedSize: Int64
    ) async throws -> UpdateDownloadResult
}

/// Native macOS review confirmation abstraction (W178/W179).
@MainActor
internal protocol UpdatePrompter {
    func confirmUpdate(from currentVersion: String, to targetVersion: String) async -> Bool
}

/// Archive extraction abstraction (production uses `/usr/bin/ditto -x -k`).
internal protocol UpdateExtractor: Sendable {
    func extractZip(at zipURL: URL, to destinationDirectory: URL) async throws
}

/// App relaunch and termination abstraction.
@MainActor
internal protocol UpdateAppLauncher {
    func relaunchApp(at appURL: URL) async throws
    func terminateCurrentApp()
}

/// Running environment abstraction for reading the current bundle URL and version.
internal protocol UpdateEnvironment: Sendable {
    var bundleURL: URL { get }
    var shortVersionString: String? { get }
}

internal struct SystemUpdateEnvironment: UpdateEnvironment {
    internal var bundleURL: URL {
        Bundle.main.bundleURL
    }

    internal var shortVersionString: String? {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
    }
}

/// Ephemeral URLSession transport enforcing strict GitHub host allowlists,
/// redirect limits, bounded response caps, and streaming SHA-256 verification.
internal final class URLSessionUpdateTransport: UpdateTransport {
    internal func fetchJSON(
        from url: URL,
        userAgent: String,
        maxBytes: Int
    ) async throws -> UpdateMetadataResponse {
        guard UpdatePolicy.isAllowedMetadataURL(url) else {
            throw MacUpdateError.disallowedRedirect(url.host ?? "unknown")
        }

        let config = makeEphemeralConfiguration(timeout: UpdatePolicy.metadataTimeout)
        let delegate = BoundedMetadataDelegate(maxBytes: maxBytes)
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }

        var request = URLRequest(url: url)
        request.httpMethod = "GET"
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("2022-11-28", forHTTPHeaderField: "X-GitHub-Api-Version")
        request.setValue(userAgent, forHTTPHeaderField: "User-Agent")

        let task = session.dataTask(with: request)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<UpdateMetadataResponse, Error>) in
                delegate.attach(continuation: continuation)
                task.resume()
            }
        } onCancel: {
            task.cancel()
        }
    }

    internal func downloadFile(
        from url: URL,
        to destinationURL: URL,
        userAgent: String,
        expectedSize: Int64
    ) async throws -> UpdateDownloadResult {
        guard UpdatePolicy.isAllowedDownloadURL(url) else {
            throw MacUpdateError.disallowedRedirect(url.host ?? "unknown")
        }
        guard expectedSize >= 1 && expectedSize <= UpdatePolicy.maxDownloadBytes else {
            throw MacUpdateError.invalidReleaseMetadata("invalid download size")
        }

        let config = makeEphemeralConfiguration(timeout: UpdatePolicy.downloadTimeout)
        let delegate = BoundedDownloadDelegate(
            destinationURL: destinationURL,
            maxBytes: expectedSize
        )
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }

        var request = URLRequest(url: url)
        request.httpMethod = "GET"
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.setValue("application/octet-stream", forHTTPHeaderField: "Accept")
        request.setValue(userAgent, forHTTPHeaderField: "User-Agent")

        let task = session.downloadTask(with: request)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<UpdateDownloadResult, Error>) in
                delegate.attach(continuation: continuation)
                task.resume()
            }
        } onCancel: {
            task.cancel()
        }
    }

    private func makeEphemeralConfiguration(timeout: TimeInterval) -> URLSessionConfiguration {
        let config = URLSessionConfiguration.ephemeral
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.httpShouldSetCookies = false
        config.urlCredentialStorage = nil
        config.timeoutIntervalForRequest = timeout
        config.timeoutIntervalForResource = timeout
        return config
    }

    private final class BoundedMetadataDelegate: NSObject, URLSessionDataDelegate, @unchecked Sendable {
        private let maxBytes: Int
        private let lock = NSLock()
        private var continuation: CheckedContinuation<UpdateMetadataResponse, Error>?
        private var finishedResult: Result<UpdateMetadataResponse, Error>?
        private var redirectCount = 0
        private var statusCode: Int?
        private var buffer = Data()
        private var terminalError: Error?

        init(maxBytes: Int) {
            self.maxBytes = maxBytes
        }

        func attach(continuation: CheckedContinuation<UpdateMetadataResponse, Error>) {
            lock.lock()
            if let result = finishedResult {
                finishedResult = nil
                lock.unlock()
                continuation.resume(with: result)
                return
            }
            self.continuation = continuation
            lock.unlock()
        }

        private func finish(with result: Result<UpdateMetadataResponse, Error>) {
            lock.lock()
            if let cont = continuation {
                continuation = nil
                lock.unlock()
                cont.resume(with: result)
            } else if finishedResult == nil {
                finishedResult = result
                lock.unlock()
            } else {
                lock.unlock()
            }
        }

        private func recordError(_ error: Error) {
            lock.lock()
            if terminalError == nil {
                terminalError = error
            }
            lock.unlock()
        }

        func urlSession(
            _ session: URLSession,
            task: URLSessionTask,
            willPerformHTTPRedirection response: HTTPURLResponse,
            newRequest request: URLRequest,
            completionHandler: @escaping (URLRequest?) -> Void
        ) {
            lock.lock()
            redirectCount += 1
            let count = redirectCount
            lock.unlock()

            guard count <= UpdatePolicy.maxRedirects else {
                recordError(MacUpdateError.networkFailure("too many metadata redirects"))
                task.cancel()
                completionHandler(nil)
                return
            }
            if let nextURL = request.url, UpdatePolicy.isAllowedMetadataURL(nextURL) {
                completionHandler(request)
                return
            }
            recordError(MacUpdateError.disallowedRedirect(request.url?.host ?? "unknown"))
            task.cancel()
            completionHandler(nil)
        }

        func urlSession(
            _ session: URLSession,
            dataTask: URLSessionDataTask,
            didReceive response: URLResponse,
            completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
        ) {
            guard let http = response as? HTTPURLResponse else {
                recordError(MacUpdateError.networkFailure("non-HTTP response"))
                completionHandler(.cancel)
                return
            }
            if response.expectedContentLength > Int64(maxBytes) {
                recordError(MacUpdateError.networkFailure("metadata response exceeded size cap"))
                completionHandler(.cancel)
                return
            }
            lock.lock()
            statusCode = http.statusCode
            lock.unlock()
            completionHandler(.allow)
        }

        func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
            lock.lock()
            let exceeded = buffer.count + data.count > maxBytes
            if !exceeded {
                buffer.append(data)
            }
            lock.unlock()

            if exceeded {
                recordError(MacUpdateError.networkFailure("metadata response exceeded size cap"))
                dataTask.cancel()
            }
        }

        func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
            lock.lock()
            let recorded = terminalError
            let code = statusCode
            let data = buffer
            lock.unlock()

            if let recorded {
                finish(with: .failure(recorded))
            } else if let error {
                finish(with: .failure(MacUpdateError.networkFailure(error.localizedDescription)))
            } else if let code {
                finish(with: .success((statusCode: code, data: data)))
            } else {
                finish(with: .failure(MacUpdateError.networkFailure("missing HTTP response")))
            }
        }
    }

    private final class BoundedDownloadDelegate: NSObject, URLSessionDownloadDelegate, @unchecked Sendable {
        private let destinationURL: URL
        private let maxBytes: Int64
        private let lock = NSLock()

        private var continuation: CheckedContinuation<UpdateDownloadResult, Error>?
        private var finishedResult: Result<UpdateDownloadResult, Error>?
        private var redirectCount = 0
        private var terminalError: Error?
        private var completedDownload: UpdateDownloadResult?

        init(destinationURL: URL, maxBytes: Int64) {
            self.destinationURL = destinationURL
            self.maxBytes = maxBytes
        }

        func attach(continuation: CheckedContinuation<UpdateDownloadResult, Error>) {
            lock.lock()
            if let result = finishedResult {
                finishedResult = nil
                lock.unlock()
                continuation.resume(with: result)
                return
            }
            self.continuation = continuation
            lock.unlock()
        }

        private func finish(with result: Result<UpdateDownloadResult, Error>) {
            lock.lock()
            if let cont = continuation {
                continuation = nil
                lock.unlock()
                cont.resume(with: result)
            } else if finishedResult == nil {
                finishedResult = result
                lock.unlock()
            } else {
                lock.unlock()
            }
        }

        private func recordError(_ error: Error) {
            lock.lock()
            if terminalError == nil {
                terminalError = error
            }
            lock.unlock()
        }

        func urlSession(
            _ session: URLSession,
            task: URLSessionTask,
            willPerformHTTPRedirection response: HTTPURLResponse,
            newRequest request: URLRequest,
            completionHandler: @escaping (URLRequest?) -> Void
        ) {
            lock.lock()
            redirectCount += 1
            let count = redirectCount
            lock.unlock()

            guard count <= UpdatePolicy.maxRedirects else {
                recordError(MacUpdateError.downloadFailed("too many redirects"))
                task.cancel()
                completionHandler(nil)
                return
            }
            guard let nextURL = request.url, UpdatePolicy.isAllowedDownloadURL(nextURL) else {
                recordError(MacUpdateError.disallowedRedirect(request.url?.host ?? "unknown"))
                task.cancel()
                completionHandler(nil)
                return
            }
            completionHandler(request)
        }

        func urlSession(
            _ session: URLSession,
            downloadTask: URLSessionDownloadTask,
            didWriteData bytesWritten: Int64,
            totalBytesWritten: Int64,
            totalBytesExpectedToWrite: Int64
        ) {
            if totalBytesWritten > maxBytes
                || (totalBytesExpectedToWrite > 0 && totalBytesExpectedToWrite > maxBytes)
            {
                let actual = max(totalBytesWritten, totalBytesExpectedToWrite)
                recordError(MacUpdateError.sizeMismatch(expected: maxBytes, actual: actual))
                downloadTask.cancel()
            }
        }

        func urlSession(
            _ session: URLSession,
            downloadTask: URLSessionDownloadTask,
            didFinishDownloadingTo location: URL
        ) {
            guard let http = downloadTask.response as? HTTPURLResponse else {
                recordError(MacUpdateError.downloadFailed("non-HTTP download response"))
                return
            }
            guard http.statusCode == 200 else {
                recordError(MacUpdateError.downloadFailed("GitHub returned HTTP \(http.statusCode)"))
                return
            }

            do {
                let result = try copyAndHash(from: location, to: destinationURL, maxBytes: maxBytes)
                lock.lock()
                completedDownload = result
                lock.unlock()
            } catch {
                recordError(error)
            }
        }

        func urlSession(
            _ session: URLSession,
            task: URLSessionTask,
            didCompleteWithError error: Error?
        ) {
            lock.lock()
            let recorded = terminalError
            let completed = completedDownload
            lock.unlock()

            if let recorded {
                finish(with: .failure(recorded))
            } else if let error {
                finish(with: .failure(MacUpdateError.downloadFailed(error.localizedDescription)))
            } else if let completed {
                finish(with: .success(completed))
            } else {
                finish(with: .failure(MacUpdateError.downloadFailed("download finished without payload")))
            }
        }

        private func copyAndHash(
            from sourceURL: URL,
            to destinationURL: URL,
            maxBytes: Int64
        ) throws -> UpdateDownloadResult {
            let reader = try FileHandle(forReadingFrom: sourceURL)
            defer { try? reader.close() }

            let fd = Darwin.open(
                destinationURL.path,
                O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW,
                S_IRUSR | S_IWUSR
            )
            guard fd >= 0 else {
                throw MacUpdateError.downloadFailed("could not create staging zip file (errno \(errno))")
            }
            let writer = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
            var succeeded = false
            defer {
                if !succeeded {
                    try? writer.close()
                    try? FileManager.default.removeItem(at: destinationURL)
                }
            }

            var hasher = SHA256()
            var totalBytes: Int64 = 0
            let chunkSize = 64 * 1024

            while true {
                let chunk = try reader.read(upToCount: chunkSize) ?? Data()
                if chunk.isEmpty { break }
                totalBytes += Int64(chunk.count)
                if totalBytes > maxBytes {
                    throw MacUpdateError.sizeMismatch(expected: maxBytes, actual: totalBytes)
                }
                hasher.update(data: chunk)
                try writer.write(contentsOf: chunk)
            }
            try writer.synchronize()
            try writer.close()
            succeeded = true

            let digest = hasher.finalize()
            let hex = digest.map { String(format: "%02x", $0) }.joined()
            return (bytesWritten: totalBytes, sha256Hex: hex)
        }
    }
}

/// Native macOS modal review dialog (W178/W179): offers "Update and restart" as the
/// sole installation action and never queues an update for quit or window close.
@MainActor
internal final class NativeUpdatePrompter: UpdatePrompter {
    internal func confirmUpdate(from currentVersion: String, to targetVersion: String) async -> Bool {
        NSApplication.shared.activate()
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = "Update Noise to \(targetVersion)?"
        alert.informativeText = """
        Noise \(currentVersion) → \(targetVersion)

        Noise will download the official macOS release, verify its Apple Developer ID signature and Gatekeeper notarization, replace the app, and restart immediately.

        Closing the window or quitting Noise won’t queue this update.
        """
        // design: confirm (W179, N12) — Escape cancels. Return does nothing, so it cannot start the update.
        alert.addButton(withTitle: "Cancel")
        let updateButton = alert.addButton(withTitle: "Update and restart")
        updateButton.keyEquivalent = ""
        return alert.runModal() == .alertSecondButtonReturn
    }
}

/// Extracts macOS `.app` ZIP archives safely using `/usr/bin/ditto -x -k`.
internal struct DittoUpdateExtractor: UpdateExtractor {
    internal func extractZip(at zipURL: URL, to destinationDirectory: URL) async throws {
        let safeZip = try UpdatePolicy.validateSafeSubprocessPath(zipURL)
        let safeDest = try UpdatePolicy.validateSafeSubprocessPath(destinationDirectory)
        let result = try await UpdateProcessRunner.run(
            executablePath: "/usr/bin/ditto",
            arguments: ["-x", "-k", safeZip, safeDest],
            timeout: UpdatePolicy.processTimeout
        )
        guard result.exitCode == 0 else {
            let detail = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
            throw MacUpdateError.extractionFailed(detail.isEmpty ? "ditto exited \(result.exitCode)" : detail)
        }
    }
}

/// Relaunches the newly installed `.app` via `NSWorkspace` and terminates the old instance.
@MainActor
internal final class WorkspaceUpdateLauncher: UpdateAppLauncher {
    internal func relaunchApp(at appURL: URL) async throws {
        let config = NSWorkspace.OpenConfiguration()
        config.createsNewApplicationInstance = true
        config.activates = true
        config.arguments = []
        let launched = try await NSWorkspace.shared.openApplication(at: appURL, configuration: config)
        guard launched.processIdentifier != ProcessInfo.processInfo.processIdentifier else {
            throw MacUpdateError.relaunchFailed(detail: "new instance did not start", rolledBack: false)
        }
    }

    internal func terminateCurrentApp() {
        NSApplication.shared.terminate(nil)
    }
}

/// Manages private `0700` same-volume staging directories and atomic app replacement
/// with automatic rollback on failure.
internal enum UpdateStaging {
    internal struct Workspace: Sendable {
        internal let rootDirectory: URL
        internal let zipURL: URL
        internal let extractDirectory: URL

        internal func cleanup() {
            try? FileManager.default.removeItem(at: rootDirectory)
        }
    }

    /// Verifies that the target app bundle and its parent directory support an in-place
    /// atomic swap before prompting the user or downloading anything.
    internal static func verifyInstallLocationWritable(targetAppURL: URL) throws {
        let resolved = targetAppURL.resolvingSymlinksInPath().standardizedFileURL
        guard resolved.pathExtension == "app" else {
            throw MacUpdateError.unsupportedInstallLocation("target is not an .app bundle")
        }
        if UpdatePolicy.isAppTranslocatedPath(resolved.path) {
            throw MacUpdateError.unsupportedInstallLocation("move Noise to Applications before updating")
        }

        var appStat = stat()
        guard lstat(resolved.path, &appStat) == 0, (appStat.st_mode & S_IFMT) == S_IFDIR else {
            throw MacUpdateError.unsupportedInstallLocation("installed app bundle is missing or a symlink")
        }

        let parentURL = resolved.deletingLastPathComponent()
        var parentStat = stat()
        guard lstat(parentURL.path, &parentStat) == 0, (parentStat.st_mode & S_IFMT) == S_IFDIR else {
            throw MacUpdateError.unsupportedInstallLocation("parent folder is invalid")
        }
        guard FileManager.default.isWritableFile(atPath: parentURL.path) else {
            throw MacUpdateError.unsupportedInstallLocation("parent folder is not writable")
        }
        if let values = try? resolved.resourceValues(forKeys: [.volumeIsReadOnlyKey]),
           values.volumeIsReadOnly == true
        {
            throw MacUpdateError.unsupportedInstallLocation("app is running from a read-only volume")
        }
    }

    /// Creates a private `0700` staging workspace on the same filesystem device (`st_dev`)
    /// as `targetAppURL` so that `rename(2)` swaps are atomic.
    internal static func createWorkspace(forTargetApp targetAppURL: URL) throws -> Workspace {
        let parentURL = targetAppURL.deletingLastPathComponent()
        var parentStat = stat()
        guard lstat(parentURL.path, &parentStat) == 0 else {
            throw MacUpdateError.unsupportedInstallLocation("cannot stat target directory")
        }

        let rootDir: URL
        if let itemReplacement = try? FileManager.default.url(
            for: .itemReplacementDirectory,
            in: .userDomainMask,
            appropriateFor: targetAppURL,
            create: true
        ) {
            var stageStat = stat()
            if lstat(itemReplacement.path, &stageStat) == 0,
               (stageStat.st_mode & S_IFMT) == S_IFDIR,
               stageStat.st_dev == parentStat.st_dev
            {
                rootDir = itemReplacement
            } else {
                try? FileManager.default.removeItem(at: itemReplacement)
                rootDir = try createSiblingStagingDirectory(in: parentURL)
            }
        } else {
            rootDir = try createSiblingStagingDirectory(in: parentURL)
        }

        guard chmod(rootDir.path, mode_t(0o700)) == 0 else {
            try? FileManager.default.removeItem(at: rootDir)
            throw MacUpdateError.unsupportedInstallLocation("failed to secure staging directory permissions")
        }

        var verifyStat = stat()
        guard lstat(rootDir.path, &verifyStat) == 0,
              (verifyStat.st_mode & S_IFMT) == S_IFDIR,
              verifyStat.st_uid == geteuid(),
              verifyStat.st_dev == parentStat.st_dev else {
            try? FileManager.default.removeItem(at: rootDir)
            throw MacUpdateError.unsupportedInstallLocation("staging directory failed ownership or volume check")
        }

        let extractDir = rootDir.appendingPathComponent("extract", isDirectory: true)
        try FileManager.default.createDirectory(
            at: extractDir,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )

        let zipURL = rootDir.appendingPathComponent(UpdatePolicy.assetFileName, isDirectory: false)
        return Workspace(
            rootDirectory: rootDir,
            zipURL: zipURL,
            extractDirectory: extractDir
        )
    }

    /// Atomically swaps `stagedAppURL` into `targetAppURL`, keeping the previous bundle
    /// at `backupURL` inside `workspace.rootDirectory` so callers can roll back if post-swap
    /// verification or relaunch fails.
    internal static func swapInPlace(
        stagedAppURL: URL,
        targetAppURL: URL,
        workspace: Workspace
    ) throws -> URL {
        var targetStat = stat()
        guard lstat(targetAppURL.path, &targetStat) == 0,
              (targetStat.st_mode & S_IFMT) == S_IFDIR else {
            throw MacUpdateError.swapFailed(detail: "target app bundle is missing or invalid", rolledBack: false)
        }
        var stagedStat = stat()
        guard lstat(stagedAppURL.path, &stagedStat) == 0,
              (stagedStat.st_mode & S_IFMT) == S_IFDIR,
              stagedStat.st_dev == targetStat.st_dev else {
            throw MacUpdateError.swapFailed(detail: "staged bundle is not on the target volume", rolledBack: false)
        }

        let backupURL = workspace.rootDirectory.appendingPathComponent(
            "Backup-\(UUID().uuidString).app",
            isDirectory: true
        )

        // Step 1: Move the existing installed bundle to the private backup location.
        guard Darwin.rename(targetAppURL.path, backupURL.path) == 0 else {
            let code = errno
            throw MacUpdateError.swapFailed(
                detail: "could not move existing app aside (errno \(code))",
                rolledBack: false
            )
        }

        // Step 2: Move the verified staged bundle into the target location.
        guard Darwin.rename(stagedAppURL.path, targetAppURL.path) == 0 else {
            let swapErrno = errno
            if Darwin.rename(backupURL.path, targetAppURL.path) == 0 {
                throw MacUpdateError.swapFailed(
                    detail: "could not move new app into place (errno \(swapErrno))",
                    rolledBack: true
                )
            } else {
                let rollbackErrno = errno
                throw MacUpdateError.rollbackFailed(
                    swapDetail: "rename new app failed (errno \(swapErrno))",
                    rollbackDetail: "restore backup failed (errno \(rollbackErrno))",
                    backupPath: backupURL.path
                )
            }
        }

        return backupURL
    }

    /// Rolls back a swapped app bundle from `backupURL` back to `targetAppURL`.
    internal static func rollback(
        targetAppURL: URL,
        backupURL: URL,
        workspace: Workspace
    ) throws {
        let failedURL = workspace.rootDirectory.appendingPathComponent(
            "Failed-\(UUID().uuidString).app",
            isDirectory: true
        )
        var targetStat = stat()
        if lstat(targetAppURL.path, &targetStat) == 0 {
            guard Darwin.rename(targetAppURL.path, failedURL.path) == 0 else {
                throw NSError(
                    domain: NSPOSIXErrorDomain,
                    code: Int(errno),
                    userInfo: [NSLocalizedDescriptionKey: "could not move failed bundle aside (errno \(errno))"]
                )
            }
        }
        guard Darwin.rename(backupURL.path, targetAppURL.path) == 0 else {
            throw NSError(
                domain: NSPOSIXErrorDomain,
                code: Int(errno),
                userInfo: [NSLocalizedDescriptionKey: "could not restore backup bundle (errno \(errno))"]
            )
        }
    }

    private static func createSiblingStagingDirectory(in parentURL: URL) throws -> URL {
        let dir = parentURL.appendingPathComponent(".Noise-update-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(
            at: dir,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )
        return dir
    }
}

/// Safe macOS app updater for Noise 2.3 (W178–W179).
///
/// - Checks the latest eligible `jmpijll/noise` GitHub release containing `Noise-macOS-arm64.zip`.
/// - Keeps dev/ad-hoc/unsigned self-updates strictly disabled.
/// - Requires native review confirmation with "Update and restart" as the sole install action
///   (never queues an update on window close or quit).
/// - Verifies archive safety, exact bundle version, arm64 architecture, Apple Developer ID
///   code signing (matching Team ID and Bundle ID as the signed running app, including nested
///   code), and Gatekeeper notarization.
/// - Rechecks `isIdle()` right before swapping and restarting, with automatic rollback on failure.
@MainActor
public final class MacUpdater {
    private let transport: UpdateTransport
    private let prompter: UpdatePrompter
    private let codeSigning: UpdateCodeSigning
    private let extractor: UpdateExtractor
    private let launcher: UpdateAppLauncher
    private let environment: UpdateEnvironment
    private let swapHandler: (URL, URL, UpdateStaging.Workspace) throws -> URL

    private static var isInstalling = false

    public convenience init() {
        self.init(
            transport: URLSessionUpdateTransport(),
            prompter: NativeUpdatePrompter(),
            codeSigning: SystemUpdateCodeSignVerifier(),
            extractor: DittoUpdateExtractor(),
            launcher: WorkspaceUpdateLauncher(),
            environment: SystemUpdateEnvironment(),
            swapHandler: UpdateStaging.swapInPlace
        )
    }

    internal init(
        transport: UpdateTransport,
        prompter: UpdatePrompter,
        codeSigning: UpdateCodeSigning,
        extractor: UpdateExtractor,
        launcher: UpdateAppLauncher,
        environment: UpdateEnvironment,
        swapHandler: @escaping (URL, URL, UpdateStaging.Workspace) throws -> URL = UpdateStaging.swapInPlace
    ) {
        self.transport = transport
        self.prompter = prompter
        self.codeSigning = codeSigning
        self.extractor = extractor
        self.launcher = launcher
        self.environment = environment
        self.swapHandler = swapHandler
    }

    /// Checks GitHub for the latest eligible `jmpijll/noise` release containing
    /// `Noise-macOS-arm64.zip` that is strictly newer than the running bundle version.
    /// Returns the canonical version string (e.g. `"2.3.1"`) or `nil` if up to date
    /// or no qualifying macOS release exists.
    public func check() async throws -> String? {
        guard let rawCurrent = environment.shortVersionString,
              let currentVersion = UpdateVersion.parseBundleVersion(rawCurrent) else {
            throw MacUpdateError.invalidBundleVersion
        }

        let (statusCode, data) = try await transport.fetchJSON(
            from: currentVersion.isStable ? UpdatePolicy.latestReleaseAPIURL : UpdatePolicy.releaseListAPIURL,
            userAgent: UpdatePolicy.userAgent(currentVersion: currentVersion.description),
            maxBytes: UpdatePolicy.maxMetadataBytes
        )
        if statusCode == 404 {
            return nil
        }
        guard statusCode == 200 else {
            throw MacUpdateError.networkFailure("GitHub returned HTTP \(statusCode)")
        }

        let releases: [GitHubReleaseResponse]
        do {
            let decoder = JSONDecoder()
            releases = currentVersion.isStable
                ? [try decoder.decode(GitHubReleaseResponse.self, from: data)]
                : try decoder.decode([GitHubReleaseResponse].self, from: data)
        } catch {
            throw MacUpdateError.invalidReleaseMetadata("invalid JSON response")
        }
        return releases.compactMap {
            try? UpdatePolicy.validateRelease($0, allowPrerelease: !currentVersion.isStable).version
        }.filter { $0 > currentVersion }.max()?.description
    }

    /// Installs the requested release after native confirmation, full cryptographic
    /// verification, and an idle recheck immediately before swap and restart.
    public func install(
        version: String,
        isIdle: @escaping @MainActor () -> Bool
    ) async throws {
        try await install(version: version, isIdle: isIdle, beginInstall: isIdle, endInstall: {})
    }

    /// Installs the requested release, entering the host's installing state in the
    /// same main-actor step as the final idle check (`beginInstall`) so no new call or
    /// screen share can start across the swap and relaunch boundary, and clearing it via
    /// `endInstall` on any failure or rollback.
    public func install(
        version: String,
        isIdle: @escaping @MainActor () -> Bool,
        beginInstall: @escaping @MainActor () -> Bool,
        endInstall: @escaping @MainActor () -> Void
    ) async throws {
        guard !Self.isInstalling else {
            throw MacUpdateError.alreadyInProgress
        }
        Self.isInstalling = true
        defer { Self.isInstalling = false }

        // 1. Require a canonical release or release candidate.
        guard let requestedVersion = UpdateVersion.target(version) else {
            throw MacUpdateError.invalidVersion(version)
        }

        // 2. Verify the running app is an officially Apple Developer ID signed .app bundle
        //    (keeps unsigned and ad-hoc dev updates strictly disabled) and writable in place.
        let runningIdentity = try codeSigning.inspectRunningApp(bundleURL: environment.bundleURL)
        guard requestedVersion.isStable || !runningIdentity.version.isStable else {
            throw MacUpdateError.invalidVersion(version)
        }
        guard requestedVersion > runningIdentity.version else {
            throw MacUpdateError.notNewer(
                requested: requestedVersion.description,
                current: runningIdentity.version.description
            )
        }
        try UpdateStaging.verifyInstallLocationWritable(targetAppURL: runningIdentity.bundleURL)

        // 3. Respect W178/W179: never interrupt an active call or screen share.
        guard isIdle() else {
            throw MacUpdateError.busy
        }

        // 4. Require explicit native confirmation ("Update and restart") before any
        //    download, staging, or extraction.
        let approved = await prompter.confirmUpdate(
            from: runningIdentity.version.description,
            to: requestedVersion.description
        )
        guard approved else {
            throw MacUpdateError.cancelled
        }

        // Recheck idle after modal dialog before downloading.
        guard isIdle() else {
            throw MacUpdateError.busy
        }

        // 5. Fetch authoritative release metadata from the pinned GitHub repository tag.
        let userAgent = UpdatePolicy.userAgent(currentVersion: runningIdentity.version.description)
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: requestedVersion)
        let (statusCode, metadataData) = try await transport.fetchJSON(
            from: tagURL,
            userAgent: userAgent,
            maxBytes: UpdatePolicy.maxMetadataBytes
        )
        guard statusCode == 200 else {
            throw MacUpdateError.networkFailure("GitHub returned HTTP \(statusCode) for release v\(requestedVersion.description)")
        }

        let release: GitHubReleaseResponse
        do {
            release = try JSONDecoder().decode(GitHubReleaseResponse.self, from: metadataData)
        } catch {
            throw MacUpdateError.invalidReleaseMetadata("invalid JSON response for release tag")
        }
        let asset = try UpdatePolicy.validateRelease(release, requiredVersion: requestedVersion,
                                                     allowPrerelease: !runningIdentity.version.isStable)

        // 6. Create private 0700 same-volume staging workspace.
        let workspace = try UpdateStaging.createWorkspace(forTargetApp: runningIdentity.bundleURL)
        var preserveWorkspaceForManualRecovery = false
        defer {
            if !preserveWorkspaceForManualRecovery {
                workspace.cleanup()
            }
        }

        // 7. Download zip strictly from allowlisted GitHub download hosts with size + SHA-256 verification.
        let (bytesWritten, sha256Hex) = try await transport.downloadFile(
            from: asset.downloadURL,
            to: workspace.zipURL,
            userAgent: userAgent,
            expectedSize: asset.expectedSize
        )
        guard bytesWritten == asset.expectedSize else {
            throw MacUpdateError.sizeMismatch(expected: asset.expectedSize, actual: bytesWritten)
        }
        if let expectedSHA = asset.expectedSHA256, sha256Hex != expectedSHA {
            throw MacUpdateError.digestMismatch(expected: expectedSHA, actual: sha256Hex)
        }

        // 8. Inspect ZIP central directory before extraction (Zip Slip & zip bomb defense).
        _ = try UpdateZipInspector.inspectArchive(at: workspace.zipURL)

        // 9. Extract into isolated staging subdirectory.
        try await extractor.extractZip(at: workspace.zipURL, to: workspace.extractDirectory)

        // 10. Locate the single extracted .app and verify bundle structure, version, arm64 Mach-O,
        //     Apple Developer ID code signing (same Team ID + Bundle ID + nested code), and
        //     Gatekeeper notarization.
        let stagedAppURL = try UpdateBundleAuditor.locateSingleAppBundle(in: workspace.extractDirectory)
        try await codeSigning.verifyCandidateApp(
            at: stagedAppURL,
            expectedIdentity: runningIdentity,
            expectedVersion: requestedVersion
        )

        // 11. W179: In one synchronous main-actor step, recheck that calls and shares are
        //     ended and enter the host's installing state before swap/relaunch so no new
        //     call or share can start while relaunching. Clear on any failure or rollback.
        guard beginInstall() else {
            throw MacUpdateError.busy
        }
        var keepInstallingState = false
        defer {
            if !keepInstallingState {
                endInstall()
            }
        }

        // 12. Atomically swap the verified bundle into place, with automatic rollback on failure.
        let backupURL: URL
        do {
            backupURL = try swapHandler(stagedAppURL, runningIdentity.bundleURL, workspace)
        } catch let error as MacUpdateError {
            if case .rollbackFailed = error {
                preserveWorkspaceForManualRecovery = true
            }
            throw error
        }

        // 13. Quick post-swap sanity check of the installed bundle before relaunching.
        do {
            let installedInfo = try UpdateBundleAuditor.readInfoPlist(ofAppAt: runningIdentity.bundleURL)
            guard installedInfo.bundleIdentifier == runningIdentity.bundleIdentifier,
                  UpdateVersion.target(installedInfo.shortVersionString) == requestedVersion else {
                throw MacUpdateError.bundleAuditFailed("installed bundle version mismatch after swap")
            }
        } catch {
            do {
                try UpdateStaging.rollback(
                    targetAppURL: runningIdentity.bundleURL,
                    backupURL: backupURL,
                    workspace: workspace
                )
            } catch let rollbackError {
                preserveWorkspaceForManualRecovery = true
                throw MacUpdateError.rollbackFailed(
                    swapDetail: error.localizedDescription,
                    rollbackDetail: rollbackError.localizedDescription,
                    backupPath: backupURL.path
                )
            }
            throw MacUpdateError.swapFailed(detail: error.localizedDescription, rolledBack: true)
        }

        // 14. Relaunch the updated app; roll back cleanly if launch fails.
        do {
            try await launcher.relaunchApp(at: runningIdentity.bundleURL)
        } catch {
            do {
                try UpdateStaging.rollback(
                    targetAppURL: runningIdentity.bundleURL,
                    backupURL: backupURL,
                    workspace: workspace
                )
            } catch let rollbackError {
                preserveWorkspaceForManualRecovery = true
                throw MacUpdateError.rollbackFailed(
                    swapDetail: "relaunch failed: \(error.localizedDescription)",
                    rollbackDetail: rollbackError.localizedDescription,
                    backupPath: backupURL.path
                )
            }
            throw MacUpdateError.relaunchFailed(detail: error.localizedDescription, rolledBack: true)
        }

        // 15. Keep installing state active while terminating the old app instance.
        keepInstallingState = true
        workspace.cleanup()
        launcher.terminateCurrentApp()
    }
}
