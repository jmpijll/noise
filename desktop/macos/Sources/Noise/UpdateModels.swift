import Foundation

/// Errors thrown by ``MacUpdater`` during update checks and installation.
public enum MacUpdateError: LocalizedError, Equatable, Sendable {
    case alreadyInProgress
    case invalidVersion(String)
    case notNewer(requested: String, current: String)
    case invalidBundleVersion
    case updatesDisabledForUnsignedOrAdHocBuild(String)
    case unsupportedInstallLocation(String)
    case busy
    case cancelled
    case networkFailure(String)
    case invalidReleaseMetadata(String)
    case disallowedRedirect(String)
    case downloadFailed(String)
    case sizeMismatch(expected: Int64, actual: Int64)
    case digestMismatch(expected: String, actual: String)
    case unsafeArchive(String)
    case extractionFailed(String)
    case bundleAuditFailed(String)
    case codeSigningFailed(String)
    case notarizationFailed(String)
    case swapFailed(detail: String, rolledBack: Bool)
    case rollbackFailed(swapDetail: String, rollbackDetail: String, backupPath: String)
    case relaunchFailed(detail: String, rolledBack: Bool)

    public var errorDescription: String? {
        switch self {
        case .alreadyInProgress:
            return "An update is already in progress."
        case .invalidVersion:
            return "Can’t use this update version."
        case .notNewer(_, let current):
            return "Noise \(current) is already up to date."
        case .invalidBundleVersion:
            return "Couldn’t read the installed Noise version."
        case .updatesDisabledForUnsignedOrAdHocBuild:
            return "This build can’t update in the app."
        case .unsupportedInstallLocation:
            return "Can’t update Noise here. Move it to Applications and try again."
        case .busy:
            return "Finish your call or share before updating."
        case .cancelled:
            return "Update cancelled."
        case .networkFailure:
            return "Couldn’t reach GitHub. Try again."
        case .invalidReleaseMetadata:
            return "Couldn’t verify the release on GitHub."
        case .disallowedRedirect:
            return "Blocked a download from an untrusted site."
        case .downloadFailed:
            return "Couldn’t download the update. Try again."
        case .sizeMismatch, .digestMismatch:
            return "The download doesn’t match the official release."
        case .unsafeArchive, .bundleAuditFailed:
            return "Can’t install this update safely."
        case .extractionFailed:
            return "Couldn’t unpack the update."
        case .codeSigningFailed:
            return "Couldn’t verify the update’s Developer ID signature."
        case .notarizationFailed:
            return "Couldn’t verify the update with Gatekeeper."
        case .swapFailed(_, let restored):
            return "Couldn’t install the update." + (restored ? " Your previous version was restored." : "")
        case .rollbackFailed(_, _, let backup):
            return "Couldn’t install the update or restore Noise. Your backup is at \(backup)."
        case .relaunchFailed(_, let restored):
            return "Couldn’t reopen Noise." + (restored ? " Your previous version was restored." : "")
        }
    }
}

/// SemVer ordering for installed bundles. Download targets use a narrower grammar.
internal struct UpdateVersion: Comparable, Equatable, Hashable, Sendable, CustomStringConvertible {
    internal enum PrereleasePart: Comparable, Equatable, Hashable, Sendable {
        case number(UInt64)
        case text(String)

        static func < (lhs: PrereleasePart, rhs: PrereleasePart) -> Bool {
            switch (lhs, rhs) {
            case (.number(let a), .number(let b)):
                return a < b
            case (.number, .text):
                return true
            case (.text, .number):
                return false
            case (.text(let a), .text(let b)):
                return a < b
            }
        }
    }

    internal let major: UInt32
    internal let minor: UInt32
    internal let patch: UInt32
    internal let prerelease: [PrereleasePart]

    internal var isStable: Bool {
        prerelease.isEmpty
    }

    internal var canonicalCore: String {
        "\(major).\(minor).\(patch)"
    }

    internal var description: String {
        if prerelease.isEmpty {
            return canonicalCore
        }
        let suffix = prerelease.map { part -> String in
            switch part {
            case .number(let n): return String(n)
            case .text(let s): return s
            }
        }.joined(separator: ".")
        return "\(canonicalCore)-\(suffix)"
    }

    internal static func < (lhs: UpdateVersion, rhs: UpdateVersion) -> Bool {
        if lhs.major != rhs.major { return lhs.major < rhs.major }
        if lhs.minor != rhs.minor { return lhs.minor < rhs.minor }
        if lhs.patch != rhs.patch { return lhs.patch < rhs.patch }

        // A stable release ranks strictly above any prerelease of the same core version.
        if lhs.prerelease.isEmpty && rhs.prerelease.isEmpty { return false }
        if lhs.prerelease.isEmpty { return false }
        if rhs.prerelease.isEmpty { return true }

        let count = min(lhs.prerelease.count, rhs.prerelease.count)
        for index in 0..<count {
            if lhs.prerelease[index] != rhs.prerelease[index] {
                return lhs.prerelease[index] < rhs.prerelease[index]
            }
        }
        return lhs.prerelease.count < rhs.prerelease.count
    }

    /// Parses a strictly canonical stable version `MAJOR.MINOR.PATCH`
    /// (no leading `v`, no leading zeros, no prerelease or build metadata).
    internal static func parseCanonicalStable(_ raw: String) -> UpdateVersion? {
        guard !raw.isEmpty, raw.utf8.count <= 32 else { return nil }
        let parts = raw.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 3 else { return nil }
        var nums: [UInt32] = []
        nums.reserveCapacity(3)
        for part in parts {
            guard let value = parseCanonicalComponent(part) else { return nil }
            nums.append(value)
        }
        return UpdateVersion(major: nums[0], minor: nums[1], patch: nums[2], prerelease: [])
    }

    internal static func parseStableReleaseTag(_ tag: String) -> UpdateVersion? {
        guard tag.hasPrefix("v") else { return nil }
        return parseCanonicalStable(String(tag.dropFirst()))
    }

    /// Match Windows install::allowed, including the u16 component bounds.
    static func target(_ raw: String) -> UpdateVersion? {
        guard raw.utf8.count <= 32, let version = parseBundleVersion(raw), version.description == raw,
              [version.major, version.minor, version.patch].allSatisfy({ $0 <= UInt16.max }) else { return nil }
        if !version.isStable {
            guard version.prerelease.count == 2, version.prerelease[0] == .text("rc"),
                  case let .number(n) = version.prerelease[1], (1...999).contains(n) else { return nil }
        }
        return version
    }

    /// Parses the running bundle's `CFBundleShortVersionString` (may include a
    /// prerelease suffix such as `2.3.0-rc.1` or build metadata, and an optional
    /// leading `v`).
    internal static func parseBundleVersion(_ raw: String) -> UpdateVersion? {
        var trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 64 else { return nil }
        if trimmed.hasPrefix("v") || trimmed.hasPrefix("V") {
            trimmed.removeFirst()
        }
        // Strip build metadata (+...) per SemVer 2.0.0.
        let withoutBuild: Substring
        if let plusIndex = trimmed.firstIndex(of: "+") {
            withoutBuild = trimmed[..<plusIndex]
        } else {
            withoutBuild = trimmed[...]
        }
        guard !withoutBuild.isEmpty else { return nil }

        let coreSub: Substring
        let preSub: Substring?
        if let dashIndex = withoutBuild.firstIndex(of: "-") {
            coreSub = withoutBuild[..<dashIndex]
            let afterDash = withoutBuild[withoutBuild.index(after: dashIndex)...]
            guard !afterDash.isEmpty else { return nil }
            preSub = afterDash
        } else {
            coreSub = withoutBuild
            preSub = nil
        }

        let coreParts = coreSub.split(separator: ".", omittingEmptySubsequences: false)
        guard coreParts.count == 2 || coreParts.count == 3 else { return nil }
        var nums: [UInt32] = []
        for part in coreParts {
            guard let value = parseCanonicalComponent(part) else { return nil }
            nums.append(value)
        }
        if nums.count == 2 {
            nums.append(0)
        }

        var prerelease: [PrereleasePart] = []
        if let preSub {
            let preParts = preSub.split(separator: ".", omittingEmptySubsequences: false)
            guard !preParts.isEmpty else { return nil }
            for part in preParts {
                guard !part.isEmpty, part.utf8.allSatisfy({ isValidPrereleaseByte($0) }) else {
                    return nil
                }
                if part.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }), let num = UInt64(part) {
                    prerelease.append(.number(num))
                } else {
                    prerelease.append(.text(part.lowercased()))
                }
            }
        }

        return UpdateVersion(major: nums[0], minor: nums[1], patch: nums[2], prerelease: prerelease)
    }

    private static func parseCanonicalComponent(_ part: Substring) -> UInt32? {
        guard !part.isEmpty, part.utf8.count <= 10 else { return nil }
        guard part.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }) else { return nil }
        if part.utf8.count > 1 && part.utf8.first == 48 {
            return nil // Reject leading zeros such as "01".
        }
        return UInt32(part)
    }

    private static func isValidPrereleaseByte(_ byte: UInt8) -> Bool {
        (byte >= 48 && byte <= 57) // 0-9
            || (byte >= 65 && byte <= 90) // A-Z
            || (byte >= 97 && byte <= 122) // a-z
            || byte == 45 // '-'
    }
}

/// Decoded subset of a GitHub Releases API JSON response.
internal struct GitHubReleaseResponse: Decodable, Sendable {
    internal struct Asset: Decodable, Sendable {
        internal let name: String
        internal let state: String?
        internal let size: Int64
        internal let browserDownloadURL: String
        internal let digest: String?

        private enum CodingKeys: String, CodingKey {
            case name
            case state
            case size
            case browserDownloadURL = "browser_download_url"
            case digest
        }
    }

    internal let tagName: String
    internal let draft: Bool
    internal let prerelease: Bool
    internal let assets: [Asset]

    private enum CodingKeys: String, CodingKey {
        case tagName = "tag_name"
        case draft
        case prerelease
        case assets
    }
}

/// Validated metadata for an official `Noise-macOS-arm64.zip` GitHub release asset.
internal struct VerifiedReleaseAsset: Equatable, Sendable {
    internal let version: UpdateVersion
    internal let downloadURL: URL
    internal let expectedSize: Int64
    /// Lowercase 64-character SHA-256 hex digest when supplied by GitHub.
    internal let expectedSHA256: String?
}

/// Verified signing and bundle identity of the currently running app.
internal struct RunningAppIdentity: Equatable, Sendable {
    internal let bundleURL: URL
    internal let bundleIdentifier: String
    internal let teamIdentifier: String
    internal let version: UpdateVersion
}

/// Security policy constants and pure validation helpers shared across updater stages.
internal enum UpdatePolicy {
    internal static let repositoryOwner = "jmpijll"
    internal static let repositoryName = "noise"
    internal static let assetFileName = "Noise-macOS-arm64.zip"

    internal static let maxMetadataBytes: Int = 1_048_576 // 1 MiB
    internal static let maxDownloadBytes: Int64 = 256 * 1024 * 1024 // 256 MiB
    internal static let maxUncompressedBytes: UInt64 = 1_024 * 1024 * 1024 // 1 GiB
    internal static let maxArchiveEntryCount: Int = 50_000
    internal static let maxRedirects: Int = 3

    internal static let metadataTimeout: TimeInterval = 15
    internal static let downloadTimeout: TimeInterval = 180
    internal static let processTimeout: TimeInterval = 60

    internal static let latestReleaseAPIURL = URL(
        string: "https://api.github.com/repos/\(repositoryOwner)/\(repositoryName)/releases/latest"
    )!

    static let releaseListAPIURL = URL(
        string: "https://api.github.com/repos/\(repositoryOwner)/\(repositoryName)/releases?per_page=10"
    )!

    internal static func tagReleaseAPIURL(for version: UpdateVersion) -> URL {
        URL(
            string: "https://api.github.com/repos/\(repositoryOwner)/\(repositoryName)/releases/tags/v\(version.description)"
        )!
    }

    internal static func expectedDownloadURLString(for version: UpdateVersion) -> String {
        "https://github.com/\(repositoryOwner)/\(repositoryName)/releases/download/v\(version.description)/\(assetFileName)"
    }

    internal static func userAgent(currentVersion: String) -> String {
        let safeVersion = currentVersion.unicodeScalars.filter { scalar in
            let v = scalar.value
            return (v >= 0x21 && v <= 0x7E) && v != 0x20
        }
        let suffix = safeVersion.isEmpty ? "0.0.0" : String(String.UnicodeScalarView(safeVersion))
        return "Noise-Desktop/\(suffix) (macOS; arm64)"
    }

    /// Validates a GitHub release response and extracts the pinned macOS arm64 asset.
    /// When `requiredVersion` is provided, the release's tag must match `v<requiredVersion>` exactly.
    internal static func validateRelease(
        _ release: GitHubReleaseResponse,
        requiredVersion: UpdateVersion? = nil,
        allowPrerelease: Bool = false
    ) throws -> VerifiedReleaseAsset {
        guard !release.draft else {
            throw MacUpdateError.invalidReleaseMetadata("release is a draft")
        }
        guard release.tagName.hasPrefix("v"),
              let parsedVersion = UpdateVersion.target(String(release.tagName.dropFirst())),
              release.prerelease == !parsedVersion.isStable, allowPrerelease || parsedVersion.isStable,
              requiredVersion == nil || requiredVersion == parsedVersion else {
            throw MacUpdateError.invalidReleaseMetadata("unexpected release channel or version")
        }

        guard let asset = release.assets.first(where: { $0.name == assetFileName }) else {
            throw MacUpdateError.invalidReleaseMetadata("missing \(assetFileName) asset")
        }
        if let state = asset.state, state != "uploaded" {
            throw MacUpdateError.invalidReleaseMetadata("asset state is '\(state)'")
        }
        guard asset.size >= 1 && asset.size <= maxDownloadBytes else {
            throw MacUpdateError.invalidReleaseMetadata("asset size \(asset.size) is outside allowed bounds")
        }

        let expectedURLString = expectedDownloadURLString(for: parsedVersion)
        guard asset.browserDownloadURL == expectedURLString,
              let downloadURL = URL(string: expectedURLString) else {
            throw MacUpdateError.invalidReleaseMetadata("unexpected asset download URL")
        }

        let sha256: String?
        if let rawDigest = asset.digest, !rawDigest.isEmpty {
            guard let parsedDigest = parseSHA256Digest(rawDigest) else {
                throw MacUpdateError.invalidReleaseMetadata("malformed asset SHA-256 digest")
            }
            sha256 = parsedDigest
        } else {
            sha256 = nil
        }

        return VerifiedReleaseAsset(
            version: parsedVersion,
            downloadURL: downloadURL,
            expectedSize: asset.size,
            expectedSHA256: sha256
        )
    }

    internal static func parseSHA256Digest(_ raw: String) -> String? {
        guard raw.hasPrefix("sha256:") else { return nil }
        let hex = raw.dropFirst("sha256:".count)
        guard hex.utf8.count == 64 else { return nil }
        guard hex.utf8.allSatisfy({ byte in
            (byte >= 48 && byte <= 57) // 0-9
                || (byte >= 65 && byte <= 70) // A-F
                || (byte >= 97 && byte <= 102) // a-f
        }) else {
            return nil
        }
        return hex.lowercased()
    }

    /// Strict allowlist for download URLs and HTTP redirect hops.
    internal static func isAllowedDownloadURL(_ url: URL) -> Bool {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            return false
        }
        guard components.scheme?.lowercased() == "https",
              components.user == nil,
              components.password == nil,
              components.port == nil,
              components.fragment == nil,
              let host = components.host?.lowercased() else {
            return false
        }
        switch host {
        case "release-assets.githubusercontent.com", "objects.githubusercontent.com":
            return !components.path.isEmpty && components.path.hasPrefix("/")
        case "github.com":
            return components.path.hasPrefix("/\(repositoryOwner)/\(repositoryName)/releases/download/")
        default:
            return false
        }
    }

    /// Strict allowlist for GitHub API requests (no redirects to arbitrary hosts).
    internal static func isAllowedMetadataURL(_ url: URL) -> Bool {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            return false
        }
        guard components.scheme?.lowercased() == "https",
              components.user == nil,
              components.password == nil,
              components.port == nil,
              components.fragment == nil,
              components.host?.lowercased() == "api.github.com",
              components.path.hasPrefix("/repos/\(repositoryOwner)/\(repositoryName)/releases") else {
            return false
        }
        return true
    }

    /// Validates an Apple Developer Team ID (strictly 10 uppercase ASCII alphanumerics).
    internal static func isValidTeamIdentifier(_ teamID: String) -> Bool {
        guard teamID.utf8.count == 10 else { return false }
        return teamID.utf8.allSatisfy { byte in
            (byte >= 48 && byte <= 57) || (byte >= 65 && byte <= 90)
        }
    }

    /// Validates a macOS bundle identifier so it cannot inject into code-signing requirements.
    internal static func isValidBundleIdentifier(_ bundleID: String) -> Bool {
        guard !bundleID.isEmpty, bundleID.utf8.count <= 255 else { return false }
        guard !bundleID.hasPrefix("."), !bundleID.hasSuffix("."), !bundleID.contains("..") else {
            return false
        }
        return bundleID.utf8.allSatisfy { byte in
            (byte >= 48 && byte <= 57)
                || (byte >= 65 && byte <= 90)
                || (byte >= 97 && byte <= 122)
                || byte == 45 // '-'
                || byte == 46 // '.'
        }
    }

    /// Validates a `CFBundleExecutable` value as a single safe filename inside `Contents/MacOS/`.
    internal static func isValidExecutableName(_ name: String) -> Bool {
        guard !name.isEmpty, name.utf8.count <= 255 else { return false }
        guard name != ".", name != ".." else { return false }
        return !name.contains("/") && !name.contains("\\") && !name.contains("\0")
    }

    /// Validates an absolute filesystem path before passing it as a subprocess argument.
    /// Rejects relative paths, leading dashes, NUL bytes, newlines, and `..` traversal components.
    internal static func validateSafeSubprocessPath(_ url: URL) throws -> String {
        guard url.isFileURL else {
            throw MacUpdateError.bundleAuditFailed("non-file URL cannot be passed to system tool")
        }
        let path = url.standardizedFileURL.path
        guard path.hasPrefix("/"), !path.hasPrefix("-") else {
            throw MacUpdateError.bundleAuditFailed("unsafe path '\(path)'")
        }
        guard !path.contains("\0"), !path.contains("\n"), !path.contains("\r") else {
            throw MacUpdateError.bundleAuditFailed("path contains control characters")
        }
        let components = path.split(separator: "/")
        guard !components.contains(".."), !components.contains(".") else {
            throw MacUpdateError.bundleAuditFailed("path contains dot traversal component")
        }
        return path
    }

    /// Detects macOS App Translocation mount paths where in-place bundle replacement is impossible.
    internal static func isAppTranslocatedPath(_ path: String) -> Bool {
        path.contains("/AppTranslocation/")
    }

    /// Builds the official Apple Developer ID Application `SecRequirement` string.
    /// - Apple Root CA (`anchor apple generic`)
    /// - Developer ID Certification Authority intermediate (`1.2.840.113635.100.6.2.6`)
    /// - Developer ID Application leaf (`1.2.840.113635.100.6.1.13`)
    /// - Optional exact bundle identifier and exact Apple Team ID (`subject.OU`)
    internal static func developerIDRequirementString(
        bundleIdentifier: String? = nil,
        teamIdentifier: String? = nil
    ) throws -> String {
        var clauses: [String] = []
        if let bundleIdentifier {
            guard isValidBundleIdentifier(bundleIdentifier) else {
                throw MacUpdateError.codeSigningFailed("invalid bundle identifier")
            }
            clauses.append("identifier \"\(bundleIdentifier)\"")
        }
        clauses.append("anchor apple generic")
        clauses.append("certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */")
        clauses.append("certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */")
        if let teamIdentifier {
            guard isValidTeamIdentifier(teamIdentifier) else {
                throw MacUpdateError.codeSigningFailed("invalid Apple Team ID")
            }
            clauses.append("certificate leaf[subject.OU] = \"\(teamIdentifier)\"")
        }
        return clauses.joined(separator: " and ")
    }

    /// Parses `/usr/sbin/spctl --assess --type execute --verbose=4` output and confirms
    /// genuine Apple Gatekeeper acceptance with a Notarized Developer ID source (rejecting
    /// disabled assessments, local overrides, and unnotarized Developer ID signatures).
    internal static func validateGatekeeperOutput(
        exitCode: Int32,
        stdout: String,
        stderr: String,
        expectedTeamIdentifier: String
    ) throws {
        let combined = [stderr, stdout]
            .filter { !$0.isEmpty }
            .joined(separator: "\n")
        let lines = combined
            .split(whereSeparator: { $0.isNewline })
            .map { $0.trimmingCharacters(in: .whitespaces) }

        guard exitCode == 0 else {
            let reason = lines.first ?? "spctl exited with status \(exitCode)"
            throw MacUpdateError.notarizationFailed(reason)
        }

        let lower = combined.lowercased()
        if lower.contains("assessments disabled") || lower.contains("rejected") {
            throw MacUpdateError.notarizationFailed("Gatekeeper assessments are disabled or rejected the app")
        }

        let hasAccepted = lines.contains { $0.hasSuffix(": accepted") || $0 == "accepted" }
        guard hasAccepted else {
            throw MacUpdateError.notarizationFailed("Gatekeeper did not report the bundle as accepted")
        }

        let hasNotarizedSource = lines.contains { $0 == "source=Notarized Developer ID" }
        guard hasNotarizedSource else {
            let reportedSource = lines.first { $0.hasPrefix("source=") } ?? "missing source"
            throw MacUpdateError.notarizationFailed("expected Notarized Developer ID, got \(reportedSource)")
        }

        if let originLine = lines.first(where: { $0.hasPrefix("origin=") }) {
            let expectedMarker = "(\(expectedTeamIdentifier))"
            guard originLine.contains("Developer ID Application:") && originLine.contains(expectedMarker) else {
                throw MacUpdateError.notarizationFailed("Gatekeeper origin did not match expected Developer ID team")
            }
        }
    }
}

/// Shared by every server in the host. A hint can only trigger an ordinary
/// GitHub check. It never supplies release metadata or a download URL.
struct UpdateHints {
    private var next: TimeInterval = 0

    mutating func take(_ fields: [String: Any], current: String?, now: TimeInterval) throws -> Bool {
        guard fields.count == 1, let raw = fields["version"] as? String,
              let version = UpdateVersion.target(raw) else { throw MacBridgeError("Invalid update hint") }
        guard let current, let running = UpdateVersion.parseBundleVersion(current),
              version > running, version.isStable || !running.isStable, now >= next else { return false }
        next = now + 300
        return true
    }
}
