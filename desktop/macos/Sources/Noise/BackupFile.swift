import Darwin
import Foundation

/// Only ciphertext crosses this boundary. Pin the directory descriptor while
/// saving, so even cleanup cannot be redirected by moving a parent directory.
enum BackupFile {
    private static func local(_ fd: Int32, _ url: URL) -> Bool {
        var fs = statfs()
        return fstatfs(fd, &fs) == 0 && fs.f_flags & UInt32(MNT_LOCAL) != 0
            && !FileManager.default.isUbiquitousItem(at: url)
    }

    static func read(_ url: URL) async throws -> Data {
        guard url.isFileURL else { throw BackupError.invalidFile }
        let fd = open(url.path, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW_ANY)
        guard fd >= 0 else { throw BackupError.invalidFile }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? file.close() }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_size > 0, info.st_size <= BackupRequest.maximumFile, local(fd, url),
              let data = try? file.read(upToCount: Int(info.st_size) + 1), data.count == info.st_size
        else { throw BackupError.invalidFile }
        return data
    }

    /// The save panel confirms any existing destination. Never overwrite an
    /// entry that appeared or changed while the helper was encrypting.
    struct Destination: Sendable {
        let url: URL
        private struct Version: Equatable, Sendable {
            let device: dev_t
            let inode: ino_t
            let seconds: Int
            let nanoseconds: Int

            init(_ s: stat) {
                device = s.st_dev
                inode = s.st_ino
                seconds = s.st_ctimespec.tv_sec
                nanoseconds = s.st_ctimespec.tv_nsec
            }
        }

        private let original: Version?

        init(_ url: URL) throws {
            guard url.isFileURL, !url.lastPathComponent.isEmpty else { throw BackupError.saveFailed }
            self.url = url
            original = try Self.existing(AT_FDCWD, url.path)
        }

        private static func existing(_ dir: Int32, _ name: String) throws -> Version? {
            var info = stat()
            if fstatat(dir, name, &info, AT_SYMLINK_NOFOLLOW) == 0 {
                guard info.st_mode & S_IFMT == S_IFREG else { throw BackupError.saveFailed }
                return Version(info)
            }
            guard errno == ENOENT else { throw BackupError.saveFailed }
            return nil
        }

        func write(_ data: Data, current: NoiseIdentity.Current) async throws {
            guard !data.isEmpty, data.count <= BackupRequest.maximumFile else { throw BackupError.saveFailed }
            let folder = url.deletingLastPathComponent()
            let dir = open(folder.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW_ANY)
            guard dir >= 0 else { throw BackupError.saveFailed }
            defer { close(dir) }
            guard local(dir, folder) else { throw BackupError.saveFailed }

            let tmp = ".\(UUID().uuidString).tmp"
            let fd = openat(dir, tmp, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL | O_NOFOLLOW, 0o600)
            guard fd >= 0 else { throw BackupError.saveFailed }
            var published = false
            defer {
                if !published { unlinkat(dir, tmp, 0) }
                close(fd)
            }
            guard let acl = acl_init(0) else { throw BackupError.saveFailed }
            defer { acl_free(UnsafeMutableRawPointer(acl)) }
            var info = stat()
            guard acl_set_fd(fd, acl) == 0, fchmod(fd, 0o600) == 0,
                  fstat(fd, &info) == 0, info.st_uid == geteuid(), info.st_mode & 0o777 == 0o600
            else { throw BackupError.saveFailed }
            let file = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
            do {
                try file.write(contentsOf: data)
                try file.synchronize()
            } catch { throw BackupError.saveFailed }

            let name = url.lastPathComponent, written = info.st_ino
            try await MainActor.run {
                guard current(), !Task.isCancelled else { throw CancellationError() }
                guard try Self.existing(dir, name) == original, try Self.existing(dir, tmp)?.inode == written,
                      renameatx_np(dir, tmp, dir, name, original == nil ? UInt32(RENAME_EXCL) : 0) == 0
                else { throw BackupError.saveFailed }
            }
            published = true
        }
    }
}
