import Cocoa
import SwiftRs

private final class DictationPasteProvider: NSObject, NSPasteboardItemDataProvider {
  let text: String
  /// Called once, when an app first asks for the text.
  var didRead: (() -> Void)?
  /// Set the moment any reader received the text.
  var provided = false
  init(text: String) { self.text = text }
  func pasteboard(
    _ pasteboard: NSPasteboard?, item: NSPasteboardItem,
    provideDataForType type: NSPasteboard.PasteboardType
  ) {
    provided = true
    item.setString(text, forType: type)
    let didRead = self.didRead
    self.didRead = nil
    didRead?()
  }
}

/// What a direct write over the selection did.
private enum DirectWrite {
  /// Provably not written: nothing was sent, or the app answered with a refusal.
  case refused
  case done
  /// Sent, but the app never answered; it may still land.
  case unconfirmed
}

private struct PasteRecord {
  let provider: DictationPasteProvider
  let saved: ClipboardSnapshot
  let changeCount: Int
}

private enum PasteFailure: Error {
  case clipboard
  case prepare
  case keystroke
}

private final class DictationTarget {
  static let shared = DictationTarget()
  /// How long a read paste may hold the clipboard when nobody reports it finished.
  static let readHold: TimeInterval = 1
  var element: AXUIElement?
  var token = ""
  var clipboardSnapshot: ClipboardSnapshot?
  var clipboardChangeCount: Int?
  var clipboardProvider: DictationPasteProvider?
  var pastes: [Int: PasteRecord] = [:]
  var nextPaste = 1

  func focusedElement() -> AXUIElement? {
    guard AXIsProcessTrusted() else { return nil }
    let system = AXUIElementCreateSystemWide()
    AXUIElementSetMessagingTimeout(system, 1)
    var value: CFTypeRef?
    guard
      AXUIElementCopyAttributeValue(system, kAXFocusedUIElementAttribute as CFString, &value)
        == .success,
      let value, CFGetTypeID(value) == AXUIElementGetTypeID()
    else { return nil }
    let element = unsafeBitCast(value, to: AXUIElement.self)
    AXUIElementSetMessagingTimeout(element, 1)
    return element
  }

  func acceptsText(_ element: AXUIElement) -> Bool {
    var role: CFTypeRef?
    var subrole: CFTypeRef?
    AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &role)
    AXUIElementCopyAttributeValue(element, kAXSubroleAttribute as CFString, &subrole)
    if subrole as? String == kAXSecureTextFieldSubrole { return false }
    var editable = DarwinBoolean(false)
    AXUIElementIsAttributeSettable(element, kAXSelectedTextAttribute as CFString, &editable)
    if editable.boolValue { return true }
    AXUIElementIsAttributeSettable(element, kAXValueAttribute as CFString, &editable)
    return editable.boolValue
      && [kAXTextFieldRole, kAXTextAreaRole, kAXComboBoxRole].contains(role as? String ?? "")
  }

  func capture() -> String {
    element = nil
    guard let focused = focusedElement(), acceptsText(focused) else {
      return
        "Focus an editable text field and enable Takeaway in System Settings > Privacy & Security > Accessibility. Password fields are excluded."
    }
    token = UUID().uuidString
    element = focused
    return "ok:" + token
  }

  /// Replaces the selection, or inserts at the caret, without touching the clipboard. Never
  /// sent where the selected text isn't settable: macOS 27 AppKit answers success there and
  /// changes nothing.
  private func setSelectedText(_ element: AXUIElement, _ text: String) -> DirectWrite {
    var settable = DarwinBoolean(false)
    guard
      AXUIElementIsAttributeSettable(element, kAXSelectedTextAttribute as CFString, &settable)
        == .success, settable.boolValue
    else { return .refused }
    switch AXUIElementSetAttributeValue(
      element, kAXSelectedTextAttribute as CFString, text as CFString)
    {
    case .success: return .done
    case .attributeUnsupported, .illegalArgument, .invalidUIElement, .notImplemented,
      .apiDisabled:
      return .refused
    // A timeout or failed messaging after the request went out: a busy app still applies it.
    default: return .unconfirmed
    }
  }

  /// The app is done with a paste it read: the person's clipboard goes back, unless they
  /// changed it since.
  func finishPaste(_ id: Int) {
    guard let record = pastes[id], record.provider.provided else { return }
    pastes[id] = nil
    restoreClipboard(record.saved, expectedChangeCount: record.changeCount, retries: 2)
  }

  func insert(token: String, text: String) -> String {
    guard token == self.token, let target = element, let focused = focusedElement(),
      CFEqual(target, focused), acceptsText(focused)
    else {
      return "The focused text field changed. Copy your last dictation from Settings > Dictation."
    }
    element = nil

    switch setSelectedText(target, text) {
    case .done: return ""
    // Pasting too could type the text twice.
    case .unconfirmed:
      return
        "The app did not confirm the dictation. If it is missing, copy it from Settings > Dictation."
    case .refused: break
    }
    switch startPaste(text) {
    case .success: return ""
    case .failure(.keystroke):
      return "Could not insert text. Copy your last dictation from Settings > Dictation."
    case .failure(.clipboard):
      return
        "Could not preserve the clipboard. Copy your last dictation from Settings > Dictation."
    case .failure(.prepare): return "Could not prepare dictation for insertion."
    }
  }

  /// Puts `text` on the clipboard as a promise, sends Command-V, and restores the person's
  /// clipboard once the read paste is finished (or after 30 s unread), unless they changed it
  /// meanwhile.
  private func startPaste(_ text: String) -> Result<Int, PasteFailure> {
    guard let source = CGEventSource(stateID: .combinedSessionState),
      let down = CGEvent(keyboardEventSource: source, virtualKey: 9, keyDown: true),
      let up = CGEvent(keyboardEventSource: source, virtualKey: 9, keyDown: false)
    else { return .failure(.keystroke) }

    let pasteboard = NSPasteboard.general
    if clipboardChangeCount != pasteboard.changeCount {
      clipboardSnapshot = nil
    }
    guard let saved = clipboardSnapshot ?? ClipboardSnapshot(pasteboard) else {
      return .failure(.clipboard)
    }
    let item = NSPasteboardItem()
    let provider = DictationPasteProvider(text: text)
    item.setDataProvider(provider, forTypes: [.string])
    item.setString("", forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
    item.setString("", forType: NSPasteboard.PasteboardType("org.nspasteboard.TransientType"))
    let clearedCount = pasteboard.clearContents()
    guard pasteboard.writeObjects([item]) else {
      clipboardSnapshot = saved
      clipboardChangeCount = clearedCount
      restoreClipboard(saved, expectedChangeCount: clearedCount, retries: 2)
      return .failure(.prepare)
    }
    let changeCount = pasteboard.changeCount
    clipboardSnapshot = saved
    clipboardChangeCount = changeCount
    clipboardProvider = provider
    let id = nextPaste
    nextPaste += 1
    pastes[id] = PasteRecord(provider: provider, saved: saved, changeCount: changeCount)
    pastes = pastes.filter { $0.key > id - 4 }
    // An app keeps reading after its first request; restoring then moves the changeCount
    // under it and it pastes nothing. The text stays until finishPaste, at most `readHold`.
    provider.didRead = {
      DispatchQueue.main.asyncAfter(deadline: .now() + Self.readHold) { self.finishPaste(id) }
    }
    // A destination may ignore Command-V and never request the promised text.
    DispatchQueue.main.asyncAfter(deadline: .now() + 30) {
      self.restoreClipboard(saved, expectedChangeCount: changeCount, retries: 2)
    }
    down.flags = .maskCommand
    up.flags = .maskCommand
    down.post(tap: .cghidEventTap)
    up.post(tap: .cghidEventTap)
    return .success(id)
  }

  private func restoreClipboard(_ saved: ClipboardSnapshot, expectedChangeCount: Int, retries: Int)
  {
    guard clipboardChangeCount == expectedChangeCount else { return }
    let pasteboard = NSPasteboard.general
    if pasteboard.changeCount == expectedChangeCount {
      let count = pasteboard.clearContents()
      if !saved.write(to: pasteboard) {
        guard pasteboard.changeCount == count else {
          clipboardSnapshot = nil
          clipboardChangeCount = nil
          clipboardProvider = nil
          return
        }
        clipboardChangeCount = count
        if retries > 0 {
          DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) {
            self.restoreClipboard(saved, expectedChangeCount: count, retries: retries - 1)
          }
        } else {
          NSLog("Could not restore dictation clipboard; keeping its owned snapshot for recovery.")
        }
        return
      }
    }
    clipboardSnapshot = nil
    clipboardChangeCount = nil
    clipboardProvider = nil
  }

}

private func onMain<T>(_ work: () -> T) -> T {
  Thread.isMainThread ? work() : DispatchQueue.main.sync(execute: work)
}

@_cdecl("_capture_dictation_target")
public func captureDictationTarget() -> SRString {
  SRString(onMain { DictationTarget.shared.capture() })
}

@_cdecl("_insert_dictation_text")
public func insertDictationText(target: SRString, text: SRString) -> SRString {
  SRString(
    onMain { DictationTarget.shared.insert(token: target.toString(), text: text.toString()) })
}
