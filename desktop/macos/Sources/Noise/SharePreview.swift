import AppKit
import CoreImage

enum CursorKind: String {
    case screen, window, game
    init(_ source: CaptureSource) {
        guard case let .window(id, pid) = source.kind else { self = .screen; return }
        let app = GameWindow.identify(.init(id: id, pid: pid))
        self = app.map { !GameRules.launcher($0.exe) } == true ? .game : .window
    }

    var key: String { "share.cursor." + rawValue }
    func shown(_ defaults: UserDefaults = .standard) -> Bool {
        defaults.object(forKey: key) as? Bool ?? (self != .game)
    }
}

/// Scale the existing encoder image on demand. No second capture, page
/// access to frames or work on the encoder queue beyond retaining a buffer.
enum SharePreview {
    private static let context = CIContext(options: [.cacheIntermediates: false])

    static func render(_ buffer: CVPixelBuffer) -> CGImage? {
        let image = CIImage(cvPixelBuffer: buffer)
        let box = CGRect(x: 0, y: 0, width: 640, height: 360)
        let scale = min(box.width / image.extent.width, box.height / image.extent.height)
        let scaled = image.transformed(by: .init(scaleX: scale, y: scale))
        return context.createCGImage(scaled, from: scaled.extent.integral)
    }

    static func wanted(visible: Bool, occluded: Bool, minimized: Bool) -> Bool {
        visible && !occluded && !minimized
    }
}

@MainActor
final class LocalPreview: NSObject, NSWindowDelegate {
    private let image = NSImageView()
    private let panel = NSPanel(contentRect: .init(x: 0, y: 0, width: 400, height: 225),
                                styleMask: [.titled, .closable, .resizable, .nonactivatingPanel],
                                backing: .buffered, defer: true)
    private var loop: Task<Void, Never>?
    private weak var capture: CaptureEngine?

    func show(_ capture: CaptureEngine) {
        self.capture = capture
        panel.title = "Your preview"
        panel.isReleasedWhenClosed = false
        panel.sharingType = .none
        panel.backgroundColor = .black
        image.imageScaling = .scaleProportionallyUpOrDown
        panel.contentView = image
        panel.delegate = self
        panel.center()
        panel.orderFrontRegardless()
        update()
    }

    func close() { panel.close() }
    func windowWillClose(_ notification: Notification) { stop() }
    func windowDidChangeOcclusionState(_ notification: Notification) { update() }

    private func stop() {
        loop?.cancel()
        loop = nil
        image.image = nil
    }

    private func update() {
        stop()
        guard SharePreview.wanted(visible: panel.isVisible, occluded: !panel.occlusionState.contains(.visible),
                                  minimized: panel.isMiniaturized) else { return }
        loop = Task { [weak self] in
            while !Task.isCancelled {
                let frame = await self?.capture?.previewFrame()
                guard !Task.isCancelled, self != nil else { return }
                self?.image.image = frame.map { NSImage(cgImage: $0, size: .zero) }
                try? await Task.sleep(for: .milliseconds(200))
            }
        }
    }
}
