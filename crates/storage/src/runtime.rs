use std::path::{Path, PathBuf};

pub trait StorageRuntime: Send + Sync + 'static {
    fn global_base(&self) -> Result<PathBuf, crate::Error>;
    fn vault_base(&self) -> Result<PathBuf, crate::Error>;
}

/// A phone app's private folders. The app passes them in: only the system knows them, and a
/// path may change between installs, so it must never be stored.
pub struct AppContainer {
    application_support: PathBuf,
    documents: PathBuf,
}

impl AppContainer {
    pub fn new(application_support: &Path, documents: &Path) -> Result<Self, crate::Error> {
        if !application_support.is_absolute() || !documents.is_absolute() {
            return Err(crate::Error::PathNotAbsolute);
        }
        Ok(Self {
            application_support: application_support.to_path_buf(),
            documents: documents.to_path_buf(),
        })
    }
}

impl StorageRuntime for AppContainer {
    fn global_base(&self) -> Result<PathBuf, crate::Error> {
        Ok(self
            .application_support
            .join(crate::global::RELEASE_APP_FOLDER))
    }

    fn vault_base(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.documents.clone())
    }
}

// Phones have Unix paths; Windows calls these relative.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn app_container_keeps_app_data_and_user_files_apart() {
        let container = AppContainer::new(
            Path::new("/c/Library/Application Support"),
            Path::new("/c/Documents"),
        )
        .unwrap();
        assert_eq!(
            container.global_base().unwrap(),
            Path::new("/c/Library/Application Support/takeaway")
        );
        assert_eq!(container.vault_base().unwrap(), Path::new("/c/Documents"));
        assert!(AppContainer::new(Path::new("Library"), Path::new("/c/Documents")).is_err());
    }
}
