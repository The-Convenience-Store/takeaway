use std::path::{Path, PathBuf};

const STAGING_BUNDLE_ID: &str = "ai.theconveniencestore.takeaway.staging";
const NIGHTLY_BUNDLE_ID: &str = "ai.theconveniencestore.takeaway.nightly";
pub(crate) const RELEASE_APP_FOLDER: &str = "takeaway";

/// The app's folder in the desktop data directory the caller resolved.
pub fn compute_default_base_in(data_dir: &Path, bundle_id: &str, is_debug: bool) -> PathBuf {
    data_dir.join(resolve_app_folder(bundle_id, is_debug))
}

// This base holds settings and the vault. Nightly keeps its own; the desktop app
// maps only the database itself onto stable's folder.
fn resolve_app_folder(bundle_id: &str, is_debug: bool) -> &str {
    if is_debug || matches!(bundle_id, STAGING_BUNDLE_ID | NIGHTLY_BUNDLE_ID) {
        bundle_id
    } else {
        RELEASE_APP_FOLDER
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_builds_never_open_another_apps_folder() {
        let stable = "ai.theconveniencestore.takeaway.stable";
        assert_eq!(resolve_app_folder(stable, false), "takeaway");
        assert_eq!(resolve_app_folder(stable, true), stable);
        let nightly = "ai.theconveniencestore.takeaway.nightly";
        assert_eq!(resolve_app_folder(nightly, false), nightly);
    }
}
