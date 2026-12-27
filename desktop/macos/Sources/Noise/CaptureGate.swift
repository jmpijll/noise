import Foundation

/// The single exit for captured media. Delivery holds the lock, so once `close`
/// returns on any thread nothing more leaves. The lock is recursive: a media
/// callback may close the gate itself.
final class CaptureGate: @unchecked Sendable {
    private enum State {
        case closed
        case armed(UInt64)
        case open(UInt64)
    }

    private let lock = NSRecursiveLock()
    private var state = State.closed
    private var lastGeneration: UInt64 = 0
    private var monitor: UUID?
    private var candidate: UInt64?
    private var held = false
    private var game = false
    private var videoHeld = false
    private var stopped = false
    private var muted = false
    private var audioToken: UInt64?
    private var failedAudio: [UInt64: UInt64] = [:]

    /// Notify the publisher under the delivery lock. A busy main actor must
    /// not delay revocation or reopen a stream from a late lifecycle event.
    private let output: @Sendable (UInt64?) -> Void

    init(output: @escaping @Sendable (UInt64?) -> Void = { _ in }) {
        self.output = output
    }

    /// Close the gate and prepare the only generation that may open it next.
    func arm(monitor: UUID? = nil, game: Bool = false) -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        reset()
        failedAudio.removeAll()
        lastGeneration += 1
        self.monitor = monitor
        self.game = game
        state = .armed(lastGeneration)
        return lastGeneration
    }

    /// Reserve a silent replacement. Its callbacks cannot publish or stop
    /// the live source. Closing the live gate also invalidates the reservation.
    func reserve(replacing generation: UInt64) -> UInt64? {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state, candidate == nil else { return nil }
        lastGeneration += 1
        // Keep only the live generation and the new candidate.
        failedAudio = failedAudio.filter { $0.key == generation }
        candidate = lastGeneration
        return candidate
    }

    func replace(with generation: UInt64, monitor: UUID, game: Bool, closed: Bool, flush: () -> Void) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open = state, candidate == generation, closed || (!held && !stopped) else { return false }
        reset()
        self.monitor = monitor
        self.game = game
        state = .open(generation)
        flush()
        output(generation)
        return true
    }

    /// The main actor distinguishes a closing window from a capture error.
    func streamStopped(_ generation: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        if case .open(generation) = state {
            stopped = true
            output(nil)
        } else { close(generation) }
    }

    /// A preparing stream may be the first to see the Mac lock. Pause the
    /// live generation too, but never let a discarded stream stop a later one.
    func locked(_ generation: UInt64) -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        if candidate == generation, case .open(let live) = state {
            reset()
            return live
        }
        close(generation)
        return generation
    }

    /// A sound callback can arrive before start returns, even on a
    /// preparing game. Retire only that stream, never the picture.
    func rejectAudio(_ generation: UInt64, token: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        if case .open(generation) = state {
            if audioToken == token { audioToken = nil }
        } else if candidate != generation { return }
        failedAudio[generation] = max(failedAudio[generation] ?? 0, token)
    }

    func observe(_ id: UUID, _ observation: CaptureObservation, departed: Bool) {
        lock.lock()
        defer { lock.unlock() }
        guard monitor == id else { return }
        if observation.isLocked || observation.isAppHidden {
            reset()
        } else if observation.presence == .gone {
            stopped = true
            output(nil)
        } else if game {
            videoHeld = observation.presence == .offScreen
        } else if departed {
            hold()
        }
    }

    /// Fails if anything closed the gate since `arm`.
    func open(_ generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .armed(generation) = state, !stopped else { return false }
        state = .open(generation)
        output(generation)
        return true
    }

    func close() {
        lock.lock()
        defer { lock.unlock() }
        reset()
    }

    /// Close only if this generation is still current.
    func close(_ generation: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        if candidate == generation { candidate = nil }
        switch state {
        case .armed(generation), .open(generation): reset()
        default: break
        }
    }

    func isOpen(_ generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if case .open(generation) = state { return true }
        return false
    }

    /// Hold output while the engine works out why a window left the screen.
    func hold() {
        lock.lock()
        defer { lock.unlock() }
        if case .open = state, !held {
            held = true
            output(nil)
        }
    }

    func release(_ generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state, !stopped else { return false }
        if held { output(generation) }
        held = false
        return true
    }

    func setMuted(_ muted: Bool) {
        lock.lock()
        defer { lock.unlock() }
        self.muted = muted
    }

    /// `token` names one audio stream, so a replaced stream cannot deliver late sound.
    func openAudio(_ token: UInt64, generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state else { return false }
        if let failed = failedAudio[generation], token <= failed { return false }
        audioToken = token
        return true
    }

    func closeAudio() {
        lock.lock()
        defer { lock.unlock() }
        audioToken = nil
    }

    @discardableResult
    func deliverVideo(_ generation: UInt64, _ body: () -> Void) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state, !held, !stopped, !videoHeld else { return false }
        body()
        return true
    }

    @discardableResult
    func deliverAudio(_ generation: UInt64, token: UInt64, _ body: () -> Void) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state, !held, !stopped, !muted, audioToken == token else { return false }
        body()
        return true
    }

    private func reset() {
        if case .open = state { output(nil) }
        state = .closed
        monitor = nil
        candidate = nil
        stopped = false
        videoHeld = false
        held = false
        audioToken = nil
    }
}
