import Foundation

/// Share state without any platform calls. Only an explicit start makes a share
/// live, and a pause or end cancels a start already in progress.
struct CaptureLifecycle {
    enum Phase: Equatable {
        case idle
        case live
        case paused(CapturePauseReason)
    }

    private(set) var phase: Phase = .idle
    private(set) var startToken: UInt64?
    private var nextToken: UInt64 = 0

    var isPaused: Bool {
        if case .paused = phase { return true }
        return false
    }

    mutating func beginStart() -> UInt64? {
        guard startToken == nil, phase != .live else { return nil }
        nextToken += 1
        startToken = nextToken
        return nextToken
    }

    mutating func finishStart(_ token: UInt64) -> Bool {
        guard startToken == token else { return false }
        startToken = nil
        phase = .live
        return true
    }

    /// The previous phase stands: a failed resume or switch stays paused.
    mutating func abortStart(_ token: UInt64) {
        if startToken == token { startToken = nil }
    }

    /// Returns true only when a live share became paused.
    mutating func pause(_ reason: CapturePauseReason) -> Bool {
        startToken = nil
        guard phase == .live else { return false }
        phase = .paused(reason)
        return true
    }

    /// Returns true when there was a share to end.
    mutating func end() -> Bool {
        startToken = nil
        guard phase != .idle else { return false }
        phase = .idle
        return true
    }
}

struct CaptureWindowCandidate: Equatable {
    let windowID: UInt32
    let processID: Int32
    let frame: CGRect
    let alpha: Double
    let isOnScreen: Bool
}

/// Whether a reviewed window can go live. A window that left the screen without
/// a Space change is minimised or hidden, and must be seen on screen again.
struct CaptureReviewVisibility: Equatable {
    /// Allow for a Space change that posts after the window left the screen.
    static let settleTime: TimeInterval = 0.55

    /// False until the window has been seen on screen.
    private(set) var isUsable = false
    private(set) var leftAt: TimeInterval?
    private var wasOnScreen = false

    mutating func observe(isOnScreen: Bool, isAppHidden: Bool, at time: TimeInterval) {
        if isAppHidden {
            isUsable = false
            leftAt = nil
        } else if isOnScreen {
            isUsable = true
            leftAt = nil
        } else if wasOnScreen {
            leftAt = time
        }
        wasOnScreen = isOnScreen && !isAppHidden
    }

    /// Seconds to wait before `isUsable` is final.
    @discardableResult
    mutating func settle(now: TimeInterval, spaceChanges: [TimeInterval]) -> TimeInterval {
        guard let left = leftAt else { return 0 }
        if CapturePolicy.isSpaceChange(offScreenAt: left, spaceChanges: spaceChanges) {
            leftAt = nil
            return 0
        }
        let remaining = left + Self.settleTime - now
        guard remaining <= 0 else { return remaining }
        leftAt = nil
        isUsable = false
        return 0
    }
}

enum CapturePolicy {
    /// H.264 level 5.2, the largest picture Apple's H.264 encoders accept.
    static let maxEncodedWidth = 4096
    static let maxEncodedHeight = 2304
    static let minEncodedSide = 64

    /// Fit inside the limits without enlarging, with even sides for 4:2:0.
    static func outputSize(
        sourceWidth: Int, sourceHeight: Int, maxWidth: Int, maxHeight: Int
    ) -> (width: Int, height: Int) {
        let width = Double(max(sourceWidth, 1))
        let height = Double(max(sourceHeight, 1))
        let limitWidth = Double(min(max(maxWidth, minEncodedSide), maxEncodedWidth))
        let limitHeight = Double(min(max(maxHeight, minEncodedSide), maxEncodedHeight))
        let scale = min(1, limitWidth / width, limitHeight / height)
        func side(_ value: Double) -> Int {
            max(Int((value * scale).rounded(.down)) & ~1, minEncodedSide)
        }
        return (side(width), side(height))
    }

    static func framesPerSecond(_ requested: Int) -> Int { min(max(requested, 1), 120) }
    static func bitrateKbps(_ requested: Int) -> Int { min(max(requested, 100), 200_000) }

    /// A Space change posts close to the moment the window leaves the screen.
    /// Anything else counts as minimised or hidden.
    static func isSpaceChange(offScreenAt: TimeInterval, spaceChanges: [TimeInterval]) -> Bool {
        spaceChanges.contains { $0 >= offScreenAt - 0.3 && $0 <= offScreenAt + 0.5 }
    }

    /// Find the picked window on macOS versions that report only its rectangle.
    /// Two possible windows are no answer: guessing could follow the wrong one.
    static func match(
        contentRect: CGRect, candidates: [CaptureWindowCandidate]
    ) -> CaptureWindowCandidate? {
        guard contentRect.width >= 1, contentRect.height >= 1 else { return nil }
        let visible = candidates.filter { $0.alpha > 0 }
        func near(_ a: CGFloat, _ b: CGFloat) -> Bool { abs(a - b) <= 1 }
        let sameSize = visible.filter {
            near($0.frame.width, contentRect.width) && near($0.frame.height, contentRect.height)
        }
        // A zero origin may mean window-relative coordinates, so position says nothing.
        let matches = contentRect.origin == .zero ? sameSize : sameSize.filter {
            near($0.frame.minX, contentRect.minX) && near($0.frame.minY, contentRect.minY)
        }
        let onScreen = matches.filter(\.isOnScreen)
        if !onScreen.isEmpty { return onScreen.count == 1 ? onScreen[0] : nil }
        return matches.count == 1 ? matches[0] : nil
    }

    /// Reads `CGSessionCopyCurrentDictionary`. No session information counts as locked.
    static func isLocked(session: [String: Any]?) -> Bool {
        guard let session else { return true }
        if (session["CGSSessionScreenIsLocked"] as? NSNumber)?.boolValue == true { return true }
        if (session["kCGSSessionOnConsoleKey"] as? NSNumber)?.boolValue == false { return true }
        return false
    }

    /// Wait before trying hardware again after `failures` hardware failures.
    static func hardwareRetryDelay(failures: Int) -> TimeInterval {
        min(30 * pow(2, Double(max(failures - 1, 0))), 600)
    }

    /// VideoToolbox needs rising timestamps, also when a still picture is sent again.
    static func nextTimestamp(_ candidate: Int64, after previous: Int64?) -> Int64 {
        guard let previous else { return candidate }
        return max(candidate, previous + 1)
    }

    /// Noise, its helpers and WebKit's shared processes are never audio choices.
    /// Room audio may play in a WebKit process, which would echo it to viewers.
    static func isInternalAudioProcess(bundleID: String?, noiseBundleIDs: [String]) -> Bool {
        guard let bundleID = bundleID?.lowercased() else { return false }
        return (noiseBundleIDs + ["com.apple.WebKit"]).contains {
            let internalID = $0.lowercased()
            return bundleID == internalID || bundleID.hasPrefix(internalID + ".")
        }
    }

    /// Relaunched app from the same bundle. The process ID always differs.
    static func isSameApp(_ app: CaptureAudioApp, bundleID: String?, bundlePath: String?) -> Bool {
        app.bundleID == bundleID && app.bundlePath != nil && app.bundlePath == bundlePath
    }
}
