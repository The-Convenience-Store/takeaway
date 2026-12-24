use std::path::{Path, PathBuf};

use crate::path::{is_safe_session_id, is_uuid};
use crate::{Error, Result};

pub fn find_session_dir(sessions_base: &Path, session_id: &str) -> Result<PathBuf> {
    // Only ids the app makes: any other name could match the person's own folder, which the
    // sweep would delete whole.
    if !(is_safe_session_id(session_id)
        && (is_uuid(session_id) || session_id.starts_with("meeting-import:")))
    {
        return Err(Error::Path("session_id_invalid".into()));
    }

    if let Some(found) = find_session_dir_recursive(sessions_base, session_id)? {
        return Ok(found);
    }
    Ok(sessions_base.join(session_id))
}

fn find_session_dir_recursive(dir: &Path, session_id: &str) -> std::io::Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_dir() {
            continue;
        }

        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };

        if name == session_id {
            return Ok(Some(path));
        }

        if !is_uuid(name)
            && let Some(found) = find_session_dir_recursive(&path, session_id)?
        {
            return Ok(Some(found));
        }
    }

    Ok(None)
}

pub fn delete_session_dir(session_dir: &Path) -> std::io::Result<()> {
    if session_dir.exists() {
        std::fs::remove_dir_all(session_dir)?;
    }
    Ok(())
}

pub fn list_uuid_files(dir: &Path, ext: &str) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            if path.extension().and_then(|e| e.to_str()) != Some(ext) {
                return None;
            }
            let stem = path.file_stem()?.to_str()?;
            if !is_uuid(stem) {
                return None;
            }
            Some((stem.to_string(), path))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{TestEnv, UUID_1, UUID_2};
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use predicates::prelude::*;

    #[test]
    fn find_session_at_root() {
        let env = TestEnv::builder()
            .folder("sessions")
            .session(UUID_1)
            .done_folder()
            .done()
            .build();

        let result = find_session_dir(&env.path().join("sessions"), UUID_1).unwrap();
        assert_eq!(result, env.folder_session_path("sessions", UUID_1));
    }

    #[test]
    fn find_session_in_nested_folder() {
        let env = TestEnv::builder()
            .folder("sessions")
            .done()
            .folder("sessions/work")
            .done()
            .folder("sessions/work/project")
            .session(UUID_1)
            .done_folder()
            .done()
            .build();

        let result = find_session_dir(&env.path().join("sessions"), UUID_1).unwrap();
        assert_eq!(
            result,
            env.path().join("sessions/work/project").join(UUID_1)
        );
    }

    #[test]
    fn find_session_fallback_when_not_found() {
        let temp = TempDir::new().unwrap();
        let sessions = temp.child("sessions");
        sessions.create_dir_all().unwrap();

        let result = find_session_dir(sessions.path(), UUID_1).unwrap();
        assert_eq!(result, sessions.path().join(UUID_1));
    }

    /// Imported meetings keep non-UUID ids; refusing them left deleted imports unpurged.
    #[test]
    fn find_session_refuses_a_name_the_app_never_makes() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("Clients")).unwrap();
        assert!(find_session_dir(temp.path(), "Clients").is_err());
    }

    #[test]
    fn find_session_accepts_an_imported_meetings_id() {
        let temp = TempDir::new().unwrap();
        let sessions = temp.child("sessions");
        sessions.create_dir_all().unwrap();
        let id = "meeting-import:0123abcd";

        let result = find_session_dir(sessions.path(), id).unwrap();

        assert_eq!(result, sessions.path().join(id));
    }

    #[test]
    fn find_session_rejects_non_uuid_session_id() {
        let temp = TempDir::new().unwrap();
        let sessions = temp.child("sessions");
        sessions.create_dir_all().unwrap();

        let result = find_session_dir(sessions.path(), "../outside");

        assert!(matches!(result, Err(Error::Path(message)) if message == "session_id_invalid"));
    }

    #[test]
    fn delete_session_dir_removes_directory() {
        let env = TestEnv::builder().session(UUID_1).done().build();

        delete_session_dir(&env.session_path(UUID_1)).unwrap();
        env.child(UUID_1).assert(predicate::path::missing());
    }

    #[test]
    fn delete_session_dir_noop_if_missing() {
        let temp = TempDir::new().unwrap();
        let missing = temp.path().join(UUID_1);

        let result = delete_session_dir(&missing);
        assert!(result.is_ok());
    }

    #[test]
    fn list_uuid_files_nonexistent_dir_returns_empty() {
        let temp = TempDir::new().unwrap();
        let nonexistent = temp.path().join("does_not_exist");

        let result = list_uuid_files(&nonexistent, "md");

        assert!(result.is_empty());
    }

    #[test]
    fn list_uuid_files_returns_only_uuid_files_with_extension() {
        let env = TestEnv::builder()
            .file(&format!("{UUID_1}.md"), "content1")
            .file(&format!("{UUID_2}.md"), "content2")
            .file("not-a-uuid.md", "skip")
            .file(&format!("{UUID_1}.txt"), "skip")
            .folder(UUID_1)
            .done()
            .build();

        let result = list_uuid_files(env.path(), "md");

        assert_eq!(result.len(), 2);
        let ids: Vec<_> = result.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&UUID_1));
        assert!(ids.contains(&UUID_2));
    }
}
