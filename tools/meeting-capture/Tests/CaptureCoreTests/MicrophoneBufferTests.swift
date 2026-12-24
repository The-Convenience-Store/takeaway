// SPDX-License-Identifier: GPL-3.0-or-later
// Modified for Takeaway, 2026. Origin and copyright are in THIRD_PARTY_NOTICES.md.

import AVFoundation
import XCTest

@testable import CaptureCore

final class MicrophoneBufferTests: XCTestCase {
  func testTapBufferIsOwnedBeforeTheEngineReusesIt() throws {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
    defer { try? FileManager.default.removeItem(at: directory) }
    let collector = LiveOutputTests.Collector()
    let output = try AudioOutput(
      directory: directory, captureID: "capture", processID: 0, bundleID: "",
      microphoneID: nil, live: LiveOutput(capacity: 16, write: collector.write))
    let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1)!
    let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 480)!
    pcm.frameLength = 480
    pcm.floatChannelData![0].initialize(repeating: 0.25, count: 480)
    output.appendMicrophone(pcm, hostTime: output.origin)
    pcm.floatChannelData![0].update(repeating: 0.9, count: 480)
    try output.end()
    let result = try output.finish(reason: "test")
    XCTAssertEqual(result.value("microphoneFrames"), "480")
    XCTAssertEqual(result.value("remoteFrames"), "0")
    let samples = collector.pcm(0).flatMap { $0.samples }
    XCTAssertEqual(samples.count, 480)
    XCTAssertTrue(samples.allSatisfy { abs($0 - 0.25) < 0.00001 })
    // Late tap callbacks after Stop cannot reopen or append to the completed recording.
    output.appendMicrophone(pcm, hostTime: output.origin)
    XCTAssertNil(output.error)
  }
}
