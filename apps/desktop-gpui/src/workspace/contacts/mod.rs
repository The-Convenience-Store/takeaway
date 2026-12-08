//! The people data layer: contact writes, name and company inference, and avatars. Speaker
//! naming, meeting info and the AI tools use it.

pub(crate) mod avatar;
pub(crate) mod identity;
pub(crate) mod ops;

pub use avatar::facehash;
