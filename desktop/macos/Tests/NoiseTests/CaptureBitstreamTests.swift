import XCTest

@testable import Noise

final class CaptureBitstreamTests: XCTestCase {
    private let sps = Data([0x67, 1, 2])
    private let pps = Data([0x68, 3])

    func testDeltaPictureGetsStartCodes() {
        let input = Data([0, 0, 0, 2, 0x06, 9, 0, 0, 0, 3, 0x41, 7, 8])
        XCTAssertEqual(
            CaptureAnnexB.accessUnit(lengthPrefixed: input, lengthSize: 4, parameterSets: []),
            Data([0, 0, 0, 1, 0x06, 9, 0, 0, 0, 1, 0x41, 7, 8]))
    }

    func testKeyframeStartsWithOneCopyOfItsParameterSets() {
        let input = Data([0, 3, 0x67, 1, 2, 0, 2, 0x68, 3, 0, 2, 0x65, 9])
        XCTAssertEqual(
            CaptureAnnexB.accessUnit(
                lengthPrefixed: input, lengthSize: 2, parameterSets: [sps, pps]),
            Data([0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9]))
    }

    func testMalformedUnitsAreRefused() {
        let cases: [Data] = [
            Data(), Data([0, 0, 0]), Data([0, 0, 0, 0]), Data([0, 0, 0, 0, 0x41]),
            Data([0, 0, 0, 9, 0x41]), Data([0xff, 0xff, 0xff, 0xff, 0x41]),
            Data([0, 0, 0, 1, 0x41, 0, 0]), Data([0, 0, 0, 2, 0x06, 1])
        ]
        for input in cases {
            XCTAssertNil(
                CaptureAnnexB.accessUnit(lengthPrefixed: input, lengthSize: 4, parameterSets: []),
                "\([UInt8](input))")
        }
        let unit = Data([0, 0, 0, 1, 0x41])
        XCTAssertNil(CaptureAnnexB.accessUnit(lengthPrefixed: unit, lengthSize: 5, parameterSets: []))
        XCTAssertNil(
            CaptureAnnexB.accessUnit(lengthPrefixed: unit, lengthSize: 4, parameterSets: [Data()]))
    }

    func testStereoInterleaves() throws {
        let left: [Float] = [0.25, 0.5, 9]
        let right: [Float] = [-0.25, -0.5, 9]
        let data = try XCTUnwrap(left.withUnsafeBufferPointer { l in
            right.withUnsafeBufferPointer { r in CapturePCM.interleave(left: l, right: r, frames: 2) }
        })
        XCTAssertEqual(data.count, 16)
        let samples = data.withUnsafeBytes { Array($0.bindMemory(to: Float.self)) }
        XCTAssertEqual(samples, [0.25, -0.25, 0.5, -0.5])
        XCTAssertNil(left.withUnsafeBufferPointer { CapturePCM.interleave(left: $0, right: $0, frames: 4) })
    }
}
