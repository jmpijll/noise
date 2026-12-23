import AppKit

@MainActor
final class LifecycleMonitor: NSObject {
    private var state = LifecycleState()
    private let act: (LifecycleState.Step) -> Void
    private var waking: DispatchWorkItem?
    private var unlocking: DispatchWorkItem?

    init(act: @escaping (LifecycleState.Step) -> Void) {
        self.act = act
        super.init()
        let screen = DistributedNotificationCenter.default()
        // AppKit holds these back while Noise is in the background unless
        // they are asked for immediately.
        screen.addObserver(self, selector: #selector(screenLocked), name: .init("com.apple.screenIsLocked"), object: nil,
                           suspensionBehavior: .deliverImmediately)
        screen.addObserver(self, selector: #selector(screenUnlocked), name: .init("com.apple.screenIsUnlocked"), object: nil,
                           suspensionBehavior: .deliverImmediately)
        // Selector observers run before the post returns, so a share is
        // paused before the Mac sleeps.
        let workspace = NSWorkspace.shared.notificationCenter
        workspace.addObserver(self, selector: #selector(willSleep), name: NSWorkspace.willSleepNotification, object: nil)
        workspace.addObserver(self, selector: #selector(didWake), name: NSWorkspace.didWakeNotification, object: nil)
        // Fast user switching: another user's session is in front.
        workspace.addObserver(self, selector: #selector(screenLocked), name: NSWorkspace.sessionDidResignActiveNotification, object: nil)
        workspace.addObserver(self, selector: #selector(screenUnlocked), name: NSWorkspace.sessionDidBecomeActiveNotification, object: nil)
        if CaptureLock.isLocked() { screenLocked() }
    }

    @objc private func screenLocked() {
        unlocking?.cancel()
        apply(state.screenLocked())
    }

    @objc private func screenUnlocked() { confirmUnlock(tries: 20) }

    /// Unlocks only once the capture engine's own check agrees. The session
    /// can report the lock, or another user in front, for a moment longer.
    private func confirmUnlock(tries: Int) {
        unlocking?.cancel()
        guard CaptureLock.isLocked() else { return apply(state.screenUnlocked()) }
        guard tries > 0 else { return }
        unlocking = after(0.5) { $0.confirmUnlock(tries: tries - 1) }
    }

    @objc private func willSleep() {
        waking?.cancel()
        apply(state.willSleep())
    }

    /// The lock can be reported just after the wake.
    @objc private func didWake() {
        waking?.cancel()
        waking = after(1.5) { $0.apply($0.state.awake(locked: CaptureLock.isLocked())) }
    }

    private func after(_ delay: TimeInterval, _ run: @escaping @MainActor (LifecycleMonitor) -> Void) -> DispatchWorkItem {
        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated { if let self { run(self) } }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
        return work
    }

    private func apply(_ steps: [LifecycleState.Step]) { steps.forEach(act) }
}
