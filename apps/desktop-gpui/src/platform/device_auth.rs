//! Device-owner authentication for the app lock: Touch ID or
//! the account password through LocalAuthentication on macOS, Windows Hello on Windows. The host
//! installs [`NativeDeviceAuth`]; without it authentication is unavailable.

use std::sync::Arc;

use futures::channel::oneshot;

/// The reason given when changing the lock settings.
pub const CHANGE_LOCK_SETTINGS: &str = "change lock settings";

pub trait DeviceAuth: Send + Sync {
    fn available(&self) -> bool;
    /// Resolves `true` only when the device owner authenticated.
    fn authenticate(&self, reason: &str) -> oneshot::Receiver<bool>;
}

#[derive(Clone)]
pub struct Installed(pub Arc<dyn DeviceAuth>);

impl gpui::Global for Installed {}

pub fn available(cx: &gpui::App) -> bool {
    cx.try_global::<Installed>()
        .is_some_and(|auth| auth.0.available())
}

pub fn authenticate(reason: &str, cx: &gpui::App) -> oneshot::Receiver<bool> {
    match cx.try_global::<Installed>() {
        Some(auth) => auth.0.authenticate(reason),
        None => {
            let (sender, receiver) = oneshot::channel();
            let _ = sender.send(false);
            receiver
        }
    }
}

pub struct NativeDeviceAuth;

#[cfg(target_os = "macos")]
#[link(name = "LocalAuthentication", kind = "framework")]
unsafe extern "C" {}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::{
        class, msg_send,
        rc::Retained,
        runtime::{AnyObject, Bool},
    };

    /// `LAPolicyDeviceOwnerAuthentication`: biometrics, a watch, or the account password.
    const DEVICE_OWNER: isize = 2;

    pub fn context() -> Option<Retained<AnyObject>> {
        unsafe { msg_send![class!(LAContext), new] }
    }

    pub fn can_evaluate(context: &AnyObject) -> bool {
        let mut error: *mut AnyObject = std::ptr::null_mut();
        unsafe { msg_send![context, canEvaluatePolicy: DEVICE_OWNER, error: &mut error] }
    }

    pub fn evaluate(context: &AnyObject, reason: &str, reply: impl Fn(bool) + 'static) {
        let Ok(reason) = std::ffi::CString::new(reason) else {
            return reply(false);
        };
        let block =
            block2::RcBlock::new(move |success: Bool, _: *mut AnyObject| reply(success.as_bool()));
        unsafe {
            let reason: *mut AnyObject =
                msg_send![class!(NSString), stringWithUTF8String: reason.as_ptr()];
            let _: () = msg_send![
                context,
                evaluatePolicy: DEVICE_OWNER,
                localizedReason: reason,
                reply: &*block
            ];
        }
    }
}

/// Whether the lock stays offered for a Windows Hello availability state, `None` when the check
/// failed or took too long. Offered means an enabled lock stays on, so only a PC that plainly has
/// no Hello may turn it off.
#[cfg(any(target_os = "windows", test))]
fn hello_offered(state: Option<i32>) -> bool {
    // DeviceNotPresent, NotConfiguredForUser, DisabledByPolicy
    !matches!(state, Some(1..=3))
}

#[cfg(target_os = "windows")]
mod hello {
    use futures::channel::oneshot;
    use windows::{
        Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier},
        Win32::{
            System::WinRT::IUserConsentVerifierInterop,
            UI::Input::KeyboardAndMouse::GetActiveWindow,
        },
        core::{HSTRING, factory},
    };
    use windows_future::IAsyncOperation;

    pub fn available() -> bool {
        // Waited for on another thread with a limit, so a stuck service can't hang the window.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let state =
                UserConsentVerifier::CheckAvailabilityAsync().and_then(|check| check.join());
            let _ = sender.send(state.map(|state| state.0).ok());
        });
        let state = receiver.recv_timeout(std::time::Duration::from_secs(2));
        super::hello_offered(state.ok().flatten())
    }

    pub fn evaluate(reason: &str, sender: oneshot::Sender<bool>) {
        // A desktop app has to name the window the Hello prompt belongs to. The active window is
        // one of ours or none, never another app's.
        let request = factory::<UserConsentVerifier, IUserConsentVerifierInterop>().and_then(
            |verifier| unsafe {
                verifier.RequestVerificationForWindowAsync::<IAsyncOperation<
                    UserConsentVerificationResult,
                >>(GetActiveWindow(), &HSTRING::from(reason))
            },
        );
        match request {
            Ok(request) => {
                std::thread::spawn(move || {
                    let verified = request
                        .join()
                        .is_ok_and(|result| result == UserConsentVerificationResult::Verified);
                    let _ = sender.send(verified);
                });
            }
            Err(error) => {
                tracing::warn!(%error, "Windows Hello prompt failed");
                let _ = sender.send(false);
            }
        }
    }
}

impl DeviceAuth for NativeDeviceAuth {
    fn available(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            macos::context().is_some_and(|context| macos::can_evaluate(&context))
        }
        #[cfg(target_os = "windows")]
        {
            hello::available()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }

    fn authenticate(&self, reason: &str) -> oneshot::Receiver<bool> {
        let (sender, receiver) = oneshot::channel();
        #[cfg(target_os = "macos")]
        {
            let sender = std::sync::Mutex::new(Some(sender));
            let reply = move |success| {
                if let Some(sender) = sender.lock().ok().and_then(|mut sender| sender.take()) {
                    let _ = sender.send(success);
                }
            };
            match macos::context() {
                Some(context) if macos::can_evaluate(&context) => {
                    // The context must outlive the evaluation; the reply block keeps it.
                    let keep = context.clone();
                    macos::evaluate(&context, reason.trim(), move |success| {
                        let _ = &keep;
                        reply(success)
                    });
                }
                _ => reply(false),
            }
        }
        #[cfg(target_os = "windows")]
        hello::evaluate(reason.trim(), sender);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = (reason, sender.send(false));
        }
        receiver
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_pc_without_hello_turns_the_lock_off() {
        use super::hello_offered;
        for state in [None, Some(0), Some(4), Some(99)] {
            assert!(hello_offered(state), "{state:?}");
        }
        for state in [1, 2, 3] {
            assert!(!hello_offered(Some(state)), "{state}");
        }
    }
}
