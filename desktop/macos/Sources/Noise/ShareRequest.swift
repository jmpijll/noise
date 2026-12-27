import Foundation

enum MacRequestError: LocalizedError {
    case request, busy, inactive, unavailable, rejected
    var errorDescription: String? {
        switch self {
        case .request: return "Check the room and stream settings."
        case .busy: return "Finish the current call or share first."
        case .inactive: return "This share has changed. Open Sharing again."
        case .unavailable: return "Open Noise to choose a source."
        case .rejected: return "The server couldn’t confirm this share."
        }
    }
}

// Never publish a local window title or app name.
struct SharePublication: Equatable {
    let window: Bool
    let rate: Int
    func fields(track: Int, generation: NSNumber) -> [String: Any] {
        ["op": "set_publication", "track": track, "generation": generation,
         "title": window ? "Window" : "Screen", "requested_kbps": rate]
    }
}

struct ShareRequest {
    let origin: URL
    let startID: String
    let room: String
    let channel: Int64
    let track: Int
    let audioTrack: Int
    let includeAudio: Bool
    let shareOnPick: Bool

    func initialAudio(window: Bool) -> CaptureAudioChoice {
        window && includeAudio ? .windowApp : .off
    }
    let session: String
    let pin: String
    let settings: CaptureSettings
    let preferredCodec: CaptureVideoCodec?

    init(origin: URL, payload p: [String: Any]) throws {
        guard ServerOrigin(url: origin) != nil,
              let id = p["startId"] as? String, UUID(uuidString: id) != nil,
              let session = p["session"] as? String, (1...4096).contains(session.utf8.count),
              let pin = p["pin"] as? String, pin.utf8.count == 64, pin.allSatisfy({ $0.isASCII && $0.isHexDigit }),
              let channel = Self.integer(p["channel"]), channel > 0,
              let track = Self.integer(p["track"]), let audioTrack = Self.integer(p["audioTrack"]),
              UInt8(exactly: track) != nil, UInt8(exactly: audioTrack) != nil, track != audioTrack
        else { throw MacRequestError.request }
        self.origin = origin
        self.startID = id
        self.room = Self.label(p["room"] as? String ?? "Voice room")
        self.channel = Int64(channel)
        self.track = track
        self.audioTrack = audioTrack
        guard let sound = Self.flag(p["includeAudio"] ?? true),
              let direct = Self.flag(p["shareOnPick"] ?? false) else { throw MacRequestError.request }
        includeAudio = sound
        shareOnPick = direct
        self.session = session
        self.pin = pin
        preferredCodec = (p["codec"] as? String).flatMap(CaptureVideoCodec.init(rawValue:))
        guard let height = Self.integer(p["resolution"] ?? 1080),
              let fps = Self.integer(p["fps"] ?? 60), let bitrate = Self.integer(p["kbps"] ?? 12000),
              [720,1080,1440,2160].contains(height), (1...120).contains(fps),
              (1...1_000_000).contains(bitrate) else { throw MacRequestError.request }
        self.settings = CaptureSettings(maxWidth: height * 16 / 9, maxHeight: height,
                                        framesPerSecond: fps, bitrateKbps: bitrate)
    }

    func change(_ payload: [String: Any], revision: Int, muted: Bool) throws -> String {
        guard payload["startId"] as? String == startID, revision > 0,
              Self.integer(payload["sourceRevision"]) == revision,
              let action = payload["change"] as? String,
              action != "mute" || Self.flag(payload["muted"]) == muted else { throw MacRequestError.inactive }
        return action
    }

    private static func flag(_ value: Any?) -> Bool? {
        guard let number = value as? NSNumber, CFGetTypeID(number) == CFBooleanGetTypeID() else { return nil }
        return number.boolValue
    }

    private static func integer(_ value: Any?) -> Int? {
        guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
        return number as? Int
    }

    static func label(_ text: String) -> String {
        String(text.unicodeScalars.filter { !CharacterSet.controlCharacters.contains($0)
            && !CharacterSet.newlines.contains($0) }.prefix(100))
    }

    var local: Bool {
        ServerOrigin.isLoopback((origin.host(percentEncoded: false) ?? "")
            .trimmingCharacters(in: CharacterSet(charactersIn: "[]")).lowercased())
    }

    func configuration(presence: [String: Any], settings: CaptureSettings, audio: Bool) throws -> [String: Any] {
        // Only use the relay advertised directly by the authenticated origin, never an address from JS.
        let advertised = presence["native_host"] as? String
        let raw = advertised ?? origin.host(percentEncoded: false) ?? ""
        let host = raw.trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        guard let port = Self.integer(presence["native_port"] ?? 47990),
              !host.isEmpty, host.utf8.count <= 253, (1...65535).contains(port),
              host.utf8.allSatisfy({ "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-:".utf8.contains($0) }),
              local || !ServerOrigin.isLoopback(host.lowercased()) else { throw MacRequestError.request }
        let address = host.contains(":") ? "[\(host)]:\(port)" : "\(host):\(port)"
        return ["host": address, "pin": pin, "session": session, "channel": channel,
                "codec": settings.codec.rawValue, "track": track, "audioTrack": audioTrack,
                "audioLane": (presence["streaming_version"] as? Int) == 1, "audioEnabled": audio,
                "width": settings.maxWidth, "height": settings.maxHeight,
                "fps": settings.framesPerSecond, "requestedKbps": settings.bitrateKbps]
    }
}

// Use the same HTTPS origin as the app. A redirect must never forward a session.
private final class NoRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

extension ShareRequest {
    func post(_ area: String, _ fields: [String: Any], timeout: TimeInterval = 6) async throws -> [String: Any] {
        guard let url = URL(string: "/api/v1/request", relativeTo: origin)?.absoluteURL else {
            throw MacRequestError.request
        }
        var command = fields
        command["channel"] = channel
        var request = URLRequest(url: url, timeoutInterval: timeout)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(pin, forHTTPHeaderField: "X-Noise-Server-Pin")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "session": session, "request": ["area": area, "command": command] as [String: Any]
        ] as [String: Any])
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.timeoutIntervalForResource = min(8, timeout * 2)
        let client = URLSession(configuration: configuration)
        defer { client.invalidateAndCancel() }
        let upload = request
        let (bytes, response) = try await withTaskCancellationHandler {
            try Task.checkCancellation()
            return try await client.bytes(for: upload, delegate: NoRedirect())
        } onCancel: {
            client.invalidateAndCancel()
        }
        guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw MacRequestError.rejected }
        var data = Data()
        for try await byte in bytes {
            guard data.count < 512 * 1024 else { throw MacRequestError.rejected }
            data.append(byte)
        }
        guard let reply = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              reply["ok"] as? Bool == true else { throw MacRequestError.rejected }
        return reply["result"] as? [String: Any] ?? [:]
    }
}
