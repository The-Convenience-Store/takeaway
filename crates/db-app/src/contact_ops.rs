use sqlx::SqliteConnection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarChange {
    Set(String),
    Remove,
    Keep,
}

const VALID_HUMANS_METADATA_SQL: &str =
    "CASE WHEN json_valid(humans.metadata_json) THEN humans.metadata_json ELSE '{}' END";

// The json_valid / json_type guards keep one malformed metadata
// row from breaking the whole query.
pub fn human_additional_emails_json_each_sql(alias: &str) -> String {
    format!(
        "json_each(CASE WHEN json_valid({alias}.metadata_json) AND json_type({alias}.metadata_json, '$.additionalEmails') = 'array' THEN json_extract({alias}.metadata_json, '$.additionalEmails') ELSE '[]' END)"
    )
}

pub fn human_has_email_sql(alias: &str, email_sql: &str) -> String {
    format!(
        "(lower({alias}.email) = lower({email_sql}) OR EXISTS (SELECT 1 FROM {} AS additional_email WHERE lower(additional_email.value) = lower({email_sql})))",
        human_additional_emails_json_each_sql(alias)
    )
}

// Same as human_has_email_sql, but the primary only matches when it is
// non-empty: an empty primary must not block the additional-email branch.
pub fn human_has_email_nonempty_primary_sql(alias: &str, email_sql: &str) -> String {
    format!(
        "((NULLIF(lower({alias}.email), '') IS NOT NULL AND lower({alias}.email) = lower({email_sql})) OR EXISTS (SELECT 1 FROM {} AS additional_email WHERE lower(additional_email.value) = lower({email_sql})))",
        human_additional_emails_json_each_sql(alias)
    )
}

pub async fn create_human(
    conn: &mut SqliteConnection,
    id: &str,
    owner_user_id: &str,
    name: &str,
    email: &str,
    now: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(concat!(
        "INSERT INTO humans (
            id, owner_user_id, organization_id, name, email,
            phone, job_title, linkedin_username, memo, pinned, pin_order,
            metadata_json, created_at, updated_at, deleted_at
          ) VALUES (
            ?, COALESCE(
              NULLIF(NULLIF(?, ''), '",
        "00000000-0000-0000-0000-000000000000",
        "'),
              '",
        "00000000-0000-0000-0000-000000000000",
        "'
            ), '', ?, ?, '', '', '', '', 0, NULL, '{}', ?, ?, NULL
          )"
    ))
    .bind(id)
    .bind(owner_user_id)
    .bind(name)
    .bind(email)
    .bind(now)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_personal_contact(
    conn: &mut SqliteConnection,
    human_id: &str,
    name: &str,
    email: &str,
    phone: &str,
    job_title: &str,
    linkedin_username: &str,
    memo: &str,
    organization_id: &str,
    avatar: &AvatarChange,
    now: &str,
) -> Result<u64, sqlx::Error> {
    let insert_metadata = match avatar {
        AvatarChange::Set(_) => "json_object('avatarDataUrl', ?)",
        AvatarChange::Remove | AvatarChange::Keep => "'{}'",
    };
    let update_metadata = match avatar {
        AvatarChange::Set(_) => {
            format!("json_set({VALID_HUMANS_METADATA_SQL}, '$.avatarDataUrl', ?)")
        }
        AvatarChange::Remove => {
            format!("json_remove({VALID_HUMANS_METADATA_SQL}, '$.avatarDataUrl')")
        }
        AvatarChange::Keep => VALID_HUMANS_METADATA_SQL.to_string(),
    };
    let sql = format!(
        "INSERT INTO humans (
          id, owner_user_id, name, email, phone, job_title,
          linkedin_username, memo, organization_id, metadata_json, created_at, updated_at, deleted_at
        ) VALUES (
          ?, ?,
          ?, ?, ?, ?, ?, ?, ?, {insert_metadata}, ?, ?, NULL
        )
        ON CONFLICT(id) DO UPDATE SET
          name = excluded.name, email = excluded.email, phone = excluded.phone,
          job_title = excluded.job_title, linkedin_username = excluded.linkedin_username,
          memo = excluded.memo, organization_id = excluded.organization_id,
          metadata_json = {update_metadata},
          updated_at = excluded.updated_at, deleted_at = NULL"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    query = query
        .bind(human_id)
        .bind(human_id)
        .bind(name)
        .bind(email)
        .bind(phone)
        .bind(job_title)
        .bind(linkedin_username)
        .bind(memo)
        .bind(organization_id);
    if let AvatarChange::Set(value) = avatar {
        query = query.bind(value);
    }
    query = query.bind(now).bind(now);
    if let AvatarChange::Set(value) = avatar {
        query = query.bind(value);
    }
    let result = query.execute(&mut *conn).await?;
    Ok(result.rows_affected())
}

pub async fn update_contact_fields(
    conn: &mut SqliteConnection,
    table: &'static str,
    assignments: &[(&'static str, String)],
    now: &str,
    contact_id: &str,
) -> Result<u64, sqlx::Error> {
    let mut sql = String::from("UPDATE ");
    sql.push_str(table);
    sql.push_str(" SET ");
    for (index, (assignment, _)) in assignments.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push_str(assignment);
    }
    sql.push_str(", updated_at = ? WHERE id = ? AND deleted_at IS NULL");
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for (_, value) in assignments {
        query = query.bind(value.as_str());
    }
    let result = query.bind(now).bind(contact_id).execute(&mut *conn).await?;
    Ok(result.rows_affected())
}

pub async fn upsert_revived_human(
    conn: &mut SqliteConnection,
    id: &str,
    owner_user_id: &str,
    name: &str,
    email: &str,
    now: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(concat!(
        "INSERT INTO humans (
            id, owner_user_id, organization_id, name, email,
            phone, job_title, linkedin_username, memo, pinned, pin_order,
            metadata_json, created_at, updated_at, deleted_at
          ) VALUES (
            ?, COALESCE(
              NULLIF(NULLIF(?, ''), '",
        "00000000-0000-0000-0000-000000000000",
        "'),
              '",
        "00000000-0000-0000-0000-000000000000",
        "'
            ), '', ?, ?, '', '', '', '', 0, NULL, '{}', ?, ?, NULL
          )
          ON CONFLICT(id) DO UPDATE SET
            deleted_at = NULL,
            updated_at = excluded.updated_at
          WHERE humans.deleted_at IS NOT NULL"
    ))
    .bind(id)
    .bind(owner_user_id)
    .bind(name)
    .bind(email)
    .bind(now)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

pub async fn insert_organization_by_name_if_missing(
    conn: &mut SqliteConnection,
    id: &str,
    owner_user_id: &str,
    name: &str,
    now: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO organizations (
            id, owner_user_id, name, memo, pinned, pin_order,
            metadata_json, created_at, updated_at, deleted_at
          )
          SELECT ?, ?, ?, '', 0, NULL, '{}', ?, ?, NULL
          WHERE NOT EXISTS (
            SELECT 1
            FROM organizations
            WHERE lower(name) = lower(?) AND deleted_at IS NULL
          )",
    )
    .bind(id)
    .bind(owner_user_id)
    .bind(name)
    .bind(now)
    .bind(now)
    .bind(name)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}
