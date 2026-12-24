//! Which account recorded pending audio: only that one may send it to Takeaway.

use super::*;
use crate::meeting::capture::LOCAL_ACCOUNT;

/// Only Takeaway's own servers keep an account's id for good. A self-run one may give a new id
/// after a reset, and audio waiting for the old one would never go.
pub(in crate::meeting) fn keeps_account_ids(api_url: &str) -> bool {
    reqwest::Url::parse(api_url).is_ok_and(|url| {
        url.host_str()
            .is_some_and(|host| host.ends_with(".theconveniencestore.ai"))
    })
}

/// The account that recorded `path`, a chunk or the whole file of `session`'s pending audio.
pub(in crate::meeting) async fn recorded_by(
    runtime: &RuntimeHandle,
    session: &SessionId,
    path: &Path,
) -> Result<Option<String>> {
    let key = format!("capture_lifecycle_pending:{}", session.0);
    let rows = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "SELECT id, value_json FROM app_settings WHERE id = ?".into(),
                    vec![json!(key)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    let Some(Ok(marker)) = rows.first().map(parse_marker_row) else {
        return Ok(None);
    };
    let stamp = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(parse_chunk_name)
        .map(|(stamp, _)| stamp as i64);
    let target = marker
        .inherited
        .into_iter()
        .find(|target| Some(target.started) == stamp)
        .unwrap_or(marker.primary);
    let account = target.account_id;
    Ok((!account.is_empty() && account != LOCAL_ACCOUNT).then_some(account))
}

/// Writes the recording account into a marker just prepared.
pub(in crate::meeting) async fn stamp_account(
    runtime: &RuntimeHandle,
    session: &SessionId,
    account: &str,
) -> Result<()> {
    if account.is_empty() {
        return Ok(());
    }
    let key = format!("capture_lifecycle_pending:{}", session.0);
    let account = account.to_owned();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE app_settings SET value_json = json_set(value_json, '$.accountId', ?) WHERE id = ?".into(),
                    vec![json!(account), json!(key)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(())
}
