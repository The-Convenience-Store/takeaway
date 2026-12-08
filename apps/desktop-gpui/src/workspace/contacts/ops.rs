//! Contact writes over `db-app`.

use desktop_runtime::{Result, ServiceError};
use sqlx::{SqliteConnection, SqlitePool};

#[derive(Clone, Debug)]
pub enum Write {
    /// Applies a contact enhancement: (re)creates the person when asked,
    /// fills the given fields and links the company when the person has none.
    Enhance {
        id: String,
        owner: String,
        create: bool,
        name: Option<String>,
        email: Option<String>,
        company: Option<String>,
    },
}

fn failure(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::Failed(error.to_string().into())
}

pub async fn apply(pool: &SqlitePool, write: Write) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await.map_err(failure)?;
    match run(&mut transaction, write, &now).await {
        Ok(()) => transaction.commit().await.map_err(failure),
        Err(error) => {
            let _ = transaction.rollback().await;
            Err(error)
        }
    }
}

async fn run(conn: &mut SqliteConnection, write: Write, now: &str) -> Result<()> {
    use takeaway_db_app as db;
    match write {
        Write::Enhance {
            id,
            owner,
            create,
            name,
            email,
            company,
        } => {
            if create {
                db::upsert_revived_human(
                    conn,
                    &id,
                    &owner,
                    name.as_deref().unwrap_or_default(),
                    email.as_deref().unwrap_or_default(),
                    now,
                )
                .await
                .map_err(failure)?;
            }
            let company = company.unwrap_or_default();
            if !company.is_empty() {
                db::insert_organization_by_name_if_missing(
                    conn,
                    &uuid::Uuid::new_v4().to_string(),
                    &owner,
                    &company,
                    now,
                )
                .await
                .map_err(failure)?;
            }
            let mut assignments: Vec<(&'static str, String)> = Vec::new();
            assignments.extend(name.map(|name| ("name = ?", name)));
            assignments.extend(email.map(|email| ("email = ?", email)));
            if !company.is_empty() {
                assignments.push((
                    "organization_id = CASE WHEN organization_id = '' THEN COALESCE((SELECT id FROM organizations WHERE lower(name) = lower(?) AND deleted_at IS NULL ORDER BY created_at, id LIMIT 1), organization_id) ELSE organization_id END",
                    company,
                ));
            }
            if !assignments.is_empty() {
                db::update_contact_fields(conn, "humans", &assignments, now, &id)
                    .await
                    .map_err(failure)?;
            }
        }
    }
    Ok(())
}

/// Test fixture: marks or clears the "This is me" contact, which older builds set from Contacts.
#[cfg(test)]
pub fn set_self_human(
    runtime: &desktop_runtime::RuntimeHandle,
    id: Option<String>,
) -> Result<desktop_runtime::Reply<()>> {
    runtime.submit(move |services| async move {
        let mut conn = services.db.pool().acquire().await.map_err(failure)?;
        match id {
            Some(id) => {
                let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                crate::meeting::speaker::set_self_human_id(&mut conn, &id, &now).await
            }
            None => crate::meeting::speaker::clear_self_human_id(&mut conn).await,
        }
    })
}
