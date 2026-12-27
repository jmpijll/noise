import Foundation

/// Only a verified system picker response can authorize a new source.
/// A pending switch never changes the identity reported to the page.
struct ShareSelection {
    enum Route: Equatable {
        case review(ShareStep)
        case publish(ShareStep, CaptureAudioChoice)
    }

    private(set) var picking = false
    private var choice: CaptureSource?
    private(set) var source: CaptureSource?
    private(set) var revision = 0
    var pending: UUID? { choice?.id }
    var screen: Bool { source?.isWindow == false }

    // A display may already contain Noise during review or startup.
    // Keep that private until the new source has actually gone live.
    var blocksGameOverlay: Bool { screen || choice?.isWindow == false }

    func redactsNotifications(paused: Bool, applying: Bool) -> Bool {
        (screen && !paused) || (applying && blocksGameOverlay)
    }

    mutating func begin() throws {
        guard !picking, pending == nil else { throw MacRequestError.busy }
        picking = true
    }

    mutating func select(_ picked: CaptureSource, request: ShareRequest) -> Route? {
        guard picking else { return nil }
        picking = false
        choice = picked
        let step: ShareStep = source == nil ? .start : .source
        guard request.shareOnPick else { return .review(step) }
        return .publish(step, request.initialAudio(window: picked.isWindow))
    }

    /// The caller retires the initial request or leaves the previous source paused.
    mutating func cancel() {
        picking = false
        choice = nil
    }

    /// Called only by the engine's live event, including verified game moves.
    /// A resume uses the existing ID and therefore retains its revision.
    mutating func commit(_ live: CaptureSource) -> Bool {
        let changed = source?.id != live.id
        if changed { revision += 1 }
        source = live
        choice = nil
        return changed
    }
}
