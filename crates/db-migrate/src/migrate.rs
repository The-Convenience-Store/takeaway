use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use sqlx::migrate::{
    AppliedMigration, Migrate, MigrateError as SqlxMigrateError, Migration, MigrationType,
};
use sqlx::pool::PoolConnection;
use sqlx::{Connection, Executor, SqlSafeStr, Sqlite, SqliteConnection};
use takeaway_db_core::Db;

use crate::error::MigrateError;
use crate::schema::DbSchema;

const MIGRATIONS_TABLE: &str = "_sqlx_migrations";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TransactionMode {
    Transactional,
    NoTransaction,
}

struct ResolvedMigration {
    migration: Migration,
    breaking: bool,
    transaction_mode: TransactionMode,
}

struct ResolvedManifest {
    migrations: Vec<ResolvedMigration>,
    known_versions: HashSet<i64>,
    max_known_version: i64,
}

struct MigrationLock<'conn> {
    tx: sqlx::Transaction<'conn, Sqlite>,
}

impl<'conn> MigrationLock<'conn> {
    async fn acquire(conn: &'conn mut PoolConnection<Sqlite>) -> Result<Self, MigrateError> {
        let tx = conn.begin_with("BEGIN IMMEDIATE").await?;
        Ok(Self { tx })
    }

    fn conn(&mut self) -> &mut SqliteConnection {
        &mut self.tx
    }

    async fn commit(self) -> Result<(), sqlx::Error> {
        self.tx.commit().await
    }

    async fn rollback(self) -> Result<(), sqlx::Error> {
        self.tx.rollback().await
    }
}

struct ProgressTracker<F> {
    on_progress: F,
    total: Option<usize>,
    completed: usize,
}

impl<F: FnMut(crate::MigrationProgress)> ProgressTracker<F> {
    fn new(on_progress: F) -> Self {
        Self {
            on_progress,
            total: None,
            completed: 0,
        }
    }

    fn init_total(&mut self, pending_count: usize) {
        if self.total.is_none() && pending_count > 0 {
            self.total = Some(pending_count);
        }
    }

    fn before_step(&mut self) {
        if self.completed == 0
            && let Some(total) = self.total
        {
            (self.on_progress)(crate::MigrationProgress {
                completed: 0,
                total,
            });
        }
    }

    fn after_step(&mut self) {
        self.completed += 1;
        if let Some(total) = self.total {
            (self.on_progress)(crate::MigrationProgress {
                completed: self.completed,
                total,
            });
        }
    }
}

enum StepOutcome {
    Done,
    Continue,
}

enum LockedStepAction<'m> {
    CommittedTransactional {
        remaining: VecDeque<&'m ResolvedMigration>,
        data_version: i64,
    },
    ClaimedNoTransaction {
        step: &'m ResolvedMigration,
        has_more: bool,
    },
}

struct ValidatedPlan<'m> {
    pending: VecDeque<&'m ResolvedMigration>,
    data_version: i64,
}

struct MigrationSession<'m, F> {
    conn: PoolConnection<Sqlite>,
    progress: ProgressTracker<F>,
    plan: Option<ValidatedPlan<'m>>,
}

impl<'m, F: FnMut(crate::MigrationProgress) + Send> MigrationSession<'m, F> {
    fn new(conn: PoolConnection<Sqlite>, on_progress: F) -> Self {
        Self {
            conn,
            progress: ProgressTracker::new(on_progress),
            plan: None,
        }
    }

    async fn run(mut self, manifest: &'m ResolvedManifest) -> Result<(), MigrateError> {
        loop {
            match self.run_next_step(manifest).await? {
                StepOutcome::Done => return Ok(()),
                StepOutcome::Continue => {}
            }
        }
    }

    async fn run_next_step(
        &mut self,
        manifest: &'m ResolvedManifest,
    ) -> Result<StepOutcome, MigrateError> {
        let mut lock = MigrationLock::acquire(&mut self.conn).await?;

        let current_data_version = match read_data_version(lock.conn()).await {
            Ok(version) => version,
            Err(err) => return Err(rollback_lock(lock, err.into()).await),
        };

        // Reuse the validated pending queue across consecutive transactional
        // commits while `PRAGMA data_version` confirms no other connection has
        // modified the database since our last commit. Any external write or
        // `-- no-transaction` lock yield triggers a full history re-validation.
        let (mut pending, data_version) = match self.plan.take() {
            Some(plan) if plan.data_version == current_data_version => {
                (plan.pending, plan.data_version)
            }
            _ => match validate_and_collect_pending(lock.conn(), manifest).await {
                Ok(pending) => (pending, current_data_version),
                Err(validation_error) => {
                    return Err(rollback_lock(lock, validation_error).await);
                }
            },
        };

        let Some(step) = pending.pop_front() else {
            return match lock.commit().await {
                Ok(()) => Ok(StepOutcome::Done),
                Err(commit_err) => {
                    Err(finalize_commit_failure(&mut self.conn, commit_err.into()).await)
                }
            };
        };

        let has_more = !pending.is_empty();
        self.progress.init_total(pending.len() + 1);
        self.progress.before_step();

        let action = match step.transaction_mode {
            TransactionMode::Transactional => {
                match execute_transactional_step_body(lock.conn(), step).await {
                    Ok(()) => match lock.commit().await {
                        Ok(()) => LockedStepAction::CommittedTransactional {
                            remaining: pending,
                            data_version,
                        },
                        Err(commit_err) => {
                            let migration_error = SqlxMigrateError::ExecuteMigration(
                                commit_err,
                                step.migration.version,
                            )
                            .into();
                            return Err(
                                finalize_commit_failure(&mut self.conn, migration_error).await
                            );
                        }
                    },
                    Err(migration_error) => {
                        return Err(rollback_lock(lock, migration_error.into()).await);
                    }
                }
            }
            TransactionMode::NoTransaction => {
                debug_assert!(!step.breaking);
                // Claim the version atomically inside BEGIN IMMEDIATE before yielding to
                // autocommit so a concurrent opener sees `Dirty(version)` and cannot run
                // the same autocommit SQL a second time.
                match claim_no_transaction_migration(lock.conn(), &step.migration).await {
                    Ok(()) => match lock.commit().await {
                        Ok(()) => LockedStepAction::ClaimedNoTransaction { step, has_more },
                        Err(commit_err) => {
                            return Err(
                                finalize_commit_failure(&mut self.conn, commit_err.into()).await
                            );
                        }
                    },
                    Err(claim_error) => {
                        return Err(rollback_lock(lock, claim_error.into()).await);
                    }
                }
            }
        };

        match action {
            LockedStepAction::CommittedTransactional {
                remaining,
                data_version,
            } => {
                let has_more = !remaining.is_empty();
                if has_more {
                    self.plan = Some(ValidatedPlan {
                        pending: remaining,
                        data_version,
                    });
                }
                self.progress.after_step();
                Ok(if has_more {
                    StepOutcome::Continue
                } else {
                    StepOutcome::Done
                })
            }
            LockedStepAction::ClaimedNoTransaction { step, has_more } => {
                apply_claimed_no_transaction_step(&mut self.conn, step).await?;
                self.progress.after_step();
                Ok(if has_more {
                    StepOutcome::Continue
                } else {
                    StepOutcome::Done
                })
            }
        }
    }
}

pub(crate) async fn run_migrations(
    db: &Db,
    schema: DbSchema,
    on_progress: impl FnMut(crate::MigrationProgress) + Send,
) -> Result<(), MigrateError> {
    let manifest = resolve_migrations(schema)?;
    let conn = db.pool().acquire().await?;
    let session = MigrationSession::new(conn, on_progress);
    session.run(&manifest).await
}

async fn read_data_version(conn: &mut SqliteConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(&mut *conn)
        .await
}

async fn validate_and_collect_pending<'m>(
    conn: &mut SqliteConnection,
    manifest: &'m ResolvedManifest,
) -> Result<VecDeque<&'m ResolvedMigration>, MigrateError> {
    <SqliteConnection as Migrate>::ensure_migrations_table(conn, MIGRATIONS_TABLE).await?;
    let min_supported_version = ensure_schema_compat_table(conn).await?;

    if let Some(version) =
        <SqliteConnection as Migrate>::dirty_version(conn, MIGRATIONS_TABLE).await?
    {
        return Err(SqlxMigrateError::Dirty(version).into());
    }

    let applied_migrations =
        <SqliteConnection as Migrate>::list_applied_migrations(conn, MIGRATIONS_TABLE).await?;
    let max_known_version = manifest.max_known_version;
    let max_applied_version = applied_migrations
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap_or(0);
    validate_applied_migrations(
        &applied_migrations,
        &manifest.known_versions,
        max_known_version,
    )?;

    // A database written by a newer build is fine to keep using as long as
    // none of its extra migrations were marked "-- breaking"; the compat
    // floor records the newest breaking migration ever applied.
    if min_supported_version > max_known_version {
        return Err(MigrateError::SchemaFromNewerApp {
            min_supported_version,
            max_known_version,
        });
    }

    let applied_by_version: HashMap<_, _> = applied_migrations
        .into_iter()
        .map(|migration| (migration.version, migration))
        .collect();

    if max_applied_version > max_known_version
        && let Some(step) = manifest.migrations.iter().find(|step| {
            !step.migration.migration_type.is_down_migration()
                && !applied_by_version.contains_key(&step.migration.version)
        })
    {
        return Err(MigrateError::DatabaseAhead {
            missing_version: step.migration.version,
            max_applied_version,
        });
    }

    let mut pending = VecDeque::new();
    for step in &manifest.migrations {
        if step.migration.migration_type.is_down_migration() {
            continue;
        }
        match applied_by_version.get(&step.migration.version) {
            Some(applied) => {
                if step.migration.checksum != applied.checksum {
                    return Err(SqlxMigrateError::VersionMismatch(step.migration.version).into());
                }
            }
            None => pending.push_back(step),
        }
    }

    Ok(pending)
}

async fn execute_transactional_step_body(
    conn: &mut SqliteConnection,
    step: &ResolvedMigration,
) -> Result<(), SqlxMigrateError> {
    let start = Instant::now();

    // Keep the compat-floor bump inside the migration's transaction so any
    // execution or deferred-FK commit failure restores the previous floor.
    if step.breaking {
        raise_min_supported_version(conn, step.migration.version)
            .await
            .map_err(SqlxMigrateError::from)?;
    }

    execute_migration_sql(conn, &step.migration).await?;
    record_applied_migration(conn, &step.migration, start.elapsed()).await?;
    Ok(())
}

async fn rollback_lock(lock: MigrationLock<'_>, migration_error: MigrateError) -> MigrateError {
    match lock.rollback().await {
        Ok(()) => migration_error,
        Err(release_error) => MigrateError::LockReleaseFailed {
            migration_error: Box::new(migration_error),
            release_error,
        },
    }
}

// `sqlx::Transaction::commit()` consumes `self`, so a failed `COMMIT` (for example a
// deferred foreign-key violation) queues an async `ROLLBACK` on Drop. Flushing with
// `ping()` ensures SQLite finishes rolling back and releasing its lock before we return.
async fn finalize_commit_failure(
    conn: &mut PoolConnection<Sqlite>,
    migration_error: MigrateError,
) -> MigrateError {
    if let Err(release_error) = conn.ping().await {
        return MigrateError::LockReleaseFailed {
            migration_error: Box::new(migration_error),
            release_error,
        };
    }

    if conn.is_in_transaction() {
        return MigrateError::LockReleaseFailed {
            migration_error: Box::new(migration_error),
            release_error: sqlx::Error::Protocol(
                "SQLite connection remained in transaction after commit failure rollback".into(),
            ),
        };
    }

    migration_error
}

async fn apply_claimed_no_transaction_step(
    conn: &mut PoolConnection<Sqlite>,
    step: &ResolvedMigration,
) -> Result<(), MigrateError> {
    let start = Instant::now();

    // In autocommit mode, an error may follow already-committed statements,
    // so leave the `success = FALSE` claim row in place for dirty-version detection.
    execute_migration_sql(conn, &step.migration).await?;

    let mut finish_lock = MigrationLock::acquire(conn).await?;
    if let Err(err) =
        complete_claimed_migration(finish_lock.conn(), step.migration.version, start.elapsed())
            .await
    {
        return Err(rollback_lock(finish_lock, err.into()).await);
    }

    if let Err(commit_err) = finish_lock.commit().await {
        return Err(finalize_commit_failure(conn, commit_err.into()).await);
    }

    Ok(())
}

async fn execute_migration_sql(
    conn: &mut SqliteConnection,
    migration: &Migration,
) -> Result<(), SqlxMigrateError> {
    conn.execute(migration.sql.clone())
        .await
        .map_err(|err| SqlxMigrateError::ExecuteMigration(err, migration.version))?;
    Ok(())
}

async fn record_applied_migration(
    conn: &mut SqliteConnection,
    migration: &Migration,
    elapsed: Duration,
) -> Result<(), SqlxMigrateError> {
    let elapsed_nanos = i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX);
    sqlx::query(
        r#"
INSERT INTO _sqlx_migrations ( version, description, success, checksum, execution_time )
VALUES ( ?1, ?2, TRUE, ?3, ?4 )
        "#,
    )
    .bind(migration.version)
    .bind(&*migration.description)
    .bind(&*migration.checksum)
    .bind(elapsed_nanos)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

async fn claim_no_transaction_migration(
    conn: &mut SqliteConnection,
    migration: &Migration,
) -> Result<(), SqlxMigrateError> {
    sqlx::query(
        r#"
INSERT INTO _sqlx_migrations ( version, description, success, checksum, execution_time )
VALUES ( ?1, ?2, FALSE, ?3, -1 )
        "#,
    )
    .bind(migration.version)
    .bind(&*migration.description)
    .bind(&*migration.checksum)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

async fn complete_claimed_migration(
    conn: &mut SqliteConnection,
    version: i64,
    elapsed: Duration,
) -> Result<(), SqlxMigrateError> {
    let elapsed_nanos = i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX);
    let result = sqlx::query(
        r#"
UPDATE _sqlx_migrations
SET success = TRUE, execution_time = ?1
WHERE version = ?2 AND success = FALSE
        "#,
    )
    .bind(elapsed_nanos)
    .bind(version)
    .execute(&mut *conn)
    .await?;

    if result.rows_affected() != 1 {
        return Err(SqlxMigrateError::Dirty(version));
    }

    Ok(())
}

fn validate_applied_migrations(
    applied_migrations: &[AppliedMigration],
    known_versions: &HashSet<i64>,
    max_known_version: i64,
) -> Result<(), SqlxMigrateError> {
    for applied_migration in applied_migrations {
        if known_versions.contains(&applied_migration.version) {
            continue;
        }
        // Versions above everything this build knows come from a newer build
        // and are tolerated (subject to the compat floor); an unknown version
        // interleaved with known ones means a divergent history.
        if applied_migration.version <= max_known_version {
            return Err(SqlxMigrateError::VersionMissing(applied_migration.version));
        }
    }

    Ok(())
}

// A step whose leading comment block contains a "-- breaking" line makes the
// schema unreadable by builds that don't include it (e.g. dropped or renamed
// columns); applying it raises the compat floor so older builds refuse to
// open the database with a clear "update Takeaway" message instead of
// misbehaving on a schema they don't understand.
fn is_breaking_step(sql: &str) -> bool {
    sql.lines()
        .map(str::trim)
        .take_while(|line| line.is_empty() || line.starts_with("--"))
        .any(|line| line == "-- breaking")
}

// Match sqlx's `-- no-transaction` detection: only scripts that begin with
// `-- no-transaction` opt out of transactions, so descriptive leading comments
// never silently turn a transactional migration into autocommit.
fn is_no_transaction_step(sql: &str) -> bool {
    sql.starts_with("-- no-transaction")
}

async fn ensure_schema_compat_table(conn: &mut SqliteConnection) -> Result<i64, sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _takeaway_schema_compat ( \
             id INTEGER PRIMARY KEY CHECK (id = 0), \
             min_supported_version INTEGER NOT NULL \
         )",
    )
    .execute(&mut *conn)
    .await?;

    if let Some(min_supported_version) = sqlx::query_scalar::<_, i64>(
        "SELECT min_supported_version FROM _takeaway_schema_compat WHERE id = 0",
    )
    .fetch_optional(&mut *conn)
    .await?
    {
        return Ok(min_supported_version);
    }

    sqlx::query(
        "INSERT OR IGNORE INTO _takeaway_schema_compat (id, min_supported_version) VALUES (0, 0)",
    )
    .execute(&mut *conn)
    .await?;

    sqlx::query_scalar("SELECT min_supported_version FROM _takeaway_schema_compat WHERE id = 0")
        .fetch_one(&mut *conn)
        .await
}

async fn raise_min_supported_version(
    conn: &mut SqliteConnection,
    version: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE _takeaway_schema_compat \
         SET min_supported_version = MAX(min_supported_version, ?1) \
         WHERE id = 0",
    )
    .bind(version)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

fn resolve_migrations(schema: DbSchema) -> Result<ResolvedManifest, MigrateError> {
    let mut seen_versions = HashMap::with_capacity(schema.steps.len());
    let mut migrations = Vec::with_capacity(schema.steps.len());

    for step in schema.steps {
        let (version, description) = parse_step_id(step.id)?;

        if let Some(first_step_id) = seen_versions.insert(version, step.id) {
            return Err(MigrateError::DuplicateStepVersion {
                version,
                first_step_id,
                second_step_id: step.id,
            });
        }

        let no_tx = is_no_transaction_step(step.sql);
        let breaking = is_breaking_step(step.sql);
        if breaking && no_tx {
            return Err(MigrateError::BreakingNoTransactionStep { step_id: step.id });
        }

        migrations.push(ResolvedMigration {
            migration: Migration::new(
                version,
                Cow::Borrowed(description),
                MigrationType::Simple,
                step.sql.into_sql_str(),
                no_tx,
            ),
            breaking,
            transaction_mode: if no_tx {
                TransactionMode::NoTransaction
            } else {
                TransactionMode::Transactional
            },
        });
    }

    migrations.sort_by_key(|step| step.migration.version);
    let max_known_version = migrations
        .last()
        .map(|step| step.migration.version)
        .unwrap_or(0);
    let known_versions = seen_versions.into_keys().collect();
    Ok(ResolvedManifest {
        migrations,
        known_versions,
        max_known_version,
    })
}

fn parse_step_id(step_id: &'static str) -> Result<(i64, &'static str), MigrateError> {
    let Some((version, description)) = step_id.split_once('_') else {
        return Err(MigrateError::InvalidStepId { step_id });
    };

    let version = version
        .parse::<i64>()
        .ok()
        .filter(|version| *version > 0)
        .ok_or(MigrateError::InvalidStepId { step_id })?;

    if description.is_empty() {
        return Err(MigrateError::InvalidStepId { step_id });
    }

    Ok((version, description))
}
