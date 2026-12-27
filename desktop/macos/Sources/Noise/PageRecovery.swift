import Foundation

struct PageProblem {
    let text: String
    var action = "Try again"
}

/// Per web view. Main-document recovery never retries API or identity errors.
struct PageRecovery {
    enum Action { case reload, notify }
    private var action: Action = .reload
    private static let backoff = [2, 5, 10, 20, 40, 60, 60, 60]
    private var attempts = 0
    private(set) var epoch = 0

    static func transient(_ status: Int) -> Bool {
        // An upstream TLS handshake or certificate error stays manual.
        [408, 429, 502, 503, 504].contains(status) || ((520...530).contains(status) && status != 525 && status != 526)
    }

    static func transient(_ error: NSError) -> Bool {
        guard error.domain == NSURLErrorDomain else { return false }
        if let cause = error.userInfo[NSUnderlyingErrorKey] as? NSError,
           cause.domain == NSURLErrorDomain, (-1206 ... -1200).contains(cause.code) { return false }
        switch URLError.Code(rawValue: error.code) {
        case .timedOut, .cannotFindHost, .cannotConnectToHost, .networkConnectionLost,
             .dnsLookupFailed, .notConnectedToInternet: return true
        default: return false
        }
    }

    mutating func navigate(reset: Bool = false) {
        epoch += 1
        // Only a quiet retry on a responsive offline document opts into notification.
        action = .reload
        if reset { attempts = 0 }
    }

    mutating func retry(transient: Bool, busy: Bool, action: Action = .reload) -> Int? {
        navigate()
        guard transient, !busy, attempts < Self.backoff.count else { return nil }
        self.action = action
        defer { attempts += 1 }
        return Self.backoff[attempts]
    }

    mutating func failure(_ message: String, host: String, transient: Bool, busy: Bool)
        -> (problem: PageProblem, delay: Int?)? {
        let delay = retry(transient: transient, busy: busy)
        guard !busy else { return nil }
        if transient, delay == nil {
            return (PageProblem(text: "Noise can’t reach \(host).", action: "Retry"), nil)
        }
        return (PageProblem(text: message), delay)
    }

    mutating func take(_ ticket: Int, busy: Bool) -> Action? {
        guard ticket == epoch else { return nil }
        let next = action
        navigate()
        return busy ? nil : next
    }
}

/// One outstanding script probe per document. A long gap in the main loop
/// (sleep, a menu or modal dialog) also delays replies and invalidates the probe.
struct PageWatchdog {
    enum Step: Equatable { case wait, probe(Int), stalled }
    private var last: TimeInterval?
    private var sent: TimeInterval?
    private var sequence = 0
    private var reloads: [TimeInterval] = []

    mutating func reset() { sent = nil }

    mutating func answered(_ id: Int) {
        if id == sequence { reset() }
    }

    mutating func tick(now: TimeInterval, blocked: Bool) -> Step {
        defer { last = now }
        if blocked { reset(); return .wait }
        if let last, now - last > 13 { reset() }
        if let sent {
            guard now - sent >= 30 else { return .wait }
            reset()
            return .stalled
        }
        sequence += 1
        sent = now
        return .probe(sequence)
    }

    mutating func restart(now: TimeInterval, busy: Bool) -> Int? {
        reset()
        reloads.removeAll { now - $0 >= 120 }
        guard !busy, reloads.count < 3 else { return nil }
        defer { reloads.append(now) }
        return [0, 2, 10][reloads.count]
    }
}
