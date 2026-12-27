import AppKit
import XCTest
@testable import Noise

final class PageRecoveryTests: XCTestCase {
    func testConfirmationRequiresExplicitContinue() {
        let dialog = PageDialog.confirm
        XCTAssertEqual(dialog.buttons.map(\.title), ["Cancel", "Continue"])
        XCTAssertEqual(dialog.buttons.map(\.key), ["\r", ""])
        XCTAssertFalse(dialog.approved(.alertFirstButtonReturn))
        XCTAssertFalse(dialog.approved(.cancel))
        XCTAssertFalse(dialog.approved(.abort))
        XCTAssertTrue(dialog.approved(.alertSecondButtonReturn))
        XCTAssertFalse(PageDialog.alert.approved(.alertSecondButtonReturn))
    }

    func testOnlyTransientMainDocumentFailuresRetry() {
        for code in [502, 503, 504, 408, 429, 522] { XCTAssertTrue(PageRecovery.transient(code)) }
        for code in [200, 401, 403, 404, 500, 525, 526] { XCTAssertFalse(PageRecovery.transient(code)) }
        XCTAssertTrue(PageRecovery.transient(URLError(.cannotConnectToHost) as NSError))
        for code: URLError.Code in [.cancelled, .secureConnectionFailed, .serverCertificateUntrusted,
                                    .serverCertificateHasBadDate, .userAuthenticationRequired] {
            XCTAssertFalse(PageRecovery.transient(URLError(code) as NSError))
        }
        XCTAssertFalse(PageRecovery.transient(NSError(domain: "identity", code: NSURLErrorTimedOut)))
        XCTAssertFalse(PageRecovery.transient(NSError(domain: NSURLErrorDomain, code: NSURLErrorTimedOut,
            userInfo: [NSUnderlyingErrorKey: URLError(.serverCertificateUntrusted)])))
    }

    func testExhaustedTransientFailureOffersManualRetry() throws {
        var page = PageRecovery()
        for delay in [2, 5, 10, 20, 40, 60, 60, 60] {
            let failure = try XCTUnwrap(page.failure("Waiting", host: "chat.test", transient: true, busy: false))
            XCTAssertEqual(failure.delay, delay)
            XCTAssertEqual(page.take(page.epoch, busy: false), .reload)
        }
        let last = try XCTUnwrap(page.failure("HTTP 429", host: "chat.test", transient: true, busy: false))
        XCTAssertNil(last.delay)
        XCTAssertEqual(last.problem.text, "Noise can’t reach chat.test.")
        XCTAssertEqual(last.problem.action, "Retry")
        XCTAssertNil(page.failure("Waiting", host: "chat.test", transient: true, busy: true))
        let permanent = try XCTUnwrap(page.failure("Bad certificate", host: "chat.test", transient: false, busy: false))
        XCTAssertEqual(permanent.problem.text, "Bad certificate")
        XCTAssertEqual(permanent.problem.action, "Try again")
        page.navigate(reset: true)
        XCTAssertEqual(page.retry(transient: true, busy: false), 2)
    }

    func testOnlyAResponsiveOfflineRetryCanBeAnEvent() {
        var recovery = PageRecovery()
        XCTAssertEqual(recovery.retry(transient: true, busy: false, action: .notify), 2)
        XCTAssertEqual(recovery.take(recovery.epoch, busy: false), .notify)
        XCTAssertEqual(recovery.retry(transient: true, busy: false, action: .notify), 5)
        let stale = recovery.epoch
        recovery.navigate() // watchdog restart, including one deferred until unlock
        XCTAssertNil(recovery.take(stale, busy: false))
        XCTAssertEqual(recovery.take(recovery.epoch, busy: false), .reload)
    }

    func testPendingCallDoesNotClaimVoice() throws {
        func decode(_ raw: String) throws -> HostCallState {
            try JSONDecoder().decode(HostCallState.self, from: Data(raw.utf8))
        }
        let pending = try decode(#"{"connected":false,"busy":true,"live":true,"room":"x"}"#)
        XCTAssertTrue(pending.isBusy)
        XCTAssertFalse(pending.connected || pending.live)
        XCTAssertEqual(pending.badge, .none)
        XCTAssertNil(pending.talkTarget)
        XCTAssertEqual(try decode(#"{"connected":false}"#), .idle)
        XCTAssertFalse(try decode(#"{"connected":true}"#).busy)
        XCTAssertTrue(try decode(#"{"connected":true,"busy":false}"#).isBusy)
        for bad in ["null", "0", "1e90", #""true""#] {
            XCTAssertThrowsError(try decode(#"{"connected":false,"busy":\#(bad)}"#))
        }
        let a = ServerAddress("a.example")!.origin, b = ServerAddress("b.example")!.origin
        var pages = ServerPages()
        _ = pages.callChanged(b, connected: true)
        _ = pages.callChanged(a, connected: pending.connected)
        XCTAssertEqual(pages.voice, b)
    }

    func testBudgetCancellationAndCallStartingDuringWait() {
        var page = PageRecovery()
        XCTAssertNil(page.retry(transient: true, busy: true))
        for wait in [2, 5, 10, 20, 40, 60, 60, 60] {
            XCTAssertEqual(page.retry(transient: true, busy: false), wait)
            let ticket = page.epoch
            XCTAssertEqual(page.take(ticket, busy: false), .reload)
            XCTAssertNil(page.take(ticket, busy: false))
        }
        XCTAssertNil(page.retry(transient: true, busy: false))
        page.navigate(reset: true)
        XCTAssertEqual(page.retry(transient: true, busy: false), 2)
        XCTAssertNil(page.take(page.epoch, busy: true))
        let ticket = page.epoch
        XCTAssertNil(page.retry(transient: false, busy: false))
        XCTAssertNil(page.take(ticket, busy: false))
    }
}

extension PageRecoveryTests {
    func testWatchdogIgnoresSuspensionDialogsAndLateAnswers() {
        var watch = PageWatchdog()
        XCTAssertEqual(watch.tick(now: 0, blocked: false), .probe(1))
        XCTAssertEqual(watch.tick(now: 30, blocked: false), .probe(2))
        XCTAssertEqual(watch.tick(now: 40, blocked: true), .wait)
        XCTAssertEqual(watch.tick(now: 50, blocked: false), .probe(3))
        watch.answered(2)
        for t in [60.0, 70] { XCTAssertEqual(watch.tick(now: t, blocked: false), .wait) }
        XCTAssertEqual(watch.tick(now: 80, blocked: false), .stalled)
        XCTAssertNil(watch.restart(now: 80, busy: true))
        for (i, delay) in [0, 2, 10].enumerated() {
            XCTAssertEqual(watch.restart(now: 80 + Double(i), busy: false), delay)
        }
        XCTAssertNil(watch.restart(now: 90, busy: false))
        XCTAssertEqual(watch.restart(now: 202, busy: false), 0)
    }

    @MainActor
    func testLogRotatesOnlyOneCopyAndUsesFixedEvents() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        let log = DesktopLog(folder: folder, limit: 40)
        log.record(.started)
        log.record(.stalled)
        log.record(.recovering)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: folder.path).sorted(), ["desktop.log", "desktop.log.1"])
        XCTAssertTrue(try String(contentsOf: log.file).hasSuffix(" recovering\n"))
        XCTAssertTrue(try String(contentsOf: log.file.appendingPathExtension("1")).hasSuffix(" stalled\n"))
    }
}
