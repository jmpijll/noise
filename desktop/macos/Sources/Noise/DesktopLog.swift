import Foundation

/// Only fixed event names cross this boundary. No errors, URLs or page data.
struct DesktopLog {
    enum Event: String { case started, unreachable, retry, stalled, terminated, recovering, exhausted }
    static let shared = DesktopLog(folder: FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Logs/Noise", isDirectory: true))
    let folder: URL
    var limit = 1_048_576
    var file: URL { folder.appendingPathComponent("desktop.log") }

    @MainActor
    func record(_ event: Event) {
        let fm = FileManager.default
        do {
            try fm.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let line = Data("\(Date().ISO8601Format()) \(event.rawValue)\n".utf8)
            if let bytes = try? file.resourceValues(forKeys: [.fileSizeKey]).fileSize, bytes + line.count > limit {
                let previous = file.appendingPathExtension("1")
                try? fm.removeItem(at: previous)
                try fm.moveItem(at: file, to: previous)
            }
            let fd = open(file.path, O_WRONLY | O_APPEND | O_CREAT | O_NOFOLLOW | O_NONBLOCK, 0o600)
            guard fd >= 0 else { return }
            let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
            try handle.write(contentsOf: line)
        } catch { /* Logging must never stop recovery. */ }
    }
}
