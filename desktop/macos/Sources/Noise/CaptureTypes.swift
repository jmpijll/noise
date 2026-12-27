import Foundation

// Values shared by the capture engine and the native coordinator. See CAPTURE-API.md.

enum CaptureSourceKind: Equatable, Sendable {
    case window(windowID: UInt32, processID: Int32)
    case display(displayID: UInt32)
}

/// One choice made in the macOS picker. `id` belongs to that choice, so an old
/// review can never start a newer selection.
struct CaptureSource: Equatable, Sendable, Identifiable {
    let id: UUID
    let kind: CaptureSourceKind
    /// Window title when macOS provides it, otherwise the app or display name.
    /// Local only: never send it to viewers (W171).
    let title: String
    let appName: String?
    let bundleID: String?
    let pixelWidth: Int
    let pixelHeight: Int

    var isWindow: Bool {
        if case .window = kind { return true }
        return false
    }
}

struct CaptureAudioApp: Equatable, Sendable, Identifiable {
    let id: UUID
    let name: String
    let bundleID: String
    let bundlePath: String?
    let processID: Int32
}

enum CaptureAudioChoice: Equatable, Sendable {
    case off
    /// The app that owns the shared window, including its other windows and tabs.
    case windowApp
    /// One app during a whole-screen share.
    case app(CaptureAudioApp)
    /// Every app except Noise during a whole-screen share.
    case allMac

    /// Window shares and whole-screen shares have separate audio choices, so
    /// neither can silently widen into the other.
    func isValid(forWindow isWindow: Bool) -> Bool {
        switch self {
        case .off: return true
        case .windowApp: return isWindow
        case .app, .allMac: return !isWindow
        }
    }
}

typealias CaptureActiveAudio = CaptureAudioChoice

enum CaptureVideoCodec: String, Sendable {
    /// Hardware first, with Apple's software encoder as a fallback (W191).
    case h264
    /// Hardware only. The pipeline fails instead of changing codec.
    case h265

    var displayName: String { self == .h264 ? "H.264" : "H.265" }
}

/// A tested mode only describes one encoder configuration. Window resizes
/// and frame-rate changes must make a fresh choice.
struct HardwareEncoderMode: Equatable, Sendable {
    let width: Int
    let height: Int
    let fps: Int
    let lowLatency: Bool
}

struct CaptureSettings: Equatable, Sendable {
    /// Upper bounds. The source is scaled down to fit and never enlarged.
    var maxWidth = 1920
    var maxHeight = 1080
    var framesPerSecond = 60
    var bitrateKbps = 8_000
    var showsCursor = true
    var codec: CaptureVideoCodec = .h264
    var hevcProbe: HardwareEncoderMode?
}

struct CaptureEngineConfiguration: Sendable {
    /// True only if room audio is rendered by this process. macOS can reliably
    /// leave out this process, not a helper or a web view.
    var noisePlaybackIsInProcess = false
    /// Extra bundle IDs that belong to Noise. The main bundle is always added.
    var excludedBundleIDs: [String] = []
}

struct CaptureVideoPacket: Sendable {
    /// One Annex B access unit in the codec chosen in `CaptureSettings`.
    let data: Data
    let isKeyframe: Bool
    let width: Int
    let height: Int
    let timestampMicroseconds: Int64
    let generation: UInt64
}

struct CaptureAudioPacket: Sendable {
    /// Interleaved little-endian Float32, 48 kHz stereo.
    let data: Data
    let frameCount: Int
    let timestampMicroseconds: Int64
    let generation: UInt64

    static let sampleRate = 48_000
    static let channelCount = 2
}

struct CaptureEncoderInfo: Equatable, Sendable {
    let isHardware: Bool
    let isLowLatency: Bool
    let width: Int
    let height: Int
    var codec: CaptureVideoCodec = .h264
}

struct CaptureStats: Equatable, Sendable {
    var capturedFrames: UInt64 = 0
    var encodedFrames: UInt64 = 0
    var droppedFrames: UInt64 = 0
    var encoderFailures: UInt64 = 0
}

enum CapturePickerPurpose: Equatable, Sendable {
    case source
    case audioApp
}

enum CapturePauseReason: Equatable, Sendable {
    case user
    case changingSource
    /// Minimised, hidden with its app or otherwise taken off screen (W170).
    case windowHidden
    case locked
    case sleep
    /// Presenter Overlay would add the camera to the picture.
    case presenterOverlay
}

enum CaptureEndReason: Equatable, Sendable {
    case stopped
    case windowClosed
    case displayDisconnected
    /// Stopped from the macOS screen sharing menu.
    case stoppedInSystem
    case encoderFailed
    case captureFailed(String)
}

enum CaptureAudioFailure: Error, Equatable, Sendable {
    case startFailed(String)
    case streamStopped(String)
    case unsupportedFormat
    /// All Mac audio cannot be offered without including Noise (W186).
    case cannotExcludeNoise
    case appNotRunning
    case screenRecordingAccessNeeded
    /// The chosen app quit during the share (W190).
    case appQuit(CaptureAudioApp)
}

enum CaptureFailure: Error, Equatable, Sendable {
    /// A picker or start is already in progress.
    case busy
    /// The review belongs to an older choice.
    case staleSource
    /// macOS did not identify one exact source.
    case sourceUnverified
    case sourceUnavailable
    /// Resume was requested before the same window came back.
    case sourceNotRestored
    case noiseWindow
    case locked
    /// Presenter Overlay is on. Nothing starts until the user turns it off.
    case presenterOverlay
    /// Paused, stopped or replaced while starting.
    case superseded
    case notSharing
    case audioNotAllowedForSource
    case audioPickerUnavailable
    case screenRecordingAccessNeeded
    case audio(CaptureAudioFailure)
    case system(String)
}

enum CaptureEvent: Equatable, Sendable {
    case sourceSelected(CaptureSource)
    case pendingSourceLost(UUID)
    case pickerCancelled(CapturePickerPurpose)
    case pickerFailed(CapturePickerPurpose, CaptureFailure)
    case audioAppSelected(CaptureAudioApp)
    case live(CaptureSource)
    case paused(CapturePauseReason)
    case resumeAvailability(Bool)
    case ended(CaptureEndReason)
    case audioActive(CaptureActiveAudio)
    case audioUnavailable(CaptureAudioFailure)
    case audioAppAvailable(CaptureAudioApp)
    case audioOfferRetired
    case encoderChanged(CaptureEncoderInfo)
}
