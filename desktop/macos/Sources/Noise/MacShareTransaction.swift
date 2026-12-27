import AppKit

/// All async work belongs to one picker session. A new share never inherits a
/// previous reply, media pipe, pending audio choice, or launch credential.
@MainActor
final class MacShareTransaction {
    // Retry on a new publication only. Reusing an old picker result after
    // a failure would bypass the user's review of which source is shared.
    private static var hevcFailed = false
    let id = UUID().uuidString
    let request: ShareRequest
    var onEnd: (() -> Void)?
    private let emit: ([String: Any]) -> Void
    private let changed: () -> Void
    private let pipe: PublisherPipe
    private let capture: CaptureEngine
    private var review: ShareReview?
    private var preview: LocalPreview? {
        willSet { preview?.close() }
    }
    private var selection = ShareSelection()
    private var source: CaptureSource? { selection.source }
    private var committed: Bool { source != nil }
    private var picking: Bool { selection.picking }
    private var settings: CaptureSettings
    private var generation: NSNumber?
    private var stopped = false
    private var locked = false
    private var busy = false
    private var ready = false
    private var software: Bool?
    private var actual: [String: Any] = [:]
    private var audioChoice: CaptureAudioChoice = .off
    private var audioWarning: String?
    private var offer: CaptureAudioApp?
    private var lastPause: Bool?
    private var lastPublication: SharePublication?
    private var audioFailed = false
    private var presenterOverlay = false
    private var grant: Int?
    private var updates: Task<Void, Never>?
    private let stills: ShareStillPublisher
    private(set) var paused = false
    private(set) var muted = false
    var revision: Int { selection.revision }
    private var resumable = false
    var canResume: Bool { paused && resumable && !locked && !picking && !busy && review == nil }
    private var screen: Bool { selection.screen }
    var blocksGameOverlay: Bool { selection.blocksGameOverlay }
    var redactsNotifications: Bool { selection.redactsNotifications(paused: paused, applying: busy) }
    var title: String { source?.title ?? "" }
    var audio: String {
        switch audioChoice {
        case .off: return "off"
        case .allMac: return "system"
        case .app, .windowApp: return "app"
        }
    }

    init(request: ShareRequest, emit: @escaping ([String: Any]) -> Void, changed: @escaping () -> Void) {
        self.request = request
        self.emit = emit
        self.changed = changed
        settings = request.settings
        var dispatch: (([String: Any]) -> Void)?
        let pipe = PublisherPipe { dispatch?($0) }
        self.pipe = pipe
        // WKWebView may render call audio out of process. Do not promise
        // process exclusion unless all playback is actually in this process.
        capture = CaptureEngine(output: { generation in
            if let generation { pipe.resume(capture: generation) } else { pipe.pause() }
        }, onVideo: { pipe.video($0) }, onAudio: { pipe.audio($0) })
        stills = ShareStillPublisher(channel: request.channel, track: request.track, post: {
            try await request.post($0, $1)
        }, picture: { [capture] selection in
            guard let frame = await capture.previewFrame(for: selection), !Task.isCancelled else { return nil }
            let encoder = Task.detached(priority: .utility) { ShareStill.jpeg(frame) }
            return await withTaskCancellationHandler { await encoder.value } onCancel: { encoder.cancel() }
        })
        dispatch = { [weak self] event in self?.publisher(event) }
        capture.cursorOnHandover = { ($0 ? CursorKind.game : .window).shown() }
        capture.canFollow = { [weak self] in
            guard let self else { return false }
            return ready && !locked && !stopped && !busy && !picking && review == nil
        }
        capture.onHandover = { pipe.switchSource() }
        capture.onEvent = { [weak self] event in self?.receive(event) }
    }

    func begin() throws {
        try selection.begin()
        do { try capture.chooseSource() }
        catch { selection.cancel(); throw error }
    }

    func lock() {
        locked = true
        preview = nil
        if !committed || !ready { finish("cancelled"); return }
        pipe.pause()
        capture.haltOutput(.locked)
        review?.discard()
        review = nil
        capture.cancelPicker()
        capture.discardPendingSource()
        selection.cancel()
        paused = true
        notify()
    }

    func unlock() {
        locked = false
        notify()
    }

    func finish(_ state: String, _ message: String? = nil) {
        guard !stopped else { return }
        stopped = true
        preview = nil
        stills.stop()
        pipe.stop()
        capture.onEvent = nil
        capture.cancelPicker()
        capture.stop()
        review?.discard()
        review = nil
        updates?.cancel()
        endPublication()
        var detail: [String: Any] = ["type": "share", "state": state, "startId": request.startID, "shareId": id]
        detail["message"] = message
        emit(detail)
        onEnd?()
    }

    private func endPublication() {
        ready = false
        guard let generation else { return }
        self.generation = nil
        let request = request
        Task {
            _ = try? await request.post("streaming", ["op": "end_publication", "track": request.track,
                                                      "generation": generation])
        }
    }

    func change(_ action: String) throws {
        guard !stopped, !locked, let source else { throw MacRequestError.inactive }
        if action == "dismiss" {
            offer = nil
            audioWarning = nil
            capture.dismissAudioOffer()
            notify()
            return
        }
        if action == "mute", !muted {
            muted = true
            offer = nil
            audioWarning = nil
            pipe.setAudio(false)
            capture.setAudioMuted(true)
            notify()
            return
        }
        guard !busy, !picking, review == nil else { throw MacRequestError.busy }
        switch action {
        case "preview" where !paused && ready:
            preview = LocalPreview()
            preview?.show(capture)
        case "source": try begin()
        case "review", "quality": show(.quality, source)
        case "audio": show(.audio, source)
        case "resume":
            guard canResume else { throw MacRequestError.inactive }
            apply(.resume, source: source, choice: audioChoice, settings: settings)
        case "mute":
            guard audioChoice != .off, !paused else { throw MacRequestError.inactive }
            muted = false
            capture.setAudioMuted(false)
            pipe.setAudio(true)
            notify()
        case "restoreAudio":
            guard screen, let app = offer, !muted, !paused else { throw MacRequestError.inactive }
            offer = nil
            apply(.restore, source: source, choice: .app(app), settings: settings)
        default: throw MacRequestError.request
        }
    }

    private func receive(_ event: CaptureEvent) {
        guard !stopped else { return }
        switch event {
        case .sourceSelected(let picked):
            guard !locked, let route = selection.select(picked, request: request) else { return }
            switch route {
            case .review(let step):
                show(step, picked)
            case .publish(let step, let choice):
                var target = settings
                target.showsCursor = CursorKind(picked).shown()
                apply(step, source: picked, choice: choice, settings: target)
            }
        case .pendingSourceLost(let id):
            guard selection.pending == id else { return }
            review?.discard()
            review = nil
            rejectSelection("That source closed. Choose another source.")
            return
        case .pickerCancelled(.audioApp):
            review?.reveal()
        case .pickerFailed(.audioApp, _):
            review?.problem = "Couldn’t select that app. Choose another app or turn audio off."
            review?.reveal()
        case .pickerCancelled(.source):
            selection.cancel()
            if !committed { finish("cancelled"); return }
        case .pickerFailed(.source, let failure):
            selection.cancel()
            if failure == .screenRecordingAccessNeeded {
                show(.access, nil)
            } else if !committed {
                finish("error", "Couldn’t verify the source. Try again.")
            } else { notify("Couldn’t switch sources. Your stream is paused.") }
        case .audioAppSelected(let app):
            review?.audio = .app(app)
            review?.problem = ""
            review?.reveal()
        case .live(let picked):
            guard !locked else { capture.haltOutput(.locked); return }
            presenterOverlay = false
            if selection.commit(picked) {
                // A manual switch starts with no sound until its own audio
                // stream succeeds. A game handover commits both together.
                audioChoice = capture.activeAudio
                pipe.setAudio(!muted && audioChoice != .off)
                if let generation { stills.commit(picked.id, generation: generation) }
                preview = nil
                settings.showsCursor = capture.showsCursor ?? settings.showsCursor
                offer = nil
                audioWarning = nil
            }
            paused = false
            resumable = false
            capture.requestKeyframe()
        case .paused(let reason):
            preview = nil
            if reason == .presenterOverlay { presenterOverlay = true }
            pipe.pause()
            paused = true
        case .resumeAvailability(let value): resumable = value
        case .ended(let reason):
            if reason == .encoderFailed {
                Self.hevcFailed = true
                finish("error", "HEVC encoding stopped. Start sharing again to use H.264.")
            } else if case .captureFailed = reason { finish("error", "Capture stopped. Choose a source to share again.") }
            else { finish("ended") }
            return
        case .audioActive(let choice):
            audioChoice = choice
            if choice != .off { audioWarning = nil }
            pipe.setAudio(!muted && choice != .off)
        case .audioUnavailable(let reason):
            pipe.setAudio(false)
            audioChoice = .off
            if !muted {
                if case .appQuit = reason { audioWarning = "The app closed. Viewers can still see the screen." }
                else { audioWarning = "Stream audio couldn’t start. Viewers can still see the picture." }
            }
        case .audioAppAvailable(let app): if !muted { offer = app }
        case .audioOfferRetired: offer = nil
        case .encoderChanged(let encoder):
            software = !encoder.isHardware
        }
        notify()
    }

    private func rejectSelection(_ message: String) {
        selection.cancel()
        capture.discardPendingSource()
        if committed {
            // A legacy review may have opened a second picker for sound.
            capture.cancelPicker()
            notify(message)
        } else { finish("error", message) }
    }

    private func stopFailedAudio() {
        guard !audioFailed, audioChoice != .off else { return }
        audioFailed = true
        offer = nil
        pipe.setAudio(false)
        capture.stopFailedAudio()
        audioChoice = .off
        if !muted { audioWarning = "Stream audio disconnected. Choose Change audio to try again." }
    }

    private func publisher(_ event: [String: Any]) {
        guard !stopped else { return }
        switch event["event"] as? String {
        case "keyframe": capture.requestKeyframe(); return
        case "ready", "status":
            if event["event"] as? String == "ready" {
                guard let gen = event["generation"] as? NSNumber,
                      event["codec"] as? String == settings.codec.rawValue else {
                    finish("error", "Couldn’t confirm the stream with the server."); return
                }
                ready = true
                generation = gen
                if let source { stills.commit(source.id, generation: gen) }
                capture.requestKeyframe()
            }
            if let rate = event["effectiveKbps"] as? Int, rate > 0, grant != rate {
                grant = rate
                capture.setBitrate(kbps: min(settings.bitrateKbps, rate))
            }
            for field in ["width", "height", "fps", "effectiveKbps", "hostGrantKbps", "rttMs", "framesDropped",
                          "viewerCeilingKbps", "uplinkCeilingKbps"] {
                if event[field] != nil { actual[field] = event[field] as? NSNumber }
            }
            if let state = event["audioState"] as? String {
                if state == "failed" {
                    stopFailedAudio()
                } else {
                    audioFailed = false
                }
            }
        case "error" where event["fatal"] as? Bool == false:
            if event["scope"] as? String == "audio" {
                stopFailedAudio()
            } else {
                notify("Couldn’t update the picture. Check Sharing and try again.")
                return
            }
        case "ended", "error": finish("error", "The server connection for this share ended."); return
        default: return
        }
        notify()
    }

    private func notify(_ message: String? = nil) {
        guard !stopped else { return }
        changed()
        guard committed, ready else { return }
        let publication = SharePublication(window: source?.isWindow == true, rate: settings.bitrateKbps)
        if lastPause != paused || lastPublication != publication { writeState(publication) }
        if paused || locked { stills.pause() }
        else { stills.resume(after: updates) }
        var detail: [String: Any] = [
            "type": "share", "shareId": id, "startId": request.startID,
            "state": paused ? "paused" : "live", "sourceRevision": revision,
            "screen": screen, "title": screen ? "Entire screen" : source?.appName ?? "Window",
            "audio": audio, "muted": muted, "canResume": canResume, "codec": settings.codec.rawValue,
            "fps": settings.framesPerSecond, "resolution": settings.maxHeight,
            "kbps": settings.bitrateKbps, "metrics": actual
        ]
        detail["audioWarning"] = audioWarning
        detail["restoreApp"] = offer?.name
        detail["software"] = software
        detail["presenterOverlay"] = presenterOverlay
        detail["message"] = message
        emit(detail)
    }

    // Serialize writes so a slow Pause response cannot overtake Resume. The
    // helper gates packets locally without waiting for any network operation.
    private func writeState(_ publication: SharePublication) {
        guard let generation else { return }
        let prior = updates
        let initial = lastPublication == nil
        let publish = lastPublication != publication
        let sendPause = lastPause != paused && (!initial || paused)
        lastPublication = publication
        let paused = paused
        lastPause = paused
        updates = Task { [weak self] in
            await prior?.value
            guard let self, !self.stopped else { return }
            let request = self.request
            do {
                if publish {
                    do {
                        _ = try await request.post("streaming", publication.fields(track: request.track,
                                                                                   generation: generation))
                    } catch where !initial {
                        self.notify("The server couldn’t confirm the new quality. Check Sharing.")
                    }
                }
                if sendPause && !self.stopped {
                    _ = try await request.post("streaming", ["op":"set_paused", "track":request.track,
                        "generation":generation, "paused":paused] as [String: Any])
                }
            } catch {
                if !self.stopped { self.finish("error", "The server couldn’t confirm sharing. Update the server and try again.") }
            }
        }
    }

    private func show(_ step: ShareStep, _ picked: CaptureSource?) {
        guard !locked, !stopped else { return }
        let initial = step == .start || step == .source
            ? request.initialAudio(window: picked?.isWindow == true) : audioChoice
        let sheet = ShareReview(step: step, request: request, source: picked, settings: settings,
                                audio: initial, muted: muted, allMac: capture.allMacAudioAvailable)
        review?.discard()
        review = sheet
        let kind = picked.map(CursorKind.init)
        if let kind, step == .start || step == .source { sheet.custom.showsCursor = kind.shown() }
        if [.start, .source, .quality].contains(step) {
            sheet.checkViewers = { [request] in await request.viewerWarning($0, starting: step == .start) }
        }
        sheet.completion = { [weak self, weak sheet] confirmed in
            guard let self, let sheet, self.review === sheet else { return }
            self.review = nil
            if !confirmed {
                self.selection.cancel()
                self.capture.discardPendingSource()
                if !self.committed { self.finish("cancelled") } else { self.notify() }
                return
            }
            if step == .access {
                do { try self.begin() }
                catch { self.finish("error", "Couldn’t open the Mac picker.") }
                return
            }
            guard let picked else { return }
            if let kind, sheet.checkViewers != nil {
                UserDefaults.standard.set(sheet.settings.showsCursor, forKey: kind.key)
            }
            self.apply(step, source: picked, choice: sheet.audio, settings: sheet.settings)
        }
        sheet.pickAudio = { [weak self, weak sheet] in
            guard let self, let sheet, self.review === sheet else { return }
            do { try self.capture.chooseAudioApp(); sheet.hide() }
            catch {
                Task {
                    do {
                        sheet.apps = try await self.capture.listAudioApps()
                        sheet.problem = sheet.apps.isEmpty ? "No apps are available." : "Choose the app under One app."
                    } catch { sheet.problem = "Allow screen recording in System Settings to list audio apps." }
                }
            }
        }
        sheet.present()
        if let picked, step == .start || step == .source {
            Task { [weak self, weak sheet] in
                guard let self, let sheet, let image = try? await self.capture.previewImage(for: picked),
                      self.review === sheet, !self.locked else { return }
                sheet.preview = NSImage(cgImage: image, size: .zero)
            }
        }
    }

    private func apply(_ step: ShareStep, source picked: CaptureSource, choice: CaptureAudioChoice,
                       settings target: CaptureSettings) {
        guard !locked, !stopped, !busy else { return }
        busy = true
        changed()
        Task {
            defer {
                busy = false
                notify()
            }
            guard !stopped, !locked else { return }
            do {
                // A publication has exactly one wire codec. Presets, a new source
                // and Resume must all retain the one announced to the relay.
                var target = target
                target.codec = settings.codec
                switch step {
                case .start, .source:
                    guard selection.pending == picked.id else { return }
                    if step == .start {
                        let room = try await request.post("presence", [:])
                        guard !stopped, !locked else { return }
                        stills.configure(room)
                        target.hevcProbe = Self.hevcFailed ? nil : await request.probeHEVC(presence: room, target: target)
                        target.codec = target.hevcProbe == nil ? .h264 : .h265
                        guard !stopped, !locked else { return }
                        // The source can disappear during the network and codec
                        // checks. Validate it again before launching the helper.
                        try await capture.requireVisible(picked.id)
                        guard !stopped, !locked, selection.pending == picked.id else { return }
                        let config = try request.configuration(presence: room, settings: target, audio: false)
                        try pipe.start(config: config, local: request.local)
                    } else {
                        pipe.update(fps: target.framesPerSecond, kbps: target.bitrateKbps)
                    }
                    let old = settings
                    settings = target
                    do {
                        try await capture.goLive(picked.id, audio: choice, settings: limited(target))
                    } catch {
                        settings = old
                        if step == .source { pipe.update(fps: old.framesPerSecond, kbps: old.bitrateKbps) }
                        throw error
                    }
                case .audio, .restore:
                    offer = nil
                    audioWarning = nil
                    try await capture.changeAudio(choice)
                    if paused { audioChoice = choice }
                case .quality:
                    try await capture.update(settings: limited(target))
                    settings = target
                    pipe.update(fps: target.framesPerSecond, kbps: target.bitrateKbps)
                case .resume: try await capture.resume()
                case .access: break
                }
            } catch {
                guard !stopped, !locked else { return }
                let failure = error as? CaptureFailure
                if step == .start || step == .source {
                    guard selection.pending == picked.id else { return }
                    if request.shareOnPick, failure != .screenRecordingAccessNeeded {
                        let message: String
                        switch failure {
                        case .presenterOverlay: message = "Turn off Presenter Overlay and choose the source again."
                        case .sourceNotRestored: message = "Restore the window and choose it again."
                        case .sourceUnavailable: message = "That source closed. Choose another source."
                        default: message = committed ? "Couldn’t switch sources. Your stream is paused."
                            : "Couldn’t start sharing. Check your source and server access."
                        }
                        rejectSelection(message)
                        return
                    }
                }
                if failure == .superseded || failure == .locked {
                    if selection.pending == picked.id { rejectSelection("Choose the source again.") }
                    return
                }
                if failure == .sourceNotRestored || failure == .screenRecordingAccessNeeded || failure == .presenterOverlay {
                    if !committed {
                        pipe.stop()
                        endPublication()
                        grant = nil
                        actual.removeAll()
                    }
                    if failure == .screenRecordingAccessNeeded {
                        selection.cancel()
                        capture.discardPendingSource()
                        show(.access, nil)
                    } else if step == .start || step == .source {
                        show(step, picked)
                        review?.audio = choice
                        review?.custom = target
                        review?.preset = QualityPreset.choices(target).firstIndex { $0.settings == target } ?? 3
                        review?.problem = failure == .presenterOverlay
                            ? "Turn off Presenter Overlay in Control Center, then try again."
                            : "Restore the window, then try again."
                    } else if failure == .presenterOverlay {
                        presenterOverlay = true
                    }
                } else if failure == .audio(.screenRecordingAccessNeeded) {
                    show(.audio, picked)
                    review?.problem = "Choose the app again in the Mac picker to share its sound."
                } else if step == .audio || step == .restore {
                    audioWarning = "Stream audio couldn’t start. Choose another audio source."
                } else if step == .start || step == .source {
                    rejectSelection(committed ? "Couldn’t switch sources. Your stream is paused."
                                    : "Couldn’t start sharing. Check your source and server access.")
                } else {
                    notify("Couldn’t apply this change. Check Sharing and try again.")
                }
            }
        }
    }

    private func limited(_ target: CaptureSettings) -> CaptureSettings {
        var result = target
        if let grant { result.bitrateKbps = min(grant, target.bitrateKbps) }
        return result
    }
}
