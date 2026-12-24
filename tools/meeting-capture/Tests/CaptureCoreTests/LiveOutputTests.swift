import AVFoundation
import XCTest

@testable import CaptureCore

/// What Takeaway's adapter reads: framed events and PCM on the tracks' own frame positions.
final class LiveOutputTests: XCTestCase {
  final class Collector: @unchecked Sendable {
    private let lock = NSLock()
    private var data = Data()
    var delay: TimeInterval = 0

    func write(_ chunk: Data) {
      if delay > 0 { Thread.sleep(forTimeInterval: delay) }
      lock.lock()
      data.append(chunk)
      lock.unlock()
      // One write is one whole frame.
      if chunk.first == WireFrame.event,
        let line = EventLine.parse(String(decoding: chunk.dropFirst(5), as: UTF8.self)),
        line.event == "tick", let frame = line.value("frame").flatMap(Int64.init)
      {
        noteTick(frame: frame)
      }
    }

    /// When each tick reached the reader, by the capture's own clock, in order.
    private var ticks: [(frame: Int64, host: Double)] = []
    func noteTick(frame: Int64) {
      lock.lock()
      ticks.append((frame, captureHostTime()))
      lock.unlock()
    }
    var tickArrivals: [(frame: Int64, host: Double)] {
      lock.lock()
      defer { lock.unlock() }
      return ticks
    }
    var tickCount: Int {
      lock.lock()
      defer { lock.unlock() }
      return ticks.count
    }

    enum Message {
      case event(EventLine)
      case pcm(track: UInt8, frame: Int64, samples: [Float])
    }

    var messages: [Message] {
      lock.lock()
      let bytes = [UInt8](data)
      lock.unlock()
      var result: [Message] = []
      var at = 0
      while at + 5 <= bytes.count {
        let length = Int(Self.littleEndian(bytes, at + 1))
        let payload = Array(bytes[(at + 5)..<(at + 5 + length)])
        if bytes[at] == WireFrame.event {
          result.append(.event(EventLine.parse(String(decoding: payload, as: UTF8.self))!))
        } else {
          let frame = payload[1..<9].enumerated().reduce(UInt64(0)) {
            $0 | UInt64($1.element) << (8 * UInt64($1.offset))
          }
          let samples = stride(from: 9, to: payload.count, by: 4).map { index in
            Float(bitPattern: Self.littleEndian(payload, index))
          }
          result.append(.pcm(track: payload[0], frame: Int64(frame), samples: samples))
        }
        at += 5 + length
      }
      XCTAssertEqual(at, bytes.count, "a message was cut")
      return result
    }

    // One shift per statement: the inline expression is too slow for Swift to type-check.
    static func littleEndian(_ bytes: [UInt8], _ at: Int) -> UInt32 {
      var word: UInt32 = 0
      for offset in 0..<4 {
        word |= UInt32(bytes[at + offset]) << UInt32(8 * offset)
      }
      return word
    }

    var events: [EventLine] {
      messages.compactMap { if case .event(let line) = $0 { line } else { nil } }
    }

    func pcm(_ track: UInt8) -> [(frame: Int64, samples: [Float])] {
      messages.compactMap {
        if case .pcm(track, let frame, let samples) = $0 { (frame, samples) } else { nil }
      }
    }
  }

  var directory: URL!

  override func setUpWithError() throws {
    directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
  }

  override func tearDownWithError() throws {
    try? FileManager.default.removeItem(at: directory)
  }

  func output(_ collector: Collector, capacity: Int = 256) throws -> AudioOutput {
    try AudioOutput(
      directory: directory, captureID: "capture-1", processID: 0, bundleID: "",
      microphoneID: nil, live: LiveOutput(capacity: capacity, write: collector.write))
  }

  func buffer(_ count: Int, sample: Float) -> AVAudioPCMBuffer {
    let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1)!
    let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count))!
    buffer.frameLength = buffer.frameCapacity
    buffer.floatChannelData![0].initialize(repeating: sample, count: count)
    return buffer
  }

  func testLiveAudioIsTheTracksOwnSamplesOnTheSharedTimeline() throws {
    let collector = Collector()
    let output = try output(collector)
    output.appendMicrophone(buffer(4800, sample: 0.25), hostTime: output.origin)
    output.appendRemote(buffer(2400, sample: 0.5), hostTime: output.origin + 0.05)
    try output.end()
    let ended = try output.finish(reason: "user_stopped")
    let mic = collector.pcm(0)
    let remote = collector.pcm(1)
    XCTAssertEqual(mic.first?.frame, 0)
    XCTAssertEqual(remote.first?.frame, 2400)
    XCTAssertEqual(mic.map(\.samples.count).reduce(0, +), 4800)
    XCTAssertEqual(remote.map(\.samples.count).reduce(0, +), 2400)
    XCTAssertTrue(mic.flatMap(\.samples).allSatisfy { abs($0 - 0.25) < 0.00001 })
    XCTAssertEqual(collector.events.first?.event, "prepared")
    XCTAssertEqual(collector.events.last, ended)
    XCTAssertEqual(ended.value("microphoneFrames"), "4800")
  }

  /// Takeaway saves the live stream. A second raw copy (about 1.4 GB an hour) is never read and
  /// filled disks mid-recording.
  func testACaptureWritesNoRawAudioToDisk() throws {
    let collector = Collector()
    let output = try output(collector)
    output.appendMicrophone(buffer(4800, sample: 0.25), hostTime: output.origin)
    output.appendRemote(buffer(4800, sample: 0.5), hostTime: output.origin)
    try output.end()
    _ = try output.finish(reason: "user_stopped")
    XCTAssertEqual(
      try FileManager.default.contentsOfDirectory(atPath: directory.path), ["capture.journal"])
    XCTAssertEqual(collector.pcm(0).map(\.samples.count).reduce(0, +), 4800)
  }

  func testPausedAudioNeverReachesTheLiveStream() throws {
    let collector = Collector()
    let output = try output(collector)
    try output.pause()
    Thread.sleep(forTimeInterval: 0.2)
    try output.resume()
    // A late callback covering the whole pause.
    output.appendMicrophone(buffer(36_000, sample: 0.5), hostTime: output.origin)
    try output.end()
    _ = try output.finish(reason: "user_stopped")
    let paused = try XCTUnwrap(collector.events.first { $0.event == "paused" })
    let resumed = try XCTUnwrap(collector.events.first { $0.event == "resumed" })
    let from = try XCTUnwrap(paused.value("frame").flatMap(Int64.init))
    let to = try XCTUnwrap(resumed.value("frame").flatMap(Int64.init))
    XCTAssertGreaterThan(to - from, 9_000)
    for run in collector.pcm(0) {
      let end = run.frame + Int64(run.samples.count)
      XCTAssertFalse(
        run.frame < to - 1 && end > from + 1, "PCM \(run.frame)..<\(end) overlaps the pause")
    }
    XCTAssertGreaterThan(collector.pcm(0).count, 0)
  }

  /// The order of events, not a clock: ticks keep coming after the pause, each ahead of the last,
  /// and none is ever ahead of the host clock less the live latency when the reader gets it.
  func testTheWatermarkAdvancesThroughAPause() throws {
    let collector = Collector()
    let output = try output(collector)
    try output.started(EventLine("started"))
    try output.pause()
    // Three ticks after the pause event. The wait only bounds a hang, never the result.
    func ticksAfterPause() -> Int {
      let events = collector.events
      guard let paused = events.firstIndex(where: { $0.event == "paused" }) else { return 0 }
      return events[paused...].filter { $0.event == "tick" }.count
    }
    let giveUp = Date().addingTimeInterval(30)
    while ticksAfterPause() < 3 && Date() < giveUp { Thread.sleep(forTimeInterval: 0.01) }
    try output.end()
    _ = try output.finish(reason: "user_stopped")
    XCTAssertGreaterThanOrEqual(ticksAfterPause(), 3)
    let arrivals = collector.tickArrivals
    let ticks = arrivals.map(\.frame)
    XCTAssertEqual(ticks, ticks.sorted())
    XCTAssertEqual(Set(ticks).count, ticks.count)
    // It moved: a watermark that stays where it is never gets here, and each tick is later than
    // the one before.
    XCTAssertGreaterThan(try XCTUnwrap(ticks.last), try XCTUnwrap(ticks.first))
    // No live sample is final before the device delivered it: a tick is behind the host clock
    // by the live latency at the moment the reader has it.
    for arrival in arrivals {
      XCTAssertLessThanOrEqual(
        arrival.frame, output.frame(at: arrival.host - AudioOutput.liveLatency))
    }
  }

  /// A reader that falls behind fails the capture loudly; the tracks still finish.
  func testAReaderThatFallsBehindFailsTheCapture() throws {
    let collector = Collector()
    collector.delay = 0.05
    let output = try output(collector, capacity: 4)
    for index in 0..<20 {
      output.appendRemote(buffer(480, sample: 0.25), hostTime: output.origin + Double(index) * 0.01)
    }
    try output.end()
    _ = try output.finish(reason: "capture_failed")
    XCTAssertEqual((output.error as? CaptureError)?.code, "live_output_overrun")
    let journal = try String(
      contentsOf: directory.appendingPathComponent("capture.journal"), encoding: .utf8)
    XCTAssertTrue(journal.contains("event=live-output-overrun"))
    XCTAssertTrue(journal.contains("event=ended"))
  }
}

/// A busy Mac delays the writer and the reader; neither may end a healthy capture. The delay is a
/// held semaphore, not a clock.
final class StallTests: XCTestCase {
  var directory: URL!

  override func setUpWithError() throws {
    directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
  }

  override func tearDownWithError() throws {
    try? FileManager.default.removeItem(at: directory)
  }

  func output(_ collector: LiveOutputTests.Collector) throws -> AudioOutput {
    try AudioOutput(
      directory: directory, captureID: "capture-1", processID: 0, bundleID: "",
      microphoneID: nil, live: LiveOutput(write: collector.write))
  }

  func buffer() -> AVAudioPCMBuffer {
    let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1)!
    let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 480)!
    buffer.frameLength = 480
    buffer.floatChannelData![0].initialize(repeating: 0.25, count: 480)
    return buffer
  }

  func append(_ output: AudioOutput, count: Int) {
    for index in 0..<count {
      let time = output.origin + Double(index) * 0.01
      output.appendMicrophone(buffer(), hostTime: time)
      output.appendRemote(buffer(), hostTime: time)
    }
  }

  /// Stop arrives while the queue is still waiting; everything queued is sent before `ended`.
  func testAStalledWriterKeepsEveryBufferThroughStop() throws {
    let collector = LiveOutputTests.Collector()
    let output = try output(collector)
    let gate = DispatchSemaphore(value: 0)
    output.holdWriter(until: gate)
    append(output, count: 200)
    DispatchQueue.global().asyncAfter(deadline: .now() + 0.05) { gate.signal() }
    try output.end()
    let ended = try output.finish(reason: "user_stopped")
    XCTAssertNil(output.error)
    for track in [UInt8(0), 1] {
      XCTAssertEqual(collector.pcm(track).map(\.samples.count).reduce(0, +), 200 * 480)
    }
    XCTAssertEqual(collector.events.last, ended)
    XCTAssertNil(ended.value("code"))
  }

  func testAStalledReaderGetsEveryMessageInOrder() {
    let gate = DispatchSemaphore(value: 0)
    var written: [UInt8] = []
    let live = LiveOutput(write: { data in
      if written.isEmpty { gate.wait() }
      written.append(data[0])
    })
    for index in 0..<800 { XCTAssertTrue(live.send(Data([UInt8(index % 251)]))) }
    gate.signal()
    live.flush()
    XCTAssertEqual(written, (0..<800).map { UInt8($0 % 251) })
  }

  func testAStallPastTheLimitStillFailsLoudly() throws {
    let output = try output(LiveOutputTests.Collector())
    let gate = DispatchSemaphore(value: 0)
    output.holdWriter(until: gate)
    append(output, count: AudioOutput.writerSlots / 2 + 1)
    XCTAssertEqual((output.error as? CaptureError)?.code, "writer_overrun")
    gate.signal()
    try output.end()
    let ended = try output.finish(reason: "capture_failed")
    XCTAssertEqual(ended.value("code"), "writer_overrun")
    let journal = try String(
      contentsOf: directory.appendingPathComponent("capture.journal"), encoding: .utf8)
    XCTAssertTrue(journal.contains("code=writer_overrun"))
  }
}

final class WireTests: XCTestCase {
  func testEventLinesRoundTripAnyValue() {
    let line = EventLine("started").with("callUrl", "https://meet.google.com/abc-defg-hij?x=1&y=2")
      .with("name", "Alex Kim = 50% (Host)\nnext").with("pid", Int32(42)).with("ok", true)
      .with("missing", nil as String?).with("peak", 0.25)
    XCTAssertFalse(line.text.contains("\n"))
    XCTAssertEqual(line.text.split(separator: " ").count, 6)
    XCTAssertEqual(EventLine.parse(line.text), line)
    XCTAssertNil(line.value("missing"))
    XCTAssertEqual(line.value("ok"), "true")
    XCTAssertNil(EventLine.parse("pid=1 event=started"))
  }

  func testLongRunsSplitIntoBoundedMessages() {
    let samples = [Float](repeating: 0.5, count: WireFrame.maxSamples + 10)
    let messages = samples.withUnsafeBufferPointer {
      WireFrame.encode(track: 1, frame: 100, samples: $0)
    }
    XCTAssertEqual(messages.count, 2)
    XCTAssertEqual(messages[0].count, 5 + 9 + WireFrame.maxSamples * 4)
    XCTAssertEqual(messages[1].count, 5 + 9 + 10 * 4)
    // The second run starts where the first ended.
    let second = [UInt8](messages[1])
    XCTAssertEqual(second[0], WireFrame.pcm)
    XCTAssertEqual(second[5], 1)
    let frame = second[6..<14].enumerated().reduce(UInt64(0)) {
      $0 | UInt64($1.element) << (8 * UInt64($1.offset))
    }
    XCTAssertEqual(frame, UInt64(100 + WireFrame.maxSamples))
  }
}
