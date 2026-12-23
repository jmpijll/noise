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
    private var held = false
    private var muted = false
    private var audioToken: UInt64?

    /// Close the gate and prepare the only generation that may open it next.
    func arm() -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        reset()
        lastGeneration += 1
        state = .armed(lastGeneration)
        return lastGeneration
    }

    /// Fails if anything closed the gate since `arm`.
    func open(_ generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .armed(generation) = state else { return false }
        state = .open(generation)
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
        if case .open = state { held = true }
    }

    func release(_ generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state else { return false }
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
        guard case .open(generation) = state, !held else { return false }
        body()
        return true
    }

    @discardableResult
    func deliverAudio(_ generation: UInt64, token: UInt64, _ body: () -> Void) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard case .open(generation) = state, !held, !muted, audioToken == token else { return false }
        body()
        return true
    }

    private func reset() {
        state = .closed
        held = false
        audioToken = nil
    }
}
