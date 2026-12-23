import AppKit
import CoreGraphics
import Foundation
import ScreenCaptureKit

/// A verified choice with the filter macOS returned for it. The filter carries
/// the user's consent, so capture uses it unchanged.
struct CapturePick {
    let source: CaptureSource
    let target: CaptureTarget
    let filter: SCContentFilter
}

struct CaptureAudioPick {
    let app: CaptureAudioApp
    let filter: SCContentFilter
}

/// Presents the shared macOS picker for one request at a time.
@MainActor
final class CapturePicker {
    enum Outcome {
        case picked(SCContentFilter)
        case cancelled
        case failed(String)
    }

    /// A new observer for each request, so a late answer to an earlier picker is
    /// never taken for this one.
    private final class Observer: NSObject, SCContentSharingPickerObserver {
        let deliver: @Sendable (Outcome) -> Void
        init(deliver: @escaping @Sendable (Outcome) -> Void) { self.deliver = deliver }

        func contentSharingPicker(
            _ picker: SCContentSharingPicker, didUpdateWith filter: SCContentFilter,
            for stream: SCStream?
        ) {
            // A change made to a running stream from the system menu is not our answer.
            if stream == nil { deliver(.picked(filter)) }
        }

        func contentSharingPicker(
            _ picker: SCContentSharingPicker, didCancelFor stream: SCStream?
        ) {
            if stream == nil { deliver(.cancelled) }
        }

        func contentSharingPickerStartDidFailWithError(_ error: any Error) {
            deliver(.failed(error.localizedDescription))
        }
    }

    private var observer: Observer?
    private var request: UUID?
    private(set) var purpose: CapturePickerPurpose?

    /// `streamsRunning` keeps the picker active: turning it off could end them.
    func present(
        _ purpose: CapturePickerPurpose, excludedBundleIDs: [String], streamsRunning: Bool,
        completion: @escaping @MainActor (Outcome) -> Void
    ) {
        cancel(streamsRunning: streamsRunning)
        var configuration = SCContentSharingPickerConfiguration()
        configuration.allowedPickerModes =
            purpose == .source ? [.singleWindow, .singleDisplay] : [.singleApplication]
        configuration.allowsChangingSelectedContent = false
        configuration.excludedBundleIDs = excludedBundleIDs

        let picker = SCContentSharingPicker.shared
        // A picker left active can replay its previous answer. Start fresh.
        if !streamsRunning { picker.isActive = false }
        picker.defaultConfiguration = configuration

        let request = UUID()
        let next = Observer { [weak self] outcome in
            DispatchQueue.main.async { [weak self] in
                guard let self, self.request == request else { return }
                if purpose == .audioApp, case .picked(let filter) = outcome,
                    CaptureSourceResolver.isReplayedSource(filter) { return }
                self.finish()
                completion(outcome)
            }
        }
        self.request = request
        observer = next
        self.purpose = purpose
        picker.add(next)
        picker.isActive = true
        if purpose == .audioApp {
            picker.present(using: .application)
        } else {
            picker.present()
        }
    }

    func cancel(streamsRunning: Bool) {
        finish()
        if !streamsRunning { SCContentSharingPicker.shared.isActive = false }
    }

    private func finish() {
        if let observer { SCContentSharingPicker.shared.remove(observer) }
        observer = nil
        request = nil
        purpose = nil
    }
}

/// Turns a picker filter into one exact window, display or app, or refuses it.
@MainActor
enum CaptureSourceResolver {
    static func resolve(
        _ filter: SCContentFilter, noiseBundleIDs: [String]
    ) -> Result<CapturePick, CaptureFailure> {
        if #available(macOS 15.2, *) {
            // `style` reports an app choice as a display, so go by the contents.
            let windows = filter.includedWindows
            if windows.count == 1, let app = windows[0].owningApplication,
                filter.includedApplications.count <= 1 {
                return window(
                    windows[0].windowID, processID: app.processID, title: windows[0].title,
                    filter: filter, noiseBundleIDs: noiseBundleIDs)
            }
            if windows.isEmpty, filter.includedApplications.isEmpty,
                filter.includedDisplays.count == 1 {
                return .success(display(filter.includedDisplays[0].displayID, filter: filter))
            }
            return .failure(.sourceUnverified)
        }
        switch filter.style {
        case .window:
            guard let match = CapturePolicy.match(
                contentRect: filter.contentRect, candidates: windowCandidates())
            else { return .failure(.sourceUnverified) }
            return window(
                match.windowID, processID: match.processID, title: nil, filter: filter,
                noiseBundleIDs: noiseBundleIDs)
        case .display:
            let matches = onlineDisplays().filter { CGDisplayBounds($0) == filter.contentRect }
            guard matches.count == 1 else { return .failure(.sourceUnverified) }
            return .success(display(matches[0], filter: filter))
        default:
            return .failure(.sourceUnverified)
        }
    }

    /// True for a window or display answer while an app was requested.
    static func isReplayedSource(_ filter: SCContentFilter) -> Bool {
        if #available(macOS 15.2, *) { return filter.includedApplications.isEmpty }
        return filter.style != .application
    }

    @available(macOS 15.2, *)
    static func resolveAudioApp(
        _ filter: SCContentFilter, noiseBundleIDs: [String]
    ) -> Result<CaptureAudioPick, CaptureFailure> {
        guard filter.includedApplications.count == 1 else { return .failure(.sourceUnverified) }
        let picked = filter.includedApplications[0]
        guard !isNoise(picked.processID, picked.bundleIdentifier, noiseBundleIDs) else {
            return .failure(.noiseWindow)
        }
        guard let app = audioApp(processID: picked.processID),
            app.bundleID == picked.bundleIdentifier
        else { return .failure(.sourceUnavailable) }
        return .success(CaptureAudioPick(app: app, filter: filter))
    }

    static func audioApp(processID: Int32) -> CaptureAudioApp? {
        guard let running = NSRunningApplication(processIdentifier: processID),
            !running.isTerminated, let bundleID = running.bundleIdentifier else { return nil }
        return CaptureAudioApp(
            id: UUID(), name: running.localizedName ?? bundleID, bundleID: bundleID,
            bundlePath: running.bundleURL?.path, processID: processID)
    }

    static func isNoise(_ processID: Int32, _ bundleID: String?, _ noiseBundleIDs: [String]) -> Bool {
        processID == ProcessInfo.processInfo.processIdentifier
            || CapturePolicy.isInternalAudioProcess(
                bundleID: bundleID, noiseBundleIDs: noiseBundleIDs)
    }

    /// Current source size in pixels, from the display that shows most of it.
    static func pixelSize(_ target: CaptureTarget, bounds: CGRect) -> (width: Int, height: Int)? {
        if case .display(let id, _, _, _) = target {
            guard let mode = CGDisplayCopyDisplayMode(id) else { return nil }
            return (mode.pixelWidth, mode.pixelHeight)
        }
        guard bounds.width >= 1, bounds.height >= 1 else { return nil }
        func overlap(_ id: CGDirectDisplayID) -> CGFloat {
            let area = CGDisplayBounds(id).intersection(bounds)
            return area.isNull ? 0 : area.width * area.height
        }
        guard let screen = onlineDisplays().max(by: { overlap($0) < overlap($1) }),
            overlap(screen) > 0, let mode = CGDisplayCopyDisplayMode(screen), mode.width > 0
        else { return nil }
        let scale = Double(mode.pixelWidth) / Double(mode.width)
        return (Int((bounds.width * scale).rounded()), Int((bounds.height * scale).rounded()))
    }

    private static func window(
        _ id: UInt32, processID: Int32, title: String?, filter: SCContentFilter,
        noiseBundleIDs: [String]
    ) -> Result<CapturePick, CaptureFailure> {
        let app = NSRunningApplication(processIdentifier: processID)
        guard !isNoise(processID, app?.bundleIdentifier, noiseBundleIDs) else {
            return .failure(.noiseWindow)
        }
        let target = CaptureTarget.window(id: id, processID: processID)
        guard CaptureObservation.read(target).presence != .gone else {
            return .failure(.sourceUnavailable)
        }
        let name = app?.localizedName
        let size = filterSize(filter)
        return .success(CapturePick(
            source: CaptureSource(
                id: UUID(), kind: .window(windowID: id, processID: processID),
                title: title.flatMap { $0.isEmpty ? nil : $0 } ?? name ?? "Window",
                appName: name, bundleID: app?.bundleIdentifier,
                pixelWidth: size.width, pixelHeight: size.height),
            target: target, filter: filter))
    }

    private static func display(_ id: CGDirectDisplayID, filter: SCContentFilter) -> CapturePick {
        let screen = NSScreen.screens.first {
            ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?
                .uint32Value == id
        }
        let target = CaptureTarget.forDisplay(id)
        let size = pixelSize(target, bounds: .zero) ?? filterSize(filter)
        return CapturePick(
            source: CaptureSource(
                id: UUID(), kind: .display(displayID: id),
                title: screen?.localizedName ?? "Display", appName: nil, bundleID: nil,
                pixelWidth: size.width, pixelHeight: size.height),
            target: target, filter: filter)
    }

    private static func filterSize(_ filter: SCContentFilter) -> (width: Int, height: Int) {
        let scale = CGFloat(filter.pointPixelScale)
        return (
            max(Int((filter.contentRect.width * scale).rounded()), 1),
            max(Int((filter.contentRect.height * scale).rounded()), 1)
        )
    }

    private static func windowCandidates() -> [CaptureWindowCandidate] {
        let list = CGWindowListCopyWindowInfo(
            [.optionAll, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
        return list.compactMap { window in
            guard let id = (window[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                let processID = (window[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                let frame = CaptureObservation.windowFrame(window) else { return nil }
            return CaptureWindowCandidate(
                windowID: id, processID: processID, frame: frame,
                alpha: (window[kCGWindowAlpha as String] as? NSNumber)?.doubleValue ?? 1,
                isOnScreen: (window[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false)
        }
    }

    private static func onlineDisplays() -> [CGDirectDisplayID] {
        var ids = [CGDirectDisplayID](repeating: 0, count: 32)
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(UInt32(ids.count), &ids, &count) == .success else { return [] }
        return Array(ids.prefix(Int(count)))
    }
}
