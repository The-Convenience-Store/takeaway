//! The values sign-in and the trial are keyed by.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

/// Platform's fixed public salt for the one-trial-per-Mac key.
const TRIAL_DEVICE_SALT: &str = "takeaway-trial-v1:";

/// The Mac's trial key: lower-case hex sha256 of the salt and its IOPlatformUUID. The raw ID is
/// never stored, logged or sent.
pub(super) fn trial_device(machine_uid: &str) -> Option<String> {
    let machine_uid = machine_uid.trim();
    (!machine_uid.is_empty()).then(|| {
        Sha256::digest(format!("{TRIAL_DEVICE_SALT}{machine_uid}"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    })
}

/// The PKCE pair: a random verifier and its SHA-256 challenge, both base64url.
pub(super) fn pkce() -> (String, String) {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}
