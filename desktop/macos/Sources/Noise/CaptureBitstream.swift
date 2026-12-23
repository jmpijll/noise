import Foundation

enum CaptureAnnexB {
    private static let startCode: [UInt8] = [0, 0, 0, 1]

    /// Convert one length-prefixed H.264 access unit. Pass parameter sets for a
    /// key frame; any in-band copies are then left out. Nil for malformed input.
    static func accessUnit(lengthPrefixed: Data, lengthSize: Int, parameterSets: [Data]) -> Data? {
        guard (1...4).contains(lengthSize), !lengthPrefixed.isEmpty else { return nil }
        var output = Data(capacity: lengthPrefixed.count + 64)
        for set in parameterSets {
            guard !set.isEmpty else { return nil }
            output.append(contentsOf: startCode)
            output.append(set)
        }
        let valid = lengthPrefixed.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) -> Bool in
            var offset = 0
            var pictures = 0
            while offset < bytes.count {
                guard bytes.count - offset > lengthSize else { return false }
                var length = 0
                for index in 0..<lengthSize { length = length << 8 | Int(bytes[offset + index]) }
                offset += lengthSize
                guard length > 0, length <= bytes.count - offset else { return false }
                let type = bytes[offset] & 0x1f
                if parameterSets.isEmpty || (type != 7 && type != 8) {
                    output.append(contentsOf: startCode)
                    output.append(contentsOf: bytes[offset..<(offset + length)])
                }
                if type == 1 || type == 5 { pictures += 1 }
                offset += length
            }
            return pictures > 0
        }
        return valid ? output : nil
    }
}

enum CapturePCM {
    /// Interleave planar stereo. Pass the same buffer twice for mono.
    static func interleave(
        left: UnsafeBufferPointer<Float>, right: UnsafeBufferPointer<Float>, frames: Int
    ) -> Data? {
        guard frames > 0, left.count >= frames, right.count >= frames else { return nil }
        var samples = [Float](repeating: 0, count: frames * 2)
        for frame in 0..<frames {
            samples[frame * 2] = left[frame]
            samples[frame * 2 + 1] = right[frame]
        }
        return samples.withUnsafeBytes { Data($0) }
    }
}
