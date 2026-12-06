//! Where the desktop app keeps its identity: data locations and keychain names. Every build
//! derives them through this crate, so an update finds the same data.

pub mod channel;
mod chunked;
pub mod paths;
pub mod secure_store;

pub use channel::Channel;
pub use paths::{Locations, app_cache_dir, app_cache_dir_in, app_data_dir, app_data_dir_in};
pub use secure_store::{SecretSlot, SecureStore};
