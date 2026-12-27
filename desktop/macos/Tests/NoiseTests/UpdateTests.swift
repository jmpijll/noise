import CryptoKit
import Darwin
import Foundation
import XCTest
@testable import Noise

final class UpdateTests: XCTestCase {
    private var tempDirs: [URL] = []

    override func tearDownWithError() throws {
        for dir in tempDirs {
            try? FileManager.default.removeItem(at: dir)
        }
        tempDirs.removeAll()
        try super.tearDownWithError()
    }

    private func makeTempDir() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("noise-update-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        tempDirs.append(dir)
        return dir
    }

    // MARK: - SemVer & Policy Tests

    func testVersionParsingAndOrdering() {
        let v230 = UpdateVersion.parseCanonicalStable("2.3.0")
        let v231 = UpdateVersion.parseCanonicalStable("2.3.1")
        let v2310 = UpdateVersion.parseCanonicalStable("2.3.10")
        let v230rc1 = UpdateVersion.parseBundleVersion("2.3.0-rc.1")
        let v230rc10 = UpdateVersion.parseBundleVersion("2.3.0-rc.10")
        let v230rc2 = UpdateVersion.parseBundleVersion("2.3.0-rc.2")

        XCTAssertNotNil(v230)
        XCTAssertNotNil(v231)
        XCTAssertNotNil(v2310)
        XCTAssertNotNil(v230rc1)
        XCTAssertNotNil(v230rc10)
        XCTAssertNotNil(v230rc2)

        XCTAssertTrue(v230! > v230rc1!)
        XCTAssertTrue(v230rc10! > v230rc2!)
        XCTAssertTrue(v231! > v230!)
        XCTAssertTrue(v2310! > v231!)
        XCTAssertFalse(v230! > v230!)
        XCTAssertFalse(v230! > v231!)

        let invalidStable = [
            "", "v2.3.0", "2.3", "2.3.0.1", "02.3.0", "2.03.0", "2.3.0-rc.1",
            "2.3.0+build.1", "2.3.0/../x", "2.3.0?", "2.3.0 ", "abc"
        ]
        for bad in invalidStable {
            XCTAssertNil(UpdateVersion.parseCanonicalStable(bad), "Expected invalid stable: \(bad)")
        }

        XCTAssertEqual(UpdateVersion.parseStableReleaseTag("v2.3.1")?.canonicalCore, "2.3.1")
        XCTAssertNil(UpdateVersion.parseStableReleaseTag("2.3.1"))
        XCTAssertNil(UpdateVersion.parseStableReleaseTag("v2.3.1-rc.1"))
    }

    func testReleaseMetadataValidation() throws {
        let validSHA = String(repeating: "a", count: 64)
        let validJSON = makeReleaseJSON(
            tag: "v2.3.1",
            draft: false,
            prerelease: false,
            assetName: "Noise-macOS-arm64.zip",
            state: "uploaded",
            size: 1024,
            downloadURL: "https://github.com/jmpijll/noise/releases/download/v2.3.1/Noise-macOS-arm64.zip",
            digest: "sha256:\(validSHA)"
        )
        let decoded = try JSONDecoder().decode(GitHubReleaseResponse.self, from: validJSON)
        let verified = try UpdatePolicy.validateRelease(decoded, requiredVersion: UpdateVersion.parseCanonicalStable("2.3.1"))
        XCTAssertEqual(verified.version.canonicalCore, "2.3.1")
        XCTAssertEqual(verified.expectedSize, 1024)
        XCTAssertEqual(verified.expectedSHA256, validSHA)

        // Reject draft, prerelease, wrong tag, missing macOS zip, wrong URL, un-uploaded, bad digest, oversize.
        let invalidCases: [Data] = [
            makeReleaseJSON(tag: "v2.3.1", draft: true, prerelease: false),
            makeReleaseJSON(tag: "v2.3.1", draft: false, prerelease: true),
            makeReleaseJSON(tag: "v2.3.1-rc.1", draft: false, prerelease: false),
            makeReleaseJSON(tag: "v2.3.1", assetName: "Noise-Setup.exe"),
            makeReleaseJSON(tag: "v2.3.1", state: "starter"),
            makeReleaseJSON(tag: "v2.3.1", size: 0),
            makeReleaseJSON(tag: "v2.3.1", size: UpdatePolicy.maxDownloadBytes + 1),
            makeReleaseJSON(tag: "v2.3.1", downloadURL: "https://evil.example/Noise-macOS-arm64.zip"),
            makeReleaseJSON(tag: "v2.3.1", digest: "sha256:nothex"),
            makeReleaseJSON(tag: "v2.3.1", digest: "md5:\(validSHA)")
        ]
        for badData in invalidCases {
            let candidate = try JSONDecoder().decode(GitHubReleaseResponse.self, from: badData)
            XCTAssertThrowsError(try UpdatePolicy.validateRelease(candidate))
        }
    }

    func testURLAllowlistsAndRedirectPolicy() {
        XCTAssertTrue(UpdatePolicy.isAllowedDownloadURL(
            URL(string: "https://github.com/jmpijll/noise/releases/download/v2.3.1/Noise-macOS-arm64.zip")!
        ))
        XCTAssertTrue(UpdatePolicy.isAllowedDownloadURL(
            URL(string: "https://release-assets.githubusercontent.com/github-production-release-asset/123?sig=abc")!
        ))
        XCTAssertTrue(UpdatePolicy.isAllowedDownloadURL(
            URL(string: "https://objects.githubusercontent.com/github-production-release-asset/123")!
        ))

        let badDownloadURLs = [
            "http://release-assets.githubusercontent.com/x",
            "https://objects.githubusercontent.com.evil.example/x",
            "https://user:pass@objects.githubusercontent.com/x",
            "https://objects.githubusercontent.com:8443/x",
            "https://objects.githubusercontent.com/x#frag",
            "https://github.com/other/repo/releases/download/v2.3.1/Noise-macOS-arm64.zip",
            "file:///tmp/Noise-macOS-arm64.zip"
        ]
        for bad in badDownloadURLs {
            XCTAssertFalse(UpdatePolicy.isAllowedDownloadURL(URL(string: bad)!), "Should reject \(bad)")
        }

        XCTAssertTrue(UpdatePolicy.isAllowedMetadataURL(UpdatePolicy.latestReleaseAPIURL))
        XCTAssertFalse(UpdatePolicy.isAllowedMetadataURL(URL(string: "https://api.github.com/repos/other/noise/releases/latest")!))
        XCTAssertFalse(UpdatePolicy.isAllowedMetadataURL(URL(string: "http://api.github.com/repos/jmpijll/noise/releases/latest")!))
    }

    func testSafeSubprocessPathAndDeveloperIDRequirement() throws {
        XCTAssertEqual(
            try UpdatePolicy.validateSafeSubprocessPath(URL(fileURLWithPath: "/Applications/Noise.app")),
            "/Applications/Noise.app"
        )
        XCTAssertThrowsError(try UpdatePolicy.validateSafeSubprocessPath(URL(string: "https://example.com/a")!))
        XCTAssertThrowsError(try UpdatePolicy.validateSafeSubprocessPath(URL(fileURLWithPath: "/tmp/bad\nname.app")))

        XCTAssertTrue(UpdatePolicy.isValidTeamIdentifier("AB12CD34EF"))
        XCTAssertFalse(UpdatePolicy.isValidTeamIdentifier("ab12cd34ef"))
        XCTAssertFalse(UpdatePolicy.isValidTeamIdentifier("SHORT"))
        XCTAssertFalse(UpdatePolicy.isValidTeamIdentifier("AB12CD34E\""))

        XCTAssertTrue(UpdatePolicy.isValidBundleIdentifier("dev.noise.Noise"))
        XCTAssertFalse(UpdatePolicy.isValidBundleIdentifier("dev.noise.\"or true"))
        XCTAssertFalse(UpdatePolicy.isValidBundleIdentifier("..evil"))

        let req = try UpdatePolicy.developerIDRequirementString(
            bundleIdentifier: "dev.noise.Noise",
            teamIdentifier: "AB12CD34EF"
        )
        XCTAssertTrue(req.contains("identifier \"dev.noise.Noise\""))
        XCTAssertTrue(req.contains("anchor apple generic"))
        XCTAssertTrue(req.contains("1.2.840.113635.100.6.2.6"))
        XCTAssertTrue(req.contains("1.2.840.113635.100.6.1.13"))
        XCTAssertTrue(req.contains("certificate leaf[subject.OU] = \"AB12CD34EF\""))
    }

    func testGatekeeperSpctlOutputValidation() throws {
        try UpdatePolicy.validateGatekeeperOutput(
            exitCode: 0,
            stdout: "",
            stderr: """
            /tmp/Noise.app: accepted
            source=Notarized Developer ID
            origin=Developer ID Application: Example Corp (AB12CD34EF)
            """,
            expectedTeamIdentifier: "AB12CD34EF"
        )

        // Reject unnotarized Developer ID.
        XCTAssertThrowsError(try UpdatePolicy.validateGatekeeperOutput(
            exitCode: 0,
            stdout: "",
            stderr: "/tmp/Noise.app: accepted\nsource=Developer ID\norigin=Developer ID Application: Example Corp (AB12CD34EF)\n",
            expectedTeamIdentifier: "AB12CD34EF"
        ))

        // Reject disabled Gatekeeper assessments.
        XCTAssertThrowsError(try UpdatePolicy.validateGatekeeperOutput(
            exitCode: 0,
            stdout: "",
            stderr: "assessments disabled\n",
            expectedTeamIdentifier: "AB12CD34EF"
        ))

        // Reject wrong Team ID in origin.
        XCTAssertThrowsError(try UpdatePolicy.validateGatekeeperOutput(
            exitCode: 0,
            stdout: "",
            stderr: "/tmp/Noise.app: accepted\nsource=Notarized Developer ID\norigin=Developer ID Application: Evil Corp (ZZ99YY88XX)\n",
            expectedTeamIdentifier: "AB12CD34EF"
        ))

        // Reject non-zero exit code.
        XCTAssertThrowsError(try UpdatePolicy.validateGatekeeperOutput(
            exitCode: 3,
            stdout: "",
            stderr: "/tmp/Noise.app: rejected\nsource=Unnotarized Developer ID\n",
            expectedTeamIdentifier: "AB12CD34EF"
        ))
    }

    // MARK: - ZIP, Mach-O & Bundle Auditor Tests

    func testZipInspectorSafety() throws {
        let dir = try makeTempDir()

        // Valid archive with .app bundle and safe internal framework symlink.
        let validZip = dir.appendingPathComponent("valid.zip")
        try writeSyntheticZip(to: validZip, entries: [
            SyntheticZipEntry(name: "Noise.app/", data: Data(), unixMode: UInt32(S_IFDIR) | 0o755),
            SyntheticZipEntry(name: "Noise.app/Contents/Info.plist", data: Data("plist".utf8), unixMode: UInt32(S_IFREG) | 0o644),
            SyntheticZipEntry(name: "Noise.app/Contents/Frameworks/Foo.framework/Versions/A/Foo", data: Data("bin".utf8), unixMode: UInt32(S_IFREG) | 0o755),
            SyntheticZipEntry(name: "Noise.app/Contents/Frameworks/Foo.framework/Versions/Current", data: Data("A".utf8), unixMode: UInt32(S_IFLNK) | 0o777)
        ])
        let summary = try UpdateZipInspector.inspectArchive(at: validZip)
        XCTAssertEqual(summary.appBundleDirectoryName, "Noise.app")
        XCTAssertEqual(summary.entryCount, 4)

        // Reject Zip Slip (../), absolute path, backslash, escaping symlink, symlink-then-write, FIFO, multiple roots, zip bomb.
        let badArchives: [(String, [SyntheticZipEntry])] = [
            ("traversal", [SyntheticZipEntry(name: "Noise.app/../../evil", data: Data("x".utf8))]),
            ("absolute", [SyntheticZipEntry(name: "/etc/passwd", data: Data("x".utf8))]),
            ("backslash", [SyntheticZipEntry(name: "Noise.app\\Contents\\x", data: Data("x".utf8))]),
            ("stray-root", [SyntheticZipEntry(name: "README.txt", data: Data("x".utf8))]),
            ("two-apps", [
                SyntheticZipEntry(name: "Noise.app/Contents/Info.plist", data: Data("a".utf8)),
                SyntheticZipEntry(name: "Evil.app/Contents/Info.plist", data: Data("b".utf8))
            ]),
            ("escaping-symlink", [
                SyntheticZipEntry(name: "Noise.app/Contents/Escape", data: Data("../../../etc/passwd".utf8), unixMode: UInt32(S_IFLNK) | 0o777)
            ]),
            ("abs-symlink", [
                SyntheticZipEntry(name: "Noise.app/Contents/Escape", data: Data("/tmp/outside".utf8), unixMode: UInt32(S_IFLNK) | 0o777)
            ]),
            ("symlink-write", [
                SyntheticZipEntry(name: "Noise.app/Contents/Link", data: Data("MacOS".utf8), unixMode: UInt32(S_IFLNK) | 0o777),
                SyntheticZipEntry(name: "Noise.app/Contents/Link/payload", data: Data("x".utf8), unixMode: UInt32(S_IFREG) | 0o644)
            ]),
            ("fifo", [
                SyntheticZipEntry(name: "Noise.app/Contents/pipe", data: Data(), unixMode: UInt32(S_IFIFO) | 0o644)
            ])
        ]

        for (label, entries) in badArchives {
            let zipURL = dir.appendingPathComponent("\(label).zip")
            try writeSyntheticZip(to: zipURL, entries: entries)
            XCTAssertThrowsError(
                try UpdateZipInspector.inspectArchive(at: zipURL),
                "Expected ZIP inspector to reject \(label)"
            )
        }

        // Reject uncompressed size cap overflow (zip bomb).
        XCTAssertThrowsError(
            try UpdateZipInspector.inspectArchive(at: validZip, maxUncompressedBytes: 2)
        )
    }

    func testMachOARM64Inspector() throws {
        let dir = try makeTempDir()

        let arm64URL = dir.appendingPathComponent("arm64")
        try makeThinMachO(cpuType: 0x0100000c).write(to: arm64URL)
        XCTAssertTrue(try UpdateMachOInspector.containsARM64Slice(at: arm64URL))

        let x86URL = dir.appendingPathComponent("x86_64")
        try makeThinMachO(cpuType: 0x01000007).write(to: x86URL)
        XCTAssertFalse(try UpdateMachOInspector.containsARM64Slice(at: x86URL))

        let universalURL = dir.appendingPathComponent("universal")
        try makeFatMachO(cpuTypes: [0x01000007, 0x0100000c]).write(to: universalURL)
        XCTAssertTrue(try UpdateMachOInspector.containsARM64Slice(at: universalURL))

        let scriptURL = dir.appendingPathComponent("script")
        try Data("#!/bin/sh\necho hi\n".utf8).write(to: scriptURL)
        XCTAssertFalse(try UpdateMachOInspector.containsARM64Slice(at: scriptURL))
    }

    func testBundleAuditor() throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(
            in: dir,
            name: "Noise.app",
            bundleID: "dev.noise.Noise",
            version: "2.3.1",
            executableCPU: 0x0100000c
        )

        // Add a safe internal symlink inside Contents/Resources.
        let resourcesDir = appURL.appendingPathComponent("Contents/Resources", isDirectory: true)
        try FileManager.default.createDirectory(at: resourcesDir, withIntermediateDirectories: true)
        try Data("hi".utf8).write(to: resourcesDir.appendingPathComponent("real.txt"))
        try FileManager.default.createSymbolicLink(
            atPath: resourcesDir.appendingPathComponent("alias.txt").path,
            withDestinationPath: "real.txt"
        )

        let audited = try UpdateBundleAuditor.auditCandidateApp(
            at: appURL,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        )
        XCTAssertEqual(audited.shortVersionString, "2.3.1")

        // Wrong expected version fails.
        XCTAssertThrowsError(try UpdateBundleAuditor.auditCandidateApp(
            at: appURL,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.2")!
        ))

        // Wrong bundle ID fails.
        XCTAssertThrowsError(try UpdateBundleAuditor.auditCandidateApp(
            at: appURL,
            expectedBundleIdentifier: "dev.noise.Other",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        ))

        // Symlink escaping outside the bundle fails.
        try FileManager.default.createSymbolicLink(
            atPath: resourcesDir.appendingPathComponent("escape.txt").path,
            withDestinationPath: "/etc/hosts"
        )
        XCTAssertThrowsError(try UpdateBundleAuditor.auditCandidateApp(
            at: appURL,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        ))

        // Non-arm64 executable fails.
        let x86App = try createFakeAppBundle(
            in: dir,
            name: "NoiseX86.app",
            bundleID: "dev.noise.Noise",
            version: "2.3.1",
            executableCPU: 0x01000007
        )
        XCTAssertThrowsError(try UpdateBundleAuditor.auditCandidateApp(
            at: x86App,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        ))

        // LSMinimumSystemVersion newer than host fails.
        let futureApp = try createFakeAppBundle(
            in: dir,
            name: "NoiseFuture.app",
            bundleID: "dev.noise.Noise",
            version: "2.3.1",
            executableCPU: 0x0100000c,
            minimumSystemVersion: "99.0"
        )
        XCTAssertThrowsError(try UpdateBundleAuditor.auditCandidateApp(
            at: futureApp,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        ))

        // Nested helper executable must be arm64.
        let helperApp = try createFakeAppBundle(
            in: dir,
            name: "NoiseHelper.app",
            bundleID: "dev.noise.Noise",
            version: "2.3.1",
            executableCPU: 0x0100000c
        )
        let helpersDir = helperApp.appendingPathComponent("Contents/Helpers", isDirectory: true)
        try FileManager.default.createDirectory(at: helpersDir, withIntermediateDirectories: true)
        let helperURL = helpersDir.appendingPathComponent("noise-mac-publish")
        try makeThinMachO(cpuType: 0x0100000c).write(to: helperURL)
        _ = chmod(helperURL.path, mode_t(0o755))
        _ = try UpdateBundleAuditor.auditCandidateApp(
            at: helperApp,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        )
        try makeThinMachO(cpuType: 0x01000007).write(to: helperURL)
        _ = chmod(helperURL.path, mode_t(0o755))
        XCTAssertThrowsError(try UpdateBundleAuditor.auditCandidateApp(
            at: helperApp,
            expectedBundleIdentifier: "dev.noise.Noise",
            expectedVersion: UpdateVersion.parseCanonicalStable("2.3.1")!
        ))
    }

    // MARK: - MacUpdater.check() Tests

    @MainActor
    func testCheckReturnsNewerStableVersionAndNilOtherwise() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")

        // 1. Newer stable release with Noise-macOS-arm64.zip -> returns "2.3.1".
        let transport = MockTransport()
        transport.jsonResponses[UpdatePolicy.latestReleaseAPIURL] = (200, makeReleaseJSON(tag: "v2.3.1"))
        let updater = makeUpdater(appURL: appURL, currentVersion: "2.3.0", transport: transport)
        let available = try await updater.check()
        XCTAssertEqual(available, "2.3.1")

        // 2. Equal version -> nil.
        transport.jsonResponses[UpdatePolicy.latestReleaseAPIURL] = (200, makeReleaseJSON(tag: "v2.3.0"))
        let equalResult = try await updater.check()
        XCTAssertNil(equalResult)

        // 3. Older version -> nil.
        transport.jsonResponses[UpdatePolicy.latestReleaseAPIURL] = (200, makeReleaseJSON(tag: "v2.2.9"))
        let olderResult = try await updater.check()
        XCTAssertNil(olderResult)

        // 4. Prerelease / missing macOS asset -> nil.
        transport.jsonResponses[UpdatePolicy.latestReleaseAPIURL] = (200, makeReleaseJSON(tag: "v2.3.2", prerelease: true))
        let preResult = try await updater.check()
        XCTAssertNil(preResult)

        transport.jsonResponses[UpdatePolicy.latestReleaseAPIURL] = (200, makeReleaseJSON(tag: "v2.3.2", assetName: "Noise-Setup.exe"))
        let noMacAssetResult = try await updater.check()
        XCTAssertNil(noMacAssetResult)

        // 5. HTTP 404 (no published stable release yet) -> nil.
        transport.jsonResponses[UpdatePolicy.latestReleaseAPIURL] = (404, Data("{}".utf8))
        let notFoundResult = try await updater.check()
        XCTAssertNil(notFoundResult)

        // 6. Running prerelease bundle offered final stable release.
        transport.jsonResponses[UpdatePolicy.releaseListAPIURL] = (200, releaseList([makeReleaseJSON(tag: "v2.3.0")]))
        let rcUpdater = makeUpdater(appURL: appURL, currentVersion: "2.3.0-rc.2", transport: transport)
        let rcUpgrade = try await rcUpdater.check()
        XCTAssertEqual(rcUpgrade, "2.3.0")
    }

    // MARK: - MacUpdater.install() Security & Flow Tests

    @MainActor
    func testInstallBlocksUnsignedAndAdHocDevBuildsBeforePromptOrDownload() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")

        let transport = MockTransport()
        let prompter = MockPrompter(approved: true)
        let codeSigning = MockCodeSigning(
            runningResult: .failure(MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("ad-hoc dev build"))
        )
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            prompter: prompter,
            codeSigning: codeSigning
        )

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected ad-hoc dev build to be blocked")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .updatesDisabledForUnsignedOrAdHocBuild("ad-hoc dev build"))
        }
        XCTAssertEqual(prompter.callCount, 0)
        XCTAssertEqual(transport.fetchCount, 0)
        XCTAssertEqual(transport.downloadCount, 0)
    }

    @MainActor
    func testInstallBlocksWhenBusyBeforePrompt() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")

        let transport = MockTransport()
        let prompter = MockPrompter(approved: true)
        let updater = makeUpdater(appURL: appURL, currentVersion: "2.3.0", transport: transport, prompter: prompter)

        do {
            try await updater.install(version: "2.3.1", isIdle: { false })
            XCTFail("Expected .busy when call or share is active")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .busy)
        }
        XCTAssertEqual(prompter.callCount, 0)
        XCTAssertEqual(transport.fetchCount, 0)
    }

    @MainActor
    func testInstallStopsWhenUserCancelsConfirmation() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")

        let transport = MockTransport()
        let prompter = MockPrompter(approved: false)
        let updater = makeUpdater(appURL: appURL, currentVersion: "2.3.0", transport: transport, prompter: prompter)

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected .cancelled")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .cancelled)
        }
        XCTAssertEqual(prompter.callCount, 1)
        XCTAssertEqual(transport.fetchCount, 0)
        XCTAssertEqual(transport.downloadCount, 0)
    }

    @MainActor
    func testInstallRechecksIdleBeforeSwapAndRestart() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        // A join starts after approval and download but before the final swap.
        let pending = try JSONDecoder().decode(HostCallState.self, from: Data(#"{"connected":false,"busy":true}"#.utf8))
        var checked = false

        let launcher = MockLauncher()
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher
        )

        do {
            try await updater.install(version: "2.3.1", isIdle: { true }, beginInstall: {
                checked = true
                return !pending.isBusy
            }, endInstall: {})
            XCTFail("Expected .busy on pre-restart idle recheck")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .busy)
        }

        XCTAssertTrue(checked)
        // Original app must remain untouched and no restart may occur.
        let installed = try UpdateBundleAuditor.readInfoPlist(ofAppAt: appURL)
        XCTAssertEqual(installed.shortVersionString, "2.3.0")
        XCTAssertTrue(launcher.relaunchedURLs.isEmpty)
        XCTAssertEqual(launcher.terminateCount, 0)
    }

    @MainActor
    func testInstallRejectsDigestMismatchAndLeavesAppUntouched() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, _) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        let wrongSHA = String(repeating: "0", count: 64)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(wrongSHA)"))
        transport.downloadPayload = zipData

        let launcher = MockLauncher()
        let updater = makeUpdater(appURL: appURL, currentVersion: "2.3.0", transport: transport, launcher: launcher)

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected .digestMismatch")
        } catch let error as MacUpdateError {
            if case .digestMismatch = error {
                // expected
            } else {
                XCTFail("Unexpected error: \(error)")
            }
        }

        let installed = try UpdateBundleAuditor.readInfoPlist(ofAppAt: appURL)
        XCTAssertEqual(installed.shortVersionString, "2.3.0")
        XCTAssertEqual(launcher.terminateCount, 0)
    }

    @MainActor
    func testInstallRejectsFailedCodeSignAndNotarization() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        let codeSigning = MockCodeSigning(
            runningResult: .success(RunningAppIdentity(
                bundleURL: appURL.resolvingSymlinksInPath().standardizedFileURL,
                bundleIdentifier: "dev.noise.Noise",
                teamIdentifier: "AB12CD34EF",
                version: UpdateVersion.parseCanonicalStable("2.3.0")!
            )),
            candidateError: MacUpdateError.notarizationFailed("source=Unnotarized Developer ID")
        )
        let launcher = MockLauncher()
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            codeSigning: codeSigning,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher
        )

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected notarization failure")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .notarizationFailed("source=Unnotarized Developer ID"))
        }

        let installed = try UpdateBundleAuditor.readInfoPlist(ofAppAt: appURL)
        XCTAssertEqual(installed.shortVersionString, "2.3.0")
        XCTAssertTrue(launcher.relaunchedURLs.isEmpty)
        XCTAssertEqual(launcher.terminateCount, 0)
    }

    @MainActor
    func testInstallEndToEndHappyPathSwapsRelaunchesAndTerminates() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        let launcher = MockLauncher()
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher
        )

        try await updater.install(version: "2.3.1", isIdle: { true })

        let installed = try UpdateBundleAuditor.readInfoPlist(ofAppAt: appURL)
        XCTAssertEqual(installed.shortVersionString, "2.3.1")
        XCTAssertEqual(launcher.relaunchedURLs.map(\.path), [appURL.resolvingSymlinksInPath().standardizedFileURL.path])
        XCTAssertEqual(launcher.terminateCount, 1)
    }

    @MainActor
    func testInstallRollsBackOnRelaunchFailure() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        let launcher = MockLauncher()
        launcher.relaunchError = NSError(domain: "LaunchError", code: 42, userInfo: [NSLocalizedDescriptionKey: "launch failed"])
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher
        )

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected relaunch failure with rollback")
        } catch let error as MacUpdateError {
            if case .relaunchFailed(_, let rolledBack) = error {
                XCTAssertTrue(rolledBack)
            } else {
                XCTFail("Expected relaunchFailed(rolledBack: true), got \(error)")
            }
        }

        // Original 2.3.0 app must be restored intact on disk.
        let installed = try UpdateBundleAuditor.readInfoPlist(ofAppAt: appURL)
        XCTAssertEqual(installed.shortVersionString, "2.3.0")
        XCTAssertEqual(launcher.terminateCount, 0)
    }

    @MainActor
    func testInstallRollsBackOnPostSwapMismatch() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        let launcher = MockLauncher()
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher,
            swapHandler: { stagedURL, targetURL, workspace in
                // Perform real swap, then corrupt the swapped Info.plist to trigger post-swap rollback.
                let backup = try UpdateStaging.swapInPlace(stagedAppURL: stagedURL, targetAppURL: targetURL, workspace: workspace)
                let badPlist = targetURL.appendingPathComponent("Contents/Info.plist")
                try Data("not a plist".utf8).write(to: badPlist)
                return backup
            }
        )

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected post-swap rollback")
        } catch let error as MacUpdateError {
            if case .swapFailed(_, let rolledBack) = error {
                XCTAssertTrue(rolledBack)
            } else {
                XCTFail("Expected swapFailed(rolledBack: true), got \(error)")
            }
        }

        let restored = try UpdateBundleAuditor.readInfoPlist(ofAppAt: appURL)
        XCTAssertEqual(restored.shortVersionString, "2.3.0")
        XCTAssertTrue(launcher.relaunchedURLs.isEmpty)
        XCTAssertEqual(launcher.terminateCount, 0)
    }

    func testTranslocationDetection() {
        XCTAssertTrue(UpdatePolicy.isAppTranslocatedPath(
            "/private/var/folders/ab/cd/T/AppTranslocation/1234-5678/d/Noise.app"
        ))
        XCTAssertFalse(UpdatePolicy.isAppTranslocatedPath("/Applications/Noise.app"))
    }

    @MainActor
    func testInstallRejectsConcurrentInstall() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")

        let prompter = SuspendedPrompter()
        let updater = makeUpdater(appURL: appURL, currentVersion: "2.3.0", prompter: prompter)

        let firstTask = Task { @MainActor in
            try await updater.install(version: "2.3.1", isIdle: { true })
        }

        // Wait until first install suspends inside the native confirmation prompt.
        await prompter.waitUntilPresented()

        do {
            try await updater.install(version: "2.3.1", isIdle: { true })
            XCTFail("Expected .alreadyInProgress")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .alreadyInProgress)
        }

        prompter.resume(approved: false)
        do {
            try await firstTask.value
            XCTFail("Expected first task to cancel")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .cancelled)
        }
    }

    @MainActor
    func testInstallEntersInstallingAtomicallyBeforeSwapAndStaysSetThroughRelaunch() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        var installingState = false
        var beginCount = 0
        var endCount = 0
        var installingDuringSwap = false
        var installingDuringRelaunch = false
        var installingDuringTerminate = false

        let launcher = MockLauncher()
        launcher.onRelaunch = {
            installingDuringRelaunch = installingState
        }
        launcher.onTerminate = {
            installingDuringTerminate = installingState
        }

        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher,
            swapHandler: { stagedURL, targetURL, workspace in
                installingDuringSwap = installingState
                return try UpdateStaging.swapInPlace(stagedAppURL: stagedURL, targetAppURL: targetURL, workspace: workspace)
            }
        )

        try await updater.install(
            version: "2.3.1",
            isIdle: { !installingState },
            beginInstall: {
                beginCount += 1
                guard !installingState else { return false }
                installingState = true
                return true
            },
            endInstall: {
                endCount += 1
                installingState = false
            }
        )

        XCTAssertEqual(beginCount, 1)
        XCTAssertTrue(installingDuringSwap, "installing state must be active before swap")
        XCTAssertTrue(installingDuringRelaunch, "installing state must remain active while relaunchApp awaits")
        XCTAssertTrue(installingDuringTerminate, "installing state must remain active until termination")
        XCTAssertTrue(installingState, "successful handoff keeps installing state active while terminating")
        XCTAssertEqual(endCount, 0)
    }

    @MainActor
    func testInstallClearsInstallingOnRelaunchFailureAndBusyBegin() async throws {
        let dir = try makeTempDir()
        let appURL = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0")
        let (zipData, zipSHA) = try makeValidUpdateZipData(in: dir, version: "2.3.1")

        let transport = MockTransport()
        let tagURL = UpdatePolicy.tagReleaseAPIURL(for: UpdateVersion.parseCanonicalStable("2.3.1")!)
        transport.jsonResponses[tagURL] = (200, makeReleaseJSON(tag: "v2.3.1", size: Int64(zipData.count), digest: "sha256:\(zipSHA)"))
        transport.downloadPayload = zipData

        // 1. If relaunch fails and rolls back, endInstall must clear installing state.
        var installingState = false
        var endCount = 0
        let launcher = MockLauncher()
        launcher.relaunchError = NSError(domain: "LaunchError", code: 7, userInfo: [NSLocalizedDescriptionKey: "boom"])
        let updater = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: launcher
        )

        do {
            try await updater.install(
                version: "2.3.1",
                isIdle: { true },
                beginInstall: {
                    installingState = true
                    return true
                },
                endInstall: {
                    endCount += 1
                    installingState = false
                }
            )
            XCTFail("Expected relaunch failure")
        } catch let error as MacUpdateError {
            if case .relaunchFailed(_, let rolledBack) = error {
                XCTAssertTrue(rolledBack)
            } else {
                XCTFail("Unexpected error: \(error)")
            }
        }
        XCTAssertFalse(installingState, "installing state must be cleared on rollback")
        XCTAssertEqual(endCount, 1)

        // 2. If beginInstall refuses (became busy before swap), endInstall must NOT be called.
        var refusedEndCount = 0
        let okLauncher = MockLauncher()
        let updater2 = makeUpdater(
            appURL: appURL,
            currentVersion: "2.3.0",
            transport: transport,
            extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
            launcher: okLauncher
        )
        do {
            try await updater2.install(
                version: "2.3.1",
                isIdle: { true },
                beginInstall: { false },
                endInstall: { refusedEndCount += 1 }
            )
            XCTFail("Expected .busy when beginInstall refuses")
        } catch let error as MacUpdateError {
            XCTAssertEqual(error, .busy)
        }
        XCTAssertEqual(refusedEndCount, 0)
        XCTAssertTrue(okLauncher.relaunchedURLs.isEmpty)
        XCTAssertEqual(okLauncher.terminateCount, 0)
    }

    @MainActor
    func testMacServicesRefusesShareStartWhileInstalling() async {
        let server = URL(string: "https://chat.example")!
        let service = MacServices(
            origin: server,
            emit: { _ in XCTFail("No share should start while installing") },
            isIdle: { false },
            isInstalling: { true },
            changed: {}
        )
        do {
            _ = try await service.handle("shareStart", ["startId": "s1"])
            XCTFail("Expected shareStart to be refused while installing")
        } catch MacRequestError.busy {
            // expected
        } catch {
            XCTFail("Unexpected error: \(error)")
        }
        XCTAssertFalse(service.active)
    }

    // MARK: - Helpers & Fakes

    @MainActor
    private func makeUpdater(
        appURL: URL,
        currentVersion: String,
        transport: MockTransport = MockTransport(),
        prompter: UpdatePrompter? = nil,
        codeSigning: UpdateCodeSigning? = nil,
        extractor: UpdateExtractor = FakeAppExtractor(bundleID: "dev.noise.Noise", version: "2.3.1"),
        launcher: MockLauncher? = nil,
        swapHandler: @escaping (URL, URL, UpdateStaging.Workspace) throws -> URL = UpdateStaging.swapInPlace
    ) -> MacUpdater {
        let canonical = appURL.resolvingSymlinksInPath().standardizedFileURL
        let parsed = UpdateVersion.parseBundleVersion(currentVersion)!
        let signing = codeSigning ?? MockCodeSigning(
            runningResult: .success(RunningAppIdentity(
                bundleURL: canonical,
                bundleIdentifier: "dev.noise.Noise",
                teamIdentifier: "AB12CD34EF",
                version: parsed
            ))
        )
        let env = MockEnvironment(bundleURL: canonical, shortVersionString: currentVersion)
        return MacUpdater(
            transport: transport,
            prompter: prompter ?? MockPrompter(approved: true),
            codeSigning: signing,
            extractor: extractor,
            launcher: launcher ?? MockLauncher(),
            environment: env,
            swapHandler: swapHandler
        )
    }

    private func makeReleaseJSON(
        tag: String,
        draft: Bool = false,
        prerelease: Bool = false,
        assetName: String = "Noise-macOS-arm64.zip",
        state: String = "uploaded",
        size: Int64 = 1024,
        downloadURL: String? = nil,
        digest: String? = nil
    ) -> Data {
        let resolvedURL = downloadURL ?? "https://github.com/jmpijll/noise/releases/download/\(tag)/\(assetName)"
        var assetDict: [String: Any] = [
            "name": assetName,
            "state": state,
            "size": size,
            "browser_download_url": resolvedURL
        ]
        if let digest {
            assetDict["digest"] = digest
        }
        let payload: [String: Any] = [
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "assets": [assetDict]
        ]
        return try! JSONSerialization.data(withJSONObject: payload, options: [])
    }

    private func createFakeAppBundle(
        in parentDir: URL,
        name: String,
        bundleID: String,
        version: String,
        executableCPU: UInt32 = 0x0100000c,
        minimumSystemVersion: String? = nil
    ) throws -> URL {
        let appURL = parentDir.appendingPathComponent(name, isDirectory: true)
        let macOSDir = appURL.appendingPathComponent("Contents/MacOS", isDirectory: true)
        try FileManager.default.createDirectory(at: macOSDir, withIntermediateDirectories: true)

        var plist: [String: Any] = [
            "CFBundleIdentifier": bundleID,
            "CFBundleShortVersionString": version,
            "CFBundlePackageType": "APPL",
            "CFBundleExecutable": "Noise"
        ]
        if let minimumSystemVersion {
            plist["LSMinimumSystemVersion"] = minimumSystemVersion
        }
        let plistData = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
        try plistData.write(to: appURL.appendingPathComponent("Contents/Info.plist"))

        let execURL = macOSDir.appendingPathComponent("Noise")
        try makeThinMachO(cpuType: executableCPU).write(to: execURL)
        _ = chmod(execURL.path, mode_t(0o755))
        return appURL
    }

    private func makeValidUpdateZipData(in dir: URL, version: String) throws -> (Data, String) {
        let zipURL = dir.appendingPathComponent("payload-\(version)-\(UUID().uuidString).zip")
        try writeSyntheticZip(to: zipURL, entries: [
            SyntheticZipEntry(name: "Noise.app/", data: Data(), unixMode: UInt32(S_IFDIR) | 0o755),
            SyntheticZipEntry(name: "Noise.app/Contents/Info.plist", data: Data("v\(version)".utf8), unixMode: UInt32(S_IFREG) | 0o644)
        ])
        let data = try Data(contentsOf: zipURL)
        let hex = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
        return (data, hex)
    }

    private func makeThinMachO(cpuType: UInt32) -> Data {
        var data = Data()
        appendUInt32LE(&data, 0xfeedfacf) // MH_MAGIC_64
        appendUInt32LE(&data, cpuType)
        appendUInt32LE(&data, 0) // cpusubtype
        appendUInt32LE(&data, 2) // MH_EXECUTE
        appendUInt32LE(&data, 0)
        appendUInt32LE(&data, 0)
        appendUInt32LE(&data, 0)
        appendUInt32LE(&data, 0)
        return data
    }

    private func makeFatMachO(cpuTypes: [UInt32]) -> Data {
        var data = Data()
        appendUInt32BE(&data, 0xcafebabe) // FAT_MAGIC
        appendUInt32BE(&data, UInt32(cpuTypes.count))
        let headerBytes = UInt32(8 + cpuTypes.count * 20)
        var sliceOffset = headerBytes
        let sliceSize: UInt32 = 32
        for cpu in cpuTypes {
            appendUInt32BE(&data, cpu)
            appendUInt32BE(&data, 0)
            appendUInt32BE(&data, sliceOffset)
            appendUInt32BE(&data, sliceSize)
            appendUInt32BE(&data, 12)
            sliceOffset += sliceSize
        }
        for cpu in cpuTypes {
            data.append(makeThinMachO(cpuType: cpu))
        }
        return data
    }

    private struct SyntheticZipEntry {
        let name: String
        let data: Data
        let unixMode: UInt32

        init(name: String, data: Data, unixMode: UInt32 = UInt32(S_IFREG) | 0o644) {
            self.name = name
            self.data = data
            self.unixMode = unixMode
        }
    }

    /// Writes a standards-compliant stored (method 0) ZIP archive for testing `UpdateZipInspector`.
    private func writeSyntheticZip(to url: URL, entries: [SyntheticZipEntry]) throws {
        var archive = Data()
        var centralDirectory = Data()

        for entry in entries {
            let localOffset = UInt32(archive.count)
            let nameData = Data(entry.name.utf8)
            let size = UInt32(entry.data.count)

            // Local file header (30 bytes + name + data)
            appendUInt32LE(&archive, 0x04034b50)
            appendUInt16LE(&archive, 20)
            appendUInt16LE(&archive, 0)
            appendUInt16LE(&archive, 0) // stored
            appendUInt16LE(&archive, 0)
            appendUInt16LE(&archive, 0)
            appendUInt32LE(&archive, 0) // crc32 unused by central directory audit
            appendUInt32LE(&archive, size)
            appendUInt32LE(&archive, size)
            appendUInt16LE(&archive, UInt16(nameData.count))
            appendUInt16LE(&archive, 0)
            archive.append(nameData)
            archive.append(entry.data)

            // Central directory file header (46 bytes + name)
            appendUInt32LE(&centralDirectory, 0x02014b50)
            appendUInt16LE(&centralDirectory, (3 << 8) | 20) // Unix host OS
            appendUInt16LE(&centralDirectory, 20)
            appendUInt16LE(&centralDirectory, 0)
            appendUInt16LE(&centralDirectory, 0) // stored
            appendUInt16LE(&centralDirectory, 0)
            appendUInt16LE(&centralDirectory, 0)
            appendUInt32LE(&centralDirectory, 0)
            appendUInt32LE(&centralDirectory, size)
            appendUInt32LE(&centralDirectory, size)
            appendUInt16LE(&centralDirectory, UInt16(nameData.count))
            appendUInt16LE(&centralDirectory, 0)
            appendUInt16LE(&centralDirectory, 0)
            appendUInt16LE(&centralDirectory, 0)
            appendUInt16LE(&centralDirectory, 0)
            appendUInt32LE(&centralDirectory, entry.unixMode << 16)
            appendUInt32LE(&centralDirectory, localOffset)
            centralDirectory.append(nameData)
        }

        let cdOffset = UInt32(archive.count)
        let cdSize = UInt32(centralDirectory.count)
        archive.append(centralDirectory)

        // End of central directory record (22 bytes)
        appendUInt32LE(&archive, 0x06054b50)
        appendUInt16LE(&archive, 0)
        appendUInt16LE(&archive, 0)
        appendUInt16LE(&archive, UInt16(entries.count))
        appendUInt16LE(&archive, UInt16(entries.count))
        appendUInt32LE(&archive, cdSize)
        appendUInt32LE(&archive, cdOffset)
        appendUInt16LE(&archive, 0)

        try archive.write(to: url)
    }

    private func appendUInt16LE(_ data: inout Data, _ value: UInt16) {
        data.append(UInt8(value & 0xFF))
        data.append(UInt8((value >> 8) & 0xFF))
    }

    private func appendUInt32LE(_ data: inout Data, _ value: UInt32) {
        data.append(UInt8(value & 0xFF))
        data.append(UInt8((value >> 8) & 0xFF))
        data.append(UInt8((value >> 16) & 0xFF))
        data.append(UInt8((value >> 24) & 0xFF))
    }

    private func appendUInt32BE(_ data: inout Data, _ value: UInt32) {
        data.append(UInt8((value >> 24) & 0xFF))
        data.append(UInt8((value >> 16) & 0xFF))
        data.append(UInt8((value >> 8) & 0xFF))
        data.append(UInt8(value & 0xFF))
    }
}

// MARK: - Test Doubles

private final class MockTransport: UpdateTransport, @unchecked Sendable {
    var jsonResponses: [URL: (Int, Data)] = [:]
    var downloadPayload: Data = Data()
    var fetchCount = 0
    var downloadCount = 0

    func fetchJSON(from url: URL, userAgent: String, maxBytes: Int) async throws -> UpdateMetadataResponse {
        fetchCount += 1
        guard let response = jsonResponses[url] else {
            throw MacUpdateError.networkFailure("no mock response for \(url.absoluteString)")
        }
        return (statusCode: response.0, data: response.1)
    }

    func downloadFile(
        from url: URL,
        to destinationURL: URL,
        userAgent: String,
        expectedSize: Int64
    ) async throws -> UpdateDownloadResult {
        downloadCount += 1
        try downloadPayload.write(to: destinationURL, options: .withoutOverwriting)
        let hex = SHA256.hash(data: downloadPayload).map { String(format: "%02x", $0) }.joined()
        return (bytesWritten: Int64(downloadPayload.count), sha256Hex: hex)
    }
}

@MainActor
private final class MockPrompter: UpdatePrompter {
    let approved: Bool
    var callCount = 0

    init(approved: Bool) {
        self.approved = approved
    }

    func confirmUpdate(from currentVersion: String, to targetVersion: String) async -> Bool {
        callCount += 1
        return approved
    }
}

@MainActor
private final class SuspendedPrompter: UpdatePrompter {
    private var promptContinuation: CheckedContinuation<Bool, Never>?
    private var presentedContinuation: CheckedContinuation<Void, Never>?
    private var presented = false

    func confirmUpdate(from currentVersion: String, to targetVersion: String) async -> Bool {
        await withCheckedContinuation { continuation in
            promptContinuation = continuation
            presented = true
            presentedContinuation?.resume()
            presentedContinuation = nil
        }
    }

    func waitUntilPresented() async {
        if presented { return }
        await withCheckedContinuation { continuation in
            presentedContinuation = continuation
        }
    }

    func resume(approved: Bool) {
        promptContinuation?.resume(returning: approved)
        promptContinuation = nil
    }
}

private struct MockCodeSigning: UpdateCodeSigning {
    let runningResult: Result<RunningAppIdentity, Error>
    let candidateError: Error?

    init(runningResult: Result<RunningAppIdentity, Error>, candidateError: Error? = nil) {
        self.runningResult = runningResult
        self.candidateError = candidateError
    }

    func inspectRunningApp(bundleURL: URL) throws -> RunningAppIdentity {
        try runningResult.get()
    }

    func verifyCandidateApp(
        at candidateURL: URL,
        expectedIdentity: RunningAppIdentity,
        expectedVersion: UpdateVersion
    ) async throws {
        _ = try UpdateBundleAuditor.auditCandidateApp(
            at: candidateURL,
            expectedBundleIdentifier: expectedIdentity.bundleIdentifier,
            expectedVersion: expectedVersion
        )
        if let candidateError {
            throw candidateError
        }
    }
}

private struct FakeAppExtractor: UpdateExtractor {
    let bundleID: String
    let version: String

    func extractZip(at zipURL: URL, to destinationDirectory: URL) async throws {
        let appURL = destinationDirectory.appendingPathComponent("Noise.app", isDirectory: true)
        let macOSDir = appURL.appendingPathComponent("Contents/MacOS", isDirectory: true)
        try FileManager.default.createDirectory(at: macOSDir, withIntermediateDirectories: true)

        let plist: [String: Any] = [
            "CFBundleIdentifier": bundleID,
            "CFBundleShortVersionString": version,
            "CFBundlePackageType": "APPL",
            "CFBundleExecutable": "Noise"
        ]
        let plistData = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
        try plistData.write(to: appURL.appendingPathComponent("Contents/Info.plist"))

        var machO = Data()
        for value: UInt32 in [0xfeedfacf, 0x0100000c, 0, 2, 0, 0, 0, 0] {
            machO.append(UInt8(value & 0xFF))
            machO.append(UInt8((value >> 8) & 0xFF))
            machO.append(UInt8((value >> 16) & 0xFF))
            machO.append(UInt8((value >> 24) & 0xFF))
        }
        let execURL = macOSDir.appendingPathComponent("Noise")
        try machO.write(to: execURL)
        _ = chmod(execURL.path, mode_t(0o755))
    }
}

@MainActor
private final class MockLauncher: UpdateAppLauncher {
    var relaunchedURLs: [URL] = []
    var relaunchError: Error?
    var terminateCount = 0
    var onRelaunch: (() -> Void)?
    var onTerminate: (() -> Void)?

    func relaunchApp(at appURL: URL) async throws {
        onRelaunch?()
        relaunchedURLs.append(appURL)
        if let relaunchError {
            throw relaunchError
        }
    }

    func terminateCurrentApp() {
        onTerminate?()
        terminateCount += 1
    }
}

private struct MockEnvironment: UpdateEnvironment {
    let bundleURL: URL
    let shortVersionString: String?
}

final class MacWordingTests: XCTestCase {
    func testUpdateCopyKeepsTheRecoveryStepAndOmitsInternalDetails() {
        let detail = "could not read metadata"
        XCTAssertEqual(MacUpdateError.networkFailure(detail).errorDescription, "Couldn’t reach GitHub. Try again.")
        XCTAssertEqual(MacUpdateError.unsupportedInstallLocation(detail).errorDescription,
                       "Can’t update Noise here. Move it to Applications and try again.")
        XCTAssertTrue(MacUpdateError.relaunchFailed(detail: detail, rolledBack: true)
            .localizedDescription.contains("previous version was restored"))
        XCTAssertTrue(MacUpdateError.rollbackFailed(swapDetail: detail, rollbackDetail: detail, backupPath: "/backup")
            .localizedDescription.contains("/backup"))
    }
}

extension UpdateTests {
    private func releaseList(_ entries: [Data]) -> Data {
        Data(("[" + entries.map { String(decoding: $0, as: UTF8.self) }.joined(separator: ",") + "]").utf8)
    }

    @MainActor
    func testCandidateChecksNewestEligibleOfficialAsset() async throws {
        let transport = MockTransport()
        let dir = try makeTempDir()
        let updater = makeUpdater(appURL: dir, currentVersion: "2.3.0-rc.9", transport: transport)
        transport.jsonResponses[UpdatePolicy.releaseListAPIURL] = (200, releaseList([
            makeReleaseJSON(tag: "v2.3.0-rc.10", prerelease: true),
            makeReleaseJSON(tag: "v2.3.0-rc.2", prerelease: true),
            makeReleaseJSON(tag: "v2.4.0", draft: true),
            makeReleaseJSON(tag: "v2.5.0-rc.1", prerelease: false),
            makeReleaseJSON(tag: "v2.6.0", prerelease: true),
            makeReleaseJSON(tag: "v2.7.0-rc.1", prerelease: true, downloadURL: "https://example.org/a.zip")
        ]))
        let offer = try await updater.check()
        XCTAssertEqual(offer, "2.3.0-rc.10")
        for bad in ["2.0.0-rc.0", "2.0.0-rc.01", "2.0.0-rc.1000", "2.0.0-beta.2", "2.0.0-RC.1",
                    "v2.0.0", "2.0", "65536.0.0", "1.02.3", "2.3.0+build", "2.3.0/..", " 2.3.0"] {
            XCTAssertNil(UpdateVersion.target(bad), bad)
        }
    }

    @MainActor
    func testOnlyCandidateCanInstallCandidateAndRequiresExactTag() async throws {
        let dir = try makeTempDir()
        let app = try createFakeAppBundle(in: dir, name: "Noise.app", bundleID: "dev.noise.Noise", version: "2.3.0-rc.9")
        let name = "2.3.0-rc.10"
        let target = try XCTUnwrap(UpdateVersion.target(name))
        let transport = MockTransport()
        let tag = UpdatePolicy.tagReleaseAPIURL(for: target)
        XCTAssertEqual(tag.lastPathComponent, "v" + name)
        let (zip, digest) = try makeValidUpdateZipData(in: dir, version: name)
        transport.downloadPayload = zip
        transport.jsonResponses[tag] = (200, makeReleaseJSON(tag: "v" + name, prerelease: true,
                                                            size: Int64(zip.count), digest: "sha256:" + digest))
        let stable = makeUpdater(appURL: app, currentVersion: "2.2.0", transport: transport)
        do {
            try await stable.install(version: name, isIdle: { true })
            XCTFail("Stable installed a candidate")
        } catch MacUpdateError.invalidVersion {}
        let candidate = makeUpdater(appURL: app, currentVersion: "2.3.0-rc.9", transport: transport,
                                    extractor: FakeAppExtractor(bundleID: "dev.noise.Noise", version: name))
        try await candidate.install(version: name, isIdle: { true })
        XCTAssertEqual(try UpdateBundleAuditor.readInfoPlist(ofAppAt: app).shortVersionString, name)
        let other = try JSONDecoder().decode(GitHubReleaseResponse.self, from: makeReleaseJSON(tag: "v2.3.0"))
        XCTAssertThrowsError(try UpdatePolicy.validateRelease(other, requiredVersion: target, allowPrerelease: true))
    }

    func testRateLimitedHintOnlyAcceptsANewerVersionOnThisChannel() throws {
        var hints = UpdateHints()
        let running = "2.3.0"
        XCTAssertTrue(MacBridgeMethod.updateHint.needsShown && MacBridgeMethod.updateHint.needsUnlocked)
        XCTAssertThrowsError(try hints.take(["version": "2.4.0", "url": "https://example.org"], current: running, now: 1))
        XCTAssertThrowsError(try hints.take(["version": "https://example.org"], current: running, now: 1))
        XCTAssertFalse(try hints.take(["version": "2.4.0-rc.1"], current: running, now: 1))
        XCTAssertFalse(try hints.take(["version": running], current: running, now: 1))
        XCTAssertTrue(try hints.take(["version": "2.4.0"], current: running, now: 1))
        XCTAssertFalse(try hints.take(["version": "2.5.0"], current: running, now: 300))
        XCTAssertTrue(try hints.take(["version": "2.5.0-rc.2"], current: "2.5.0-rc.1", now: 301))
    }
}
