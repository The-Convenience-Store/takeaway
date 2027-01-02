pub use crate::chunked::SecretSlot;
use crate::chunked::{self, ChunkedError};

const SECURE_STORE_SUFFIX: &str = "secure-store";
#[cfg(target_os = "macos")]
const MACOS_KEYCHAIN_ACCESS_ERROR_PREFIX: &str = "macOS couldn't access your login Keychain.";
#[cfg(target_os = "linux")]
const LINUX_SECRET_SERVICE_ACCESS_ERROR: &str =
    "Linux couldn't access Secret Service. Unlock your login keyring, then try again.";
#[cfg(target_os = "linux")]
const LINUX_SECRET_SERVICE_UNAVAILABLE_ERROR: &str =
    "Linux Secret Service is unavailable. Start your desktop keyring service, then try again.";

#[cfg(target_os = "macos")]
const ERR_SEC_AUTH_FAILED: i32 = -25293;

/// The keychain service (Windows: target suffix) holding a desktop channel's secrets.
pub fn service(identifier: &str) -> String {
    format!("{identifier}.{SECURE_STORE_SUFFIX}")
}

/// The keychain account holding `scope`'s `key`.
pub fn account(identifier: &str, scope: &str, key: &str) -> String {
    let account = format!("{scope}:{key}");
    if identifier == "ai.theconveniencestore.takeaway.dev" {
        // Dev builds are ad-hoc signed; their items carry a version prefix.
        format!("v2:{account}")
    } else {
        account
    }
}

/// The message the desktop app shows for a credential-store failure.
pub fn error_message(error: keyring::Error) -> String {
    #[cfg(target_os = "macos")]
    if keychain_error_code(&error) == Some(ERR_SEC_AUTH_FAILED) {
        return format!(
            "{MACOS_KEYCHAIN_ACCESS_ERROR_PREFIX} Use “Repair Keychain Access” below, then try again."
        );
    }

    #[cfg(target_os = "linux")]
    match error {
        keyring::Error::NoStorageAccess(_) => {
            return LINUX_SECRET_SERVICE_ACCESS_ERROR.to_string();
        }
        keyring::Error::PlatformFailure(_) => {
            return LINUX_SECRET_SERVICE_UNAVAILABLE_ERROR.to_string();
        }
        _ => {}
    }

    error.to_string()
}

#[cfg(target_os = "macos")]
fn keychain_error_code(error: &keyring::Error) -> Option<i32> {
    let source = match error {
        keyring::Error::PlatformFailure(source) | keyring::Error::NoStorageAccess(source) => source,
        _ => return None,
    };

    source
        .downcast_ref::<security_framework::base::Error>()
        .map(|error| error.code())
}

fn chunked_error(error: ChunkedError) -> String {
    match error {
        ChunkedError::Keyring(error) => error_message(error),
        ChunkedError::Slot(error) => error,
        ChunkedError::Incomplete => {
            "secure-store secret is incomplete; save it again to repair it".to_string()
        }
    }
}

pub type KeyringEntry = fn(&str, &str) -> keyring::Result<keyring::Entry>;

/// A desktop channel's secrets: service and account names, chunking for values
/// over the platform's size limit. Calls block on the
/// platform credential store, which may wait for a user prompt.
pub struct SecureStore<F> {
    identifier: String,
    entry: F,
}

impl SecureStore<KeyringEntry> {
    pub fn keyring(identifier: &str) -> Self {
        Self::new(identifier, keyring::Entry::new)
    }
}

impl<F, S> SecureStore<F>
where
    F: Fn(&str, &str) -> keyring::Result<S>,
    S: SecretSlot,
{
    /// `entry` opens the credential at `(service, account)`.
    pub fn new(identifier: &str, entry: F) -> Self {
        Self {
            identifier: identifier.to_string(),
            entry,
        }
    }

    pub fn read(&self, scope: &str, key: &str) -> Result<Option<String>, String> {
        let location = self.location(scope, key)?;
        match location.read() {
            Ok(secret) => Ok(Some(secret)),
            Err(ChunkedError::Keyring(keyring::Error::NoEntry)) => Ok(None),
            Err(error) => Err(chunked_error(error)),
        }
    }

    pub fn write(&self, scope: &str, key: &str, value: &str) -> Result<(), String> {
        self.location(scope, key)?.write(value)
    }

    pub fn delete(&self, scope: &str, key: &str) -> Result<(), String> {
        self.location(scope, key)?.delete()
    }

    fn location(&self, scope: &str, key: &str) -> Result<Location<'_, F>, String> {
        if scope.trim().is_empty() || key.trim().is_empty() {
            return Err("secure-store scope and key must not be empty".to_string());
        }

        Ok(Location {
            service: service(&self.identifier),
            account: account(&self.identifier, scope, key),
            entry: &self.entry,
        })
    }
}

impl SecureStore<KeyringEntry> {
    /// Whether `scope`'s `key` has a saved value, without reading it, so nobody is asked for
    /// anything. `Err` means it isn't known.
    pub fn holds(&self, scope: &str, key: &str) -> Result<bool, String> {
        let location = self.location(scope, key)?;
        // The item's attributes only: macOS asks the person only before handing out data.
        #[cfg(target_os = "macos")]
        {
            use security_framework::item::{ItemClass, ItemSearchOptions};
            const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
            let found = ItemSearchOptions::new()
                .class(ItemClass::generic_password())
                .service(&location.service)
                .account(&location.account)
                .load_attributes(true)
                .skip_authenticated_items(true)
                .search();
            match found {
                Ok(items) => Ok(!items.is_empty()),
                Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(false),
                Err(error) => Err(error.to_string()),
            }
        }
        // Windows Credential Manager never prompts, so the usual read will do.
        #[cfg(target_os = "windows")]
        match location.read() {
            Ok(_) => Ok(true),
            Err(ChunkedError::Keyring(keyring::Error::NoEntry)) => Ok(false),
            Err(error) => Err(chunked_error(error)),
        }
        // A locked Secret Service collection asks for its password on any read.
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = location;
            Err("not asked, since it may prompt".to_string())
        }
    }
}

struct Location<'a, F> {
    service: String,
    account: String,
    entry: &'a F,
}

impl<F, S> Location<'_, F>
where
    F: Fn(&str, &str) -> keyring::Result<S>,
    S: SecretSlot,
{
    fn slot(&self) -> impl Fn(&str) -> Result<S, String> + '_ {
        |account| (self.entry)(&self.service, account).map_err(error_message)
    }

    fn read(&self) -> Result<String, ChunkedError> {
        chunked::read(self.slot(), &self.account)
    }

    fn write(&self, value: &str) -> Result<(), String> {
        chunked::write(self.slot(), &self.account, value).map_err(chunked_error)
    }

    fn delete(&self) -> Result<(), String> {
        chunked::delete(self.slot(), &self.account).map_err(chunked_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    #[test]
    fn maps_bundle_identifiers_to_secure_store_services() {
        for (identifier, expected) in [
            (
                "ai.theconveniencestore.takeaway.dev",
                "ai.theconveniencestore.takeaway.dev.secure-store",
            ),
            (
                "ai.theconveniencestore.takeaway.staging",
                "ai.theconveniencestore.takeaway.staging.secure-store",
            ),
            (
                "ai.theconveniencestore.takeaway.stable",
                "ai.theconveniencestore.takeaway.stable.secure-store",
            ),
            ("com.example.app", "com.example.app.secure-store"),
        ] {
            assert_eq!(
                service(identifier),
                expected,
                "unexpected service for {identifier}"
            );
        }
    }

    #[test]
    fn versions_dev_accounts_across_signing_changes() {
        assert_eq!(
            account(
                "ai.theconveniencestore.takeaway.dev",
                "provider",
                "deepgram"
            ),
            "v2:provider:deepgram"
        );
        assert_eq!(
            account(
                "ai.theconveniencestore.takeaway.stable",
                "provider",
                "deepgram"
            ),
            "provider:deepgram"
        );
    }

    /// Every identifier in use: the service and an account.
    #[test]
    fn identifier_keychain_golden() {
        for (identifier, expected_service, expected_account) in [
            (
                "ai.theconveniencestore.takeaway.dev",
                "ai.theconveniencestore.takeaway.dev.secure-store",
                "v2:ai-provider-api-keys:llm:openai",
            ),
            (
                "ai.theconveniencestore.takeaway.staging",
                "ai.theconveniencestore.takeaway.staging.secure-store",
                "ai-provider-api-keys:llm:openai",
            ),
            (
                "ai.theconveniencestore.takeaway.nightly",
                "ai.theconveniencestore.takeaway.nightly.secure-store",
                "ai-provider-api-keys:llm:openai",
            ),
            (
                "ai.theconveniencestore.takeaway.stable",
                "ai.theconveniencestore.takeaway.stable.secure-store",
                "ai-provider-api-keys:llm:openai",
            ),
        ] {
            assert_eq!(service(identifier), expected_service, "{identifier}");
            assert_eq!(
                account(identifier, "ai-provider-api-keys", "llm:openai"),
                expected_account,
                "{identifier}"
            );
        }
    }

    const WINDOWS_MAX_UTF16_UNITS: usize = 1280;

    #[derive(Default)]
    struct Keychain {
        items: RefCell<BTreeMap<(String, String), String>>,
    }

    struct Item {
        keychain: Rc<Keychain>,
        key: (String, String),
    }

    impl SecretSlot for Item {
        fn get(&self) -> keyring::Result<String> {
            let items = self.keychain.items.borrow();
            items.get(&self.key).cloned().ok_or(keyring::Error::NoEntry)
        }

        fn set(&self, value: &str) -> keyring::Result<()> {
            if value.encode_utf16().count() > WINDOWS_MAX_UTF16_UNITS {
                return Err(keyring::Error::TooLong("password".to_string(), 2560));
            }
            let mut items = self.keychain.items.borrow_mut();
            items.insert(self.key.clone(), value.to_string());
            Ok(())
        }

        fn delete(&self) -> keyring::Result<()> {
            let mut items = self.keychain.items.borrow_mut();
            items
                .remove(&self.key)
                .map(|_| ())
                .ok_or(keyring::Error::NoEntry)
        }
    }

    fn store(
        identifier: &str,
        keychain: &Rc<Keychain>,
    ) -> SecureStore<impl Fn(&str, &str) -> keyring::Result<Item>> {
        let keychain = keychain.clone();
        SecureStore::new(identifier, move |service: &str, account: &str| {
            Ok(Item {
                keychain: keychain.clone(),
                key: (service.to_string(), account.to_string()),
            })
        })
    }

    fn item(service: &str, account: &str) -> (String, String) {
        (service.to_string(), account.to_string())
    }

    #[test]
    fn secrets_are_written_read_and_deleted_at_the_channel_account() {
        let keychain = Rc::new(Keychain::default());
        let store = store("ai.theconveniencestore.takeaway.dev", &keychain);
        assert_eq!(store.read("provider", "deepgram").unwrap(), None);

        store.write("provider", "deepgram", "new").unwrap();
        assert_eq!(
            keychain.items.borrow().clone(),
            BTreeMap::from([(
                item(
                    "ai.theconveniencestore.takeaway.dev.secure-store",
                    "v2:provider:deepgram"
                ),
                "new".to_string()
            )])
        );
        assert_eq!(
            store.read("provider", "deepgram").unwrap(),
            Some("new".to_string())
        );

        store.delete("provider", "deepgram").unwrap();
        assert!(keychain.items.borrow().is_empty());
        assert!(store.read(" ", "deepgram").is_err());
    }

    /// The chunk layout used when a value exceeds the platform limit.
    #[test]
    fn chunk_layout_golden() {
        let keychain = Rc::new(Keychain::default());
        let store = store("ai.theconveniencestore.takeaway.stable", &keychain);
        let secret = "x".repeat(3000);
        store
            .write("ai-provider-api-keys", "llm:openai", &secret)
            .unwrap();

        let items = keychain.items.borrow().clone();
        let service = "ai.theconveniencestore.takeaway.stable.secure-store";
        let primary = &items[&item(service, "ai-provider-api-keys:llm:openai")];
        let manifest = primary
            .strip_prefix("takeaway-secure-store-chunks:v1:")
            .unwrap();
        let (generation, count) = manifest.split_once(':').unwrap();
        assert_eq!(count, "3");
        for (index, length) in [1024, 1024, 952].into_iter().enumerate() {
            let chunk = format!("ai-provider-api-keys:llm:openai:chunk:{generation}:{index}");
            assert_eq!(items[&item(service, &chunk)].len(), length, "{chunk}");
        }
        assert_eq!(items.len(), 4);
        assert_eq!(
            store.read("ai-provider-api-keys", "llm:openai").unwrap(),
            Some(secret)
        );
    }
}
