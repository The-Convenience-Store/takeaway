import Foundation
import Network
import TakeawayCore

/// Sends waiting recordings to be transcribed. iOS carries the requests on while the app is paused;
/// which to make, and what an answer means, is in `src/uploads.rs`. Info.plist names the address:
/// `TakeawayAPIURL`.
@MainActor
final class Uploader: NSObject, URLSessionDataDelegate, URLSessionDownloadDelegate {
    static let session = "takeaway.uploads"

    /// Why nothing is moving. The recording stays on the phone through each of them.
    enum Hold { case offline, signedOut, outOfHours }

    private(set) var hold: Hold? {
        didSet { if hold != oldValue { held(hold) } }
    }
    private let held: @MainActor (Hold?) -> Void
    private let network = Uploader.monitor()

    private let core: OpaquePointer
    private let account: Account
    private let api: URL
    /// Called after an answer changed what is saved.
    private let changed: @MainActor () async -> Void
    private var urls: URLSession!
    private var bodies: [Int: Data] = [:]
    private var answers: [Task<Void, Never>] = []
    private var delivered: [CheckedContinuation<Void, Never>] = []
    private var finishedUnasked = false
    private var failed: Set<String> = []
    /// Notes whose answer is still being saved: asking again now would do the work twice.
    private var saving: Set<String> = []
    /// Meetings the person deleted: nothing of theirs is sent, even by a send already under way.
    private var deleted: Set<String> = []
    private var isSending = false
    private var again = false
    private var later: Task<Void, Never>?

    /// What a request is for. It goes with the task, so it is known after a relaunch too.
    private struct Job: Codable, Sendable {
        let noteId: String
        let name: String
        let sentFile: Bool
        /// Written notes rather than a recording; `name` is then empty.
        var notes: Bool? = false
    }

    private struct Notes: Decodable, Sendable {
        let noteId: String
        let body: String
    }

    private struct Upload: Decodable, Sendable {
        let noteId: String
        let name: String
        let file: String?
        let contentType: String?
        let retranscribe: Bool
    }

    init(
        core: OpaquePointer, account: Account,
        changed: @escaping @MainActor () async -> Void,
        held: @escaping @MainActor (Hold?) -> Void
    ) throws {
        let setting = Bundle.main.object(forInfoDictionaryKey: "TakeawayAPIURL") as? String
        guard let setting, let api = URL(string: setting), api.host() != nil else {
            throw Account.Failure.message("This build has no address for transcripts.")
        }
        self.core = core
        self.account = account
        self.api = api
        self.changed = changed
        self.held = held
        super.init()
        let configuration = URLSessionConfiguration.background(withIdentifier: Self.session)
        urls = URLSession(configuration: configuration, delegate: self, delegateQueue: .main)
        // iOS holds a background request until there is a network, and says nothing meanwhile.
        network.pathUpdateHandler = { [weak self] path in
            let online = path.status == .satisfied
            MainActor.assumeIsolated {
                guard let self else { return }
                if !online {
                    self.hold = .offline
                } else if self.hold == .offline {
                    self.hold = nil
                    Task { await self.send() }
                }
            }
        }
        network.start(queue: .main)
    }

    private static func monitor() -> NWPathMonitor {
        #if DEBUG
            // `-offline YES`: the simulator has no cellular, so this is a phone with no internet.
            if UserDefaults.standard.bool(forKey: "offline") {
                return NWPathMonitor(requiredInterfaceType: .cellular)
            }
        #endif
        return NWPathMonitor()
    }

    /// Starts every request that can be made now. Safe to call at any time.
    func send() async {
        if isSending {
            again = true
            return
        }
        isSending = true
        defer { isSending = false }
        repeat {
            again = false
            do {
                try await start()
                if hold == .signedOut { hold = nil }
            } catch Account.Failure.signedOut {
                hold = .signedOut
            } catch Account.Failure.unavailable {
                hold = .offline
                trySoon()
            } catch {
                // The next call tries again.
            }
        } while again
    }

    /// Call before a meeting is deleted.
    func forget(_ noteId: String) async {
        deleted.insert(noteId)
        for task in await urls.allTasks where Self.job(task)?.noteId == noteId { task.cancel() }
    }

    /// Call before signing out: these requests carry this person's token.
    func cancelAll() async {
        for task in await urls.allTasks { task.cancel() }
    }

    /// Returns once every answer iOS held for us is dealt with.
    func answered() async {
        // They can all be in before anyone asks.
        if finishedUnasked {
            finishedUnasked = false
            return
        }
        await withCheckedContinuation { delivered.append($0) }
    }

    private func start() async throws {
        // First: without a token nothing may be marked as sent.
        let token = try await account.token()
        let tasks = await urls.allTasks
        let underWay = tasks.filter { $0.state == .running }.compactMap { Self.job($0)?.name }
        nonisolated(unsafe) let core = core
        let inFlight = String(decoding: try JSONEncoder().encode(underWay), as: UTF8.self)
        let uploads: [Upload] = try await Task.detached {
            try Self.value(takeaway_pending_uploads(core, inFlight))
        }.value
        guard account.isSignedIn else { throw Account.Failure.signedOut }
        for upload in uploads where !deleted.contains(upload.noteId) {
            let path = upload.file == nil ? "stt/jobs/\(upload.name)" : "stt/jobs"
            var address = api.appending(path: path)
            if upload.file != nil {
                address.append(queryItems: [URLQueryItem(name: "meeting_id", value: upload.noteId)])
            }
            var request = URLRequest(url: address)
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
            let task: URLSessionTask
            if let file = upload.file {
                request.httpMethod = "POST"
                request.setValue(upload.contentType, forHTTPHeaderField: "Content-Type")
                request.setValue(upload.name, forHTTPHeaderField: "x-takeaway-chunk")
                if upload.retranscribe {
                    request.setValue("1", forHTTPHeaderField: "x-takeaway-retranscribe")
                }
                task = urls.uploadTask(with: request, fromFile: URL(filePath: file))
            } else {
                task = urls.downloadTask(with: request)
            }
            let job = Job(noteId: upload.noteId, name: upload.name, sentFile: upload.file != nil)
            task.taskDescription = String(decoding: try JSONEncoder().encode(job), as: UTF8.self)
            task.resume()
        }
        try await startNotes(token: token, beside: tasks)
    }

    /// Asks for the written notes of each transcribed recording that has none.
    private func startNotes(token: String, beside tasks: [URLSessionTask]) async throws {
        let underWay = tasks.filter { $0.state == .running }.compactMap { Self.job($0) }
        nonisolated(unsafe) let core = core
        let pending: [Notes] = try await Task.detached {
            try Self.value(takeaway_pending_notes(core))
        }.value
        guard account.isSignedIn else { return }
        for notes in pending where !deleted.contains(notes.noteId) {
            if saving.contains(notes.noteId) { continue }
            if underWay.contains(where: { $0.notes == true && $0.noteId == notes.noteId }) {
                continue
            }
            // One automatic try, as on the Mac; a failed one is tried again at the next launch.
            if failed.contains(notes.noteId) { continue }
            var request = URLRequest(url: api.appending(path: "llm/messages"))
            request.httpMethod = "POST"
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.setValue("2023-06-01", forHTTPHeaderField: "anthropic-version")
            request.setValue("enhance", forHTTPHeaderField: "x-takeaway-task")
            request.setValue("meeting_summary", forHTTPHeaderField: "x-takeaway-feature")
            // A background upload sends a file; iOS reads it while the app is paused.
            let file = FileManager.default.temporaryDirectory
                .appending(path: "notes-\(notes.noteId).json")
            try Data(notes.body.utf8).write(
                to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            let task = urls.uploadTask(with: request, fromFile: file)
            let job = Job(noteId: notes.noteId, name: "", sentFile: true, notes: true)
            task.taskDescription = String(decoding: try JSONEncoder().encode(job), as: UTF8.self)
            task.resume()
        }
    }

    private func finish(_ job: Job, status: UInt16, body: Data, token: String?) async {
        nonisolated(unsafe) let core = core
        let next: String? = try? await Task.detached {
            try body.withUnsafeBytes { bytes in
                let data = bytes.bindMemory(to: UInt8.self).baseAddress
                return try Self.value(
                    job.notes == true
                        ? takeaway_notes_answered(core, job.noteId, status, data, bytes.count)
                        : takeaway_upload_answered(
                            core, job.noteId, job.name, job.sentFile, status, data, bytes.count))
            }
        }.value
        saving.remove(job.noteId)
        if status == 200 || status == 202 { hold = nil }
        if job.notes == true {
            if next == "wait" { failed.insert(job.noteId) }
            // Notes can't be written, but the transcript is there to read.
            if next == "stop" { return }
        }
        switch next {
        case "go_on":
            await send()
            await changed()
        case "renew":
            do {
                _ = try await account.token(refused: token)
                // Not at once: if every token is refused, asking would never end.
                trySoon()
            } catch Account.Failure.signedOut {
                hold = .signedOut
            } catch {
                trySoon()
            }
        case "wait":
            trySoon()
        case "stop": hold = .outOfHours
        default: break
        }
    }

    // shortcut: only while the app runs; opening it again also asks. Schedule it with iOS if
    // transcripts are found waiting on phones left closed.
    private func trySoon() {
        guard later == nil else { return }
        later = Task {
            try? await Task.sleep(for: .seconds(15))
            later = nil
            await send()
        }
    }

    private static func job(_ task: URLSessionTask) -> Job? {
        task.taskDescription.flatMap { try? JSONDecoder().decode(Job.self, from: Data($0.utf8)) }
    }

    nonisolated func urlSession(_: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        MainActor.assumeIsolated { bodies[dataTask.taskIdentifier, default: Data()].append(data) }
    }

    nonisolated func urlSession(
        _: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo file: URL
    ) {
        // The file is gone once this returns.
        let body = (try? Data(contentsOf: file)) ?? Data()
        MainActor.assumeIsolated { bodies[downloadTask.taskIdentifier] = body }
    }

    nonisolated func urlSession(
        _: URLSession, task: URLSessionTask, didCompleteWithError error: (any Error)?
    ) {
        MainActor.assumeIsolated {
            let body = bodies.removeValue(forKey: task.taskIdentifier) ?? Data()
            guard let job = Self.job(task) else { return }
            if job.notes == true {
                saving.insert(job.noteId)
                try? FileManager.default.removeItem(
                    at: FileManager.default.temporaryDirectory
                        .appending(path: "notes-\(job.noteId).json"))
            }
            let status = error == nil ? (task.response as? HTTPURLResponse)?.statusCode ?? 0 : 0
            // A cancelled request says nothing about the network.
            if let error = error as? URLError, error.code != .cancelled { hold = .offline }
            let token = task.originalRequest?.value(forHTTPHeaderField: "Authorization")?
                .replacingOccurrences(of: "Bearer ", with: "")
            answers.append(
                Task { await finish(job, status: UInt16(status), body: body, token: token) })
        }
    }

    nonisolated func urlSessionDidFinishEvents(forBackgroundURLSession _: URLSession) {
        MainActor.assumeIsolated {
            let answers = answers
            let delivered = delivered
            self.answers = []
            self.delivered = []
            finishedUnasked = delivered.isEmpty
            Task {
                for answer in answers { await answer.value }
                delivered.forEach { $0.resume() }
            }
        }
    }

    private nonisolated static func value<Value: Decodable>(
        _ reply: UnsafeMutablePointer<CChar>?
    ) throws -> Value {
        guard let reply else { throw Account.Failure.message("") }
        defer { takeaway_string_free(reply) }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let answer = try decoder.decode(Answer<Value>.self, from: Data(String(cString: reply).utf8))
        guard let ok = answer.ok else { throw Account.Failure.message(answer.error ?? "") }
        return ok
    }
}

private struct Answer<Value: Decodable>: Decodable {
    let ok: Value?
    let error: String?
}
