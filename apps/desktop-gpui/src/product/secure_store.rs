//! The secure store behind sign-in tokens and provider keys. A sandbox profile keeps its own
//! keychain service. A channel run uses the channel's secure store, so an update finds the
//! secrets already saved.

use std::sync::Arc;

use desktop_runtime::{Result, ServiceError};
use futures::future::BoxFuture;
use takeaway_desktop_identity::SecretSlot;
use zeroize::Zeroizing;

fn failure(message: &str) -> ServiceError {
    ServiceError::Failed(message.to_owned().into())
}

pub trait SecureStore: Send + Sync {
    fn read(&self, key: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>>;
    fn write(&self, key: String, value: Zeroizing<String>) -> BoxFuture<'static, Result<()>>;
    fn remove(&self, key: String) -> BoxFuture<'static, Result<()>>;
}

pub struct KeyringStore {
    service: Arc<str>,
}

impl KeyringStore {
    pub fn new(service: impl Into<Arc<str>>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

impl SecureStore for KeyringStore {
    fn read(&self, key: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
        let service = self.service.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let entry = keyring::Entry::new(&service, &key).map_err(|_| storage_error())?;
                match entry.get_password() {
                    Ok(value) => Ok(Some(Zeroizing::new(value))),
                    Err(keyring::Error::NoEntry) => Ok(None),
                    Err(_) => Err(storage_error()),
                }
            })
            .await
            .map_err(|_| storage_error())?
        })
    }

    fn write(&self, key: String, value: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
        let service = self.service.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                keyring::Entry::new(&service, &key)
                    .map_err(|_| storage_error())?
                    .set_password(&value)
                    .map_err(|_| storage_error())
            })
            .await
            .map_err(|_| storage_error())?
        })
    }

    fn remove(&self, key: String) -> BoxFuture<'static, Result<()>> {
        let service = self.service.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let entry = keyring::Entry::new(&service, &key).map_err(|_| storage_error())?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(_) => Err(storage_error()),
                }
            })
            .await
            .map_err(|_| storage_error())?
        })
    }
}

fn storage_error() -> ServiceError {
    failure("Secure credential storage is locked or unavailable. Unlock it and retry")
}

/// The channel's secure store behind this app's flat secret names: a name's first segment is
/// the scope, so chunking and the dev prefix follow it.
pub struct ChannelStore<F> {
    store: Arc<takeaway_desktop_identity::SecureStore<F>>,
}

impl ChannelStore<takeaway_desktop_identity::secure_store::KeyringEntry> {
    pub fn keyring(identifier: &str) -> Self {
        Self::new(takeaway_desktop_identity::SecureStore::keyring(identifier))
    }
}

impl<F, S> ChannelStore<F>
where
    F: Fn(&str, &str) -> keyring::Result<S> + Send + Sync + 'static,
    S: SecretSlot,
{
    pub fn new(store: takeaway_desktop_identity::SecureStore<F>) -> Self {
        Self {
            store: Arc::new(store),
        }
    }

    fn run<T: Send + 'static>(
        &self,
        key: String,
        operation: impl FnOnce(
            &takeaway_desktop_identity::SecureStore<F>,
            &str,
            &str,
        ) -> std::result::Result<T, String>
        + Send
        + 'static,
    ) -> BoxFuture<'static, Result<T>> {
        let store = self.store.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (scope, key) = key
                    .split_once(':')
                    .ok_or_else(|| failure("Invalid secure-store name"))?;
                operation(&store, scope, key).map_err(|error| failure(&error))
            })
            .await
            .map_err(|_| failure("Secure credential storage is unavailable"))?
        })
    }
}

impl<F, S> SecureStore for ChannelStore<F>
where
    F: Fn(&str, &str) -> keyring::Result<S> + Send + Sync + 'static,
    S: SecretSlot,
{
    fn read(&self, key: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
        self.run(key, |store, scope, key| {
            Ok(store.read(scope, key)?.map(Zeroizing::new))
        })
    }

    fn write(&self, key: String, value: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
        self.run(key, move |store, scope, key| {
            store.write(scope, key, &value)
        })
    }

    fn remove(&self, key: String) -> BoxFuture<'static, Result<()>> {
        self.run(key, |store, scope, key| store.delete(scope, key))
    }
}

/// An in-memory keychain behind `SecretSlot`, rejecting values over Windows' limit like
/// the Windows keychain does.
#[cfg(test)]
pub(crate) mod mock {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    use takeaway_desktop_identity::SecretSlot;

    const WINDOWS_MAX_UTF16_UNITS: usize = 1280;

    #[derive(Clone, Default)]
    pub struct Keychain(pub Arc<Mutex<BTreeMap<(String, String), String>>>);

    pub struct Item {
        keychain: Keychain,
        key: (String, String),
    }

    impl Keychain {
        pub fn entry(
            &self,
        ) -> impl Fn(&str, &str) -> keyring::Result<Item> + Send + Sync + 'static {
            let keychain = self.clone();
            move |service, account| {
                Ok(Item {
                    keychain: keychain.clone(),
                    key: (service.to_owned(), account.to_owned()),
                })
            }
        }

        pub fn insert(&self, service: &str, account: &str, value: &str) {
            self.0
                .lock()
                .unwrap()
                .insert((service.to_owned(), account.to_owned()), value.to_owned());
        }

        pub fn accounts(&self) -> Vec<(String, String)> {
            self.0.lock().unwrap().keys().cloned().collect()
        }
    }

    impl SecretSlot for Item {
        fn get(&self) -> keyring::Result<String> {
            let items = self.keychain.0.lock().unwrap();
            items.get(&self.key).cloned().ok_or(keyring::Error::NoEntry)
        }

        fn set(&self, value: &str) -> keyring::Result<()> {
            if value.encode_utf16().count() > WINDOWS_MAX_UTF16_UNITS {
                return Err(keyring::Error::TooLong("password".into(), 2560));
            }
            let mut items = self.keychain.0.lock().unwrap();
            items.insert(self.key.clone(), value.to_owned());
            Ok(())
        }

        fn delete(&self) -> keyring::Result<()> {
            let mut items = self.keychain.0.lock().unwrap();
            items
                .remove(&self.key)
                .map(|_| ())
                .ok_or(keyring::Error::NoEntry)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The flat name maps to the channel's service, account and chunk layout per channel.
    #[tokio::test]
    async fn channel_store_reads_and_writes_channel_keychain_items() {
        let keychain = mock::Keychain::default();
        let name = "platform:session".to_owned();
        keychain.insert(
            "ai.theconveniencestore.takeaway.stable.secure-store",
            "platform:session",
            "stable-code",
        );
        let stable = ChannelStore::new(takeaway_desktop_identity::SecureStore::new(
            "ai.theconveniencestore.takeaway.stable",
            keychain.entry(),
        ));
        assert_eq!(
            stable
                .read(name.clone())
                .await
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("stable-code")
        );

        let dev = ChannelStore::new(takeaway_desktop_identity::SecureStore::new(
            "ai.theconveniencestore.takeaway.dev",
            keychain.entry(),
        ));
        dev.write(name.clone(), Zeroizing::new("x".repeat(3000)))
            .await
            .unwrap();
        assert_eq!(
            dev.read(name.clone())
                .await
                .unwrap()
                .map(|value| value.len()),
            Some(3000)
        );
        let dev_items = keychain
            .accounts()
            .into_iter()
            .filter(|(service, _)| service == "ai.theconveniencestore.takeaway.dev.secure-store")
            .count();
        assert_eq!(dev_items, 4, "a manifest and three chunks");
        dev.remove(name.clone()).await.unwrap();
        assert_eq!(dev.read(name).await.unwrap(), None);
        assert_eq!(
            keychain.accounts(),
            [(
                "ai.theconveniencestore.takeaway.stable.secure-store".to_owned(),
                "platform:session".to_owned()
            )]
        );
    }

    /// Long provider credentials are chunked under the
    /// channel's account.
    #[tokio::test]
    async fn provider_keys_use_chunked_accounts() {
        use crate::meeting::config::{ProviderKind, store_secrets, store_writer};
        let keychain = mock::Keychain::default();
        let store = || {
            takeaway_desktop_identity::SecureStore::new(
                "ai.theconveniencestore.takeaway.stable",
                keychain.entry(),
            )
        };
        let credential = "c".repeat(3000);
        store_writer(store())(ProviderKind::Llm, "openai".into(), credential.clone())
            .await
            .unwrap();
        assert_eq!(
            store_secrets(store())(ProviderKind::Llm, "openai".into())
                .await
                .unwrap(),
            Some(credential)
        );
        let accounts = keychain.accounts();
        assert_eq!(accounts.len(), 4, "a manifest and three chunks");
        assert!(accounts.iter().all(|(service, account)| {
            service == "ai.theconveniencestore.takeaway.stable.secure-store"
                && account.starts_with("ai-provider-api-keys:llm:openai")
        }));
    }
}
