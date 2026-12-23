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
