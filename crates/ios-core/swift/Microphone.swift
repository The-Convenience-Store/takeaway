import AVFAudio
import Accelerate
import os
import TakeawayCore
import UIKit

/// The phone's microphone. It reports what iOS does and follows the core's answer; every decision
/// is in `src/recorder.rs`. The app needs `NSMicrophoneUsageDescription`, and `audio` in
/// `UIBackgroundModes` to keep recording with the screen off.
final class Microphone: @unchecked Sendable {
  struct Failure: Error { let message: String }

  /// Sound copied from the microphone and not yet taken by the core.
  private struct Backlog {
    var seconds = 0.0
    var missed = false
  }
  private static let longestBacklog = 30.0
  private let backlog = OSAllocatedUnfairLock(initialState: Backlog())

  // Everything below runs on this queue, never on the main thread: the core waits for the disk.
  private let queue = DispatchQueue(label: "microphone")
  private let core: OpaquePointer
  private var engine: AVAudioEngine?
  private var observers: [NSObjectProtocol] = []
  private var heard: @Sendable (_ level: Float, _ seconds: Double) -> Void = { _, _ in }

  init(core: OpaquePointer) {
    self.core = core
  }

  static var permission: AVAudioApplication.recordPermission {
    AVAudioApplication.shared.recordPermission
  }

  /// Asks once; after a refusal only the Settings app can change the answer.
  static func requestPermission() async -> Bool {
    await AVAudioApplication.requestRecordPermission()
  }

  /// Returns the id of the note being recorded into. `heard` gets the loudness (0 to 1) and length
  /// of each piece of saved sound, off the main thread.
  func start(
    title: String, into noteId: String?,
    heard: @escaping @Sendable (_ level: Float, _ seconds: Double) -> Void
  ) async throws -> String {
    try await run {
      guard Self.permission == .granted else {
        throw Failure(message: "microphone permission is not granted")
      }
      let id = try Self.value(takeaway_recording_start(self.core, title, noteId))
      self.heard = heard
      self.observe()
      self.perform(TAKEAWAY_MIC_START)
      return id
    }
  }

  func pause() async {
    try? await run { self.report(TAKEAWAY_MIC_PAUSED) }
  }

  func resume() async {
    try? await run { self.report(TAKEAWAY_MIC_UNPAUSED) }
  }

  /// Whether something took the microphone away, and what stops the sound from being saved.
  func status() async throws -> (interrupted: Bool, problem: String?) {
    try await run {
      let status = try Self.reply(takeaway_recording_status(self.core)) as? [String: Any]
      return (status?["interrupted"] as? Bool ?? false, status?["problem"] as? String)
    }
  }

  func stop() async throws -> String {
    try await run {
      self.observers.forEach(NotificationCenter.default.removeObserver)
      self.observers = []
      self.stopEngine()
      // Lets music that the recording silenced play on; a refusal loses nothing.
      try? AVAudioSession.sharedInstance().setActive(
        false, options: .notifyOthersOnDeactivation)
      return try Self.value(takeaway_recording_stop(self.core))
    }
  }

  private func run<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async throws -> T {
    try await withCheckedThrowingContinuation { done in
      queue.async { done.resume(with: Result(catching: work)) }
    }
  }

  private static func reply(_ reply: UnsafeMutablePointer<CChar>?) throws -> Any? {
    defer { takeaway_string_free(reply) }
    let json = reply.map { Data(String(cString: $0).utf8) } ?? Data()
    let object = try JSONSerialization.jsonObject(with: json) as? [String: Any]
    if let error = object?["error"] as? String { throw Failure(message: error) }
    return object?["ok"]
  }

  private static func value(_ json: UnsafeMutablePointer<CChar>?) throws -> String {
    guard let value = try reply(json) as? String else {
      throw Failure(message: "nothing was recording")
    }
    return value
  }

  private func observe() {
    on(AVAudioSession.interruptionNotification) { note in
      let info = note.userInfo
      let type = (info?[AVAudioSessionInterruptionTypeKey] as? UInt)
        .flatMap(AVAudioSession.InterruptionType.init)
      // Resumes even when iOS doesn't suggest it: with the screen off, nothing else would.
      return type == .ended ? TAKEAWAY_MIC_RESUMABLE : TAKEAWAY_MIC_INTERRUPTED
    }
    on(.AVAudioEngineConfigurationChange) { _ in TAKEAWAY_MIC_REBUILT }
    on(AVAudioSession.mediaServicesWereResetNotification) { _ in TAKEAWAY_MIC_REBUILT }
    on(UIApplication.didBecomeActiveNotification) { _ in TAKEAWAY_APP_ACTIVE }
  }

  private func on(
    _ name: Notification.Name, _ event: @escaping @Sendable (Notification) -> TakeawayMicEvent
  ) {
    observers.append(
      NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) {
        [weak self] note in
        let event = event(note)
        self?.queue.async { [weak self] in self?.report(event) }
      })
  }

  private func report(_ event: TakeawayMicEvent) {
    // After stop the core may already be closed.
    guard !observers.isEmpty else { return }
    let action = takeaway_recording_event(core, Int32(event.rawValue))
    perform(TakeawayMicAction(rawValue: UInt32(action)))
  }

  private func perform(_ action: TakeawayMicAction) {
    switch action {
    case TAKEAWAY_MIC_START:
      do {
        try startEngine()
      } catch {
        // A call can still hold the microphone, and iOS won't say when it lets go.
        report(TAKEAWAY_MIC_INTERRUPTED)
        queue.asyncAfter(deadline: .now() + 5) { [weak self] in
          self?.report(TAKEAWAY_MIC_RESUMABLE)
        }
      }
    case TAKEAWAY_MIC_STOP: stopEngine()
    default: break
    }
  }

  private func startEngine() throws {
    stopEngine()
    let session = AVAudioSession.sharedInstance()
    // shortcut: the phone's own or a wired microphone; allow Bluetooth if people ask for it.
    try session.setCategory(.record, mode: .default)
    try session.setActive(true)
    let engine = AVAudioEngine()
    let input = engine.inputNode
    let format = input.outputFormat(forBus: 0)
    // installTap raises an exception Swift cannot catch when there is no input.
    guard format.sampleRate > 0, format.channelCount > 0 else {
      throw Failure(message: "no microphone")
    }
    input.installTap(onBus: 0, bufferSize: 4096, format: format) { [weak self] buffer, _ in
      let heardAt = takeaway_clock_ms()
      guard let samples = buffer.floatChannelData?[0] else { return }
      self?.take(
        Array(UnsafeBufferPointer(start: samples, count: Int(buffer.frameLength))),
        rate: format.sampleRate, heardAt: heardAt)
    }
    self.engine = engine
    try engine.start()
  }

  /// Called by the microphone, so it only hands the sound over; the queue may be waiting for the
  /// disk.
  private func take(_ samples: [Float], rate: Double, heardAt: UInt64) {
    let seconds = Double(samples.count) / rate
    let (fits, firstMiss) = backlog.withLock { backlog in
      let fits = backlog.seconds + seconds <= Self.longestBacklog
      let firstMiss = !fits && !backlog.missed
      backlog.missed = !fits
      if fits { backlog.seconds += seconds }
      return (fits, firstMiss)
    }
    if firstMiss { queue.async { [weak self] in self?.report(TAKEAWAY_MIC_MISSED) } }
    guard fits else { return }
    queue.async { [weak self] in
      guard let self else { return }
      backlog.withLock { $0.seconds -= seconds }
      // A buffer that arrives after the engine stopped; the core may already be closed.
      guard engine != nil else { return }
      guard takeaway_recording_write(core, samples, samples.count, UInt32(rate), heardAt) else {
        return stopEngine()
      }
      let decibels = 20 * log10(max(vDSP.rootMeanSquare(samples), 1e-6))
      heard(min(max((decibels + 50) / 50, 0), 1), seconds)
    }
  }

  private func stopEngine() {
    engine?.inputNode.removeTap(onBus: 0)
    engine?.stop()
    engine = nil
  }
}
