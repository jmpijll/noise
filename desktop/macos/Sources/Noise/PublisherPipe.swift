import Darwin
import Foundation

/// Feeds captured media to the bundled `noise-mac-publish` helper.
///
/// Call `start` and `stop` on the main thread. Every other method is safe from
/// any thread and never waits for the helper. Events arrive on the main queue
/// in order, and none arrive once `stop()` has returned on the main thread.
///
/// Besides the helper's own events, this sends `keyframe` (`reason`: `start`,
/// `queue_drop` or `format`), a non-fatal `error` with scope `video`, and, if
/// the helper dies without saying so, a fatal `error` with scope `process`
/// followed by `ended` with reason `process`.
final class PublisherPipe: @unchecked Sendable {
    private let onEvent: ([String: Any]) -> Void
    private let helperURL: URL
    private let stopGrace: TimeInterval
    private let lock = NSLock()
    private var session: PublisherSession?
    private var run = 0

    convenience init(onEvent: @escaping ([String: Any]) -> Void) {
        self.init(
            helperURL: Bundle.main.bundleURL
                .appendingPathComponent("Contents/Helpers/noise-mac-publish"),
            onEvent: onEvent)
    }

    init(helperURL: URL, stopGrace: TimeInterval = 2.5,
         onEvent: @escaping ([String: Any]) -> Void) {
        self.helperURL = helperURL
        self.stopGrace = stopGrace
        self.onEvent = onEvent
    }

    deinit { session?.stop() }

    /// `config` is the helper's startup object. `local` means the server is on
    /// loopback.
    func start(config: [String: Any], local: Bool) throws {
        if let session = current, !session.isFinished { throw PublisherError.alreadyRunning }
        let queue = try PublisherQueue(config: config)
        guard FileManager.default.isExecutableFile(atPath: helperURL.path) else {
            throw PublisherError.helperMissing
        }
        let id = lock.withLock { () -> Int in
            session = nil
            run += 1
            return run
        }
        let next = PublisherSession(queue: queue, stopGrace: stopGrace) { [weak self] event in
            DispatchQueue.main.async { self?.deliver(event, run: id) }
        }
        try next.launch(helperURL, local: local)
        lock.withLock { session = next }
    }

    func video(_ packet: CaptureVideoPacket) {
        current?.change {
            guard $0.capture == packet.generation else { return }
            $0.video(data: packet.data, isKeyframe: packet.isKeyframe,
                     width: packet.width, height: packet.height,
                     timestampMicroseconds: packet.timestampMicroseconds,
                     now: DispatchTime.now().uptimeNanoseconds)
        }
    }

    func audio(_ packet: CaptureAudioPacket) {
        current?.change { if $0.capture == packet.generation { $0.audio(data: packet.data) } }
    }

    /// Closes the gate and drops queued media before returning.
    func pause() { current?.change { $0.pause() } }

    func switchSource() { current?.change { $0.switchSource() } }

    func resume(capture: UInt64) { current?.change { $0.resume(capture: capture) } }

    func setAudio(_ enabled: Bool) { current?.change { $0.setAudio(enabled) } }

    func update(fps: Int, kbps: Int) { current?.change { $0.update(fps: fps, kbps: kbps) } }

    /// Returns at once. The helper gets a short time to leave, then is killed.
    func stop() {
        let old = lock.withLock { () -> PublisherSession? in
            let old = session
            session = nil
            run += 1
            return old
        }
        old?.stop()
    }

    private var current: PublisherSession? { lock.withLock { session } }

    private func deliver(_ event: [String: Any], run id: Int) {
        guard lock.withLock({ run == id }) else { return }
        onEvent(event)
    }
}

/// One helper process. Its reader and exit handler keep it alive until exit.
private final class PublisherSession: @unchecked Sendable {
    private static let keyframeInterval: UInt64 = 500_000_000

    private let emit: ([String: Any]) -> Void
    private let stopGrace: TimeInterval
    private let process = Process()
    private let input = Pipe()
    private let output = Pipe()
    // One byte per revoked source. This pipe bypasses blocked media writes.
    private let revocations = Pipe()
    /// The only place that writes to or closes stdin.
    private let writer = DispatchQueue(label: "noise.publisher.write", qos: .userInteractive)
    private let reader = DispatchQueue(label: "noise.publisher.read", qos: .userInitiated)
    private let timer = DispatchQueue(label: "noise.publisher.timer", qos: .userInitiated)

    private let lock = NSLock()
    private var queue: PublisherQueue
    private var pumping = false
    private var lastKeyframeRequest: UInt64 = 0
    private var keyframeTimerArmed = false
    private var reaping = false
    private var sawEnded = false
    private var exited = false
    private var outputClosed = false
    private var finished = false

    init(queue: PublisherQueue, stopGrace: TimeInterval,
         emit: @escaping ([String: Any]) -> Void) {
        self.queue = queue
        self.stopGrace = stopGrace
        self.emit = emit
    }

    var isFinished: Bool { lock.withLock { finished } }

    func launch(_ url: URL, local: Bool) throws {
        var environment = ProcessInfo.processInfo.environment
        environment["NOISE_DESKTOP_HELPER_ORIGIN"] = local ? "local" : "remote"
        process.executableURL = url
        process.arguments = []
        process.environment = environment
        process.standardInput = input
        process.standardOutput = output
        // The helper uses descriptor 2 only as a read end. Never inherit a
        // writer in the child, so parent death also revokes outstanding work.
        let signal = revocations.fileHandleForWriting.fileDescriptor
        guard fcntl(signal, F_SETFD, FD_CLOEXEC) == 0,
              fcntl(signal, F_SETNOSIGPIPE, 1) == 0,
              fcntl(signal, F_SETFL, O_NONBLOCK) == 0 else { throw POSIXError(.EIO) }
        process.standardError = revocations.fileHandleForReading
        process.qualityOfService = .userInteractive

        let writeEnd = input.fileHandleForWriting.fileDescriptor
        let readEnd = output.fileHandleForReading.fileDescriptor
        // A dead helper must give EPIPE, not a signal that ends Noise.
        _ = fcntl(writeEnd, F_SETNOSIGPIPE, 1)
        _ = fcntl(writeEnd, F_SETFD, FD_CLOEXEC)
        _ = fcntl(readEnd, F_SETFD, FD_CLOEXEC)

        process.terminationHandler = { [self] _ in
            lock.withLock { exited = true }
            finishIfDone()
        }
        do {
            try process.run()
        } catch {
            process.terminationHandler = nil
            throw error
        }
        // Without these, a dead helper would never show as EPIPE or EOF.
        try? revocations.fileHandleForReading.close()
        try? input.fileHandleForReading.close()
        try? output.fileHandleForWriting.close()

        reader.async { [self] in readOutput(readEnd) }
        change { _ in }
    }

    /// Applies a change, then wakes the writer. Holds the lock only briefly.
    func change(_ body: (inout PublisherQueue) -> Void) {
        lock.lock()
        defer { lock.unlock() }
        let before = queue.source
        body(&queue)
        if queue.source != before {
            var pulse: UInt8 = 1
            let writer = revocations.fileHandleForWriting
            var count: Int
            repeat { count = Darwin.write(writer.fileDescriptor, &pulse, 1) } while count < 0 && errno == EINTR
            if count != 1 {
                // A full or broken side channel must never leave the old source live.
                try? writer.close()
                queue.stop()
            }
        }
        serviceRequests()
        if !pumping {
            pumping = true
            writer.async { [self] in pump() }
        }
    }

    func stop() {
        change { $0.stop() }
        reap()
    }

    // MARK: Writing

    private func pump() {
        let descriptor = input.fileHandleForWriting.fileDescriptor
        while true {
            lock.lock()
            let source = queue.source
            let step = queue.next(now: DispatchTime.now().uptimeNanoseconds)
            serviceRequests()
            if step == nil { pumping = false }
            lock.unlock()

            switch step {
            case nil:
                return
            case .write(let head, let body)?:
                // Controls stay ordered. Once a media header starts we must
                // finish its body for framing, even if the helper discards it.
                if body != nil, !lock.withLock({ queue.canWrite(source) }) { continue }
                if Self.write(head, to: descriptor),
                   body.map({ Self.write($0, to: descriptor) }) ?? true { continue }
                closeInput()
                reap()
                return
            case .finish(let last)?:
                _ = Self.write(last, to: descriptor)
                closeInput()
                return
            }
        }
    }

    /// Writer queue only. `pumping` stays set, so nothing uses the descriptor again.
    private func closeInput() {
        lock.withLock {
            queue.close()
            pumping = true
        }
        try? revocations.fileHandleForWriting.close()
        try? input.fileHandleForWriting.close()
    }

    private static func write(_ data: Data, to descriptor: Int32) -> Bool {
        data.withUnsafeBytes { bytes in
            var offset = 0
            while offset < bytes.count {
                let count = Darwin.write(
                    descriptor, bytes.baseAddress! + offset, bytes.count - offset)
                if count > 0 {
                    offset += count
                } else if count == 0 || errno != EINTR {
                    return false
                }
            }
            return true
        }
    }

    // MARK: Reading

    private func readOutput(_ descriptor: Int32) {
        var lines = PublisherLines()
        var buffer = [UInt8](repeating: 0, count: 16 * 1024)
        while true {
            let count = Darwin.read(descriptor, &buffer, buffer.count)
            if count < 0, errno == EINTR { continue }
            guard count > 0 else { break }
            for line in lines.append(Data(buffer[..<count])) { receive(line) }
        }
        try? output.fileHandleForReading.close()
        lock.withLock { outputClosed = true }
        finishIfDone()
    }

    private func receive(_ line: Data) {
        guard let event = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any],
              let name = event["event"] as? String
        else { return }
        if name == "sourceKeyframe" {
            if let source = event["sourceGeneration"] as? UInt64 {
                lock.withLock { queue.confirmedKeyframe(source: source) }
            }
            return
        }
        emit(event)
        switch name {
        case "ready":
            change {
                if let state = event["audioState"] as? String { $0.audioState(state) }
                $0.markReady()
            }
        case "status":
            if let state = event["audioState"] as? String {
                lock.withLock { queue.audioState(state) }
            }
        case "keyframe":
            lock.withLock { lastKeyframeRequest = DispatchTime.now().uptimeNanoseconds }
        case "ended":
            lock.withLock { sawEnded = true }
            stop()
        default:
            break
        }
    }

    // MARK: Requests

    /// Lock held. `emit` only posts to the main queue. A request inside the
    /// interval is delayed, not lost: a still source may send nothing further.
    private func serviceRequests() {
        if let message = queue.notice {
            queue.notice = nil
            emit(["event": "error", "scope": "video", "message": message, "fatal": false])
        }
        guard let reason = queue.keyframeNeeded, !keyframeTimerArmed else { return }
        let now = DispatchTime.now().uptimeNanoseconds
        let due = lastKeyframeRequest + Self.keyframeInterval
        if lastKeyframeRequest == 0 || now >= due {
            lastKeyframeRequest = now
            queue.keyframeNeeded = nil
            emit(["event": "keyframe", "reason": reason])
        } else {
            keyframeTimerArmed = true
            timer.asyncAfter(deadline: DispatchTime(uptimeNanoseconds: due)) { [weak self] in
                guard let self else { return }
                self.lock.withLock {
                    self.keyframeTimerArmed = false
                    self.serviceRequests()
                }
            }
        }
    }

    // MARK: Exit

    /// Makes sure the helper leaves, which also frees a blocked write.
    private func reap() {
        let first = lock.withLock { () -> Bool in
            defer { reaping = true }
            return !reaping && !exited
        }
        guard first else { return }
        timer.asyncAfter(deadline: .now() + stopGrace) { [self] in
            guard process.isRunning else { return }
            process.terminate()
            timer.asyncAfter(deadline: .now() + 1) { [self] in
                if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            }
        }
    }

    /// Waits for both exit and end of output, so a final `ended` is not missed.
    private func finishIfDone() {
        let unexpected = lock.withLock { () -> Bool? in
            guard exited, outputClosed, !finished else { return nil }
            finished = true
            queue.stop()
            return !sawEnded
        }
        guard let unexpected else { return }
        change { _ in }
        process.terminationHandler = nil
        guard unexpected else { return }
        emit(["event": "error", "scope": "process", "fatal": true,
              "message": "The publisher stopped unexpectedly."])
        emit(["event": "ended", "reason": "process"])
    }
}
