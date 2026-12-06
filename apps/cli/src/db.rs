use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::{Args, Error, Result};

pub async fn open(args: &Args) -> Result<takeaway_db_core::Db> {
    let path = resolve_path(args)?;
    if !path.is_file() {
        return Err(Error::DatabaseNotFound(path));
    }

    takeaway_db_core::Db::connect_local_read_only(&path)
        .await
        .map_err(|error| Error::operation("open database", error.to_string()))
}

pub async fn open_write(args: &Args) -> Result<takeaway_db_core::Db> {
    let path = resolve_path(args)?;
    if !path.is_file() {
        return Err(Error::DatabaseNotFound(path));
    }

    takeaway_db_core::Db::connect_local_read_write(&path)
        .await
        .map_err(|error| Error::operation("open database for writes", error.to_string()))
}

pub(crate) fn resolve_path(args: &Args) -> Result<PathBuf> {
    if let Some(path) = &args.db_path {
        return Ok(path.clone());
    }
    if let Some(base) = &args.base {
        return Ok(base.join("app.db"));
    }

    let data_dir = dirs::data_dir().ok_or_else(|| {
        Error::operation("resolve database path", "data directory is unavailable")
    })?;
    Ok(resolve_default_path(&data_dir))
}

fn resolve_default_path(data_dir: &Path) -> PathBuf {
    let command_name = std::env::args_os()
        .next()
        .and_then(|path| Path::new(&path).file_name().map(|name| name.to_owned()));
    resolve_default_path_for_command(data_dir, command_name.as_deref())
}

fn resolve_default_path_for_command(data_dir: &Path, command_name: Option<&OsStr>) -> PathBuf {
    let command_name = command_name
        .and_then(OsStr::to_str)
        .and_then(|name| Path::new(name).file_stem())
        .and_then(OsStr::to_str);
    // `takeaway-nightly` falls through: the Nightly desktop app opens the same
    // database as stable.
    let channel_identifier = match command_name {
        Some("takeaway-dev") => Some("ai.theconveniencestore.takeaway.dev"),
        Some("takeaway-staging") => Some("ai.theconveniencestore.takeaway.staging"),
        _ => None,
    };
    if let Some(identifier) = channel_identifier {
        return data_dir.join(identifier).join("app.db");
    }

    let current = data_dir.join("takeaway").join("app.db");
    if current.is_file() {
        return current;
    }

    let identifier = data_dir
        .join("ai.theconveniencestore.takeaway.stable")
        .join("app.db");
    if identifier.is_file() {
        return identifier;
    }

    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_path_never_reads_another_apps_database() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("some-other-app");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("app.db"), "").unwrap();
        let command = Some(OsStr::new("takeaway"));
        let current = dir.path().join("takeaway/app.db");
        assert_eq!(
            resolve_default_path_for_command(dir.path(), command),
            current
        );

        let identifier = dir
            .path()
            .join("ai.theconveniencestore.takeaway.stable/app.db");
        std::fs::create_dir_all(identifier.parent().unwrap()).unwrap();
        std::fs::write(&identifier, "").unwrap();
        assert_eq!(
            resolve_default_path_for_command(dir.path(), command),
            identifier
        );
    }

    #[test]
    fn channel_commands_target_their_channel_database() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("takeaway/app.db");
        std::fs::create_dir_all(stable.parent().unwrap()).unwrap();
        std::fs::write(&stable, "").unwrap();

        assert_eq!(
            resolve_default_path_for_command(dir.path(), Some(OsStr::new("takeaway-dev"))),
            dir.path()
                .join("ai.theconveniencestore.takeaway.dev/app.db")
        );
        assert_eq!(
            resolve_default_path_for_command(dir.path(), Some(OsStr::new("takeaway-staging"))),
            dir.path()
                .join("ai.theconveniencestore.takeaway.staging/app.db")
        );
        assert_eq!(
            resolve_default_path_for_command(dir.path(), Some(OsStr::new("takeaway-dev.exe"))),
            dir.path()
                .join("ai.theconveniencestore.takeaway.dev/app.db")
        );
        assert_eq!(
            resolve_default_path_for_command(dir.path(), Some(OsStr::new("takeaway-staging.exe"))),
            dir.path()
                .join("ai.theconveniencestore.takeaway.staging/app.db")
        );
        for command in ["takeaway-nightly", "takeaway-nightly.exe"] {
            assert_eq!(
                resolve_default_path_for_command(dir.path(), Some(OsStr::new(command))),
                stable
            );
        }
    }
}
