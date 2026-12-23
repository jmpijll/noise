import AppKit
import CoreGraphics
import CoreMedia
import Foundation
import ScreenCaptureKit

/// Picks, captures and encodes one share. See CAPTURE-API.md for the contract.
@MainActor
final class CaptureEngine {
    /// Runs on the main actor, in order.
    var onEvent: ((CaptureEvent) -> Void)?

    private struct Share {
        let pick: CapturePick
        let monitor: CaptureSourceMonitor
        let monitorID: UUID
        var settings: CaptureSettings
        var audio: CaptureAudioChoice
        var generation: UInt64
        var video: CaptureStreamSession?
        var pipeline: CaptureVideoPipeline?
        var outputWidth = 0
        var outputHeight = 0
        var observation: CaptureObservation?
        /// False once the window left the screen without a Space change. Seeing
        /// it on screen again makes it true.
        var isRestored = true
        /// The window just left the screen and the reason is not known yet.
        var isJudging = false
    }

    /// A reviewed choice, watched from selection so going live can tell a
    /// minimised window from one in another Space.
    private struct Pending {
        let pick: CapturePick
        let monitor: CaptureSourceMonitor
        let monitorID: UUID
        var visibility = CaptureReviewVisibility()
        var observation: CaptureObservation?
    }

    /// The parts other threads may touch.
    final class Shared: @unchecked Sendable {
        let gate = CaptureGate()
        private let lock = NSLock()
        private var pipeline: CaptureVideoPipeline?
        private var bitrate: Int?

        func setPipeline(_ next: CaptureVideoPipeline?) {
            lock.lock()
            defer { lock.unlock() }
            pipeline = next
            // A grant can arrive while awaiting ScreenCaptureKit startup.
            // Enqueue it before activation, serialized with later rate changes.
            if let bitrate { next?.setRate(kbps: bitrate) }
        }

        func currentPipeline() -> CaptureVideoPipeline? {
            lock.lock()
            defer { lock.unlock() }
            return pipeline
        }

        /// Kept for later generations until settings replace it.
        func setBitrate(_ kbps: Int?) {
            lock.lock()
            defer { lock.unlock() }
            bitrate = kbps
            if let kbps { pipeline?.setRate(kbps: kbps) }
        }

        func bitrateOverride() -> Int? {
            lock.lock()
            defer { lock.unlock() }
            return bitrate
        }
    }

    private final class Observers {
        var tokens: [(NotificationCenter, NSObjectProtocol)] = []
        deinit { tokens.forEach { $0.0.removeObserver($0.1) } }
    }

    private let configuration: CaptureEngineConfiguration
    private let noiseBundleIDs: [String]
    private let onVideo: @Sendable (CaptureVideoPacket) -> Void
    private let onAudio: @Sendable (CaptureAudioPacket) -> Void
    private nonisolated let shared = Shared()
    private let observers = Observers()
    private let picker = CapturePicker()

    private var lifecycle = CaptureLifecycle()
    private var share: Share?
    private var pending: Pending?
    private var spaceChanges: [TimeInterval] = []
    private var departures: UInt64 = 0
    private var resumeAvailable = false
    private var resizeTask: Task<Void, Never>?

    /// The stream that reported Presenter Overlay, kept only to learn when it is
    /// turned off. Its pictures are discarded.
    private var overlayWatch: (session: CaptureStreamSession, generation: UInt64)?
    /// Presenter Overlay paused this share and may still be on.
    private var overlaySuspected = false

    private var isMuted = false
    private var audioSession: CaptureStreamSession?
    private var audioToken: UInt64 = 0
    private var activeAudio = CaptureAudioChoice.off
    /// Filters returned by the picker for chosen apps, by choice.
    private var audioFilters: [UUID: SCContentFilter] = [:]
    private var lostApp: CaptureAudioApp?
    private var offeredApp: CaptureAudioApp?

    init(
        configuration: CaptureEngineConfiguration = CaptureEngineConfiguration(),
        onVideo: @escaping @Sendable (CaptureVideoPacket) -> Void,
        onAudio: @escaping @Sendable (CaptureAudioPacket) -> Void
    ) {
        self.configuration = configuration
        noiseBundleIDs = configuration.excludedBundleIDs
            + [Bundle.main.bundleIdentifier].compactMap { $0 }
        self.onVideo = onVideo
        self.onAudio = onAudio
        observeSystem()
    }

    // MARK: Access

    static var hasScreenRecordingAccess: Bool { CGPreflightScreenCaptureAccess() }

    var allMacAudioAvailable: Bool { configuration.noisePlaybackIsInProcess }

    nonisolated var stats: CaptureStats { shared.currentPipeline()?.stats ?? CaptureStats() }

    nonisolated func requestKeyframe() { shared.currentPipeline()?.requestKeyframe() }

    nonisolated func setBitrate(kbps: Int) {
        shared.setBitrate(kbps)
    }

    // MARK: Choosing

    func chooseSource() throws {
        guard picker.purpose == nil, lifecycle.startToken == nil else { throw CaptureFailure.busy }
        guard !CaptureLock.isLocked() else { throw CaptureFailure.locked }
        discardPendingSource()
        pause(.changingSource)
        picker.present(
            .source, excludedBundleIDs: noiseBundleIDs, streamsRunning: false
        ) { [weak self] outcome in self?.sourcePickerFinished(outcome) }
        refreshResumeAvailability()
    }

    func chooseAudioApp() throws {
        guard #available(macOS 15.2, *) else { throw CaptureFailure.audioPickerUnavailable }
        guard picker.purpose == nil, lifecycle.startToken == nil else { throw CaptureFailure.busy }
        guard !CaptureLock.isLocked() else { throw CaptureFailure.locked }
        picker.present(
            .audioApp, excludedBundleIDs: noiseBundleIDs, streamsRunning: share?.video != nil || overlayWatch != nil
        ) { [weak self] outcome in
            guard let self else { return }
            switch outcome {
            case .picked(let filter):
                switch CaptureSourceResolver.resolveAudioApp(
                    filter, noiseBundleIDs: self.noiseBundleIDs) {
                case .success(let pick):
                    self.audioFilters[pick.app.id] = pick.filter
                    self.emit(.audioAppSelected(pick.app))
                case .failure(let failure):
                    self.emit(.pickerFailed(.audioApp, failure))
                }
            case .cancelled:
                self.emit(.pickerCancelled(.audioApp))
            case .failed(let message):
                self.emit(.pickerFailed(.audioApp, .system(message)))
            }
            self.refreshResumeAvailability()
        }
    }

    func cancelPicker() {
        guard let purpose = picker.purpose else { return }
        picker.cancel(streamsRunning: share?.video != nil || overlayWatch != nil)
        emit(.pickerCancelled(purpose))
        refreshResumeAvailability()
    }

    func discardPendingSource() {
        pending?.monitor.cancel()
        pending = nil
    }

    /// Running apps that can supply sound. Never prompts for access.
    func listAudioApps() async throws -> [CaptureAudioApp] {
        guard Self.hasScreenRecordingAccess else {
            throw CaptureFailure.screenRecordingAccessNeeded
        }
        let content = try await SCShareableContent.excludingDesktopWindows(
            true, onScreenWindowsOnly: false)
        return content.applications
            .filter {
                !CaptureSourceResolver.isNoise($0.processID, $0.bundleIdentifier, noiseBundleIDs)
                    && NSRunningApplication(processIdentifier: $0.processID)?.activationPolicy
                        == .regular
            }
            .compactMap { CaptureSourceResolver.audioApp(processID: $0.processID) }
            .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    /// One local still for review. It never passes through the media callbacks.
    func previewImage(for source: CaptureSource, maxPixels: Int = 960) async throws -> CGImage {
        guard let pick = pending?.pick, pick.source.id == source.id else {
            throw CaptureFailure.staleSource
        }
        guard !CaptureLock.isLocked() else { throw CaptureFailure.locked }
        let size = CapturePolicy.outputSize(
            sourceWidth: source.pixelWidth, sourceHeight: source.pixelHeight,
            maxWidth: maxPixels, maxHeight: maxPixels)
        let image = try await SCScreenshotManager.captureImage(
            contentFilter: pick.filter,
            configuration: CaptureStreamSession.videoConfiguration(
                width: size.width, height: size.height, settings: CaptureSettings()))
        guard pending?.pick.source.id == source.id else { throw CaptureFailure.staleSource }
        guard !CaptureLock.isLocked() else { throw CaptureFailure.locked }
        return image
    }

    private func sourcePickerFinished(_ outcome: CapturePicker.Outcome) {
        switch outcome {
        case .picked(let filter):
            switch CaptureSourceResolver.resolve(filter, noiseBundleIDs: noiseBundleIDs) {
            case .success(let pick):
                discardPendingSource()
                let monitorID = UUID()
                pending = Pending(
                    pick: pick, monitor: monitor(pick.target, id: monitorID), monitorID: monitorID)
                emit(.sourceSelected(pick.source))
            case .failure(let failure):
                emit(.pickerFailed(.source, failure))
            }
        case .cancelled:
            emit(.pickerCancelled(.source))
        case .failed(let message):
            emit(.pickerFailed(.source, .system(message)))
        }
        refreshResumeAvailability()
    }

    // MARK: Sharing

    func goLive(
        _ sourceID: UUID, audio: CaptureAudioChoice, settings: CaptureSettings
    ) async throws {
        guard let pick = pending?.pick, pick.source.id == sourceID else {
            throw CaptureFailure.staleSource
        }
        guard audio.isValid(forWindow: pick.source.isWindow) else {
            throw CaptureFailure.audioNotAllowedForSource
        }
        try await requireVisible(sourceID)
        shared.setBitrate(nil)
        try await start(pick, audio: audio, settings: settings, resuming: false)
    }

    func resume() async throws {
        guard let share, lifecycle.isPaused else { throw CaptureFailure.notSharing }
        guard picker.purpose == nil else { throw CaptureFailure.busy }
        guard !CaptureLock.isLocked() else { throw CaptureFailure.locked }
        guard overlayWatch == nil else { throw CaptureFailure.presenterOverlay }
        guard share.isRestored, share.observation?.isAppHidden != true else {
            throw CaptureFailure.sourceNotRestored
        }
        discardPendingSource()
        try await start(share.pick, audio: share.audio, settings: share.settings, resuming: true)
    }

    /// Refuses a reviewed window that is minimised or hidden. The choice stays
    /// valid, so the user can restore the window and try again.
    private func requireVisible(_ sourceID: UUID) async throws {
        while true {
            guard let pick = pending?.pick, pick.source.id == sourceID else {
                throw CaptureFailure.superseded
            }
            let now = ProcessInfo.processInfo.systemUptime
            // Read again: the monitor may not have seen the last tenth of a second.
            let observation = CaptureObservation.read(pick.target)
            guard observation.presence != .gone else { throw CaptureFailure.sourceUnavailable }
            guard pick.source.isWindow else { return }
            pending?.visibility.observe(
                isOnScreen: observation.presence == .onScreen,
                isAppHidden: observation.isAppHidden, at: now)
            let wait = pending?.visibility.settle(now: now, spaceChanges: spaceChanges) ?? 0
            if wait <= 0 {
                guard pending?.visibility.isUsable == true else {
                    throw CaptureFailure.sourceNotRestored
                }
                return
            }
            try await Task.sleep(nanoseconds: UInt64(wait * 1_000_000_000))
        }
    }

    func pause() { pause(.user) }

    func stop() { end(.stopped) }

    /// Stops delivery before it returns, on any thread.
    nonisolated func haltOutput(_ reason: CapturePauseReason = .user) {
        shared.gate.close()
        if Thread.isMainThread {
            MainActor.assumeIsolated { pause(reason) }
        } else {
            DispatchQueue.main.async { self.pause(reason) }
        }
    }

    private func start(
        _ pick: CapturePick, audio: CaptureAudioChoice, settings: CaptureSettings, resuming: Bool
    ) async throws {
        guard !CaptureLock.isLocked() else { throw CaptureFailure.locked }
        let observation = CaptureObservation.read(pick.target)
        guard observation.presence != .gone, !observation.isAppHidden else {
            throw CaptureFailure.sourceUnavailable
        }
        guard let token = lifecycle.beginStart() else { throw CaptureFailure.busy }

        var settings = settings
        if let bitrate = shared.bitrateOverride() { settings.bitrateKbps = bitrate }
        let source = CaptureSourceResolver.pixelSize(pick.target, bounds: observation.bounds)
            ?? (width: pick.source.pixelWidth, height: pick.source.pixelHeight)
        let size = CapturePolicy.outputSize(
            sourceWidth: source.width, sourceHeight: source.height,
            maxWidth: settings.maxWidth, maxHeight: settings.maxHeight)

        let gate = shared.gate
        let generation = gate.arm()
        let pipeline = CaptureVideoPipeline(
            generation: generation, settings: settings, gate: gate, sink: onVideo,
            onEncoder: { [weak self] info in
                DispatchQueue.main.async { [weak self] in self?.encoderChanged(info, generation: generation) }
            },
            onFailure: { [weak self] message in
                DispatchQueue.main.async { [weak self] in self?.pipelineFailed(message, generation: generation) }
            })
        let video = CaptureStreamSession(
            filter: pick.filter,
            configuration: CaptureStreamSession.videoConfiguration(
                width: size.width, height: size.height, settings: settings),
            type: .screen, queue: pipeline.sampleQueue,
            handlers: handlers(generation: generation, picture: { [weak pipeline] buffer, time in
                pipeline?.offer(buffer, at: time)
            }, stopped: { [weak self] error in
                gate.close(generation)
                DispatchQueue.main.async { [weak self] in self?.videoStopped(error, generation: generation) }
            }))

        func abandon() {
            gate.close(generation)
            video.stop()
            pipeline.invalidate()
            lifecycle.abortStart(token)
            refreshResumeAvailability()
        }
        func overlayRefused() -> CaptureFailure {
            guard lifecycle.startToken == token else {
                abandon()
                return .superseded
            }
            overlaySuspected = true
            if resuming, !CaptureLock.isLocked() {
                gate.close(generation)
                pipeline.invalidate()
                lifecycle.abortStart(token)
                watchOverlay(video, generation: generation)
                refreshResumeAvailability()
            } else {
                abandon()
            }
            return .presenterOverlay
        }
        do {
            try await video.start()
        } catch {
            let superseded = lifecycle.startToken != token
            abandon()
            throw superseded ? CaptureFailure.superseded : Self.failure(error)
        }
        if let error = video.stopError {
            abandon()
            throw Self.failure(error)
        }
        // After an overlay pause, give macOS time to report that it is still on.
        // Nothing is sent meanwhile.
        if overlaySuspected { try? await Task.sleep(nanoseconds: 750_000_000) }
        if video.isOverlayActive { throw overlayRefused() }
        if resuming {
            guard share?.isRestored == true else {
                abandon()
                throw CaptureFailure.sourceNotRestored
            }
        } else {
            // The window may have been minimised while macOS was starting.
            do {
                try await requireVisible(pick.source.id)
            } catch {
                abandon()
                throw error
            }
        }
        // The Mac may have locked or the source closed while macOS was starting.
        guard !CaptureLock.isLocked() else {
            abandon()
            throw CaptureFailure.locked
        }
        guard CaptureObservation.read(pick.target).presence != .gone else {
            abandon()
            throw CaptureFailure.sourceUnavailable
        }
        guard lifecycle.startToken == token, gate.open(generation),
            lifecycle.finishStart(token)
        else {
            if video.isOverlayActive { throw overlayRefused() }
            abandon()
            throw CaptureFailure.superseded
        }

        stopOverlayWatch()
        overlaySuspected = false
        if resuming, share != nil {
            share?.generation = generation
            if share?.isJudging == true { gate.hold() }
        } else if let reviewed = pending {
            // Keep the same monitor, so nothing is missed between review and live.
            share?.monitor.cancel()
            share = Share(
                pick: pick, monitor: reviewed.monitor, monitorID: reviewed.monitorID,
                settings: settings, audio: audio, generation: generation,
                observation: reviewed.observation)
            pending = nil
        }
        share?.settings = settings
        share?.video = video
        share?.pipeline = pipeline
        share?.outputWidth = size.width
        share?.outputHeight = size.height
        shared.setPipeline(pipeline)
        pipeline.activate()
        if !resuming { retireAudioOffer() }
        guard isLive(generation) else { return }
        emit(.live(pick.source))
        refreshResumeAvailability()

        // The picture is already live, so a sound failure is only reported (W188).
        guard isLive(generation) else { return }
        do {
            // The choice may have changed while the picture was starting.
            try await startAudio(share?.audio ?? .off, generation: generation)
        } catch let failure as CaptureAudioFailure {
            audioFailed(failure, generation: generation)
        } catch {
            // A newer audio choice or a pause replaced this one.
        }
    }

    func update(settings: CaptureSettings) async throws {
        guard share != nil else { throw CaptureFailure.notSharing }
        guard share?.settings.codec == settings.codec else { throw CaptureFailure.busy }
        guard lifecycle.startToken == nil else { throw CaptureFailure.busy }
        shared.setBitrate(nil)
        share?.settings = settings
        share?.pipeline?.setRate(
            kbps: settings.bitrateKbps, framesPerSecond: settings.framesPerSecond)
        do {
            try await applyVideoConfiguration(force: true)
        } catch {
            throw Self.failure(error)
        }
    }

    private func pause(_ reason: CapturePauseReason) {
        // A start in progress is cancelled even when nothing is live yet.
        shared.gate.close()
        guard lifecycle.pause(reason) else {
            // Locking, sleeping or changing source ends all capture, also this.
            if reason != .user, reason != .presenterOverlay, overlayWatch != nil {
                stopOverlayWatch()
                refreshResumeAvailability()
            }
            return
        }
        if reason == .presenterOverlay {
            overlaySuspected = true
            if let share, let video = share.video, video.isOverlayActive {
                self.share?.video = nil
                watchOverlay(video, generation: share.generation)
            }
        }
        stopStreams()
        emit(.paused(reason))
        refreshResumeAvailability()
    }

    private func end(_ reason: CaptureEndReason) {
        shared.gate.close()
        let ended = lifecycle.end()
        picker.cancel(streamsRunning: false)
        discardPendingSource()
        guard ended else { return }
        stopStreams()
        stopOverlayWatch()
        overlaySuspected = false
        share?.monitor.cancel()
        share = nil
        retireAudioOffer()
        audioFilters.removeAll()
        isMuted = false
        shared.gate.setMuted(false)
        shared.setBitrate(nil)
        resumeAvailable = false
        emit(.ended(reason))
    }

    private func stopStreams() {
        resizeTask?.cancel()
        resizeTask = nil
        shared.setPipeline(nil)
        share?.video?.stop()
        share?.pipeline?.invalidate()
        share?.video = nil
        share?.pipeline = nil
        stopAudio()
    }

    private func watchOverlay(_ session: CaptureStreamSession, generation: UInt64) {
        stopOverlayWatch()
        overlayWatch = (session, generation)
    }

    private func stopOverlayWatch() {
        overlayWatch?.session.stop()
        overlayWatch = nil
    }

    /// Only makes Resume available. The share stays paused.
    private func overlayStopped(generation: UInt64) {
        guard overlayWatch?.generation == generation else { return }
        stopOverlayWatch()
        overlaySuspected = false
        refreshResumeAvailability()
    }

    private func isLive(_ generation: UInt64) -> Bool {
        lifecycle.phase == .live && share?.generation == generation
    }

    // MARK: Stream callbacks

    private func handlers(
        generation: UInt64,
        picture: @escaping @Sendable (CVPixelBuffer, CMTime) -> Void = { _, _ in },
        sound: @escaping @Sendable (Data, Int, Int64) -> Void = { _, _, _ in },
        unsupportedSound: @escaping @Sendable () -> Void = {},
        stopped: @escaping @Sendable (NSError) -> Void
    ) -> CaptureStreamSession.Handlers {
        let gate = shared.gate
        return CaptureStreamSession.Handlers(
            picture: picture, sound: sound, unsupportedSound: unsupportedSound,
            locked: { [weak self] in
                gate.close(generation)
                DispatchQueue.main.async { [weak self] in self?.interrupted(.locked, generation: generation) }
            },
            presenterOverlay: { [weak self] in
                gate.close(generation)
                DispatchQueue.main.async { [weak self] in
                    self?.interrupted(.presenterOverlay, generation: generation)
                }
            },
            presenterOverlayStopped: { [weak self] in
                DispatchQueue.main.async { [weak self] in
                    self?.overlayStopped(generation: generation)
                }
            },
            stopped: stopped)
    }

    private func interrupted(_ reason: CapturePauseReason, generation: UInt64) {
        if isLive(generation) { pause(reason) }
    }

    private func encoderChanged(_ info: CaptureEncoderInfo, generation: UInt64) {
        if isLive(generation) { emit(.encoderChanged(info)) }
    }

    private func pipelineFailed(_ message: String, generation: UInt64) {
        if isLive(generation) {
            end(share?.settings.codec == .h265 ? .encoderFailed : .captureFailed(message))
        }
    }

    private func videoStopped(_ error: NSError, generation: UInt64) {
        if overlayWatch?.generation == generation {
            stopOverlayWatch()
            if error.domain == SCStreamError.errorDomain,
                error.code == SCStreamError.Code.userStopped.rawValue {
                end(.stoppedInSystem)
            } else {
                // Its state is unknown now, so Resume checks for it again.
                refreshResumeAvailability()
            }
            return
        }
        guard isLive(generation), let share else { return }
        if CaptureLock.isLocked() {
            pause(.locked)
        } else if CaptureObservation.read(share.pick.target).presence == .gone {
            end(share.pick.source.isWindow ? .windowClosed : .displayDisconnected)
        } else if error.domain == SCStreamError.errorDomain,
            error.code == SCStreamError.Code.userStopped.rawValue {
            end(.stoppedInSystem)
        } else {
            end(.captureFailed(error.localizedDescription))
        }
    }

    // MARK: Source and lock

    private func monitor(_ target: CaptureTarget, id: UUID) -> CaptureSourceMonitor {
        let gate = shared.gate
        return CaptureSourceMonitor(target: target) { [weak self] previous, observation in
            let time = ProcessInfo.processInfo.systemUptime
            // Stop output here first. The main actor may be busy.
            if observation.isLocked || observation.isAppHidden || observation.presence == .gone {
                gate.close()
            } else if previous?.presence == .onScreen, observation.presence == .offScreen {
                gate.hold()
            }
            DispatchQueue.main.async { [weak self] in self?.observed(observation, at: time, monitorID: id) }
        }
    }

    private func observed(_ next: CaptureObservation, at time: TimeInterval, monitorID: UUID) {
        if pending?.monitorID == monitorID {
            pending?.observation = next
            pending?.visibility.observe(
                isOnScreen: next.presence == .onScreen, isAppHidden: next.isAppHidden, at: time)
            settlePending()
        }
        guard let current = share, current.monitorID == monitorID else {
            // A replaced source may have closed the gate as the new one opened it.
            if let share, isLive(share.generation) {
                if !shared.gate.isOpen(share.generation) {
                    pause(.changingSource)
                } else if !share.isJudging, shared.gate.release(share.generation) {
                    requestKeyframe()
                }
            }
            return
        }
        let previous = current.observation
        share?.observation = next

        if next.presence == .gone {
            end(current.pick.source.isWindow ? .windowClosed : .displayDisconnected)
            return
        }
        if next.isLocked {
            pause(.locked)
        } else if next.isAppHidden {
            share?.isRestored = false
            pause(.windowHidden)
        }
        if next.presence == .onScreen {
            share?.isRestored = !next.isAppHidden
            if let previous, previous.bounds != next.bounds { scheduleResize() }
        } else if previous?.presence == .onScreen {
            leftScreen(at: time, monitorID: monitorID)
        }
        refreshResumeAvailability()
    }

    /// macOS does not say why a window left the screen. The monitor already holds
    /// output. Keep the share only if the user changed Space.
    private func leftScreen(at time: TimeInterval, monitorID: UUID) {
        // Again here: the gate may have opened after the monitor's own hold.
        shared.gate.hold()
        share?.isJudging = true
        departures += 1
        let departure = departures
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 550_000_000)
            guard let self, let share = self.share, share.monitorID == monitorID
            else { return }
            if self.departures == departure { self.share?.isJudging = false }
            if CapturePolicy.isSpaceChange(offScreenAt: time, spaceChanges: self.spaceChanges) {
                // A later departure is still being judged and keeps its hold.
                if self.departures == departure, self.shared.gate.release(share.generation) {
                    self.requestKeyframe()
                }
            } else {
                // Back on screen already still needs an explicit Resume (W170).
                if share.observation?.presence != .onScreen { self.share?.isRestored = false }
                if self.isLive(share.generation) { self.pause(.windowHidden) }
                self.refreshResumeAvailability()
            }
        }
    }

    /// Judge now, while the Space changes around the departure are still known.
    private func settlePending() {
        pending?.visibility.settle(
            now: ProcessInfo.processInfo.systemUptime, spaceChanges: spaceChanges)
    }

    private func scheduleResize() {
        guard lifecycle.phase == .live else { return }
        resizeTask?.cancel()
        resizeTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 250_000_000)
            guard !Task.isCancelled else { return }
            // On failure the old size stays and macOS keeps scaling into it.
            try? await self?.applyVideoConfiguration(force: false)
        }
    }

    private func applyVideoConfiguration(force: Bool) async throws {
        guard lifecycle.phase == .live, let share, let video = share.video else { return }
        let bounds = share.observation?.bounds
            ?? CaptureObservation.read(share.pick.target).bounds
        guard let source = CaptureSourceResolver.pixelSize(share.pick.target, bounds: bounds)
        else { return }
        let size = CapturePolicy.outputSize(
            sourceWidth: source.width, sourceHeight: source.height,
            maxWidth: share.settings.maxWidth, maxHeight: share.settings.maxHeight)
        guard force || size.width != share.outputWidth || size.height != share.outputHeight
        else { return }
        let generation = share.generation
        try await video.update(CaptureStreamSession.videoConfiguration(
            width: size.width, height: size.height, settings: share.settings))
        guard self.share?.generation == generation else { return }
        self.share?.outputWidth = size.width
        self.share?.outputHeight = size.height
    }

    private func refreshResumeAvailability() {
        let available: Bool
        if let share, lifecycle.isPaused, lifecycle.startToken == nil, picker.purpose == nil,
            overlayWatch == nil {
            available = share.isRestored && share.observation?.isAppHidden != true
                && !CaptureLock.isLocked()
        } else {
            available = false
        }
        guard available != resumeAvailable else { return }
        resumeAvailable = available
        emit(.resumeAvailability(available))
    }

    // MARK: Audio

    func setAudioMuted(_ muted: Bool) {
        shared.gate.setMuted(muted)
        isMuted = muted
        if muted { retireAudioOffer() }
    }

    func dismissAudioOffer() { retireAudioOffer() }

    /// Cuts stream audio when the publisher can no longer send it. No sound is
    /// delivered after this returns and no event is sent for it. The picture and
    /// a deliberate mute are unchanged. Resume does not bring the sound back.
    func stopFailedAudio() {
        stopAudio()
        share?.audio = .off
        lostApp = nil
        offeredApp = nil
    }

    /// The previous sound stops first and never comes back on failure.
    func changeAudio(_ choice: CaptureAudioChoice) async throws {
        guard let current = share else { throw CaptureFailure.notSharing }
        guard choice.isValid(forWindow: current.pick.source.isWindow) else {
            throw CaptureFailure.audioNotAllowedForSource
        }
        retireAudioOffer()
        stopAudio()
        share?.audio = choice
        // While paused, the choice applies at Resume.
        guard isLive(current.generation) else { return }
        do {
            try await startAudio(choice, generation: current.generation)
        } catch let failure as CaptureAudioFailure {
            share?.audio = .off
            emit(.audioActive(.off))
            throw CaptureFailure.audio(failure)
        }
    }

    /// Throws `CaptureAudioFailure`, or `CaptureFailure.superseded` when a newer
    /// choice, a pause or the end of the share replaced this start.
    private func startAudio(_ choice: CaptureAudioChoice, generation: UInt64) async throws {
        stopAudio()
        let token = audioToken
        if choice == .off {
            emit(.audioActive(.off))
            return
        }
        guard let filter = try await audioFilter(choice) else { throw CaptureFailure.superseded }
        guard audioToken == token, isLive(generation) else { throw CaptureFailure.superseded }

        let gate = shared.gate
        let deliver = onAudio
        let session = CaptureStreamSession(
            filter: filter, configuration: CaptureStreamSession.audioConfiguration(),
            type: .audio, queue: DispatchQueue(label: "noise.capture.audio", qos: .userInteractive),
            handlers: handlers(generation: generation, sound: { data, frames, time in
                gate.deliverAudio(generation, token: token) {
                    deliver(CaptureAudioPacket(
                        data: data, frameCount: frames, timestampMicroseconds: time,
                        generation: generation))
                }
            }, unsupportedSound: { [weak self] in
                DispatchQueue.main.async { [weak self] in self?.audioStopped(.unsupportedFormat, token: token) }
            }, stopped: { [weak self] error in
                let message = error.localizedDescription
                DispatchQueue.main.async { [weak self] in
                    self?.audioStopped(.streamStopped(message), token: token)
                }
            }))
        audioSession = session
        do {
            try await session.start()
        } catch {
            guard audioToken == token else { throw CaptureFailure.superseded }
            stopAudio()
            throw CaptureAudioFailure.startFailed(error.localizedDescription)
        }
        guard audioToken == token, isLive(generation) else {
            session.stop()
            throw CaptureFailure.superseded
        }
        if let error = session.stopError {
            stopAudio()
            throw CaptureAudioFailure.startFailed(error.localizedDescription)
        }
        // The app may have quit while its stream was starting.
        if case .app(let app) = choice, !Self.isRunning(app) {
            stopAudio()
            throw CaptureAudioFailure.appQuit(app)
        }
        guard gate.openAudio(token, generation: generation) else {
            throw CaptureFailure.superseded
        }
        activeAudio = choice
        emit(.audioActive(choice))
    }

    /// Always the exact requested scope. There is no wider fallback.
    private func audioFilter(_ choice: CaptureAudioChoice) async throws -> SCContentFilter? {
        guard let share else { return nil }
        switch choice {
        case .off:
            return nil
        case .windowApp:
            // For one window, macOS supplies the sound of the app that owns it.
            return share.pick.filter
        case .allMac:
            guard allMacAudioAvailable else { throw CaptureAudioFailure.cannotExcludeNoise }
            return share.pick.filter
        case .app(let app):
            guard Self.isRunning(app),
                !CaptureSourceResolver.isNoise(app.processID, app.bundleID, noiseBundleIDs)
            else { throw CaptureAudioFailure.appNotRunning }
            if let filter = audioFilters[app.id] { return filter }
            guard Self.hasScreenRecordingAccess else {
                throw CaptureAudioFailure.screenRecordingAccessNeeded
            }
            let content: SCShareableContent
            do {
                content = try await SCShareableContent.excludingDesktopWindows(
                    true, onScreenWindowsOnly: false)
            } catch {
                throw CaptureAudioFailure.startFailed(error.localizedDescription)
            }
            guard let match = content.applications.first(where: {
                $0.processID == app.processID && $0.bundleIdentifier == app.bundleID
            }) else { throw CaptureAudioFailure.appNotRunning }
            guard case .display(let displayID) = share.pick.source.kind,
                let display = content.displays.first(where: { $0.displayID == displayID })
            else { throw CaptureAudioFailure.startFailed("The shared display is unavailable") }
            return SCContentFilter(display: display, including: [match], exceptingWindows: [])
        }
    }

    private func stopAudio() {
        audioToken += 1
        shared.gate.closeAudio()
        audioSession?.stop()
        audioSession = nil
        activeAudio = .off
    }

    /// Only for a stream that already delivered sound. `startAudio` reports the rest.
    private func audioStopped(_ failure: CaptureAudioFailure, token: UInt64) {
        guard audioToken == token, activeAudio != .off, let share else { return }
        if case .app(let app) = activeAudio, !Self.isRunning(app) {
            audioFailed(.appQuit(app), generation: share.generation)
        } else {
            audioFailed(failure, generation: share.generation)
        }
    }

    private func audioFailed(_ failure: CaptureAudioFailure, generation: UInt64) {
        guard share?.generation == generation else { return }
        stopAudio()
        // A later Resume must not retry by itself (W188, W190).
        share?.audio = .off
        if case .appQuit(let app) = failure, !isMuted { lostApp = app } else { lostApp = nil }
        emit(.audioActive(.off))
        // A deliberate mute never triggers the notice or the offer (W188, W190).
        guard !isMuted else { return }
        emit(.audioUnavailable(failure))
        offerLostApp()
    }

    private static func isRunning(_ app: CaptureAudioApp) -> Bool {
        guard let running = NSRunningApplication(processIdentifier: app.processID) else {
            return false
        }
        return !running.isTerminated && running.bundleIdentifier == app.bundleID
    }

    private func offerLostApp() {
        guard let lostApp, offeredApp == nil, !isMuted, share != nil else { return }
        let match = NSRunningApplication.runningApplications(withBundleIdentifier: lostApp.bundleID)
            .first {
                !$0.isTerminated && CapturePolicy.isSameApp(
                    lostApp, bundleID: $0.bundleIdentifier, bundlePath: $0.bundleURL?.path)
            }
        guard let match, let app = CaptureSourceResolver.audioApp(processID: match.processIdentifier)
        else { return }
        offeredApp = app
        emit(.audioAppAvailable(app))
    }

    private func retireAudioOffer() {
        lostApp = nil
        guard offeredApp != nil else { return }
        offeredApp = nil
        emit(.audioOfferRetired)
    }

    private func appTerminated(_ processID: Int32) {
        if offeredApp?.processID == processID {
            offeredApp = nil
            emit(.audioOfferRetired)
        }
        // Checked while paused too, so Resume cannot bring the sound back.
        if let share, case .app(let app) = share.audio, app.processID == processID {
            audioFailed(.appQuit(app), generation: share.generation)
        }
    }

    // MARK: System

    private func observeSystem() {
        let workspace = NSWorkspace.shared.notificationCenter
        func observe(
            _ center: NotificationCenter, _ name: Notification.Name,
            _ handler: @escaping @MainActor (CaptureEngine, Int32?) -> Void
        ) {
            let token = center.addObserver(forName: name, object: nil, queue: .main) {
                [weak self] notification in
                let app = notification.userInfo?[NSWorkspace.applicationUserInfoKey]
                    as? NSRunningApplication
                let processID = app?.processIdentifier
                MainActor.assumeIsolated {
                    guard let self else { return }
                    handler(self, processID)
                }
            }
            observers.tokens.append((center, token))
        }
        observe(workspace, NSWorkspace.activeSpaceDidChangeNotification) { engine, _ in
            let now = ProcessInfo.processInfo.systemUptime
            engine.spaceChanges = engine.spaceChanges.filter { $0 > now - 5 } + [now]
            engine.settlePending()
        }
        observe(workspace, NSWorkspace.willSleepNotification) { engine, _ in engine.pause(.sleep) }
        observe(workspace, NSWorkspace.sessionDidResignActiveNotification) { engine, _ in
            engine.pause(.locked)
        }
        observe(workspace, NSWorkspace.didTerminateApplicationNotification) { engine, processID in
            if let processID { engine.appTerminated(processID) }
        }
        observe(workspace, NSWorkspace.didLaunchApplicationNotification) { engine, _ in
            engine.offerLostApp()
        }
        let distributed = DistributedNotificationCenter.default()
        observe(distributed, Notification.Name("com.apple.screenIsLocked")) { engine, _ in
            engine.pause(.locked)
        }
        observe(distributed, Notification.Name("com.apple.screenIsUnlocked")) { engine, _ in
            engine.refreshResumeAvailability()
        }
    }

    private func emit(_ event: CaptureEvent) { onEvent?(event) }

    private static func failure(_ error: any Error) -> CaptureFailure {
        if let failure = error as? CaptureFailure { return failure }
        let error = error as NSError
        if error.domain == SCStreamError.errorDomain,
            error.code == SCStreamError.Code.userDeclined.rawValue {
            return .screenRecordingAccessNeeded
        }
        return .system(error.localizedDescription)
    }
}
