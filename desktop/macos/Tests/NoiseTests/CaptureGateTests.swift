import XCTest

@testable import Noise

final class CaptureGateTests: XCTestCase {
    func testOnlyTheArmedGenerationOpens() {
        let gate = CaptureGate()
        let old = gate.arm()
        let new = gate.arm()
        XCTAssertFalse(gate.open(old))
        XCTAssertFalse(gate.deliverVideo(new) {})
        XCTAssertTrue(gate.open(new))
        XCTAssertFalse(gate.deliverVideo(old) {})
        XCTAssertTrue(gate.deliverVideo(new) {})
        gate.close(old)
        XCTAssertTrue(gate.isOpen(new))
        gate.close(new)
        XCTAssertFalse(gate.deliverVideo(new) {})
        XCTAssertFalse(gate.open(new))
    }

    func testCloseWhileStartingPreventsOpening() {
        let gate = CaptureGate()
        let generation = gate.arm()
        gate.close()
        XCTAssertFalse(gate.open(generation))
    }

    func testHoldCoversPictureAndSound() {
        let gate = CaptureGate()
        let generation = gate.arm()
        XCTAssertTrue(gate.open(generation))
        XCTAssertTrue(gate.openAudio(1, generation: generation))
        gate.hold()
        XCTAssertFalse(gate.deliverVideo(generation) {})
        XCTAssertFalse(gate.deliverAudio(generation, token: 1) {})
        XCTAssertTrue(gate.release(generation))
        XCTAssertTrue(gate.deliverAudio(generation, token: 1) {})
    }

    func testMuteSurvivesANewGenerationAndOldSoundStaysOut() {
        let gate = CaptureGate()
        gate.setMuted(true)
        let generation = gate.arm()
        XCTAssertFalse(gate.openAudio(1, generation: generation))
        XCTAssertTrue(gate.open(generation))
        XCTAssertTrue(gate.openAudio(1, generation: generation))
        XCTAssertFalse(gate.deliverAudio(generation, token: 1) {})
        XCTAssertTrue(gate.deliverVideo(generation) {})
        gate.setMuted(false)
        XCTAssertTrue(gate.openAudio(2, generation: generation))
        XCTAssertFalse(gate.deliverAudio(generation, token: 1) {})
        XCTAssertTrue(gate.deliverAudio(generation, token: 2) {})
    }

    func testCallbackMayCloseTheGate() {
        let gate = CaptureGate()
        let generation = gate.arm()
        XCTAssertTrue(gate.open(generation))
        XCTAssertTrue(gate.deliverVideo(generation) { gate.close() })
        XCTAssertFalse(gate.deliverVideo(generation) {})
    }

    func testCloseWaitsForARunningCallback() {
        let gate = CaptureGate()
        let generation = gate.arm()
        XCTAssertTrue(gate.open(generation))
        let entered = DispatchSemaphore(value: 0)
        let leave = DispatchSemaphore(value: 0)
        let closed = expectation(description: "closed")
        let closedEarly = expectation(description: "closed early")
        closedEarly.isInverted = true
        DispatchQueue.global().async {
            gate.deliverVideo(generation) {
                entered.signal()
                leave.wait()
            }
        }
        entered.wait()
        DispatchQueue.global().async {
            gate.close()
            closedEarly.fulfill()
            closed.fulfill()
        }
        wait(for: [closedEarly], timeout: 0.1)
        leave.signal()
        wait(for: [closed], timeout: 2)
        XCTAssertFalse(gate.deliverVideo(generation) {})
    }
}

extension CaptureGateTests {
    func testStopLockAndUserSelectionCancelReplacement() throws {
        for action in ["stop", "lock", "select"] {
            let gate = CaptureGate(), id = UUID()
            let old = gate.arm(monitor: id)
            XCTAssertTrue(gate.open(old))
            let next = try XCTUnwrap(gate.reserve(replacing: old))
            if action == "lock" {
                gate.observe(id, .init(presence: .onScreen, isLocked: true), departed: false)
            } else {
                gate.close()
            }
            if action == "select" {
                let chosen = gate.arm()
                XCTAssertTrue(gate.open(chosen))
                XCTAssertFalse(gate.replace(with: next, monitor: UUID(), game: true, closed: true) { XCTFail() })
                XCTAssertTrue(gate.deliverVideo(chosen) {})
            }
            XCTAssertFalse(gate.replace(with: next, monitor: UUID(), game: true, closed: true) { XCTFail() })
            XCTAssertFalse(gate.deliverVideo(next) {})
        }
    }

    func testLockSeenFirstByPreparingStreamInvalidatesBoth() throws {
        let gate = CaptureGate()
        let old = gate.arm()
        XCTAssertTrue(gate.open(old))
        let next = try XCTUnwrap(gate.reserve(replacing: old))
        XCTAssertEqual(gate.locked(next), old)
        XCTAssertFalse(gate.deliverVideo(old) {})
        XCTAssertFalse(gate.replace(with: next, monitor: UUID(), game: true, closed: true) { XCTFail() })
        let resumed = gate.arm()
        XCTAssertTrue(gate.open(resumed))
        XCTAssertEqual(gate.locked(next), next)
        XCTAssertTrue(gate.isOpen(resumed))
    }

    func testPreparationAndFailureLeaveLauncherLive() throws {
        let gate = CaptureGate()
        let old = gate.arm()
        XCTAssertTrue(gate.open(old))
        XCTAssertTrue(gate.openAudio(1, generation: old))
        let next = try XCTUnwrap(gate.reserve(replacing: old))
        XCTAssertNil(gate.reserve(replacing: old))
        XCTAssertFalse(gate.deliverVideo(next) {})
        XCTAssertFalse(gate.openAudio(2, generation: next))
        XCTAssertFalse(gate.deliverAudio(next, token: 1) {})
        gate.streamStopped(next)
        XCTAssertFalse(gate.replace(with: next, monitor: UUID(), game: true, closed: false) { XCTFail() })
        XCTAssertTrue(gate.deliverVideo(old) {})
        XCTAssertTrue(gate.deliverAudio(old, token: 1) {})
        let retry = try XCTUnwrap(gate.reserve(replacing: old))
        gate.streamStopped(next)
        XCTAssertTrue(gate.replace(with: retry, monitor: UUID(), game: true, closed: false) {})
    }

    func testAudioFailureDoesNotDiscardGamePictureOrLeakLauncherSound() throws {
        let gate = CaptureGate()
        let old = gate.arm()
        XCTAssertTrue(gate.open(old))
        XCTAssertTrue(gate.openAudio(1, generation: old))
        let game = try XCTUnwrap(gate.reserve(replacing: old))
        gate.rejectAudio(game, token: 2)
        XCTAssertTrue(gate.deliverAudio(old, token: 1) {})
        gate.rejectAudio(old, token: 1)
        XCTAssertFalse(gate.openAudio(1, generation: old))
        XCTAssertTrue(gate.replace(with: game, monitor: UUID(), game: true, closed: false) {})
        XCTAssertTrue(gate.deliverVideo(game) {})
        gate.rejectAudio(old, token: 1)
        XCTAssertFalse(gate.openAudio(2, generation: game))
        XCTAssertFalse(gate.deliverAudio(old, token: 1) {})
        XCTAssertFalse(gate.deliverAudio(game, token: 2) {})
        XCTAssertTrue(gate.openAudio(3, generation: game))
        gate.rejectAudio(game, token: 2)
        XCTAssertTrue(gate.deliverAudio(game, token: 3) {})
        gate.rejectAudio(game, token: 3)
        XCTAssertFalse(gate.deliverAudio(game, token: 3) {})
        XCTAssertTrue(gate.deliverVideo(game) {})
    }

    func testHandoverPreservesMuteAndRejectsLateAudioAndMonitor() throws {
        let gate = CaptureGate(), id = UUID()
        let old = gate.arm(monitor: id)
        XCTAssertTrue(gate.open(old))
        XCTAssertTrue(gate.openAudio(4, generation: old))
        let next = try XCTUnwrap(gate.reserve(replacing: old))
        gate.setMuted(true)
        gate.streamStopped(old)
        XCTAssertFalse(gate.deliverAudio(old, token: 4) {})
        XCTAssertFalse(gate.replace(with: next, monitor: UUID(), game: true, closed: false) { XCTFail() })
        var flushed = false
        XCTAssertTrue(gate.replace(with: next, monitor: UUID(), game: true, closed: true) { flushed = true })
        XCTAssertTrue(flushed)
        gate.observe(id, .init(presence: .gone, isLocked: false), departed: true)
        XCTAssertTrue(gate.deliverVideo(next) {})
        XCTAssertFalse(gate.deliverVideo(old) {})
        XCTAssertTrue(gate.openAudio(5, generation: next))
        XCTAssertFalse(gate.deliverAudio(next, token: 5) {})
        gate.setMuted(false)
        XCTAssertFalse(gate.deliverAudio(old, token: 4) {})
        XCTAssertFalse(gate.deliverAudio(next, token: 4) {})
        XCTAssertTrue(gate.deliverAudio(next, token: 5) {})
    }

    func testMinimisedGameHoldsOnlyPictureOrdinaryWindowHoldsBoth() {
        for game in [false, true] {
            let gate = CaptureGate(), id = UUID()
            let generation = gate.arm(monitor: id, game: game)
            XCTAssertTrue(gate.open(generation))
            XCTAssertTrue(gate.openAudio(1, generation: generation))
            gate.observe(id, .init(presence: .offScreen, isLocked: false), departed: true)
            XCTAssertFalse(gate.deliverVideo(generation) {})
            XCTAssertEqual(gate.deliverAudio(generation, token: 1) {}, game)
            gate.observe(id, .init(presence: .onScreen, isLocked: false), departed: false)
            XCTAssertEqual(gate.deliverVideo(generation) {}, game)
            gate.observe(id, .init(presence: .offScreen, isLocked: false, isAppHidden: true), departed: true)
            XCTAssertFalse(gate.isOpen(generation))
        }
    }
}

extension CaptureGateTests {
    func testPublisherIsRevokedBeforeMonitorReturns() {
        final class Recorder: @unchecked Sendable { var changes: [UInt64?] = [] }
        for state in [CaptureObservation(presence: .onScreen, isLocked: true),
                      .init(presence: .offScreen, isLocked: false, isAppHidden: true),
                      .init(presence: .offScreen, isLocked: false),
                      .init(presence: .gone, isLocked: false)] {
            let recorder = Recorder(), id = UUID()
            let gate = CaptureGate { recorder.changes.append($0) }
            let generation = gate.arm(monitor: id)
            XCTAssertTrue(gate.open(generation))
            gate.observe(id, state, departed: true)
            XCTAssertEqual(recorder.changes, [generation, nil])
            XCTAssertFalse(gate.deliverVideo(generation) {})
            if gate.release(generation) { XCTAssertEqual(recorder.changes, [generation, nil, generation]) }
        }
    }
}
