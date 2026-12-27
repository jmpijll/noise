import AppKit
import SwiftUI

enum ShareStep {
    case start, source, quality, audio, restore, resume, access
    var action: String {
        switch self {
        case .start: return "Go live"
        case .source: return "Switch source"
        case .quality: return "Apply quality"
        case .audio: return "Change audio"
        case .restore: return "Share app audio"
        case .resume: return "Resume"
        case .access: return "Choose source…"
        }
    }
}

struct QualityPreset: Identifiable {
    let name: String
    let settings: CaptureSettings
    var id: String { name }
    var detail: String { "\(settings.maxHeight)p\(settings.framesPerSecond)" }

    static func choices(_ current: CaptureSettings) -> [QualityPreset] {
        let options: [(String, Int, Int, Int)] = [
            ("Data saver", 720, 30, 8000), ("Balanced", 1080, 60, 12000), ("High", 1440, 60, 15000)
        ]
        return options.map { name, height, fps, rate in
            var settings = current
            settings.maxWidth = height * 16 / 9
            settings.maxHeight = height
            settings.framesPerSecond = fps
            settings.bitrateKbps = rate
            return QualityPreset(name: name, settings: settings)
        } + [QualityPreset(name: "Custom", settings: current)]
    }
}

@MainActor
final class ShareReview: NSObject, ObservableObject, NSWindowDelegate {
    let step: ShareStep
    let shareOnPick: Bool
    let server: String
    let room: String
    let source: CaptureSource?
    let canExcludeNoise: Bool
    let muted: Bool
    @Published var preview: NSImage?
    @Published var audio: CaptureAudioChoice
    @Published var apps: [CaptureAudioApp] = []
    @Published var accessReady = false
    @Published var preset: Int
    @Published var custom: CaptureSettings
    @Published var problem = ""
    var checkViewers: ((CaptureSettings) async -> String?)?
    @Published var warning: String?
    var settings: CaptureSettings { QualityPreset.choices(custom)[preset].settings }

    var pickAudio: () -> Void = {}
    var completion: (Bool) -> Void = { _ in }
    private var window: NSWindow?
    private var observer: NSObjectProtocol?

    init(step: ShareStep, request: ShareRequest, source: CaptureSource?, settings: CaptureSettings,
         audio: CaptureAudioChoice, muted: Bool, allMac: Bool) {
        self.step = step
        self.shareOnPick = request.shareOnPick
        self.server = ServerOrigin(url: request.origin)?.key ?? ""
        self.room = request.room
        self.source = source
        self.muted = muted
        self.audio = audio
        self.canExcludeNoise = allMac
        self.custom = settings
        self.preset = QualityPreset.choices(settings).firstIndex { $0.settings == settings } ?? 3
    }

    func present() {
        let panel = NSPanel(contentViewController: NSHostingController(rootView: ReviewContent(model: self)))
        panel.title = step == .start || step == .access ? "Go live" : "Sharing"
        panel.styleMask = [.titled, .closable]
        panel.isReleasedWhenClosed = false
        panel.hidesOnDeactivate = false
        panel.delegate = self
        panel.center()
        self.window = panel
        if step == .access {
            accessReady = CaptureEngine.hasScreenRecordingAccess
            observer = NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification,
                                                              object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor in self?.accessReady = CaptureEngine.hasScreenRecordingAccess }
            }
        }
        reveal()
    }

    func reveal() {
        NSApp.activate()
        window?.makeKeyAndOrderFront(nil)
    }

    func hide() { window?.orderOut(nil) }
    func windowShouldClose(_ sender: NSWindow) -> Bool { finish(false); return false }
    func finish(_ accepted: Bool) {
        let callback = completion
        discard()
        callback(accepted)
    }
    func discard() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        window?.delegate = nil
        window?.close()
        window = nil
        completion = { _ in }
        pickAudio = {}
    }
}

private struct ReviewContent: View {
    @ObservedObject var model: ShareReview
    private var appName: String {
        if case .app(let app) = model.audio { return app.name }
        return model.source?.appName ?? "this app"
    }
    private var ready: Bool {
        model.step != .access || model.accessReady
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Label(model.room, systemImage: "rectangle.on.rectangle").font(.headline)
            Text(model.server).foregroundStyle(.secondary).textSelection(.enabled).lineLimit(2)
            if model.step == .access {
                access
            } else if let source = model.source {
                if let preview = model.preview {
                    Image(nsImage: preview).resizable().aspectRatio(contentMode: .fit)
                        .frame(maxWidth: .infinity, maxHeight: 128)
                        .background(Color.black, in: RoundedRectangle(cornerRadius: 8))
                        .accessibilityLabel("Private source preview")
                }
                Text(source.title).fontWeight(.semibold).lineLimit(2)
                if let check = model.checkViewers {
                    quality
                    Toggle("Show cursor", isOn: $model.custom.showsCursor)
                        .task(id: model.settings) {
                            model.warning = nil
                            try? await Task.sleep(for: .milliseconds(250))
                            guard !Task.isCancelled else { return }
                            let warning = await check(model.settings)
                            if !Task.isCancelled { model.warning = warning }
                        }
                    if let warning = model.warning { Text(warning).foregroundStyle(.orange).font(.callout) }
                }
                if [.start,.source,.audio].contains(model.step) { audio(source) }
                if model.step == .restore {
                    Text("Share sound from all windows and tabs of \(appName)?")
                }
                if model.muted { Text("Stream audio stays muted.").foregroundStyle(.secondary) }
                if model.step == .start || model.step == .source {
                    Text("Anyone who can open this room can watch without joining.").font(.callout)
                }
            }
            if !model.problem.isEmpty { Text(model.problem).foregroundStyle(.orange).font(.callout) }
            Divider()
            HStack {
                Spacer()
                Button("Cancel") { model.finish(false) }.keyboardShortcut(.cancelAction)
                Button(model.step.action) {
                    model.finish(true)
                }.buttonStyle(.borderedProminent).disabled(!ready)
            }
        }
        .padding(18).frame(width: 430).fixedSize(horizontal: false, vertical: true)
    }

    private var access: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(model.accessReady ? "Screen recording access is ready." :
                    "Allow Noise to record the screen in System Settings, then return to Noise.")
            if !model.accessReady {
                Button("Open System Settings…") {
                    if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
                        NSWorkspace.shared.open(url)
                    }
                }
            }
            Text(model.shareOnPick ? "Sharing starts when you choose a source." : "Review your source before going live.")
                .foregroundStyle(.secondary)
        }
    }

    private var quality: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Quality").font(.subheadline)
            HStack(spacing: 6) {
                ForEach(Array(QualityPreset.choices(model.custom).enumerated()), id: \.offset) { index, option in
                    Button { model.preset = index } label: {
                        VStack(spacing: 2) {
                            Text(option.name).fontWeight(.medium)
                            Text(option.detail).font(.caption).monospacedDigit()
                        }.frame(maxWidth: .infinity, minHeight: 36)
                    }.buttonStyle(.plain)
                        .background(model.preset == index ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.08),
                                    in: RoundedRectangle(cornerRadius: 6))
                        .overlay(RoundedRectangle(cornerRadius: 6).stroke(model.preset == index ? Color.accentColor : Color.clear))
                        .accessibilityAddTraits(model.preset == index ? .isSelected : [])
                }
            }
            if model.preset == 3 {
                HStack {
                    Picker("Size", selection: $model.custom.maxHeight) {
                        ForEach([720,1080,1440,2160], id: \.self) { Text(verbatim: "\($0)p").tag($0) }
                    }.onChange(of: model.custom.maxHeight) { _, h in model.custom.maxWidth = h * 16 / 9 }
                    Picker("Frame rate", selection: $model.custom.framesPerSecond) {
                        ForEach([30,60,90,120], id: \.self) { Text("\($0) fps").tag($0) }
                    }
                }
                Stepper("Up to \(model.custom.bitrateKbps / 1000) Mbps", value: $model.custom.bitrateKbps,
                        in: 1000...100000, step: 1000)
            }
        }
    }

    @ViewBuilder private func audio(_ source: CaptureSource) -> some View {
        HStack {
            Text("Audio")
            Button("Off") { model.audio = .off }.tint(model.audio == .off ? .accentColor : nil)
            if source.isWindow {
                Button("App audio") { model.audio = .windowApp }.tint(model.audio == .windowApp ? .accentColor : nil)
            } else {
                if model.apps.isEmpty {
                    Button("One app…") { model.pickAudio() }
                } else {
                    Menu("One app") {
                        ForEach(model.apps) { app in Button(app.name) { model.audio = .app(app) } }
                    }
                }
                if model.canExcludeNoise {
                    Button("All Mac audio") { model.audio = .allMac }
                }
            }
        }.buttonStyle(.bordered)
        Group {
            switch model.audio {
            case .off: EmptyView()
            case .windowApp, .app: Text("Sound from all windows and tabs of \(appName) is included.")
            case .allMac: Text("Viewers hear all apps and notifications except Noise.").foregroundStyle(.orange)
            }
        }.font(.callout)
    }
}
