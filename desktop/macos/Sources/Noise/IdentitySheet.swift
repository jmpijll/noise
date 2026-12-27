import AppKit
import UniformTypeIdentifiers

/// The launcher owns the complete workflow. No passphrase, file handle or
/// replacement authority is ever handed to a server document.
@MainActor
final class IdentitySheet {
    enum Action { case backup, restore }
    private let parent: NSWindow
    private let identity: NoiseIdentity
    private let recovery: IdentityRecovery
    private var cancelled = false
    private var dialog: NSAlert?
    private var picker: NSSavePanel?
    private var progress: NSAlert?
    private var form: IdentityForm?
    private var panel: NSPanel?

    init(parent: NSWindow, identity: NoiseIdentity) {
        self.parent = parent
        self.identity = identity
        recovery = IdentityRecovery(identity: identity)
    }

    @objc func cancel() {
        guard !cancelled else { return }
        cancelled = true
        recovery.cancelNoiseIdRestore()
        form?.clear()
        if let panel { parent.endSheet(panel, returnCode: .abort) }
        picker?.cancel(nil)
        if let dialog { parent.endSheet(dialog.window, returnCode: .abort) }
        endProgress()
    }

    func present(_ action: Action) async {
        defer { recovery.cancelNoiseIdRestore() }
        do {
            switch action {
            case .backup: try await backup()
            case .restore: try await restore()
            }
        } catch is CancellationError {
            return
        } catch {
            endProgress()
            let detail = Self.message(error, saving: action == .backup)
            let notice = alert("Noise ID", detail)
            notice.addButton(withTitle: "Close")
            _ = try? await show(notice)
        }
    }

    private func backup() async throws {
        let prompt = IdentityForm(.backup, style: .shared)
        defer { prompt.clear() }
        guard try await ask(prompt) == .OK else { return }
        let passphrase = prompt.inputs[0].stringValue
        prompt.clear()
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "Noise ID backup.noiseid"
        guard let url = try await select(panel) else { return }
        try beginProgress("Saving backup…")
        try await recovery.backupNoiseId(to: url, passphrase: passphrase)
        endProgress()
        try await finish("Backup saved as \(url.lastPathComponent).")
    }

    private func restore() async throws {
        var hint = ""
        while !cancelled {
            let panel = NSOpenPanel()
            panel.message = hint
            panel.resolvesAliases = false
            guard let url = try await select(panel) else { return }
            do {
                try beginProgress("Checking backup…")
                let token = try await recovery.chooseNoiseIdBackup(url)
                endProgress()
                if try await unlock(token, file: url.lastPathComponent) { return }
            } catch let error as BackupError where error == .expired || error == .invalidFile {
                endProgress()
                hint = Self.message(error, saving: false)
            }
        }
    }

    /// Returns false only when another file should be chosen.
    private func unlock(_ token: UUID, file: String) async throws -> Bool {
        var hint = ""
        while !cancelled {
            let prompt = IdentityForm(.restore(file), style: .shared, error: hint)
            defer { prompt.clear() }
            let choice = try await ask(prompt)
            if choice == .continue { recovery.cancelNoiseIdRestore(); return false }
            guard choice == .OK else { return true }
            let password = prompt.inputs[0].stringValue
            prompt.clear()
            do {
                try beginProgress("Restoring Noise ID…")
                let fingerprint = try await recovery.restoreNoiseId(token, passphrase: password) { from, to in
                    self.endProgress()
                    let replace = IdentityForm(.replace(from, to), style: .shared)
                    return (try? await self.ask(replace)) == .OK
                }
                endProgress()
                try await finish(restored(fingerprint))
                identity.acknowledgedRestore(fingerprint)
                return true
            } catch let error as BackupError where error == .wrongPassphrase || error == .tooLong {
                endProgress()
                hint = Self.message(error, saving: false)
            }
        }
        throw CancellationError()
    }

    private func ask(_ prompt: IdentityForm) async throws -> NSApplication.ModalResponse {
        guard !cancelled, parent.isVisible else { throw CancellationError() }
        let sheet = NSPanel(contentRect: prompt.bounds, styleMask: [.titled, .fullSizeContentView],
                            backing: .buffered, defer: true)
        sheet.titleVisibility = .hidden
        sheet.titlebarAppearsTransparent = true
        sheet.isReleasedWhenClosed = false
        sheet.contentView = prompt
        sheet.initialFirstResponder = prompt.initial
        prompt.finish = { [weak self, weak sheet] response in
            guard let self, let sheet, self.panel === sheet else { return }
            self.parent.endSheet(sheet, returnCode: response)
        }
        form = prompt
        panel = sheet
        defer { panel = nil; form = nil }
        let answer = await parent.beginSheet(sheet)
        guard !cancelled else { throw CancellationError() }
        return answer
    }

    private func select(_ panel: NSSavePanel) async throws -> URL? {
        guard !cancelled, let type = UTType(filenameExtension: "noiseid") else { throw CancellationError() }
        panel.allowedContentTypes = [type]
        panel.allowsOtherFileTypes = false
        picker = panel
        defer { picker = nil }
        let result = await panel.beginSheetModal(for: parent)
        guard !cancelled else { throw CancellationError() }
        return result == .OK ? panel.url : nil
    }

    private func alert(_ title: String, _ detail: String) -> NSAlert {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = detail
        return alert
    }

    private func show(_ alert: NSAlert) async throws -> NSApplication.ModalResponse {
        guard !cancelled, parent.isVisible else { throw CancellationError() }
        dialog = alert
        defer { dialog = nil }
        let response = await alert.beginSheetModal(for: parent)
        guard !cancelled else { throw CancellationError() }
        return response
    }

    private func beginProgress(_ title: String) throws {
        guard !cancelled else { throw CancellationError() }
        let alert = alert(title, "")
        let button = alert.addButton(withTitle: "Cancel")
        progress = alert
        alert.beginSheetModal(for: parent) { [weak self] result in
            if result == .alertFirstButtonReturn { self?.cancel() }
        }
        // Invalidate consent on click, before the sheet animates out.
        button.target = self
        button.action = #selector(cancel)
    }

    private func endProgress() {
        if let progress { parent.endSheet(progress.window, returnCode: .stop) }
        progress = nil
    }

    private func restored(_ fingerprint: String) -> String {
        "Noise ID restored.\n\n\(IdentityWire.display(fingerprint))"
    }

    private func finish(_ detail: String) async throws {
        let notice = alert("Noise ID", detail)
        notice.addButton(withTitle: "Done")
        _ = try await show(notice)
    }

    static func message(_ error: Error, saving: Bool) -> String {
        switch error as? BackupError {
        case .noIdentity: return "There is no Noise ID on this Mac to back up."
        case .weakPassphrase: return "Use at least 12 characters."
        case .mismatch: return "The passphrases do not match."
        case .tooLong: return "Use a passphrase of at most 1,024 UTF-8 bytes."
        case .invalidFile: return "That file is not a Noise ID backup, or it is damaged."
        case .wrongPassphrase: return "That passphrase does not open this backup."
        case .expired: return "Choose the backup file again."
        default: return saving ? "The backup was not saved. Try again." : "Your Noise ID was not restored. Try again."
        }
    }
}
