import AppKit
import CoreGraphics
import Foundation

/// The exact thing the user picked, checked by identity and not by title.
enum CaptureTarget: Equatable, Sendable {
    case window(id: UInt32, processID: Int32)
    case display(id: UInt32, vendor: UInt32, model: UInt32, serial: UInt32)

    static func forDisplay(_ id: CGDirectDisplayID) -> CaptureTarget {
        .display(
            id: id, vendor: CGDisplayVendorNumber(id), model: CGDisplayModelNumber(id),
            serial: CGDisplaySerialNumber(id))
    }
}

struct CaptureObservation: Equatable, Sendable {
    enum Presence: Equatable, Sendable {
        case onScreen
        case offScreen
        case gone
    }

    var presence: Presence
    var isLocked: Bool
    var isAppHidden = false
    /// Global points, top-left origin.
    var bounds: CGRect = .zero

    /// Uses only window server data that needs no screen recording access.
    static func read(_ target: CaptureTarget) -> CaptureObservation {
        let locked = CaptureLock.isLocked()
        switch target {
        case .display(let id, _, _, _):
            guard CGDisplayIsOnline(id) != 0, CaptureTarget.forDisplay(id) == target else {
                return CaptureObservation(presence: .gone, isLocked: locked)
            }
            return CaptureObservation(
                presence: .onScreen, isLocked: locked, bounds: CGDisplayBounds(id))
        case .window(let id, let processID):
            guard let list = CGWindowListCopyWindowInfo([.optionIncludingWindow], id)
                as? [[String: Any]]
            else { return CaptureObservation(presence: .offScreen, isLocked: locked) }
            guard let window = list.first(where: {
                ($0[kCGWindowNumber as String] as? NSNumber)?.uint32Value == id
                    && ($0[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == processID
            }) else { return CaptureObservation(presence: .gone, isLocked: locked) }
            let onScreen = (window[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false
            let hidden = NSRunningApplication(processIdentifier: processID)?.isHidden ?? false
            return CaptureObservation(
                presence: onScreen ? .onScreen : .offScreen, isLocked: locked, isAppHidden: hidden,
                bounds: windowFrame(window) ?? .zero)
        }
    }

    static func windowFrame(_ window: [String: Any]) -> CGRect? {
        guard let value = window[kCGWindowBounds as String] as? NSDictionary else { return nil }
        return CGRect(dictionaryRepresentation: value as CFDictionary)
    }
}

/// Watches the source and the lock ten times a second, live or paused. A still
/// picture produces no samples, so sample checks alone would miss a lock.
final class CaptureSourceMonitor: @unchecked Sendable {
    private let queue = DispatchQueue(label: "noise.capture.monitor", qos: .userInteractive)
    private let timer: DispatchSourceTimer
    private var last: CaptureObservation?
    private var missing = 0

    /// `onChange` runs on the monitor queue, first call included.
    init(
        target: CaptureTarget,
        onChange: @escaping @Sendable (_ previous: CaptureObservation?, _ next: CaptureObservation) -> Void
    ) {
        timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now(), repeating: .milliseconds(100), leeway: .milliseconds(10))
        timer.setEventHandler { [weak self] in
            guard let self else { return }
            var now = CaptureObservation.read(target)
            // Ending is final, so a source must be missing twice in a row.
            self.missing = now.presence == .gone ? self.missing + 1 : 0
            if self.missing == 1 { now.presence = .offScreen }
            guard now != self.last else { return }
            let previous = self.last
            self.last = now
            onChange(previous, now)
        }
        timer.resume()
    }

    func cancel() { timer.cancel() }

    deinit { timer.cancel() }
}
