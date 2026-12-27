import Foundation
import ImageIO
import UniformTypeIdentifiers

/// The room thumbnail is separate from the local preview. The server
/// checks consent again and verifies ownership when accepting put_still.
enum ShareStill {
    static func allowed(_ room: [String: Any], channel: Int64, track: Int, generation: NSNumber) -> Bool {
        guard room["channel"] as? Int64 == channel,
              let preview = room["voice_preview"] as? [String: Any],
              let consent = preview["allow_stills"] as? NSNumber,
              CFGetTypeID(consent) == CFBooleanGetTypeID(), consent.boolValue,
              let tracks = room["tracks"] as? [[String: Any]] else { return false }
        return tracks.contains {
            $0["kind"] as? String == "video" && $0["track"] as? Int == track
                && $0["generation"] as? NSNumber == generation
                && ($0["rendition_of"] == nil || $0["rendition_of"] is NSNull)
                && $0["paused"] as? Bool != true
        }
    }

    static func jpeg(_ frame: CGImage) -> Data? {
        guard let context = CGContext(data: nil, width: 320, height: 180, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
        context.setFillColor(gray: 0, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: 320, height: 180))
        let scale = min(320 / CGFloat(frame.width), 180 / CGFloat(frame.height))
        let width = CGFloat(frame.width) * scale, height = CGFloat(frame.height) * scale
        context.draw(frame, in: CGRect(x: (320 - width) / 2, y: (180 - height) / 2, width: width, height: height))
        guard let image = context.makeImage() else { return nil }
        for quality in [0.72, 0.55, 0.4, 0.25] {
            guard !Task.isCancelled else { return nil }
            let data = NSMutableData()
            guard let output = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil)
            else { return nil }
            CGImageDestinationAddImage(output, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
            if CGImageDestinationFinalize(output), data.length <= 49_152 { return data as Data }
        }
        return nil
    }
}

/// One publisher per share. Both picker changes and game handovers commit
/// through the same live event. Never infer a picture's source after an await.
@MainActor
final class ShareStillPublisher {
    private let channel: Int64
    private let track: Int
    private let post: (String, [String: Any]) async throws -> [String: Any]
    private let picture: (UUID) async -> Data?
    private var generation: NSNumber?
    private var selection: UUID?
    private var revisions = false
    private(set) var source = 0
    private(set) var pictures: Task<Void, Never>?
    private var retirement: Task<Void, Never>?

    init(channel: Int64, track: Int,
         post: @escaping (String, [String: Any]) async throws -> [String: Any],
         picture: @escaping (UUID) async -> Data?) {
        self.channel = channel
        self.track = track
        self.post = post
        self.picture = picture
    }

    deinit {
        pictures?.cancel()
        retirement?.cancel()
    }

    private static func supportsRevisions(_ room: [String: Any]) -> Bool {
        guard let preview = room["voice_preview"] as? [String: Any],
              let flag = preview["source_revisions"] as? NSNumber else { return false }
        return CFGetTypeID(flag) == CFBooleanGetTypeID() && flag.boolValue
    }

    func configure(_ room: [String: Any]) {
        revisions = Self.supportsRevisions(room)
    }

    func commit(_ id: UUID, generation: NSNumber) {
        guard selection != id || self.generation != generation else { return }
        source = self.generation == generation ? source + 1 : 0
        self.generation = generation
        selection = id
        stop()
        guard source > 0, revisions else { return }
        // Retiring a picture requires no pixels or consent. Don't queue it
        // behind streaming updates, a paused share or a blocked encoder.
        retirement = Task { [post, track, source] in
            while !Task.isCancelled {
                do {
                    _ = try await post("voice_preview", ["op": "still_source", "track": track,
                                                         "generation": generation, "source": source])
                    return
                } catch {
                    try? await Task.sleep(for: .seconds(20))
                }
            }
        }
    }

    func pause() {
        pictures?.cancel()
        pictures = nil
    }

    func stop() {
        pause()
        retirement?.cancel()
        retirement = nil
    }

    func resume(after updates: Task<Void, Never>? = nil) {
        guard pictures == nil, let generation, let selection, source == 0 || revisions else { return }
        pictures = Task { [weak self, retirement, source] in
            await retirement?.value
            await updates?.value
            while !Task.isCancelled, self != nil {
                await self?.publish(selection, generation: generation, source: source)
                try? await Task.sleep(for: .seconds(20))
            }
        }
    }

    private func publish(_ id: UUID, generation: NSNumber, source: Int) async {
        func current() -> Bool {
            !Task.isCancelled && selection == id && self.generation == generation && self.source == source
        }
        guard let room = try? await post("presence", [:]), current() else { return }
        if source == 0 { configure(room) }
        else if !Self.supportsRevisions(room) { return }
        guard ShareStill.allowed(room, channel: channel, track: track, generation: generation),
              let jpeg = await picture(id), current() else { return }
        var fields: [String: Any] = ["op": "put_still", "track": track, "generation": generation,
                                     "jpeg": jpeg.base64EncodedString()]
        if revisions { fields["source"] = source }
        _ = try? await post("voice_preview", fields)
    }
}
