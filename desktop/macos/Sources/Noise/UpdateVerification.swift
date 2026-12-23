import Darwin
import Foundation
import Security

/// Result of running a system subprocess safely without a shell.
internal struct ProcessResult: Sendable {
    internal let exitCode: Int32
    internal let stdout: String
    internal let stderr: String
}

/// Runs fixed macOS system tools directly (`Process`) without a shell, with clean
/// environment variables, concurrent bounded pipe draining, and a hard timeout.
internal enum UpdateProcessRunner {
    private static let maxCapturedOutputBytes = 256 * 1024

    private final class State: @unchecked Sendable {
        private let lock = NSLock()
        private var stdoutData = Data()
        private var stderrData = Data()
        private var didResume = false
        private var timedOut = false

        func appendStdout(_ chunk: Data) {
            lock.lock()
            defer { lock.unlock() }
            guard stdoutData.count < UpdateProcessRunner.maxCapturedOutputBytes else { return }
            let remaining = UpdateProcessRunner.maxCapturedOutputBytes - stdoutData.count
            stdoutData.append(chunk.prefix(remaining))
        }

        func appendStderr(_ chunk: Data) {
            lock.lock()
            defer { lock.unlock() }
            guard stderrData.count < UpdateProcessRunner.maxCapturedOutputBytes else { return }
            let remaining = UpdateProcessRunner.maxCapturedOutputBytes - stderrData.count
            stderrData.append(chunk.prefix(remaining))
        }

        func markTimedOut() {
            lock.lock()
            timedOut = true
            lock.unlock()
        }

        func claimResume() -> (shouldResume: Bool, timedOut: Bool, stdout: Data, stderr: Data) {
            lock.lock()
            defer { lock.unlock() }
            if didResume {
                return (false, timedOut, Data(), Data())
            }
            didResume = true
            return (true, timedOut, stdoutData, stderrData)
        }
    }

    internal static func run(
        executablePath: String,
        arguments: [String],
        timeout: TimeInterval = UpdatePolicy.processTimeout
    ) async throws -> ProcessResult {
        guard executablePath.hasPrefix("/"),
              !executablePath.contains("\0"),
              !executablePath.contains("..") else {
            throw MacUpdateError.extractionFailed("invalid tool path")
        }
        for arg in arguments {
            guard !arg.contains("\0") else {
                throw MacUpdateError.extractionFailed("subprocess argument contains NUL byte")
            }
        }

        let process = Process()
        process.executableURL = URL(fileURLWithPath: executablePath)
        process.arguments = arguments
        process.environment = [
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "LC_ALL": "C",
            "LANG": "C"
        ]

        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe
        process.standardInput = FileHandle.nullDevice

        let state = State()
        let stdoutHandle = stdoutPipe.fileHandleForReading
        let stderrHandle = stderrPipe.fileHandleForReading

        stdoutHandle.readabilityHandler = { handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
            } else {
                state.appendStdout(data)
            }
        }
        stderrHandle.readabilityHandler = { handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
            } else {
                state.appendStderr(data)
            }
        }

        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                let timeoutWorkItem = DispatchWorkItem {
                    if process.isRunning {
                        state.markTimedOut()
                        process.terminate()
                    }
                }
                DispatchQueue.global(qos: .utility).asyncAfter(
                    deadline: .now() + timeout,
                    execute: timeoutWorkItem
                )

                process.terminationHandler = { proc in
                    timeoutWorkItem.cancel()
                    stdoutHandle.readabilityHandler = nil
                    stderrHandle.readabilityHandler = nil

                    let remainingOut = stdoutHandle.readDataToEndOfFile()
                    if !remainingOut.isEmpty { state.appendStdout(remainingOut) }
                    let remainingErr = stderrHandle.readDataToEndOfFile()
                    if !remainingErr.isEmpty { state.appendStderr(remainingErr) }
                    try? stdoutHandle.close()
                    try? stderrHandle.close()

                    let snapshot = state.claimResume()
                    guard snapshot.shouldResume else { return }
                    if snapshot.timedOut {
                        continuation.resume(
                            throwing: MacUpdateError.extractionFailed("\(executablePath) timed out")
                        )
                        return
                    }
                    let outText = String(decoding: snapshot.stdout, as: UTF8.self)
                    let errText = String(decoding: snapshot.stderr, as: UTF8.self)
                    continuation.resume(
                        returning: ProcessResult(
                            exitCode: proc.terminationStatus,
                            stdout: outText,
                            stderr: errText
                        )
                    )
                }

                do {
                    try process.run()
                } catch {
                    timeoutWorkItem.cancel()
                    stdoutHandle.readabilityHandler = nil
                    stderrHandle.readabilityHandler = nil
                    try? stdoutHandle.close()
                    try? stderrHandle.close()
                    let snapshot = state.claimResume()
                    if snapshot.shouldResume {
                        continuation.resume(
                            throwing: MacUpdateError.extractionFailed(
                                "failed to launch \(executablePath): \(error.localizedDescription)"
                            )
                        )
                    }
                }
            }
        } onCancel: {
            if process.isRunning {
                process.terminate()
            }
        }
    }
}

/// Pure-Swift ZIP Central Directory inspector that validates archive entries
/// before extraction to prevent Zip Slip, zip bombs, special files, and unexpected roots.
internal enum UpdateZipInspector {
    private static let eocdSignature: UInt32 = 0x06054b50
    private static let zip64LocatorSignature: UInt32 = 0x07064b50
    private static let zip64EOCDSignature: UInt32 = 0x06064b50
    private static let centralHeaderSignature: UInt32 = 0x02014b50
    private static let maxCommentSearch = 65_557 // 22 + 65535

    internal struct InspectionSummary: Equatable, Sendable {
        internal let appBundleDirectoryName: String
        internal let entryCount: Int
        internal let totalUncompressedBytes: UInt64
    }

    internal static func inspectArchive(
        at zipURL: URL,
        maxUncompressedBytes: UInt64 = UpdatePolicy.maxUncompressedBytes,
        maxEntries: Int = UpdatePolicy.maxArchiveEntryCount
    ) throws -> InspectionSummary {
        let handle = try FileHandle(forReadingFrom: zipURL)
        defer { try? handle.close() }

        let fileSize = try handle.seekToEnd()
        guard fileSize >= 22 else {
            throw MacUpdateError.unsafeArchive("archive is too small to be a valid ZIP file")
        }

        let tailLength = min(fileSize, UInt64(maxCommentSearch))
        let tailStart = fileSize - tailLength
        try handle.seek(toOffset: tailStart)
        let tailData = try handle.read(upToCount: Int(tailLength)) ?? Data()

        guard let eocdRelative = findEOCD(in: tailData, fileSize: fileSize, tailStart: tailStart) else {
            throw MacUpdateError.unsafeArchive("missing ZIP end-of-central-directory record")
        }
        let eocdFileOffset = tailStart + UInt64(eocdRelative)

        let diskNumber = readUInt16LE(tailData, at: eocdRelative + 4)
        let cdDiskNumber = readUInt16LE(tailData, at: eocdRelative + 6)
        guard diskNumber == 0 && cdDiskNumber == 0 else {
            throw MacUpdateError.unsafeArchive("multi-disk ZIP archives are not supported")
        }

        var entryCount = UInt64(readUInt16LE(tailData, at: eocdRelative + 10))
        var cdSize = UInt64(readUInt32LE(tailData, at: eocdRelative + 12))
        var cdOffset = UInt64(readUInt32LE(tailData, at: eocdRelative + 16))

        if entryCount == 0xFFFF || cdSize == 0xFFFFFFFF || cdOffset == 0xFFFFFFFF {
            guard eocdFileOffset >= 20 else {
                throw MacUpdateError.unsafeArchive("truncated ZIP64 locator")
            }
            try handle.seek(toOffset: eocdFileOffset - 20)
            let locator = try handle.read(upToCount: 20) ?? Data()
            guard locator.count == 20, readUInt32LE(locator, at: 0) == zip64LocatorSignature else {
                throw MacUpdateError.unsafeArchive("missing ZIP64 end-of-central-directory locator")
            }
            let zip64EOCDOffset = readUInt64LE(locator, at: 8)
            guard zip64EOCDOffset + 56 <= eocdFileOffset else {
                throw MacUpdateError.unsafeArchive("invalid ZIP64 EOCD offset")
            }
            try handle.seek(toOffset: zip64EOCDOffset)
            let zip64Header = try handle.read(upToCount: 56) ?? Data()
            guard zip64Header.count == 56, readUInt32LE(zip64Header, at: 0) == zip64EOCDSignature else {
                throw MacUpdateError.unsafeArchive("invalid ZIP64 EOCD header")
            }
            entryCount = readUInt64LE(zip64Header, at: 32)
            cdSize = readUInt64LE(zip64Header, at: 40)
            cdOffset = readUInt64LE(zip64Header, at: 48)
        }

        guard entryCount > 0, entryCount <= UInt64(maxEntries) else {
            throw MacUpdateError.unsafeArchive("archive entry count \(entryCount) is outside allowed bounds")
        }
        guard cdSize <= 64 * 1024 * 1024,
              cdOffset <= fileSize,
              cdSize <= fileSize - cdOffset else {
            throw MacUpdateError.unsafeArchive("central directory bounds exceed archive size")
        }

        try handle.seek(toOffset: cdOffset)
        let cdData = try handle.read(upToCount: Int(cdSize)) ?? Data()
        guard UInt64(cdData.count) == cdSize else {
            throw MacUpdateError.unsafeArchive("could not read full ZIP central directory")
        }

        var cursor = 0
        var totalUncompressed: UInt64 = 0
        var appRootName: String?
        var allEntryPaths: [String] = []
        var symlinkPaths: Set<String> = []

        for _ in 0..<Int(entryCount) {
            guard cursor + 46 <= cdData.count else {
                throw MacUpdateError.unsafeArchive("truncated central directory entry")
            }
            guard readUInt32LE(cdData, at: cursor) == centralHeaderSignature else {
                throw MacUpdateError.unsafeArchive("corrupt central directory header signature")
            }

            let compressionMethod = readUInt16LE(cdData, at: cursor + 10)
            var uncompressedSize = UInt64(readUInt32LE(cdData, at: cursor + 24))
            let compressedSize = UInt64(readUInt32LE(cdData, at: cursor + 20))
            let nameLen = Int(readUInt16LE(cdData, at: cursor + 28))
            let extraLen = Int(readUInt16LE(cdData, at: cursor + 30))
            let commentLen = Int(readUInt16LE(cdData, at: cursor + 32))
            let versionMadeBy = readUInt16LE(cdData, at: cursor + 4)
            let externalAttributes = readUInt32LE(cdData, at: cursor + 38)
            let localHeaderOffset = UInt64(readUInt32LE(cdData, at: cursor + 42))

            let recordEnd = cursor + 46 + nameLen + extraLen + commentLen
            guard recordEnd <= cdData.count else {
                throw MacUpdateError.unsafeArchive("central directory entry overflows directory")
            }

            let nameSlice = cdData[(cursor + 46)..<(cursor + 46 + nameLen)]
            guard let entryName = String(data: Data(nameSlice), encoding: .utf8), !entryName.isEmpty else {
                throw MacUpdateError.unsafeArchive("archive contains non-UTF-8 or empty entry name")
            }

            if uncompressedSize == 0xFFFFFFFF {
                let extraStart = cursor + 46 + nameLen
                let extraSlice = cdData[extraStart..<(extraStart + extraLen)]
                guard let zip64Uncompressed = parseZip64UncompressedSize(
                    extraData: Data(extraSlice),
                    needUncompressed: true,
                    needCompressed: compressedSize == 0xFFFFFFFF
                ) else {
                    throw MacUpdateError.unsafeArchive("missing ZIP64 uncompressed size")
                }
                uncompressedSize = zip64Uncompressed
            }

            let (nextTotal, overflow) = totalUncompressed.addingReportingOverflow(uncompressedSize)
            guard !overflow && nextTotal <= maxUncompressedBytes else {
                throw MacUpdateError.unsafeArchive("uncompressed archive size exceeds safety limit")
            }
            totalUncompressed = nextTotal

            // Validate entry path against traversal, absolute paths, backslashes, NULs, and stray roots.
            guard !entryName.hasPrefix("/"),
                  !entryName.contains("\\"),
                  !entryName.contains("\0") else {
                throw MacUpdateError.unsafeArchive("archive contains unsafe path '\(entryName)'")
            }
            let rawComponents = entryName.split(separator: "/", omittingEmptySubsequences: false)
            for (idx, component) in rawComponents.enumerated() {
                if idx == rawComponents.count - 1 && component.isEmpty {
                    continue // Trailing slash for directory entries.
                }
                guard !component.isEmpty, component != ".", component != ".." else {
                    throw MacUpdateError.unsafeArchive("archive contains path traversal '\(entryName)'")
                }
            }

            guard let firstComponent = rawComponents.first, !firstComponent.isEmpty else {
                throw MacUpdateError.unsafeArchive("archive contains empty root component")
            }
            let rootName = String(firstComponent)

            // Reject special Unix file types (FIFO, char/block devices, sockets) and inspect symlinks.
            let hostOS = versionMadeBy >> 8
            var isSymlinkEntry = false
            if hostOS == 3 || hostOS == 19 { // Unix or macOS
                let unixMode = (externalAttributes >> 16) & 0o170000
                if unixMode != 0 {
                    let allowedModes: Set<UInt32> = [
                        UInt32(S_IFREG),
                        UInt32(S_IFDIR),
                        UInt32(S_IFLNK)
                    ]
                    guard allowedModes.contains(unixMode) else {
                        throw MacUpdateError.unsafeArchive("archive contains disallowed special file '\(entryName)'")
                    }
                    isSymlinkEntry = (unixMode == UInt32(S_IFLNK))
                }
            }

            let normalizedEntryPath = entryName.hasSuffix("/") ? String(entryName.dropLast()) : entryName
            allEntryPaths.append(normalizedEntryPath)

            if isSymlinkEntry {
                symlinkPaths.insert(normalizedEntryPath)
                if compressionMethod == 0 && localHeaderOffset != 0xFFFFFFFF {
                    try verifyStoredSymlinkTarget(
                        in: handle,
                        fileSize: fileSize,
                        localHeaderOffset: localHeaderOffset,
                        entryPath: normalizedEntryPath,
                        uncompressedSize: uncompressedSize,
                        rootName: rootName
                    )
                }
            }

            if rootName == "__MACOSX" {
                cursor = recordEnd
                continue
            }
            guard rootName.hasSuffix(".app"), rootName.count > 4 else {
                throw MacUpdateError.unsafeArchive("archive contains unexpected top-level entry '\(rootName)'")
            }
            if let existing = appRootName {
                guard existing == rootName else {
                    throw MacUpdateError.unsafeArchive("archive contains multiple top-level app bundles")
                }
            } else {
                appRootName = rootName
            }

            cursor = recordEnd
        }

        // Prevent symlink-then-write attacks: no archive entry may extract beneath a symlink entry.
        if !symlinkPaths.isEmpty {
            for entryPath in allEntryPaths {
                let parts = entryPath.split(separator: "/")
                if parts.count <= 1 { continue }
                var prefix = String(parts[0])
                for idx in 1..<(parts.count - 1) {
                    if symlinkPaths.contains(prefix) {
                        throw MacUpdateError.unsafeArchive(
                            "archive writes through symlink path '\(prefix)'"
                        )
                    }
                    prefix += "/\(parts[idx])"
                }
                if symlinkPaths.contains(prefix) {
                    throw MacUpdateError.unsafeArchive(
                        "archive writes through symlink path '\(prefix)'"
                    )
                }
            }
        }

        guard let foundAppRoot = appRootName else {
            throw MacUpdateError.unsafeArchive("archive does not contain an .app bundle")
        }

        return InspectionSummary(
            appBundleDirectoryName: foundAppRoot,
            entryCount: Int(entryCount),
            totalUncompressedBytes: totalUncompressed
        )
    }

    /// Reads an uncompressed (method 0) symlink entry's target from its local file header
    /// and verifies it stays strictly within the `.app` bundle root before extraction.
    private static func verifyStoredSymlinkTarget(
        in handle: FileHandle,
        fileSize: UInt64,
        localHeaderOffset: UInt64,
        entryPath: String,
        uncompressedSize: UInt64,
        rootName: String
    ) throws {
        guard uncompressedSize > 0 && uncompressedSize <= UInt64(PATH_MAX) else {
            throw MacUpdateError.unsafeArchive("invalid symlink target length for '\(entryPath)'")
        }
        guard localHeaderOffset + 30 <= fileSize else {
            throw MacUpdateError.unsafeArchive("truncated local header for symlink '\(entryPath)'")
        }
        try handle.seek(toOffset: localHeaderOffset)
        let localHeader = try handle.read(upToCount: 30) ?? Data()
        guard localHeader.count == 30, readUInt32LE(localHeader, at: 0) == 0x04034b50 else {
            throw MacUpdateError.unsafeArchive("invalid local header signature for symlink '\(entryPath)'")
        }
        let localNameLen = UInt64(readUInt16LE(localHeader, at: 26))
        let localExtraLen = UInt64(readUInt16LE(localHeader, at: 28))
        let dataOffset = localHeaderOffset + 30 + localNameLen + localExtraLen
        guard dataOffset + uncompressedSize <= fileSize else {
            throw MacUpdateError.unsafeArchive("truncated symlink payload for '\(entryPath)'")
        }
        try handle.seek(toOffset: dataOffset)
        let targetData = try handle.read(upToCount: Int(uncompressedSize)) ?? Data()
        guard let target = String(data: targetData, encoding: .utf8),
              !target.isEmpty,
              !target.contains("\0"),
              !target.hasPrefix("/") else {
            throw MacUpdateError.unsafeArchive("unsafe symlink target in '\(entryPath)'")
        }

        // Resolve relative target against the symlink's parent directory inside the archive.
        var stack = entryPath.split(separator: "/").dropLast().map(String.init)
        for part in target.split(separator: "/", omittingEmptySubsequences: true) {
            if part == "." { continue }
            if part == ".." {
                guard stack.count > 1 else {
                    throw MacUpdateError.unsafeArchive("symlink '\(entryPath)' escapes archive bundle root")
                }
                stack.removeLast()
            } else {
                stack.append(String(part))
            }
        }
        guard stack.first == rootName else {
            throw MacUpdateError.unsafeArchive("symlink '\(entryPath)' escapes archive bundle root")
        }
    }

    private static func findEOCD(in data: Data, fileSize: UInt64, tailStart: UInt64) -> Int? {
        guard data.count >= 22 else { return nil }
        var offset = data.count - 22
        while offset >= 0 {
            if readUInt32LE(data, at: offset) == eocdSignature {
                let commentLength = Int(readUInt16LE(data, at: offset + 20))
                if tailStart + UInt64(offset + 22 + commentLength) == fileSize {
                    return offset
                }
            }
            if offset == 0 { break }
            offset -= 1
        }
        return nil
    }

    private static func parseZip64UncompressedSize(
        extraData: Data,
        needUncompressed: Bool,
        needCompressed: Bool
    ) -> UInt64? {
        var pos = 0
        while pos + 4 <= extraData.count {
            let headerID = readUInt16LE(extraData, at: pos)
            let fieldSize = Int(readUInt16LE(extraData, at: pos + 2))
            let payloadStart = pos + 4
            let payloadEnd = payloadStart + fieldSize
            guard payloadEnd <= extraData.count else { return nil }
            if headerID == 0x0001 {
                if needUncompressed && fieldSize >= 8 {
                    _ = needCompressed
                    return readUInt64LE(extraData, at: payloadStart)
                }
            }
            pos = payloadEnd
        }
        return nil
    }

    private static func readUInt16LE(_ data: Data, at offset: Int) -> UInt16 {
        UInt16(data[offset]) | (UInt16(data[offset + 1]) << 8)
    }

    private static func readUInt32LE(_ data: Data, at offset: Int) -> UInt32 {
        UInt32(data[offset])
            | (UInt32(data[offset + 1]) << 8)
            | (UInt32(data[offset + 2]) << 16)
            | (UInt32(data[offset + 3]) << 24)
    }

    private static func readUInt64LE(_ data: Data, at offset: Int) -> UInt64 {
        let low = UInt64(readUInt32LE(data, at: offset))
        let high = UInt64(readUInt32LE(data, at: offset + 4))
        return low | (high << 32)
    }
}

/// Pure-Swift Mach-O header checker confirming an executable contains an `arm64` slice.
internal enum UpdateMachOInspector {
    private static let mhMagic64: UInt32 = 0xfeedfacf
    private static let fatMagic: UInt32 = 0xcafebabe
    private static let fatMagic64: UInt32 = 0xcafebabf
    private static let cpuTypeARM64: UInt32 = 0x0100000c

    internal static func containsARM64Slice(at executableURL: URL) throws -> Bool {
        let handle = try FileHandle(forReadingFrom: executableURL)
        defer { try? handle.close() }

        let fileSize = try handle.seekToEnd()
        guard fileSize >= 16 else { return false }

        try handle.seek(toOffset: 0)
        let header = try handle.read(upToCount: 8) ?? Data()
        guard header.count == 8 else { return false }

        let magicLE = readUInt32LE(header, at: 0)
        if magicLE == mhMagic64 {
            let cpuType = readUInt32LE(header, at: 4)
            return cpuType == cpuTypeARM64
        }

        let magicBE = readUInt32BE(header, at: 0)
        if magicBE == fatMagic || magicBE == fatMagic64 {
            let archCount = Int(readUInt32BE(header, at: 4))
            guard archCount >= 1 && archCount <= 32 else { return false }
            let entrySize = (magicBE == fatMagic) ? 20 : 32
            let tableBytes = archCount * entrySize
            guard UInt64(8 + tableBytes) <= fileSize else { return false }

            let table = try handle.read(upToCount: tableBytes) ?? Data()
            guard table.count == tableBytes else { return false }

            for idx in 0..<archCount {
                let base = idx * entrySize
                let cpuType = readUInt32BE(table, at: base)
                let sliceOffset: UInt64
                let sliceSize: UInt64
                if magicBE == fatMagic {
                    sliceOffset = UInt64(readUInt32BE(table, at: base + 8))
                    sliceSize = UInt64(readUInt32BE(table, at: base + 12))
                } else {
                    sliceOffset = readUInt64BE(table, at: base + 8)
                    sliceSize = readUInt64BE(table, at: base + 16)
                }
                guard sliceSize > 0,
                      sliceOffset <= fileSize,
                      sliceSize <= fileSize - sliceOffset else {
                    return false
                }
                if cpuType == cpuTypeARM64 {
                    return true
                }
            }
        }
        return false
    }

    private static func readUInt32LE(_ data: Data, at offset: Int) -> UInt32 {
        UInt32(data[offset])
            | (UInt32(data[offset + 1]) << 8)
            | (UInt32(data[offset + 2]) << 16)
            | (UInt32(data[offset + 3]) << 24)
    }

    private static func readUInt32BE(_ data: Data, at offset: Int) -> UInt32 {
        (UInt32(data[offset]) << 24)
            | (UInt32(data[offset + 1]) << 16)
            | (UInt32(data[offset + 2]) << 8)
            | UInt32(data[offset + 3])
    }

    private static func readUInt64BE(_ data: Data, at offset: Int) -> UInt64 {
        let high = UInt64(readUInt32BE(data, at: offset))
        let low = UInt64(readUInt32BE(data, at: offset + 4))
        return (high << 32) | low
    }
}

/// Audits an extracted `.app` bundle on disk without following symlinks and reads
/// `Info.plist` directly from disk (avoiding `Bundle` cache pollution).
internal enum UpdateBundleAuditor {
    internal struct InfoPlistMetadata: Equatable, Sendable {
        internal let bundleIdentifier: String
        internal let shortVersionString: String
        internal let executableName: String
        internal let minimumSystemVersion: String?
    }

    /// Locates the single top-level `.app` real directory inside `extractDirURL`.
    internal static func locateSingleAppBundle(in extractDirURL: URL) throws -> URL {
        let entries = try FileManager.default.contentsOfDirectory(
            at: extractDirURL,
            includingPropertiesForKeys: nil,
            options: []
        )
        var foundApps: [URL] = []
        for entry in entries {
            let name = entry.lastPathComponent
            if name == "__MACOSX" { continue }
            guard name.hasSuffix(".app") else {
                throw MacUpdateError.bundleAuditFailed("unexpected top-level item '\(name)' in extracted archive")
            }
            var st = stat()
            guard lstat(entry.path, &st) == 0 else {
                throw MacUpdateError.bundleAuditFailed("could not inspect extracted bundle")
            }
            guard (st.st_mode & S_IFMT) == S_IFDIR else {
                throw MacUpdateError.bundleAuditFailed("extracted .app is not a real directory")
            }
            foundApps.append(entry)
        }
        guard foundApps.count == 1, let appURL = foundApps.first else {
            throw MacUpdateError.bundleAuditFailed("expected exactly one .app bundle, found \(foundApps.count)")
        }
        return appURL
    }

    /// Reads `Contents/Info.plist` directly without using `Foundation.Bundle`.
    internal static func readInfoPlist(ofAppAt appURL: URL) throws -> InfoPlistMetadata {
        let infoURL = appURL
            .appendingPathComponent("Contents", isDirectory: true)
            .appendingPathComponent("Info.plist", isDirectory: false)
        var st = stat()
        guard lstat(infoURL.path, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else {
            throw MacUpdateError.bundleAuditFailed("missing or invalid Contents/Info.plist")
        }
        let data = try Data(contentsOf: infoURL)
        guard let plist = try PropertyListSerialization.propertyList(
            from: data,
            options: [],
            format: nil
        ) as? [String: Any] else {
            throw MacUpdateError.bundleAuditFailed("Contents/Info.plist is not a valid dictionary")
        }
        if let packageType = plist["CFBundlePackageType"] as? String, packageType != "APPL" {
            throw MacUpdateError.bundleAuditFailed("unexpected CFBundlePackageType '\(packageType)'")
        }
        guard let bundleID = plist["CFBundleIdentifier"] as? String,
              UpdatePolicy.isValidBundleIdentifier(bundleID) else {
            throw MacUpdateError.bundleAuditFailed("missing or invalid CFBundleIdentifier")
        }
        guard let shortVersion = plist["CFBundleShortVersionString"] as? String,
              !shortVersion.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw MacUpdateError.bundleAuditFailed("missing CFBundleShortVersionString")
        }
        guard let executableName = plist["CFBundleExecutable"] as? String,
              UpdatePolicy.isValidExecutableName(executableName) else {
            throw MacUpdateError.bundleAuditFailed("missing or unsafe CFBundleExecutable")
        }
        let minSystemVersion = (plist["LSMinimumSystemVersion"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return InfoPlistMetadata(
            bundleIdentifier: bundleID,
            shortVersionString: shortVersion.trimmingCharacters(in: .whitespacesAndNewlines),
            executableName: executableName,
            minimumSystemVersion: (minSystemVersion?.isEmpty == false) ? minSystemVersion : nil
        )
    }

    /// Performs a full structural, symlink-containment, Info.plist, version, and arm64
    /// Mach-O audit on a staged candidate `.app` bundle.
    internal static func auditCandidateApp(
        at appURL: URL,
        expectedBundleIdentifier: String,
        expectedVersion: UpdateVersion
    ) throws -> InfoPlistMetadata {
        var rootStat = stat()
        guard lstat(appURL.path, &rootStat) == 0, (rootStat.st_mode & S_IFMT) == S_IFDIR else {
            throw MacUpdateError.bundleAuditFailed("candidate bundle is not a directory")
        }

        let canonicalRootURL = appURL.resolvingSymlinksInPath().standardizedFileURL
        let canonicalRoot = canonicalRootURL.path
        let rootPrefix = canonicalRoot.hasSuffix("/") ? canonicalRoot : canonicalRoot + "/"

        // Walk the canonical bundle tree without traversing symlinks, ensuring every symlink
        // (and its final resolved target) stays strictly inside the bundle and no special files exist.
        var stack: [URL] = [canonicalRootURL]
        var visitedEntries = 0
        while let dir = stack.popLast() {
            let children = try FileManager.default.contentsOfDirectory(
                at: dir,
                includingPropertiesForKeys: nil,
                options: []
            )
            for child in children {
                visitedEntries += 1
                guard visitedEntries <= UpdatePolicy.maxArchiveEntryCount else {
                    throw MacUpdateError.bundleAuditFailed("candidate bundle exceeds file count limit")
                }
                var childStat = stat()
                guard lstat(child.path, &childStat) == 0 else {
                    throw MacUpdateError.bundleAuditFailed("failed to inspect \(child.lastPathComponent)")
                }
                let fileType = childStat.st_mode & S_IFMT
                switch fileType {
                case S_IFDIR:
                    stack.append(child)
                case S_IFREG:
                    break
                case S_IFLNK:
                    let destination = try readSymlinkTarget(at: child.path)
                    let resolvedURL: URL
                    if destination.hasPrefix("/") {
                        resolvedURL = URL(fileURLWithPath: destination).standardizedFileURL
                    } else {
                        resolvedURL = child.deletingLastPathComponent()
                            .appendingPathComponent(destination)
                            .standardizedFileURL
                    }
                    let resolvedPath = resolvedURL.path
                    guard resolvedPath == canonicalRoot || resolvedPath.hasPrefix(rootPrefix) else {
                        throw MacUpdateError.bundleAuditFailed(
                            "symlink '\(child.lastPathComponent)' escapes app bundle"
                        )
                    }
                    let finalTarget = resolvedURL.resolvingSymlinksInPath().standardizedFileURL.path
                    guard finalTarget == canonicalRoot || finalTarget.hasPrefix(rootPrefix) else {
                        throw MacUpdateError.bundleAuditFailed(
                            "symlink chain '\(child.lastPathComponent)' escapes app bundle"
                        )
                    }
                default:
                    throw MacUpdateError.bundleAuditFailed(
                        "bundle contains disallowed special file '\(child.lastPathComponent)'"
                    )
                }
            }
        }

        let info = try readInfoPlist(ofAppAt: appURL)
        guard info.bundleIdentifier == expectedBundleIdentifier else {
            throw MacUpdateError.bundleAuditFailed(
                "bundle identifier '\(info.bundleIdentifier)' did not match '\(expectedBundleIdentifier)'"
            )
        }
        guard let candidateVersion = UpdateVersion.parseCanonicalStable(info.shortVersionString),
              candidateVersion == expectedVersion else {
            throw MacUpdateError.bundleAuditFailed(
                "bundle version '\(info.shortVersionString)' did not match expected '\(expectedVersion.canonicalCore)'"
            )
        }
        if let minOS = info.minimumSystemVersion,
           let requiredOS = parseOperatingSystemVersion(minOS),
           !ProcessInfo.processInfo.isOperatingSystemAtLeast(requiredOS)
        {
            throw MacUpdateError.bundleAuditFailed(
                "update requires macOS \(minOS) or newer"
            )
        }

        let executableURL = appURL
            .appendingPathComponent("Contents", isDirectory: true)
            .appendingPathComponent("MacOS", isDirectory: true)
            .appendingPathComponent(info.executableName, isDirectory: false)
        var execStat = stat()
        guard lstat(executableURL.path, &execStat) == 0, (execStat.st_mode & S_IFMT) == S_IFREG else {
            throw MacUpdateError.bundleAuditFailed("main executable is missing or not a regular file")
        }
        guard (execStat.st_mode & (S_IXUSR | S_IXGRP | S_IXOTH)) != 0 else {
            throw MacUpdateError.bundleAuditFailed("main executable is not marked executable")
        }
        let hasARM64 = try UpdateMachOInspector.containsARM64Slice(at: executableURL)
        guard hasARM64 else {
            throw MacUpdateError.bundleAuditFailed("main executable does not contain an arm64 slice")
        }

        // Verify any nested helper executables (e.g. Contents/Helpers/noise-mac-publish)
        // are regular arm64 Mach-O binaries.
        for helperURL in try nestedExecutableURLs(in: appURL, excludingMainExecutable: executableURL) {
            let helperARM64 = try UpdateMachOInspector.containsARM64Slice(at: helperURL)
            guard helperARM64 else {
                throw MacUpdateError.bundleAuditFailed(
                    "nested executable '\(helperURL.lastPathComponent)' does not contain an arm64 slice"
                )
            }
        }

        return info
    }

    /// Returns regular executable files inside `Contents/Helpers` and `Contents/MacOS`
    /// (excluding the main executable already verified).
    internal static func nestedExecutableURLs(
        in appURL: URL,
        excludingMainExecutable mainExecutableURL: URL? = nil
    ) throws -> [URL] {
        let excludedPath = mainExecutableURL?.resolvingSymlinksInPath().standardizedFileURL.path
        let subdirs = [
            appURL.appendingPathComponent("Contents/Helpers", isDirectory: true),
            appURL.appendingPathComponent("Contents/MacOS", isDirectory: true)
        ]
        var result: [URL] = []
        for dir in subdirs {
            var dirStat = stat()
            guard lstat(dir.path, &dirStat) == 0, (dirStat.st_mode & S_IFMT) == S_IFDIR else {
                continue
            }
            let children = try FileManager.default.contentsOfDirectory(
                at: dir,
                includingPropertiesForKeys: nil,
                options: []
            )
            for child in children {
                var childStat = stat()
                guard lstat(child.path, &childStat) == 0,
                      (childStat.st_mode & S_IFMT) == S_IFREG,
                      (childStat.st_mode & (S_IXUSR | S_IXGRP | S_IXOTH)) != 0 else {
                    continue
                }
                let canonicalPath = child.resolvingSymlinksInPath().standardizedFileURL.path
                if let excludedPath, canonicalPath == excludedPath {
                    continue
                }
                result.append(child)
            }
        }
        return result
    }

    private static func parseOperatingSystemVersion(_ raw: String) -> OperatingSystemVersion? {
        let parts = raw.split(separator: ".", omittingEmptySubsequences: false)
        guard (1...3).contains(parts.count) else { return nil }
        var values: [Int] = []
        for part in parts {
            guard !part.isEmpty, let num = Int(part), num >= 0 else { return nil }
            values.append(num)
        }
        let major = values[0]
        let minor = values.count > 1 ? values[1] : 0
        let patch = values.count > 2 ? values[2] : 0
        return OperatingSystemVersion(majorVersion: major, minorVersion: minor, patchVersion: patch)
    }

    private static func readSymlinkTarget(at path: String) throws -> String {
        var buffer = [CChar](repeating: 0, count: Int(PATH_MAX) + 1)
        let length = readlink(path, &buffer, Int(PATH_MAX))
        guard length >= 0 else {
            throw MacUpdateError.bundleAuditFailed("could not read symlink target")
        }
        buffer[length] = 0
        return String(cString: buffer)
    }
}

/// Abstraction for inspecting the running app's code signature and verifying
/// candidate bundles (Apple Developer ID, Team ID, Bundle ID, nested code, Gatekeeper).
internal protocol UpdateCodeSigning: Sendable {
    func inspectRunningApp(bundleURL: URL) throws -> RunningAppIdentity
    func verifyCandidateApp(
        at candidateURL: URL,
        expectedIdentity: RunningAppIdentity,
        expectedVersion: UpdateVersion
    ) async throws
}

/// Real macOS Security.framework + Gatekeeper (`spctl`) verifier.
internal struct SystemUpdateCodeSignVerifier: UpdateCodeSigning {
    private static let linkerSignedFlag: UInt32 = 0x20000

    internal func inspectRunningApp(bundleURL: URL) throws -> RunningAppIdentity {
        let resolvedURL = bundleURL.resolvingSymlinksInPath().standardizedFileURL
        guard resolvedURL.pathExtension == "app" else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("not running from an .app bundle")
        }
        if UpdatePolicy.isAppTranslocatedPath(resolvedURL.path) {
            throw MacUpdateError.unsupportedInstallLocation("move Noise to Applications before updating")
        }

        var selfCode: SecCode?
        let copySelfStatus = SecCodeCopySelf(SecCSFlags(), &selfCode)
        guard copySelfStatus == errSecSuccess, let dynamicCode = selfCode else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("unable to inspect running app signature")
        }

        var staticCodeRef: SecStaticCode?
        let staticStatus = SecCodeCopyStaticCode(dynamicCode, SecCSFlags(), &staticCodeRef)
        guard staticStatus == errSecSuccess, let staticCode = staticCodeRef else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("unable to locate signed app on disk")
        }

        // Cross-check the kernel's signed bundle path against Bundle.main.bundleURL.
        var codePathRef: CFURL?
        let pathStatus = SecCodeCopyPath(staticCode, SecCSFlags(), &codePathRef)
        guard pathStatus == errSecSuccess, let codeURL = codePathRef as URL? else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("unable to determine signed bundle path")
        }
        let canonicalCodeURL = codeURL.resolvingSymlinksInPath().standardizedFileURL
        guard canonicalCodeURL.path == resolvedURL.path else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("running bundle path mismatch")
        }

        let info = try copySigningInfo(from: staticCode, isRunningApp: true)

        // Reject ad-hoc, linker-signed, or unsigned dev builds immediately.
        guard !info.isAdHoc, !info.isLinkerSigned else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("ad-hoc or unsigned dev build")
        }
        guard let teamID = info.teamIdentifier, UpdatePolicy.isValidTeamIdentifier(teamID) else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("missing Apple Developer Team ID")
        }
        guard let signingID = info.signingIdentifier, UpdatePolicy.isValidBundleIdentifier(signingID) else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("missing signing bundle identifier")
        }

        // Require official Apple Developer ID Application certificate on the running app.
        let reqString = try UpdatePolicy.developerIDRequirementString(
            bundleIdentifier: signingID,
            teamIdentifier: teamID
        )
        let requirement = try makeRequirement(reqString, isRunningApp: true)

        var dynamicError: Unmanaged<CFError>?
        let dynamicValid = SecCodeCheckValidityWithErrors(
            dynamicCode,
            SecCSFlags(),
            requirement,
            &dynamicError
        )
        guard dynamicValid == errSecSuccess else {
            let detail = describeCFError(dynamicError?.takeRetainedValue(), status: dynamicValid)
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild(
                "running app is not signed with Apple Developer ID (\(detail))"
            )
        }

        let strictFlags = SecCSFlags(
            rawValue: UInt32(kSecCSCheckAllArchitectures)
                | UInt32(kSecCSCheckNestedCode)
                | UInt32(kSecCSStrictValidate)
                | UInt32(kSecCSRestrictSymlinks)
                | UInt32(kSecCSRestrictToAppLike)
        )
        var staticError: Unmanaged<CFError>?
        let staticValid = SecStaticCodeCheckValidityWithErrors(
            staticCode,
            strictFlags,
            requirement,
            &staticError
        )
        guard staticValid == errSecSuccess else {
            let detail = describeCFError(staticError?.takeRetainedValue(), status: staticValid)
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild(
                "on-disk app signature is invalid (\(detail))"
            )
        }

        let plist = try UpdateBundleAuditor.readInfoPlist(ofAppAt: canonicalCodeURL)
        guard plist.bundleIdentifier == signingID else {
            throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild(
                "Info.plist bundle identifier does not match code signature"
            )
        }
        guard let currentVersion = UpdateVersion.parseBundleVersion(plist.shortVersionString) else {
            throw MacUpdateError.invalidBundleVersion
        }

        return RunningAppIdentity(
            bundleURL: canonicalCodeURL,
            bundleIdentifier: signingID,
            teamIdentifier: teamID,
            version: currentVersion
        )
    }

    internal func verifyCandidateApp(
        at candidateURL: URL,
        expectedIdentity: RunningAppIdentity,
        expectedVersion: UpdateVersion
    ) async throws {
        // 1. Audit filesystem structure, symlink containment, Info.plist, exact version, and arm64 Mach-O.
        _ = try UpdateBundleAuditor.auditCandidateApp(
            at: candidateURL,
            expectedBundleIdentifier: expectedIdentity.bundleIdentifier,
            expectedVersion: expectedVersion
        )

        // 2. Verify Apple Developer ID signature, exact Team ID, exact Bundle ID, and nested code via Security.framework.
        var staticCodeRef: SecStaticCode?
        let createStatus = SecStaticCodeCreateWithPath(candidateURL as CFURL, SecCSFlags(), &staticCodeRef)
        guard createStatus == errSecSuccess, let staticCode = staticCodeRef else {
            throw MacUpdateError.codeSigningFailed("could not inspect candidate code signature (status \(createStatus))")
        }

        let reqString = try UpdatePolicy.developerIDRequirementString(
            bundleIdentifier: expectedIdentity.bundleIdentifier,
            teamIdentifier: expectedIdentity.teamIdentifier
        )
        let requirement = try makeRequirement(reqString, isRunningApp: false)

        let strictFlags = SecCSFlags(
            rawValue: UInt32(kSecCSCheckAllArchitectures)
                | UInt32(kSecCSCheckNestedCode)
                | UInt32(kSecCSStrictValidate)
                | UInt32(kSecCSRestrictSymlinks)
                | UInt32(kSecCSRestrictToAppLike)
        )
        var cfError: Unmanaged<CFError>?
        let validStatus = SecStaticCodeCheckValidityWithErrors(
            staticCode,
            strictFlags,
            requirement,
            &cfError
        )
        guard validStatus == errSecSuccess else {
            let detail = describeCFError(cfError?.takeRetainedValue(), status: validStatus)
            throw MacUpdateError.codeSigningFailed(detail)
        }

        let info = try copySigningInfo(from: staticCode, isRunningApp: false)
        guard !info.isAdHoc, !info.isLinkerSigned else {
            throw MacUpdateError.codeSigningFailed("candidate is ad-hoc or linker-signed")
        }
        guard info.hasHardenedRuntime else {
            throw MacUpdateError.codeSigningFailed("candidate does not enable Hardened Runtime")
        }
        guard info.teamIdentifier == expectedIdentity.teamIdentifier else {
            throw MacUpdateError.codeSigningFailed("candidate Team ID does not match running app")
        }
        guard info.signingIdentifier == expectedIdentity.bundleIdentifier else {
            throw MacUpdateError.codeSigningFailed("candidate Bundle ID does not match running app")
        }
        guard info.certificateCount > 0 else {
            throw MacUpdateError.codeSigningFailed("candidate signing certificate chain is empty")
        }

        // 2b. Verify every nested executable (e.g. Contents/Helpers/noise-mac-publish) is
        //     signed by the exact same Apple Developer ID Team ID with Hardened Runtime.
        let nestedReqString = try UpdatePolicy.developerIDRequirementString(
            bundleIdentifier: nil,
            teamIdentifier: expectedIdentity.teamIdentifier
        )
        let nestedRequirement = try makeRequirement(nestedReqString, isRunningApp: false)
        let nestedFlags = SecCSFlags(
            rawValue: UInt32(kSecCSCheckAllArchitectures)
                | UInt32(kSecCSStrictValidate)
        )
        let auditedInfo = try UpdateBundleAuditor.readInfoPlist(ofAppAt: candidateURL)
        let mainExecURL = candidateURL
            .appendingPathComponent("Contents/MacOS", isDirectory: true)
            .appendingPathComponent(auditedInfo.executableName, isDirectory: false)
        for nestedURL in try UpdateBundleAuditor.nestedExecutableURLs(
            in: candidateURL,
            excludingMainExecutable: mainExecURL
        ) {
            var nestedCodeRef: SecStaticCode?
            let nestedCreate = SecStaticCodeCreateWithPath(nestedURL as CFURL, SecCSFlags(), &nestedCodeRef)
            guard nestedCreate == errSecSuccess, let nestedCode = nestedCodeRef else {
                throw MacUpdateError.codeSigningFailed(
                    "could not inspect nested code '\(nestedURL.lastPathComponent)'"
                )
            }
            var nestedErr: Unmanaged<CFError>?
            let nestedStatus = SecStaticCodeCheckValidityWithErrors(
                nestedCode,
                nestedFlags,
                nestedRequirement,
                &nestedErr
            )
            guard nestedStatus == errSecSuccess else {
                let detail = describeCFError(nestedErr?.takeRetainedValue(), status: nestedStatus)
                throw MacUpdateError.codeSigningFailed(
                    "nested code '\(nestedURL.lastPathComponent)' failed signing check (\(detail))"
                )
            }
            let nestedInfo = try copySigningInfo(from: nestedCode, isRunningApp: false)
            guard !nestedInfo.isAdHoc,
                  !nestedInfo.isLinkerSigned,
                  nestedInfo.hasHardenedRuntime,
                  nestedInfo.teamIdentifier == expectedIdentity.teamIdentifier else {
                throw MacUpdateError.codeSigningFailed(
                    "nested code '\(nestedURL.lastPathComponent)' signing flags or Team ID invalid"
                )
            }
        }

        // 3. Verify Apple Gatekeeper assessment and notarization (`source=Notarized Developer ID`).
        let safePath = try UpdatePolicy.validateSafeSubprocessPath(candidateURL)
        let spctlResult = try await UpdateProcessRunner.run(
            executablePath: "/usr/sbin/spctl",
            arguments: ["--assess", "--type", "execute", "--verbose=4", safePath],
            timeout: 30
        )
        try UpdatePolicy.validateGatekeeperOutput(
            exitCode: spctlResult.exitCode,
            stdout: spctlResult.stdout,
            stderr: spctlResult.stderr,
            expectedTeamIdentifier: expectedIdentity.teamIdentifier
        )
    }

    private struct SigningInfo {
        let signingIdentifier: String?
        let teamIdentifier: String?
        let isAdHoc: Bool
        let isLinkerSigned: Bool
        let hasHardenedRuntime: Bool
        let certificateCount: Int
    }

    private func copySigningInfo(from staticCode: SecStaticCode, isRunningApp: Bool) throws -> SigningInfo {
        var infoRef: CFDictionary?
        let flags = SecCSFlags(rawValue: UInt32(kSecCSSigningInformation))
        let status = SecCodeCopySigningInformation(staticCode, flags, &infoRef)
        guard status == errSecSuccess, let dict = infoRef as? [String: Any] else {
            if isRunningApp {
                throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("could not read code signing metadata")
            }
            throw MacUpdateError.codeSigningFailed("could not read candidate signing metadata (status \(status))")
        }

        let rawFlags = (dict[kSecCodeInfoFlags as String] as? NSNumber)?.uint32Value ?? 0
        let sigFlags = SecCodeSignatureFlags(rawValue: rawFlags)
        let certificates = dict[kSecCodeInfoCertificates as String] as? [Any] ?? []

        return SigningInfo(
            signingIdentifier: dict[kSecCodeInfoIdentifier as String] as? String,
            teamIdentifier: dict[kSecCodeInfoTeamIdentifier as String] as? String,
            isAdHoc: sigFlags.contains(.adhoc),
            isLinkerSigned: (rawFlags & Self.linkerSignedFlag) != 0,
            hasHardenedRuntime: sigFlags.contains(.runtime),
            certificateCount: certificates.count
        )
    }

    private func makeRequirement(_ requirementString: String, isRunningApp: Bool) throws -> SecRequirement {
        var requirement: SecRequirement?
        var errorRef: Unmanaged<CFError>?
        let status = SecRequirementCreateWithStringAndErrors(
            requirementString as CFString,
            SecCSFlags(),
            &errorRef,
            &requirement
        )
        guard status == errSecSuccess, let requirement else {
            let detail = describeCFError(errorRef?.takeRetainedValue(), status: status)
            if isRunningApp {
                throw MacUpdateError.updatesDisabledForUnsignedOrAdHocBuild("invalid signing requirement (\(detail))")
            }
            throw MacUpdateError.codeSigningFailed("invalid signing requirement (\(detail))")
        }
        return requirement
    }

    private func describeCFError(_ error: CFError?, status: OSStatus) -> String {
        if let error {
            return (error as Error).localizedDescription
        }
        return "OSStatus \(status)"
    }
}
