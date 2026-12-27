import Foundation

extension ShareRequest {
    func considerHEVC(_ target: CaptureSettings) -> Bool {
        // Auto keeps the faster H.264 path at 1080p and below. An existing
        // HEVC preference still requires receiver and encoder support.
        if let preferredCodec { return preferredCodec == .h265 }
        return target.maxHeight > 1080 && target.framesPerSecond <= 60
    }

    // Match desktop Auto. The server snapshot describes other voice occupants,
    // not future viewers. A missing, empty or partial snapshot cannot opt in.
    static func canUseHEVC(_ preview: [String: Any]) -> Bool {
        guard preview["codec"] as? String == "h265",
              let truncated = preview["decoder_truncated"] as? NSNumber,
              CFGetTypeID(truncated) == CFBooleanGetTypeID(), !truncated.boolValue,
              let viewers = preview["decoders"] as? [[String: Any]], !viewers.isEmpty else { return false }
        // A later source or quality change can raise the resolution while
        // keeping this publication alive. Require hardware for that case too.
        return viewers.allSatisfy { $0["state"] as? String == "hardware" }
    }

    /// The codec belongs to the relay publication. Probe before the helper
    /// starts, using blank frames only. Failure of this optional check must
    /// never prevent the user from starting a compatible H.264 share.
    func probeHEVC(presence: [String: Any], target: CaptureSettings) async -> HardwareEncoderMode? {
        guard considerHEVC(target), presence["streaming_version"] as? Int == 1,
              let snapshot = try? await post("streaming", [
                "op": "preview", "codec": "h265", "requested_kbps": target.bitrateKbps,
                "width": target.maxWidth, "height": target.maxHeight, "fps": target.framesPerSecond
              ], timeout: 1), Self.canUseHEVC(snapshot) else { return nil }
        // Check the ceiling, since a small shared window can grow.
        return await Task.detached(priority: .userInitiated) {
            CaptureVideoPipeline.hardwareMode(
                .h265, width: target.maxWidth, height: target.maxHeight, settings: target)
        }.value
    }
}

extension ShareRequest {
    func viewerWarning(_ target: CaptureSettings, starting: Bool) async -> String? {
        let codec: CaptureVideoCodec = starting && considerHEVC(target) ? .h265 : target.codec
        guard let snapshot = try? await post("streaming", [
            "op": "preview", "codec": codec.rawValue, "requested_kbps": target.bitrateKbps,
            "width": target.maxWidth, "height": target.maxHeight, "fps": target.framesPerSecond
        ], timeout: 2) else { return nil }
        // Auto falls back before publication. Later changes keep the live codec.
        let selected = starting && !Self.canUseHEVC(snapshot) ? .h264 : codec
        return Self.warning(snapshot, codec: selected, rate: target.bitrateKbps)
    }

    static func warning(_ snapshot: [String: Any], codec: CaptureVideoCodec, rate: Int) -> String? {
        let all = snapshot["decoder_states"] as? [String: [String]]
        let reports = snapshot["decoders"] as? [[String: Any]] ?? []
        let states = all?[codec.rawValue] ?? reports.map {
            snapshot["codec"] as? String == codec.rawValue ? $0["state"] as? String ?? "unknown" : "unknown"
        }
        var warnings: [String] = []
        if states.contains("unsupported") {
            warnings.append("Some viewers can’t play \(codec.displayName).")
        } else if states.contains("software") {
            warnings.append("Some viewers need software decoding for \(codec.displayName).")
        } else if states.contains("unknown") || snapshot["decoder_truncated"] as? Bool == true {
            warnings.append("Some viewers haven’t reported codec support.")
        }
        if snapshot["consequence"] is [String: Any] {
            warnings.append("Another viewer could lower the quality of other streams.")
        } else if let grant = snapshot["grant_kbps"] as? Int, grant < rate,
                  let viewers = snapshot["assumed_viewers"] as? [Any], !viewers.isEmpty {
            warnings.append("The server may limit this stream to \(grant) kbps.")
        }
        return warnings.isEmpty ? nil : warnings.joined(separator: " ")
    }
}
