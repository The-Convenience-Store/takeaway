# `db-migrate`

## Role

App-database migration execution. Migration behavior follows `sqlx`.

## Owns

- Migration orchestration and `_sqlx_migrations` bookkeeping.
- `MigrationStep` → `sqlx::migrate::Migration` translation.
- Validation of step ids and duplicate versions.

## Does Not Own

- Pool creation or database opening.
- App table definitions, row types, query APIs, migration SQL contents.

## Invariants

- Preserves `sqlx` semantics: ordered apply, checksum validation, dirty-version detection, idempotent re-run.
