import Darwin
import Foundation
import Security

enum BackupError: Error, Equatable {
    case invalidFile, wrongPassphrase, weakPassphrase, mismatch, tooLong
    case expired, noIdentity, saveFailed, restoreFailed, helperFailed
}

/// A single-use request. The only copy handed to the subprocess is its stdin.
// Frame storage is immutable after init and wiped on final release.
final class BackupRequest: @unchecked Sendable {
    enum Operation: UInt8 { case check, export, restore }
    static let maximumFile = 4096
    let operation: Operation
    private let frame: NSMutableData

    init(_ operation: Operation, passphrase: String = "", body: Data) throws {
        let n = passphrase.utf8.count
        guard n <= 1024 else { throw BackupError.tooLong }
        guard body.count <= Self.maximumFile else { throw BackupError.invalidFile }
        self.operation = operation
        frame = NSMutableData(length: 3 + n + body.count)!
        let bytes = frame.mutableBytes.assumingMemoryBound(to: UInt8.self)
        bytes[0] = operation.rawValue
        bytes[1] = UInt8(n >> 8)
        bytes[2] = UInt8(n & 255)
        for (i, byte) in passphrase.utf8.enumerated() { bytes[3 + i] = byte }
        body.copyBytes(to: bytes + 3 + n, count: body.count)
    }

    deinit { memset_s(frame.mutableBytes, frame.length, 0, frame.length) }

    fileprivate func write(to fd: Int32) throws {
        guard fcntl(fd, F_SETNOSIGPIPE, 1) != -1 else { throw BackupError.helperFailed }
        var sent = 0
        while sent < frame.length {
            let count = Darwin.write(fd, frame.bytes + sent, frame.length - sent)
            guard count > 0 else { throw BackupError.helperFailed }
            sent += count
        }
    }

    static func decode(_ reply: UnsafeRawBufferPointer, for operation: Operation) throws -> Data {
        guard reply.count >= 3, reply.count <= 3 + maximumFile,
              Int(reply[1]) * 256 + Int(reply[2]) == reply.count - 3 else { throw BackupError.helperFailed }
        if reply[0] != 0 {
            guard reply.count == 3 else { throw BackupError.helperFailed }
            switch reply[0] {
            case 1: throw BackupError.wrongPassphrase
            case 2: throw BackupError.invalidFile
            case 3: throw BackupError.weakPassphrase
            default: throw BackupError.helperFailed
            }
        }
        let bytes = reply.dropFirst(3)
        switch operation {
        case .check where bytes.isEmpty, .restore where bytes.count == 64: break
        case .export where bytes.count == 223 && bytes.starts(with: "NOISEID\0".utf8): break
        default: throw BackupError.helperFailed
        }
        return Data(bytes)
    }
}

/// Validate the enclosing app's nested signature and pin the child's actual
/// code directory before writing even the first byte. No PATH lookup or
/// inherited environment. This also works for an ad-hoc signed bundle.
struct BackupExecutable {
    let url: URL
    let arguments: [String]
    let verify: (pid_t) throws -> Void

    static func bundled() throws -> BackupExecutable {
        let bundle = Bundle.main.bundleURL.resolvingSymlinksInPath()
        guard bundle.pathExtension == "app" else { throw BackupError.helperFailed }
        let url = bundle.appendingPathComponent("Contents/Helpers/noise-mac-publish")
        var app: SecCode?
        var parent, helper: SecStaticCode?
        var path: CFURL?
        let strict = SecCSFlags(rawValue: UInt32(kSecCSStrictValidate | kSecCSCheckNestedCode | kSecCSRestrictSymlinks))
        guard url.resolvingSymlinksInPath().path == url.path,
              SecCodeCopySelf([], &app) == errSecSuccess, let app,
              SecCodeCopyStaticCode(app, [], &parent) == errSecSuccess, let parent,
              SecCodeCopyPath(parent, [], &path) == errSecSuccess,
              (path as URL?)?.resolvingSymlinksInPath().path == bundle.path,
              SecStaticCodeCreateWithPath(url as CFURL, [], &helper) == errSecSuccess, let helper else {
            throw BackupError.helperFailed
        }
        let child = try pinned(helper, arguments: ["--noise-id"])
        guard child.url.path == url.path, SecCodeCheckValidity(app, [], nil) == errSecSuccess,
              SecStaticCodeCheckValidity(parent, strict, nil) == errSecSuccess else { throw BackupError.helperFailed }
        return child
    }

    static func pinned(_ code: SecStaticCode, arguments: [String]) throws -> BackupExecutable {
        var path: CFURL?
        var info: CFDictionary?
        let flags = SecCSFlags(rawValue: UInt32(kSecCSSigningInformation))
        guard SecCodeCopyPath(code, [], &path) == errSecSuccess, let url = path as URL?,
              SecStaticCodeCheckValidity(code, [], nil) == errSecSuccess,
              SecCodeCopySigningInformation(code, flags, &info) == errSecSuccess,
              let hash = (info as? [String: Any])?[kSecCodeInfoUnique as String] as? Data, !hash.isEmpty
        else { throw BackupError.helperFailed }
        var requirement: SecRequirement?
        let expression = "cdhash H\"\(IdentityWire.hex(hash))\""
        guard SecRequirementCreateWithString(expression as CFString, [], &requirement) == errSecSuccess,
              let requirement else { throw BackupError.helperFailed }
        return BackupExecutable(url: url, arguments: arguments) { pid in
            var guest: SecCode?
            let query = [kSecGuestAttributePid as String: pid] as CFDictionary
            guard SecCodeCopyGuestWithAttributes(nil, query, [], &guest) == errSecSuccess, let guest,
                  SecCodeCheckValidity(guest, [], requirement) == errSecSuccess else { throw BackupError.helperFailed }
        }
    }
}

/// The only writer and reader run off the main actor. Timeout and cancellation
/// close a blocked pipe by stopping this invocation's child.
final class BackupPipe: @unchecked Sendable {
    private let process = Process()
    private let lock = NSLock()
    private var stopped = false

    static func send(_ request: BackupRequest) async throws -> Data {
        try await BackupPipe().exchange(request, timeout: 30) { try BackupExecutable.bundled() }
    }

    func exchange(_ request: BackupRequest, timeout: TimeInterval,
                  executable: @escaping @Sendable () throws -> BackupExecutable) async throws -> Data {
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                DispatchQueue.global(qos: .userInitiated).async { [self] in
                    let timer = DispatchWorkItem { [weak self] in self?.stop() }
                    DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: timer)
                    defer { timer.cancel() }
                    do {
                        let data = try self.run(request, try executable())
                        continuation.resume(returning: data)
                    } catch let error as BackupError {
                        continuation.resume(throwing: error)
                    } catch {
                        continuation.resume(throwing: BackupError.helperFailed)
                    }
                }
            }
        } onCancel: { self.stop() }
    }

    private func stop() {
        lock.withLock {
            stopped = true
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        }
    }

    private func run(_ request: BackupRequest, _ child: BackupExecutable) throws -> Data {
        let input = Pipe(), output = Pipe()
        process.executableURL = child.url
        process.arguments = child.arguments
        process.environment = [:]
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        try lock.withLock {
            guard !stopped else { throw BackupError.helperFailed }
            try process.run()
        }
        defer {
            stop()
            process.waitUntilExit()
        }
        try child.verify(process.processIdentifier)
        try request.write(to: input.fileHandleForWriting.fileDescriptor)
        try input.fileHandleForWriting.close()
        let capacity = 3 + BackupRequest.maximumFile + 1
        return try withUnsafeTemporaryAllocation(of: UInt8.self, capacity: capacity) { bytes in
            let start = bytes.baseAddress!
            defer { memset_s(start, capacity, 0, capacity) }
            var count = 0
            while count < capacity {
                let read = Darwin.read(output.fileHandleForReading.fileDescriptor, start + count, capacity - count)
                guard read >= 0 else { throw BackupError.helperFailed }
                if read == 0 { break }
                count += read
            }
            guard count < capacity else { throw BackupError.helperFailed }
            process.waitUntilExit()
            guard !lock.withLock({ stopped }), process.terminationReason == .exit, process.terminationStatus == 0
            else { throw BackupError.helperFailed }
            return try BackupRequest.decode(UnsafeRawBufferPointer(start: start, count: count), for: request.operation)
        }
    }
}
