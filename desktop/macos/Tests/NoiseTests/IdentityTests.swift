import CryptoKit
import Security
import XCTest
@testable import Noise

/// No Keychain, UI, preferences or network. Values below come independently
/// from the Node Ed25519 helpers in scripts/test-cross-dm.mjs (seeds 01, 02).
final class IdentityMemory: IdentityBackend, @unchecked Sendable {
    var bytes: Data?
    var unreadable = false
    var readOnly = false
    var reads = 0
    var writes = 0
    var beforeSave: () -> Void = {}
    var afterSave: () -> Void = {}
    var accessLog = [KeychainAccess]()

    func read(access: KeychainAccess) throws -> Data? {
        accessLog.append(access)
        reads += 1
        if unreadable { throw KeychainUnavailable() }
        return bytes
    }

    func save(_ data: Data, revision: UUID, replacing: UUID?, access: KeychainAccess, current: () -> Bool) throws {
        accessLog.append(access)
        writes += 1
        beforeSave()
        guard !readOnly, try record()?.revision == replacing, current() else { throw KeychainUnavailable() }
        bytes = data
        afterSave()
    }

    func record() throws -> IdentityRecord? {
        try bytes.map { try PropertyListDecoder().decode(IdentityRecord.self, from: $0) }
    }

    func seed(_ byte: UInt8 = 1) throws {
        let key = try Curve25519.Signing.PrivateKey(rawRepresentation: Data(repeating: byte, count: 32))
        bytes = try PropertyListEncoder().encode(IdentityRecord(key: key))
    }
}

@MainActor
final class IdentityTests: XCTestCase {
    typealias Fields = [String: Any]
    private let memory = IdentityMemory()
    private lazy var id = NoiseIdentity(vault: IdentityVault(backend: memory), now: { [unowned self] in self.time })
    private var time = 1_766_276_700.0
    private var origin = "https://alpha.example"
    private var visit = UUID()
    private var active = true
    private var token = "synthetic"
    private var member = 7
    private var pin = String(repeating: "a", count: 64)
    private var prompts: [IdentityApproval] = []
    private var decision: () -> Bool = { true }
    private var sessionReads = 0
    private var onRead: () -> Void = {}
    private let nonce = "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM"
    private let key = "iojj3XQJ8ZX9UtstPLpdcspnCb8dlBIb83SIAbQPb1w"
    private let fingerprint = "88df62acd013cbe3ab224fbb9a3f0f42c2bf66b0e8712390c32a45ebfac08ba1"
    private let peerSignature = "_mpAbtS7vMDBFdRYNnHMvarw4Lu7yPAhE9Ri1hnepasKIFfInC_932cEr2nu7EomuFzeswjmrUAPGJwsbai1Bw"

    private var bind: Fields {
        ["origin": origin, "memberId": member, "serverPin": pin, "accountLabel": "River",
         "challenge": nonce, "expiresAt": 1_766_276_800, "deferCommit": false]
    }

    private var route: Fields {
        ["action": "propose", "memberId": member, "canonicalServerPin": pin, "canonicalChannelId": 42, "epoch": 1,
         "peerPublicKey": "gTl3Dqh9F19Wo1Rmw0x-zMuNipG07jeiXfYPW4_Js5Q", "peerLabel": "Sky",
         "peerFingerprint": "a5ec8e095014f6017aac03d4d2d11153e99ae4f56b32f365bcab4c58593c1fbb",
         "pairId": "107b6e33409b2507c617a2fc96c007bd3c096d10765d7df4059c1433e4f9de00"]
    }

    private func call(_ method: MacBridgeMethod, _ fields: Fields) throws -> MacBridgeCall {
        let data = try JSONSerialization.data(withJSONObject: fields)
        return try MacBridgeCall(body: ["method": method.rawValue, "payload": String(decoding: data, as: UTF8.self)])
    }

    @discardableResult
    private func request(_ method: MacBridgeMethod, _ fields: Fields = [:]) async throws -> Fields {
        let asked = visit
        let result = try await id.handle(call(method, fields), origin: origin, visit: asked, current: {
            self.active && self.visit == asked
        }, session: {
            sessionReads += 1
            onRead()
            return #"{"token":"\#(token)","memberId":\#(member),"pin":"\#(pin)","expiresAt":1766277700000}"#
        }, confirm: { approval in
            prompts.append(approval)
            return decision()
        })
        if method == .clearIdentityBinding {
            XCTAssertEqual(result as? Bool, true)
            return [:]
        }
        return try XCTUnwrap(result as? Fields)
    }

    private func reject(_ method: MacBridgeMethod, _ fields: Fields, line: UInt = #line) async {
        do {
            try await request(method, fields)
            XCTFail("Accepted \(method.rawValue)", line: line)
        } catch {}
    }

    private func stage() async throws -> Fields {
        var requestFields = bind
        requestFields["deferCommit"] = true
        return try await request(.signIdentityBind, requestFields)
    }

    func testOnlyExplicitIdentityActionsCanInteract() async throws {
        try memory.seed()
        _ = try await id.getLocalIdentity()
        try await request(.getIdentityStatus)
        XCTAssertEqual(memory.accessLog, [.automatic, .automatic])
        memory.accessLog = []
        let proof = try await stage()
        XCTAssertEqual(memory.accessLog, [.interactive, .interactive, .interactive])
        memory.accessLog = []
        try await request(.commitIdentityBinding, proof)
        try await request(.clearIdentityBinding)
        XCTAssertEqual(memory.accessLog, [.automatic, .automatic, .automatic, .automatic])
        memory.accessLog = []
        _ = try await id.exportRequest(passphrase: "twelve words on a clear day", current: { true })
        XCTAssertEqual(memory.accessLog, [.interactive])
    }

    func testLoginKeychainAttributesWithoutTouchingKeychain() {
        let query = IdentityKeychain.query
        XCTAssertNil(query[kSecUseDataProtectionKeychain as String])
        XCTAssertEqual(query[kSecAttrSynchronizable as String] as? Bool, false)
        let revision = UUID()
        let attributes = IdentityKeychain.attributes(Data(), revision: revision)
        XCTAssertNil(attributes[kSecAttrAccessible as String])
        XCTAssertEqual(attributes[kSecAttrGeneric as String] as? Data, Data(revision.uuidString.utf8))
        XCTAssertEqual(IdentityWire.display(fingerprint), "88DF62AC D013CBE3 AB224FBB 9A3F0F42\nC2BF66B0 E8712390 C32A45EB FAC08BA1")
    }

    func testTopLevelOnlyAndGesture() throws {
        let server = try XCTUnwrap(ServerAddress(origin)?.origin)
        let other = ServerAddress("https://beta.example")?.origin
        let script = MacBridgeScript.source(origin: server)
        XCTAssertTrue(MacBridgeScript.features.contains("noiseId"))
        for name in ["getLocalIdentity", "backupNoiseId", "chooseNoiseIdBackup", "restoreNoiseId", "cancelNoiseIdRestore"] {
            XCTAssertNil(MacBridgeMethod(rawValue: name))
            XCTAssertFalse(script.contains(name))
        }
        for method in [MacBridgeMethod.getIdentityStatus, .signIdentityBind, .commitIdentityBinding, .signDmRoute, .clearIdentityBinding] {
            XCTAssertTrue(script.contains("request('\(method.rawValue)'"))
            let message = try call(method, [:])
            var action = HostUserAction()
            func check(_ shown: ServerOrigin?, locked: Bool = false) throws {
                try message.authorize(from: server, shown: shown, voice: nil, locked: locked, userAction: &action, now: 3)
            }
            action.record(server, at: 2)
            XCTAssertThrowsError(try check(other))
            XCTAssertThrowsError(try check(server, locked: true))
            XCTAssertNoThrow(try check(server))
            if [.signIdentityBind, .signDmRoute].contains(method) {
                XCTAssertThrowsError(try check(server))
            }
        }
    }

    func testNoReadBackdoorOrReplacementOnFailure() async throws {
        let empty = try await id.getLocalIdentity()
        XCTAssertEqual(empty["exists"] as? Bool, false)
        let status = try await request(.getIdentityStatus)
        XCTAssertNil(status["publicKey"])
        XCTAssertNil(memory.bytes)
        memory.unreadable = true
        await reject(.signIdentityBind, bind)
        do { _ = try await id.getLocalIdentity(); XCTFail() } catch {}
        XCTAssertNil(memory.bytes)
        memory.unreadable = false
        memory.bytes = Data("damaged".utf8)
        await reject(.signIdentityBind, bind)
        XCTAssertEqual(memory.bytes, Data("damaged".utf8))
        XCTAssertTrue(prompts.isEmpty)
        memory.bytes = nil
        decision = { false }
        await reject(.signIdentityBind, bind)
        XCTAssertEqual(prompts.count, 1)
        XCTAssertNil(memory.bytes)
        decision = { true }
        memory.readOnly = true
        await reject(.signIdentityBind, bind)
        XCTAssertNil(memory.bytes)
    }

    // CryptoKit can randomize signatures. Both implementations must verify
    // over the same byte string, including on an identical route retry.
    private func verify(_ result: Fields, node: String) throws {
        let bytes = try XCTUnwrap(prompts.last?.message)
        let signer = try Curve25519.Signing.PublicKey(rawRepresentation: IdentityWire.decode(key))
        for sig in [node, try XCTUnwrap(result["signature"] as? String)] {
            XCTAssertTrue(try signer.isValidSignature(IdentityWire.decode(sig, length: 64), for: bytes))
        }
    }

    func testBindFixtureAndWindowsProof() async throws {
        try memory.seed()
        let signed = try await stage()
        XCTAssertEqual(signed["publicKey"] as? String, key)
        XCTAssertEqual(signed["fingerprint"] as? String, fingerprint)
        XCTAssertEqual(signed["pendingCommit"] as? Bool, true)
        try verify(signed, node: "tRuTobu-9S53m63gz64uooKsRCepQDB8V6MFzsIVi_GgPRub1NUjODpvtwqNrbZRh2u0Km3xqupsOT6yFTCfDA")
        XCTAssertEqual(signed.count, 9)
        let prompt = try XCTUnwrap(prompts.first)
        for text in [origin, "River", "#7", IdentityWire.display(pin), IdentityWire.display(fingerprint)] { XCTAssertTrue(prompt.body.contains(text)) }
        let before = try await request(.getIdentityStatus)
        XCTAssertEqual(before["bound"] as? Bool, false)
        XCTAssertNil(before["publicKey"])
        var proof = signed
        for (lhs, rhs) in ["publicKey": "public_key", "serverPin": "server_pin", "memberId": "member_id", "issuedAt": "issued_at"] {
            proof[rhs] = proof.removeValue(forKey: lhs)
        }
        let committed = try await request(.commitIdentityBinding, proof)
        XCTAssertEqual(committed["committed"] as? Bool, true)
        let after = try await request(.getIdentityStatus, ["memberId": 7])
        XCTAssertEqual(after["publicKey"] as? String, key)
        let local = try await id.getLocalIdentity()
        XCTAssertEqual(local["fingerprint"] as? String, fingerprint)
        let other = try await request(.getIdentityStatus, ["memberId": 8])
        XCTAssertNil(other["publicKey"])
        await reject(.commitIdentityBinding, proof)
        await reject(.signIdentityBind, bind)
        XCTAssertEqual(prompts.count, 1)
    }

    func testBadInputsNeverPrompt() async throws {
        for (field, value): (String, Any) in [
            ("memberId", 8), ("memberId", true), ("memberId", -1), ("memberId", 1.5),
            ("memberId", 1e240), ("memberId", 9_007_199_254_740_992),
            ("serverPin", String(repeating: "b", count: 64)), ("serverPin", "z"),
            ("origin", origin + "/"), ("challenge", nonce + "="), ("challenge", nonce + "A"),
            ("accountLabel", "  "), ("accountLabel", "x\u{202e}y"), ("accountLabel", "x\ny"),
            ("accountLabel", String(repeating: "a", count: 81)), ("deferCommit", 1), ("replace", "true"),
            ("expiresAt", 1_766_276_700), ("expiresAt", 1_766_280_301), ("expiresAt", 1e100)
        ] {
            var fields = bind
            fields[field] = value
            await reject(.signIdentityBind, fields)
        }
        for bad in [Double.nan, .infinity, -.infinity] { XCTAssertThrowsError(try IdentityWire.number(bad)) }
        await reject(.signDmRoute, route)
        XCTAssertTrue(prompts.isEmpty)
        XCTAssertNil(memory.bytes)
    }

    func testConsentBoundToPageAndExactSessionAtSigning() async throws {
        active = false
        await reject(.signIdentityBind, bind)
        XCTAssertEqual(memory.reads, 0)
        active = true
        decision = { [unowned self] in visit = UUID(); return true }
        await reject(.signIdentityBind, bind)
        decision = { [unowned self] in token = "changed"; return true }
        await reject(.signIdentityBind, bind)
        decision = { [unowned self] in member += 1; return true }
        await reject(.signIdentityBind, bind)
        decision = { [unowned self] in pin = String(repeating: "b", count: 64); return true }
        await reject(.signIdentityBind, bind)
        decision = { true }
        sessionReads = 0
        onRead = { [unowned self] in if sessionReads == 2 { active = false } }
        await reject(.signIdentityBind, bind)
        XCTAssertEqual(prompts.count, 5)
        XCTAssertEqual(memory.writes, 0)
        XCTAssertNil(memory.bytes)
    }

    func testExpiredConfirmationAndChangedLocalKey() async throws {
        decision = { [unowned self] in time += 100; return true }
        await reject(.signIdentityBind, bind)
        XCTAssertNil(memory.bytes)
        time -= 100
        decision = { [unowned self] in try? memory.seed(2); return true }
        await reject(.signIdentityBind, bind)
        XCTAssertTrue(try XCTUnwrap(memory.record()).links.isEmpty)
        // Reject before signing, even though a later compare-and-set would
        // also stop a stale write from replacing the other key.
        XCTAssertEqual(memory.writes, 0)
        decision = { true }
        memory.beforeSave = { [unowned self] in DispatchQueue.main.sync { self.active = false } }
        await reject(.signIdentityBind, bind)
        XCTAssertTrue(try XCTUnwrap(memory.record()).links.isEmpty)
    }

    func testReplacementDropsApprovalEvenIfTheOldKeyIsRestored() async throws {
        let signed = try await stage()
        let previous = try XCTUnwrap(memory.record())
        let other = try Curve25519.Signing.PrivateKey(rawRepresentation: Data(repeating: 9, count: 32))
        for key in [other, try previous.signingKey()] {
            _ = try await id.install(IdentityRecord(key: key), current: { true }) { _, _ in true }
        }
        await reject(.commitIdentityBinding, signed)
        XCTAssertTrue(try XCTUnwrap(memory.record()).links.isEmpty)
    }

    func testCommitConsumesExactProofOnceOnly() async throws {
        let signed = try await stage()
        var wrong = signed
        wrong["memberId"] = 8
        await reject(.commitIdentityBinding, wrong)
        await reject(.commitIdentityBinding, signed)
        XCTAssertTrue(try XCTUnwrap(memory.record()).links.isEmpty)
    }

    func testProofCannotTravelOrOutliveApproval() async throws {
        var proof = try await stage()
        visit = UUID()
        await reject(.commitIdentityBinding, proof)
        var fresh = bind
        fresh["challenge"] = IdentityWire.base64(Data(repeating: 9, count: 32))
        fresh["deferCommit"] = true
        proof = try await request(.signIdentityBind, fresh)
        time += 100
        await reject(.commitIdentityBinding, proof)
        XCTAssertTrue(try XCTUnwrap(memory.record()).links.isEmpty)
    }

    func testPinChangeIsInactiveUntilExplicitRelink() async throws {
        try await request(.signIdentityBind, bind)
        let original = pin
        pin = String(repeating: "b", count: 64)
        let status = try await request(.getIdentityStatus)
        XCTAssertNil(status["publicKey"])
        var next = bind
        next["challenge"] = IdentityWire.base64(Data(repeating: 6, count: 32))
        decision = { false }
        await reject(.signIdentityBind, next)
        let warning = try XCTUnwrap(prompts.last)
        XCTAssertTrue(warning.title.contains("pin changed"))
        for value in [pin, original] { XCTAssertTrue(warning.body.contains(IdentityWire.display(value))) }
        XCTAssertEqual(try memory.record()?.links[origin]?.pin, try IdentityWire.pin(original))
    }

    func testPinOwnershipReassignmentAndReplayAfterClear() async throws {
        try await request(.signIdentityBind, bind)
        let alpha = origin
        origin = "https://beta.example"
        let hidden = try await request(.getIdentityStatus)
        XCTAssertNil(hidden["fingerprint"])
        await reject(.signIdentityBind, bind)
        origin = alpha
        member = 8
        var next = bind
        next["challenge"] = IdentityWire.base64(Data(repeating: 5, count: 32))
        await reject(.signIdentityBind, next)
        next["replace"] = true
        try await request(.signIdentityBind, next)
        XCTAssertTrue(prompts.last?.body.contains("#7") == true)
        try await request(.clearIdentityBinding)
        await reject(.signIdentityBind, next)
        await reject(.signDmRoute, route)
        origin = "https://beta.example"
        try await request(.signIdentityBind, bind)
        XCTAssertEqual(prompts.count, 3)
    }

    func testRouteFixturesPeerProofAndGlobalHistory() async throws {
        try memory.seed()
        try await request(.signIdentityBind, bind)
        var accept = route
        accept["action"] = "accept"
        accept["proposerSignature"] = peerSignature
        let first = try await request(.signDmRoute, accept)
        let signature = "NscTL_DHLTHWGyRIdoU8u98PfPHhewiaqufSGioD5IZ8V9Xdy2i62QNm1b9P6WpVUg19oRfPtOJotIHbWYXeCQ"
        try verify(first, node: signature)
        XCTAssertTrue(prompts.last?.title.contains("Accept") == true)
        for text in [origin, "Sky", "#42", "Revision 1"] { XCTAssertTrue(prompts.last?.body.contains(text) == true) }
        let retry = try await request(.signDmRoute, route)
        try verify(retry, node: signature)
        var change = route
        change["canonicalChannelId"] = 43
        let moved = try await request(.signDmRoute, change)
        XCTAssertEqual(moved["epoch"] as? Int64, 2)
        await reject(.signDmRoute, accept)
        XCTAssertEqual(prompts.count, 4)
        try await request(.clearIdentityBinding)
        origin = "https://beta.example"
        pin = String(repeating: "b", count: 64)
        try await request(.signIdentityBind, bind)
        let movedAgain = try await request(.signDmRoute, route)
        XCTAssertEqual(movedAgain["epoch"] as? Int64, 3)
        decision = { [unowned self] in time += 300; return true }
        await reject(.signDmRoute, route)
    }

    func testInvalidRouteNeverPrompts() async throws {
        try memory.seed()
        try await request(.signIdentityBind, bind)
        for (field, value): (String, Any) in [
            ("action", "unknown"), ("action", "accept"), ("memberId", 17), ("peerPublicKey", key),
            ("peerFingerprint", fingerprint), ("peerLabel", "bad\u{2067}"), ("pairId", pin),
            ("canonicalServerPin", String(repeating: "b", count: 64)), ("canonicalChannelId", 0),
            ("epoch", 65537), ("epoch", 1e220), ("proposerSignature", peerSignature)
        ] {
            var fields = route
            fields[field] = value
            await reject(.signDmRoute, fields)
        }
        var accept = route
        accept["action"] = "accept"
        accept["proposerSignature"] = peerSignature
        accept["canonicalChannelId"] = 44
        await reject(.signDmRoute, accept)
        XCTAssertEqual(prompts.count, 1)
        XCTAssertTrue(try XCTUnwrap(memory.record()).routes.isEmpty)
    }
}
