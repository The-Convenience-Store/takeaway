import AuthenticationServices
import Foundation
import Security
import TakeawayCore
import UIKit

/// The signed-in person. It shows the page, makes the requests and holds the Keychain; every
/// decision is in `src/account.rs`. Info.plist names the addresses: `TakeawayIssuerURL`,
/// `TakeawayClientID` and `TakeawayRedirectURL`.
@MainActor
final class Account: NSObject, ASWebAuthenticationPresentationContextProviding {
    enum Failure: LocalizedError {
        case signedOut
        /// Offline or busy: the session is still good.
        case unavailable
        case message(String)

        var errorDescription: String? {
            switch self {
            case .signedOut: "Sign in to continue."
            case .unavailable: "Takeaway couldn't reach sign-in. Check your connection."
            case .message(let message): message
            }
        }
    }

    private(set) var isSignedIn: Bool
    private let core: OpaquePointer
    private let redirect: URL
    private var page: ASWebAuthenticationSession?
    private var refresh: Task<Bool, Error>?

    /// Set by a sign-out, so the next sign-in asks who it is instead of taking Safari's session.
    private static let askWho = "accountAskWho"

    /// Throws when the Keychain can't be read yet, as before the first unlock after a restart: that
    /// is not a sign-out, so try again once the phone is unlocked.
    init(core: OpaquePointer) throws {
        let setting = { (key: String) in Bundle.main.object(forInfoDictionaryKey: key) as? String }
        guard let issuer = setting("TakeawayIssuerURL"), let client = setting("TakeawayClientID"),
            let address = setting("TakeawayRedirectURL"), let redirect = URL(string: address)
        else { throw Failure.message("Sign-in is not set up in this build.") }
        self.core = core
        self.redirect = redirect
        isSignedIn = try Self.value(
            takeaway_account_open(core, issuer, client, address, Keychain.read()))
    }

    /// Returns false when the person closed the page. `provider` is "google", "github" or nil.
    func signIn(with provider: String? = nil) async throws -> Bool {
        let address: String = try Self.value(takeaway_sign_in(core, provider))
        guard let address = URL(string: address), let back = try await show(address) else {
            return false
        }
        let request: Request = try Self.value(
            takeaway_sign_in_came_back(core, back.absoluteString))
        _ = try await send(request)
        UserDefaults.standard.removeObject(forKey: Self.askWho)
        return true
    }

    /// Cancel uploads under way first: they carry this person's token.
    func signOut() async throws {
        struct SignOut: Decodable { let request: Request? }
        let answer: SignOut = try Self.value(takeaway_sign_out(core))
        isSignedIn = false
        UserDefaults.standard.set(true, forKey: Self.askWho)
        try Keychain.write(nil)
        // Best effort: signing out here also works offline.
        if let request = answer.request { _ = await Self.post(request) }
    }

    /// A token good for at least a minute. `refused` is one that was just answered 401.
    func token(refused: String? = nil) async throws -> String {
        struct Token: Decodable {
            let token: String?
            let request: Request?
            let signedOut: Bool?
        }
        while true {
            let answer: Token = try Self.value(takeaway_token(core, refused))
            if let token = answer.token { return token }
            if answer.signedOut == true {
                isSignedIn = false
                throw Failure.signedOut
            }
            if let request = answer.request {
                refresh = Task { try await self.send(request) }
            }
            // Everyone who asks meanwhile waits for the one refresh.
            guard let refresh, try await refresh.value else { throw Failure.unavailable }
        }
    }

    /// Returns whether the session changed.
    private func send(_ request: Request) async throws -> Bool {
        // A refresh token is used up by its answer. Being paused before the new one is
        // saved would sign the person out.
        let task = UIApplication.shared.beginBackgroundTask()
        defer { UIApplication.shared.endBackgroundTask(task) }
        let (status, body) = await Self.post(request)
        struct Answer: Decodable { let save: String? }
        let answer: Answer = try body.withUnsafeBytes { bytes in
            try Self.value(
                takeaway_account_answer(
                    core, request.id, status, bytes.bindMemory(to: UInt8.self).baseAddress,
                    bytes.count))
        }
        guard let save = answer.save else { return false }
        isSignedIn = true
        try Keychain.write(save)
        return true
    }

    private func show(_ address: URL) async throws -> URL? {
        let callback: ASWebAuthenticationSession.Callback =
            if redirect.scheme == "https", let host = redirect.host() {
                .https(host: host, path: redirect.path())
            } else {
                .customScheme(redirect.scheme ?? "")
            }
        defer { page = nil }
        return try await withCheckedThrowingContinuation { finished in
            let page = ASWebAuthenticationSession(url: address, callback: callback) { back, error in
                if let error = error as? ASWebAuthenticationSessionError,
                    error.code == .canceledLogin
                {
                    finished.resume(returning: nil)
                } else if let error {
                    finished.resume(throwing: error)
                } else {
                    finished.resume(returning: back)
                }
            }
            page.presentationContextProvider = self
            page.prefersEphemeralWebBrowserSession = UserDefaults.standard.bool(
                forKey: Self.askWho)
            self.page = page
            // A page that can't start calls back with the reason.
            page.start()
        }
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        return scenes.first { $0.activationState == .foregroundActive }?.keyWindow
            ?? ASPresentationAnchor()
    }

    private struct Request: Decodable, Sendable {
        let id: UInt64
        let url: URL
        let form: String
    }

    /// Status 0 when no answer came.
    private static func post(_ request: Request) async -> (UInt16, Data) {
        var post = URLRequest(url: request.url, timeoutInterval: 20)
        post.httpMethod = "POST"
        post.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        post.httpBody = Data(request.form.utf8)
        // Nothing of an answer that holds tokens is ever cached on the disk.
        guard let (body, response) = try? await URLSession(configuration: .ephemeral).data(for: post),
            let response = response as? HTTPURLResponse
        else { return (0, Data()) }
        return (UInt16(response.statusCode), body)
    }

    private static func value<Value: Decodable>(
        _ reply: UnsafeMutablePointer<CChar>?
    ) throws -> Value {
        guard let reply else { throw Failure.message("") }
        defer { takeaway_string_free(reply) }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let answer = try decoder.decode(Reply<Value>.self, from: Data(String(cString: reply).utf8))
        guard let ok = answer.ok else { throw Failure.message(answer.error ?? "") }
        return ok
    }
}

private struct Reply<Value: Decodable>: Decodable {
    let ok: Value?
    let error: String?
}

/// One item, on this device only: not in iCloud Keychain, and not in a backup restored elsewhere.
/// Readable once the phone has been unlocked after a restart, since uploads go on while it is locked.
private enum Keychain {
    private static var item: [CFString: Any] {
        [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: "takeaway.session",
            kSecAttrAccount: Bundle.main.bundleIdentifier ?? "",
        ]
    }

    static func read() throws -> String? {
        var found: CFTypeRef?
        let query = item.merging([kSecReturnData: true]) { $1 }
        let status = SecItemCopyMatching(query as CFDictionary, &found)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = found as? Data else { throw failure(status) }
        return String(decoding: data, as: UTF8.self)
    }

    static func write(_ value: String?) throws {
        guard let value else {
            let status = SecItemDelete(item as CFDictionary)
            guard status == errSecSuccess || status == errSecItemNotFound else {
                throw failure(status)
            }
            return
        }
        let new: [CFString: Any] = [
            kSecValueData: Data(value.utf8),
            kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        var status = SecItemUpdate(item as CFDictionary, new as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(item.merging(new) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw failure(status) }
    }

    private static func failure(_ status: OSStatus) -> NSError {
        NSError(domain: NSOSStatusErrorDomain, code: Int(status))
    }
}
