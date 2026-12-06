-- The whole app schema. Every table holds one person's library on this device.

CREATE TABLE action_items (
  id                 TEXT PRIMARY KEY NOT NULL,
  session_id         TEXT NOT NULL DEFAULT '',
  source_type        TEXT NOT NULL DEFAULT '',
  source_id          TEXT NOT NULL DEFAULT '',
  source_order       INTEGER NOT NULL DEFAULT 0,
  assignee_human_id  TEXT NOT NULL DEFAULT '',
  status             TEXT NOT NULL DEFAULT 'todo',
  text               TEXT NOT NULL DEFAULT '',
  body_json          TEXT NOT NULL DEFAULT '{}',
  due_at             TEXT NOT NULL DEFAULT '',
  completed_at       TEXT,
  created_by         TEXT NOT NULL DEFAULT '',
  updated_by         TEXT NOT NULL DEFAULT '',
  metadata_json      TEXT NOT NULL DEFAULT '{}',
  created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at         TEXT
) STRICT;

CREATE TABLE app_settings (
  id          TEXT PRIMARY KEY NOT NULL,
  value_json  TEXT NOT NULL DEFAULT 'null',
  updated_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE attachment_local_state (
  attachment_id  TEXT PRIMARY KEY NOT NULL,
  session_id     TEXT NOT NULL DEFAULT '',
  relative_path  TEXT NOT NULL DEFAULT '',
  availability   TEXT NOT NULL DEFAULT 'present'
                 CHECK (availability IN ('present', 'absent')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  absent_sha256  TEXT NOT NULL DEFAULT '',
  pending_unlink INTEGER NOT NULL DEFAULT 0 CHECK (pending_unlink IN (0, 1))
) STRICT;

CREATE TABLE calendars (
  id                    TEXT PRIMARY KEY NOT NULL,
  tracking_id_calendar  TEXT NOT NULL DEFAULT '',
  name                  TEXT NOT NULL DEFAULT '',
  enabled               INTEGER NOT NULL DEFAULT 0,
  provider              TEXT NOT NULL DEFAULT '',
  source                TEXT NOT NULL DEFAULT '',
  color                 TEXT NOT NULL DEFAULT '#888',
  connection_id         TEXT NOT NULL DEFAULT '',
  created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
  updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
  deleted_at            TEXT
);

CREATE TABLE chat_groups (
  id             TEXT PRIMARY KEY NOT NULL,
  owner_user_id  TEXT NOT NULL DEFAULT '',
  title          TEXT NOT NULL DEFAULT '',
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at     TEXT
) STRICT;

CREATE TABLE chat_messages (
  id             TEXT PRIMARY KEY NOT NULL,
  chat_group_id  TEXT NOT NULL DEFAULT '',
  owner_user_id  TEXT NOT NULL DEFAULT '',
  role           TEXT NOT NULL DEFAULT '',
  content        TEXT NOT NULL DEFAULT '',
  metadata_json  TEXT NOT NULL DEFAULT '{}',
  parts_json     TEXT NOT NULL DEFAULT '[]',
  status         TEXT NOT NULL DEFAULT 'ready',
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at     TEXT
) STRICT;

CREATE TABLE daily_notes (
  id             TEXT PRIMARY KEY NOT NULL,
  owner_user_id  TEXT NOT NULL DEFAULT '',
  note_date      TEXT NOT NULL DEFAULT '',
  body_format    TEXT NOT NULL DEFAULT 'prosemirror_json',
  body           TEXT NOT NULL DEFAULT '',
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at     TEXT
) STRICT;

CREATE TABLE entity_mentions (
  id            TEXT PRIMARY KEY NOT NULL,
  owner_user_id TEXT NOT NULL DEFAULT '',
  source_type   TEXT NOT NULL DEFAULT '',
  source_id     TEXT NOT NULL DEFAULT '',
  target_type   TEXT NOT NULL DEFAULT '',
  target_id     TEXT NOT NULL DEFAULT '',
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at    TEXT
) STRICT;

CREATE TABLE events (
  id                    TEXT PRIMARY KEY NOT NULL,
  tracking_id_event     TEXT NOT NULL DEFAULT '',
  calendar_id           TEXT NOT NULL DEFAULT '',
  title                 TEXT NOT NULL DEFAULT '',
  started_at            TEXT NOT NULL DEFAULT '',
  ended_at              TEXT NOT NULL DEFAULT '',
  location              TEXT NOT NULL DEFAULT '',
  meeting_link          TEXT NOT NULL DEFAULT '',
  description           TEXT NOT NULL DEFAULT '',
  note                  TEXT NOT NULL DEFAULT '',
  recurrence_series_id  TEXT NOT NULL DEFAULT '',
  has_recurrence_rules  INTEGER NOT NULL DEFAULT 0,
  is_all_day            INTEGER NOT NULL DEFAULT 0,
  provider              TEXT NOT NULL DEFAULT '',
  participants_json     TEXT,
  created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
  updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
  deleted_at            TEXT,
  attendance_json       TEXT
);

CREATE TABLE folder_attachments (
  id                TEXT PRIMARY KEY NOT NULL,
  folder_path       TEXT NOT NULL DEFAULT '',
  filename          TEXT NOT NULL DEFAULT '',
  relative_path     TEXT NOT NULL DEFAULT '',
  content_type      TEXT NOT NULL DEFAULT '',
  size_bytes        INTEGER NOT NULL DEFAULT 0,
  sha256            TEXT NOT NULL DEFAULT '',
  source_type       TEXT NOT NULL DEFAULT 'folder_material',
  source_id         TEXT NOT NULL DEFAULT '',
  metadata_json     TEXT NOT NULL DEFAULT '{}',
  created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at        TEXT
) STRICT;

CREATE TABLE folders (
  id            TEXT PRIMARY KEY NOT NULL,
  path          TEXT NOT NULL DEFAULT '',
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at    TEXT,
  instructions  TEXT NOT NULL DEFAULT '',
  icon_json     TEXT NOT NULL DEFAULT '{"type":"icon","value":"folder","color":"#9ca3af"}'
) STRICT;

CREATE TABLE humans (
  id                 TEXT PRIMARY KEY NOT NULL,
  owner_user_id      TEXT NOT NULL DEFAULT '',
  organization_id    TEXT NOT NULL DEFAULT '',
  name               TEXT NOT NULL DEFAULT '',
  email              TEXT NOT NULL DEFAULT '',
  phone              TEXT NOT NULL DEFAULT '',
  job_title          TEXT NOT NULL DEFAULT '',
  linkedin_username  TEXT NOT NULL DEFAULT '',
  memo               TEXT NOT NULL DEFAULT '',
  pinned             INTEGER NOT NULL DEFAULT 0,
  pin_order          INTEGER,
  metadata_json      TEXT NOT NULL DEFAULT '{}',
  created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at         TEXT
) STRICT;

CREATE TABLE local_meeting_notice_claims (
  claim_key TEXT PRIMARY KEY NOT NULL CHECK (
    length(claim_key) = 64 AND claim_key NOT GLOB '*[^0-9a-f]*'
  ),
  capture_id TEXT NOT NULL CHECK (
    capture_id = trim(capture_id)
    AND length(capture_id) > 0
    AND length(capture_id) <= 128
  ),
  claimed_at_ms INTEGER NOT NULL CHECK (claimed_at_ms >= 0),
  state TEXT NOT NULL DEFAULT 'dispatching' CHECK (
    state IN ('dispatching', 'sent', 'unconfirmed')
  ),
  settled_at_ms INTEGER CHECK (settled_at_ms IS NULL OR settled_at_ms >= 0)
) STRICT;

CREATE TABLE local_meeting_purges (
 meeting_id TEXT PRIMARY KEY NOT NULL,
 export_sha256 TEXT NOT NULL DEFAULT '',
 paths_json TEXT NOT NULL DEFAULT '[]'
) STRICT;

CREATE TABLE local_recording_import_jobs (
 id TEXT PRIMARY KEY NOT NULL,
 meeting_id TEXT NOT NULL DEFAULT '',
 request_key TEXT UNIQUE,
 file_path TEXT NOT NULL DEFAULT '',
 processing_status TEXT NOT NULL DEFAULT 'queued',
 summary_status TEXT NOT NULL DEFAULT 'pending',
 error TEXT,
 worker_id TEXT,
 updated_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE local_recording_import_worker (
 id TEXT PRIMARY KEY NOT NULL,
 vault_path TEXT NOT NULL DEFAULT '',
 updated_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE managed_app_settings (
 id TEXT PRIMARY KEY NOT NULL,
 value_json TEXT NOT NULL DEFAULT 'null'
) STRICT;

CREATE TABLE migration_import_items (
  id                TEXT PRIMARY KEY NOT NULL,
  run_id            TEXT NOT NULL DEFAULT '',
  source_path       TEXT NOT NULL DEFAULT '',
  source_kind       TEXT NOT NULL DEFAULT '',
  source_sha256     TEXT NOT NULL DEFAULT '',
  status            TEXT NOT NULL DEFAULT 'pending',
  discovered_count  INTEGER NOT NULL DEFAULT 0,
  imported_count    INTEGER NOT NULL DEFAULT 0,
  skipped_count     INTEGER NOT NULL DEFAULT 0,
  conflict_count    INTEGER NOT NULL DEFAULT 0,
  error             TEXT NOT NULL DEFAULT '',
  created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  completed_at      TEXT,
  matched_count     INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE migration_import_runs (
  id                TEXT PRIMARY KEY NOT NULL,
  importer_version  INTEGER NOT NULL DEFAULT 1,
  source_root       TEXT NOT NULL DEFAULT '',
  dry_run           INTEGER NOT NULL DEFAULT 0,
  status            TEXT NOT NULL DEFAULT 'running',
  discovered_count  INTEGER NOT NULL DEFAULT 0,
  imported_count    INTEGER NOT NULL DEFAULT 0,
  skipped_count     INTEGER NOT NULL DEFAULT 0,
  conflict_count    INTEGER NOT NULL DEFAULT 0,
  error_count       INTEGER NOT NULL DEFAULT 0,
  started_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  completed_at      TEXT,
  error             TEXT NOT NULL DEFAULT '',
  matched_count     INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE migration_import_targets (
  id           TEXT PRIMARY KEY NOT NULL,
  run_id       TEXT NOT NULL DEFAULT '',
  item_id      TEXT NOT NULL DEFAULT '',
  source_path  TEXT NOT NULL DEFAULT '',
  source_kind  TEXT NOT NULL DEFAULT '',
  table_name   TEXT NOT NULL DEFAULT '',
  target_id    TEXT NOT NULL DEFAULT '',
  status       TEXT NOT NULL DEFAULT 'pending',
  error        TEXT NOT NULL DEFAULT '',
  created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE organizations (
  id             TEXT PRIMARY KEY NOT NULL,
  owner_user_id  TEXT NOT NULL DEFAULT '',
  name           TEXT NOT NULL DEFAULT '',
  memo           TEXT NOT NULL DEFAULT '',
  pinned         INTEGER NOT NULL DEFAULT 0,
  pin_order      INTEGER,
  metadata_json  TEXT NOT NULL DEFAULT '{}',
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at     TEXT
) STRICT;

CREATE TABLE search_index_dirty (
  entity_type  TEXT NOT NULL,
  entity_id    TEXT NOT NULL,
  generation   INTEGER NOT NULL DEFAULT 1,
  queued_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  acknowledged_generation INTEGER NOT NULL DEFAULT 0
    CHECK (acknowledged_generation >= 0 AND acknowledged_generation <= generation),
  PRIMARY KEY (entity_type, entity_id)
) STRICT;

CREATE TABLE search_index_state (
  id                  TEXT PRIMARY KEY NOT NULL DEFAULT 'default' CHECK (id = 'default'),
  projection_version  INTEGER NOT NULL DEFAULT 0,
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE session_attachments (
  id                TEXT PRIMARY KEY NOT NULL,
  session_id        TEXT NOT NULL DEFAULT '',
  filename          TEXT NOT NULL DEFAULT '',
  relative_path     TEXT NOT NULL DEFAULT '',
  content_type      TEXT NOT NULL DEFAULT '',
  size_bytes        INTEGER NOT NULL DEFAULT 0,
  sha256            TEXT NOT NULL DEFAULT '',
  source_type       TEXT NOT NULL DEFAULT '',
  source_id         TEXT NOT NULL DEFAULT '',
  metadata_json     TEXT NOT NULL DEFAULT '{}',
  created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at        TEXT
) STRICT;

CREATE TABLE session_disclosure_attempts (
  id TEXT PRIMARY KEY CHECK (
    id = trim(id) AND length(id) > 0 AND length(id) <= 128
  ),
  session_id TEXT NOT NULL CHECK (
    session_id = trim(session_id)
    AND length(session_id) > 0
    AND length(session_id) <= 128
  ),
  attempted_at TEXT NOT NULL CHECK (
    attempted_at = trim(attempted_at) AND length(attempted_at) > 0
  ),
  platform TEXT NOT NULL DEFAULT 'unknown' CHECK (
    platform IN (
      'slack_huddle',
      'zoom',
      'google_meet',
      'teams',
      'webex',
      'browser',
      'unknown'
    )
  ),
  surface TEXT NOT NULL DEFAULT '' CHECK (length(surface) <= 128),
  message_version TEXT NOT NULL DEFAULT 'takeaway-disclosure-v1' CHECK (
    length(message_version) BETWEEN 1 AND 64
  ),
  message TEXT NOT NULL DEFAULT '' CHECK (length(CAST(message AS BLOB)) <= 4096),
  delivery TEXT NOT NULL CHECK (delivery IN ('sent', 'not_sent', 'cancelled')),
  failure_reason TEXT NOT NULL DEFAULT '' CHECK (
    length(CAST(failure_reason AS BLOB)) <= 2048
  ),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE session_disclosure_deliveries (
  id TEXT PRIMARY KEY NOT NULL CHECK (
    id = trim(id) AND length(id) > 0 AND length(id) <= 128
  ),
  session_id TEXT NOT NULL CHECK (
    session_id = trim(session_id)
    AND length(session_id) > 0
    AND length(session_id) <= 128
  ),
  capture_id TEXT NOT NULL CHECK (
    capture_id = trim(capture_id)
    AND length(capture_id) > 0
    AND length(capture_id) <= 128
  ),
  attempted_at TEXT NOT NULL CHECK (
    attempted_at = trim(attempted_at) AND length(attempted_at) > 0
  ),
  platform TEXT NOT NULL DEFAULT 'unknown' CHECK (
    platform IN (
      'slack_huddle',
      'zoom',
      'google_meet',
      'teams',
      'webex',
      'browser',
      'unknown'
    )
  ),
  message_version TEXT NOT NULL DEFAULT 'takeaway-disclosure-v1' CHECK (
    length(message_version) BETWEEN 1 AND 64
  ),
  message TEXT NOT NULL DEFAULT '' CHECK (length(CAST(message AS BLOB)) <= 4096),
  delivery TEXT NOT NULL CHECK (
    delivery IN ('sent', 'not_sent', 'cancelled', 'unconfirmed')
  ),
  reason TEXT NOT NULL DEFAULT '' CHECK (length(reason) <= 64),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE session_document_versions (
  id            TEXT PRIMARY KEY NOT NULL,
  document_id   TEXT NOT NULL DEFAULT '',
  session_id    TEXT NOT NULL DEFAULT '',
  body_format   TEXT NOT NULL DEFAULT '',
  body          TEXT NOT NULL DEFAULT '',
  source        TEXT NOT NULL DEFAULT 'local',
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE session_documents (
  id                        TEXT PRIMARY KEY NOT NULL,
  session_id                TEXT NOT NULL DEFAULT '',
  kind                      TEXT NOT NULL DEFAULT 'note',
  template_id               TEXT NOT NULL DEFAULT '',
  title                     TEXT NOT NULL DEFAULT '',
  body_format               TEXT NOT NULL DEFAULT 'prosemirror_json',
  body                      TEXT NOT NULL DEFAULT '',
  source_hash               TEXT NOT NULL DEFAULT '',
  generation_metadata_json  TEXT NOT NULL DEFAULT '{}',
  sort_order                INTEGER NOT NULL DEFAULT 0,
  created_by                TEXT NOT NULL DEFAULT '',
  updated_by                TEXT NOT NULL DEFAULT '',
  created_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at                TEXT
) STRICT;

CREATE TABLE session_participant_consent (
  session_id TEXT NOT NULL CHECK (
    session_id = trim(session_id)
    AND length(session_id) > 0
    AND length(session_id) <= 128
  ),
  participant_key TEXT NOT NULL CHECK (
    participant_key = trim(participant_key)
    AND length(participant_key) > 0
    AND length(participant_key) <= 256
  ),
  status TEXT NOT NULL CHECK (status IN ('unknown', 'consented', 'declined')),
  source TEXT NOT NULL CHECK (
    source IN ('explicit_chat_reply', 'explicit_ui', 'unseen')
  ),
  updated_at TEXT NOT NULL CHECK (
    updated_at = trim(updated_at) AND length(updated_at) > 0
  ),
  PRIMARY KEY (session_id, participant_key)
) STRICT;

CREATE TABLE session_participants (
  id             TEXT PRIMARY KEY NOT NULL,
  owner_user_id  TEXT NOT NULL DEFAULT '',
  session_id     TEXT NOT NULL DEFAULT '',
  human_id       TEXT NOT NULL DEFAULT '',
  display_name   TEXT NOT NULL DEFAULT '',
  email          TEXT NOT NULL DEFAULT '',
  role           TEXT NOT NULL DEFAULT '',
  source         TEXT NOT NULL DEFAULT '',
  metadata_json  TEXT NOT NULL DEFAULT '{}',
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at     TEXT
) STRICT;

CREATE TABLE session_proposals (
  id                  TEXT PRIMARY KEY NOT NULL,
  session_id          TEXT NOT NULL DEFAULT '',
  kind                TEXT NOT NULL DEFAULT '',
  target_id           TEXT NOT NULL DEFAULT '',
  base_updated_at     TEXT NOT NULL DEFAULT '',
  current_markdown    TEXT NOT NULL DEFAULT '',
  proposed_markdown   TEXT NOT NULL DEFAULT '',
  status              TEXT NOT NULL DEFAULT 'pending',
  source              TEXT NOT NULL DEFAULT '',
  created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE session_tags (
  id            TEXT PRIMARY KEY NOT NULL,
  owner_user_id TEXT NOT NULL DEFAULT '',
  session_id    TEXT NOT NULL DEFAULT '',
  tag_id        TEXT NOT NULL DEFAULT '',
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at    TEXT
) STRICT;

CREATE TABLE sessions (
  id                   TEXT PRIMARY KEY NOT NULL,
  owner_user_id        TEXT NOT NULL DEFAULT '',
  title                TEXT NOT NULL DEFAULT '',
  kind                 TEXT NOT NULL DEFAULT 'meeting',
  status               TEXT NOT NULL DEFAULT 'active',
  created_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  started_at           TEXT NOT NULL DEFAULT '',
  ended_at             TEXT NOT NULL DEFAULT '',
  timezone             TEXT NOT NULL DEFAULT '',
  language             TEXT NOT NULL DEFAULT '',
  event_id             TEXT NOT NULL DEFAULT '',
  external_event_id    TEXT NOT NULL DEFAULT '',
  external_provider    TEXT NOT NULL DEFAULT '',
  series_id            TEXT NOT NULL DEFAULT '',
  source_apps_json     TEXT NOT NULL DEFAULT '[]',
  event_json           TEXT NOT NULL DEFAULT '',
  folder_path          TEXT NOT NULL DEFAULT '',
  slug                 TEXT NOT NULL DEFAULT '',
  metadata_json        TEXT NOT NULL DEFAULT '{}',
  deleted_at           TEXT,
  locked               INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE tags (
  id             TEXT PRIMARY KEY NOT NULL,
  owner_user_id  TEXT NOT NULL DEFAULT '',
  name           TEXT NOT NULL DEFAULT '',
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at     TEXT
) STRICT;

CREATE TABLE templates (
  id            TEXT PRIMARY KEY NOT NULL,
  title         TEXT NOT NULL DEFAULT '',
  description   TEXT NOT NULL DEFAULT '',
  pinned        INTEGER NOT NULL DEFAULT 0,
  pin_order     INTEGER,
  category      TEXT,
  targets_json  TEXT,
  sections_json TEXT NOT NULL DEFAULT '[]',
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
  updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
  icon_json     TEXT NOT NULL DEFAULT '{"type":"icon","value":"notebook-tabs","color":"#9ca3af"}'
);

CREATE TABLE transcript_live_deltas (
  id             TEXT PRIMARY KEY NOT NULL,
  transcript_id  TEXT NOT NULL DEFAULT ''
    REFERENCES transcript_live_state(transcript_id) ON DELETE CASCADE,
  sequence       INTEGER NOT NULL DEFAULT 0 CHECK (sequence >= 0),
  delta_json     TEXT NOT NULL DEFAULT '{"new_words":[],"replaced_ids":[],"partials":[]}'
    CHECK (json_valid(delta_json) AND json_type(delta_json) = 'object'),
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  UNIQUE (transcript_id, sequence)
) STRICT;

CREATE TABLE transcript_live_state (
  transcript_id  TEXT PRIMARY KEY NOT NULL,
  next_sequence  INTEGER NOT NULL DEFAULT 0 CHECK (next_sequence >= 0),
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE transcripts (
  id                    TEXT PRIMARY KEY NOT NULL,
  owner_user_id         TEXT NOT NULL DEFAULT '',
  session_id            TEXT NOT NULL DEFAULT '',
  source                TEXT NOT NULL DEFAULT '',
  provider              TEXT NOT NULL DEFAULT '',
  model                 TEXT NOT NULL DEFAULT '',
  language              TEXT NOT NULL DEFAULT '',
  started_at_ms         INTEGER NOT NULL DEFAULT 0,
  ended_at_ms           INTEGER,
  audio_attachment_id   TEXT NOT NULL DEFAULT '',
  memo                  TEXT NOT NULL DEFAULT '',
  words_json            TEXT NOT NULL DEFAULT '[]',
  speaker_hints_json    TEXT NOT NULL DEFAULT '[]',
  metadata_json         TEXT NOT NULL DEFAULT '{}',
  created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at            TEXT,
  content_revision      INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE voiceprint_candidates (
  id                    TEXT PRIMARY KEY NOT NULL CHECK (
    id = trim(id) AND length(id) > 0
  ),
  keyring_scope          TEXT NOT NULL DEFAULT 'voiceprint_candidates' CHECK (
    keyring_scope = 'voiceprint_candidates'
  ),
  keyring_key            TEXT NOT NULL DEFAULT '' CHECK (keyring_key = id),
  model_provider        TEXT NOT NULL DEFAULT '' CHECK (
    model_provider = trim(model_provider) AND length(model_provider) > 0
  ),
  model_version         TEXT NOT NULL DEFAULT '' CHECK (
    model_version = trim(model_version) AND length(model_version) > 0
  ),
  capture_domain        TEXT NOT NULL DEFAULT '' CHECK (
    capture_domain = trim(capture_domain) AND length(capture_domain) > 0
  ),
  source_session_id     TEXT NOT NULL DEFAULT '' CHECK (
    source_session_id = trim(source_session_id) AND length(source_session_id) > 0
  ),
  source_transcript_id  TEXT NOT NULL DEFAULT '' CHECK (
    source_transcript_id = trim(source_transcript_id) AND length(source_transcript_id) > 0
  ),
  source_attachment_id  TEXT NOT NULL DEFAULT '' CHECK (
    source_attachment_id = trim(source_attachment_id) AND length(source_attachment_id) > 0
  ),
  source_speaker_label  TEXT NOT NULL DEFAULT '' CHECK (
    source_speaker_label = trim(source_speaker_label)
    AND length(source_speaker_label) > 0
    AND length(CAST(source_speaker_label AS BLOB)) <= 1024
  ),
  speaker_channel       INTEGER NOT NULL DEFAULT 0 CHECK (speaker_channel >= 0),
  speaker_index         INTEGER CHECK (speaker_index IS NULL OR speaker_index >= 0),
  source_start_ms       INTEGER NOT NULL DEFAULT 0 CHECK (source_start_ms >= 0),
  source_end_ms         INTEGER NOT NULL DEFAULT 0 CHECK (source_end_ms > source_start_ms),
  quality_score         REAL NOT NULL DEFAULT 0 CHECK (quality_score BETWEEN 0.0 AND 1.0),
  expires_at            TEXT NOT NULL DEFAULT '' CHECK (
    expires_at = trim(expires_at) AND length(expires_at) > 0
  ),
  created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at            TEXT,
  UNIQUE (keyring_scope, keyring_key)
) STRICT;

CREATE TABLE voiceprint_exemplars (
  id                    TEXT PRIMARY KEY NOT NULL CHECK (
    id = trim(id) AND length(id) > 0
  ),
  human_id              TEXT NOT NULL DEFAULT '' CHECK (
    human_id = trim(human_id) AND length(human_id) > 0
  ),
  keyring_scope          TEXT NOT NULL DEFAULT 'voiceprint_exemplars' CHECK (
    keyring_scope = 'voiceprint_exemplars'
  ),
  keyring_key            TEXT NOT NULL DEFAULT '' CHECK (keyring_key = id),
  model_provider        TEXT NOT NULL DEFAULT '' CHECK (
    model_provider = trim(model_provider) AND length(model_provider) > 0
  ),
  model_version         TEXT NOT NULL DEFAULT '' CHECK (
    model_version = trim(model_version) AND length(model_version) > 0
  ),
  capture_domain        TEXT NOT NULL DEFAULT '' CHECK (
    capture_domain = trim(capture_domain) AND length(capture_domain) > 0
  ),
  confirmation_source   TEXT NOT NULL DEFAULT '' CHECK (
    confirmation_source IN (
      'accessibility_active_speaker',
      'manual_speaker_assignment',
      'isolated_mic_capture'
    )
  ),
  source_session_id     TEXT NOT NULL DEFAULT '' CHECK (
    source_session_id = trim(source_session_id) AND length(source_session_id) > 0
  ),
  source_transcript_id  TEXT NOT NULL DEFAULT '' CHECK (
    source_transcript_id = trim(source_transcript_id) AND length(source_transcript_id) > 0
  ),
  source_attachment_id  TEXT NOT NULL DEFAULT '' CHECK (
    source_attachment_id = trim(source_attachment_id) AND length(source_attachment_id) > 0
  ),
  source_speaker_label  TEXT NOT NULL DEFAULT '' CHECK (
    source_speaker_label = trim(source_speaker_label)
    AND length(source_speaker_label) > 0
    AND length(CAST(source_speaker_label AS BLOB)) <= 1024
  ),
  source_start_ms       INTEGER NOT NULL DEFAULT 0 CHECK (source_start_ms >= 0),
  source_end_ms         INTEGER NOT NULL DEFAULT 0 CHECK (source_end_ms > source_start_ms),
  quality_score         REAL NOT NULL DEFAULT 0 CHECK (quality_score BETWEEN 0.0 AND 1.0),
  label_confidence      REAL NOT NULL DEFAULT 0 CHECK (label_confidence BETWEEN 0.0 AND 1.0),
  confirmed_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  deleted_at            TEXT,
  UNIQUE (keyring_scope, keyring_key)
) STRICT;

CREATE TABLE webhook_endpoints (
  id                    TEXT PRIMARY KEY CHECK (
    id = trim(id)
    AND length(id) > 0
    AND length(id) <= 512
  ),
  url                   TEXT NOT NULL CHECK (
    url = trim(url)
    AND length(url) > 0
    AND length(url) <= 2048
  ),
  secret                TEXT NOT NULL CHECK (length(secret) > 0 AND length(secret) <= 200),
  events_json           TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(events_json)),
  active                INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
  created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  last_delivery_at      TEXT,
  last_delivery_status  TEXT NOT NULL DEFAULT '' CHECK (length(last_delivery_status) <= 200)
) STRICT;

CREATE INDEX idx_action_items_session_id ON action_items(session_id);
CREATE INDEX idx_action_items_source ON action_items(source_type, source_id);
CREATE INDEX idx_attachment_local_state_session_id
ON attachment_local_state(session_id);
CREATE INDEX idx_calendars_provider ON calendars(provider);
CREATE INDEX idx_chat_messages_group_id ON chat_messages(chat_group_id, created_at);
CREATE INDEX idx_daily_notes_note_date ON daily_notes(note_date);
CREATE INDEX idx_entity_mentions_source ON entity_mentions(source_type, source_id);
CREATE INDEX idx_entity_mentions_target ON entity_mentions(target_type, target_id);
CREATE INDEX idx_events_calendar_id ON events(calendar_id);
CREATE INDEX idx_events_provider_tracking_id
ON events(provider, tracking_id_event)
WHERE deleted_at IS NULL AND tracking_id_event <> '';
CREATE INDEX idx_events_started_at ON events(started_at);
CREATE INDEX idx_folder_attachments_folder_path
  ON folder_attachments(folder_path);
CREATE INDEX idx_folders_path
  ON folders(path);
CREATE INDEX idx_humans_email ON humans(email);
CREATE INDEX idx_humans_organization_id ON humans(organization_id);
CREATE INDEX idx_migration_import_items_run_id ON migration_import_items(run_id);
CREATE INDEX idx_migration_import_items_source ON migration_import_items(source_path, source_sha256);
CREATE INDEX idx_migration_import_targets_run_id
ON migration_import_targets(run_id);
CREATE INDEX idx_migration_import_targets_source
ON migration_import_targets(source_path, target_id);
CREATE INDEX idx_migration_import_targets_table
ON migration_import_targets(run_id, table_name, status);
CREATE INDEX idx_session_attachments_session_id ON session_attachments(session_id);
CREATE INDEX idx_session_disclosure_attempts_session
ON session_disclosure_attempts (session_id, attempted_at);
CREATE INDEX idx_session_disclosure_deliveries_session
ON session_disclosure_deliveries (session_id, attempted_at);
CREATE INDEX idx_session_document_versions_document
ON session_document_versions(document_id, created_at);
CREATE INDEX idx_session_documents_kind ON session_documents(kind);
CREATE INDEX idx_session_documents_session_id ON session_documents(session_id);
CREATE INDEX idx_session_participants_human_id ON session_participants(human_id);
CREATE INDEX idx_session_participants_session_id ON session_participants(session_id);
CREATE INDEX idx_session_proposals_session_status
  ON session_proposals (session_id, status, created_at);
CREATE INDEX idx_session_proposals_status_created
  ON session_proposals (status, created_at);
CREATE INDEX idx_session_tags_session_id ON session_tags(session_id);
CREATE INDEX idx_session_tags_tag_id ON session_tags(tag_id);
CREATE INDEX idx_sessions_created_at ON sessions(created_at);
CREATE INDEX idx_sessions_event_id ON sessions(event_id);
CREATE INDEX idx_sessions_external_event
ON sessions(external_provider, external_event_id, created_at, id)
WHERE deleted_at IS NULL AND external_event_id <> '';
CREATE INDEX idx_sessions_folder_path ON sessions(folder_path);
CREATE INDEX idx_tags_name ON tags(name);
CREATE INDEX idx_transcript_live_deltas_transcript_sequence
ON transcript_live_deltas(transcript_id, sequence);
CREATE INDEX idx_transcripts_session_id ON transcripts(session_id);
CREATE INDEX idx_voiceprint_candidates_expiry
ON voiceprint_candidates(expires_at)
WHERE deleted_at IS NULL;
CREATE INDEX idx_voiceprint_candidates_speaker
ON voiceprint_candidates(source_transcript_id, speaker_channel, speaker_index);
CREATE INDEX idx_voiceprint_exemplars_human
ON voiceprint_exemplars(human_id, created_at);
CREATE INDEX idx_voiceprint_exemplars_source_session
ON voiceprint_exemplars(source_session_id, source_start_ms);

-- Search indexing reads this queue. Every write to a searchable row marks its
-- entity dirty.
CREATE TRIGGER managed_app_settings_delete BEFORE DELETE ON app_settings
WHEN EXISTS(SELECT 1 FROM managed_app_settings m WHERE m.id=OLD.id)
BEGIN SELECT RAISE(ABORT, 'setting is managed'); END;

CREATE TRIGGER managed_app_settings_insert BEFORE INSERT ON app_settings
WHEN EXISTS(SELECT 1 FROM managed_app_settings m WHERE m.id=NEW.id AND m.value_json<>NEW.value_json)
BEGIN SELECT RAISE(ABORT, 'setting is managed'); END;

CREATE TRIGGER managed_app_settings_update BEFORE UPDATE ON app_settings
WHEN EXISTS(SELECT 1 FROM managed_app_settings m WHERE m.id=OLD.id AND (m.value_json<>NEW.value_json OR NEW.id<>OLD.id))
BEGIN SELECT RAISE(ABORT, 'setting is managed'); END;

CREATE TRIGGER search_index_humans_delete
AFTER DELETE ON humans
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('human', OLD.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_humans_insert
AFTER INSERT ON humans
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('human', NEW.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_humans_update
AFTER UPDATE ON humans
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('human', OLD.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');

  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'human', NEW.id
  WHERE NEW.id <> OLD.id
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_organizations_delete
AFTER DELETE ON organizations
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('organization', OLD.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_organizations_insert
AFTER INSERT ON organizations
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('organization', NEW.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_organizations_update
AFTER UPDATE ON organizations
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('organization', OLD.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');

  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'organization', NEW.id
  WHERE NEW.id <> OLD.id
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_session_documents_delete
AFTER DELETE ON session_documents
WHEN OLD.session_id <> ''
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', OLD.session_id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_session_documents_insert
AFTER INSERT ON session_documents
WHEN NEW.session_id <> ''
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', NEW.session_id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_session_documents_update
AFTER UPDATE ON session_documents
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'session', OLD.session_id
  WHERE OLD.session_id <> ''
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');

  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'session', NEW.session_id
  WHERE NEW.session_id <> '' AND NEW.session_id <> OLD.session_id
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_sessions_delete
AFTER DELETE ON sessions
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', OLD.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_sessions_insert
AFTER INSERT ON sessions
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', NEW.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_sessions_update
AFTER UPDATE ON sessions
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', OLD.id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');

  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'session', NEW.id
  WHERE NEW.id <> OLD.id
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_transcripts_delete
AFTER DELETE ON transcripts
WHEN OLD.session_id <> ''
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', OLD.session_id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_transcripts_insert
AFTER INSERT ON transcripts
WHEN NEW.session_id <> ''
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  VALUES ('session', NEW.session_id)
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

CREATE TRIGGER search_index_transcripts_update
AFTER UPDATE ON transcripts
BEGIN
  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'session', OLD.session_id
  WHERE OLD.session_id <> ''
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');

  INSERT INTO search_index_dirty (entity_type, entity_id)
  SELECT 'session', NEW.session_id
  WHERE NEW.session_id <> '' AND NEW.session_id <> OLD.session_id
  ON CONFLICT (entity_type, entity_id) DO UPDATE SET
    generation = search_index_dirty.generation + 1,
    queued_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');
END;

-- Keeps earlier bodies of a note so the user can go back to one. A version is
-- the body that was replaced by a write. Writes within ten minutes of the
-- previous version are one editing session and do not add another.
CREATE TRIGGER session_documents_version_before_update
BEFORE UPDATE OF body ON session_documents
WHEN NEW.body IS NOT OLD.body
  AND OLD.body <> ''
  AND NOT EXISTS (
    SELECT 1 FROM session_document_versions AS recent
    WHERE recent.document_id = OLD.id
      AND recent.source = 'local'
      AND recent.created_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-10 minutes')
  )
BEGIN
  INSERT INTO session_document_versions (
    id, document_id, session_id, body_format, body, source
  )
  VALUES (
    lower(hex(randomblob(16))),
    OLD.id,
    OLD.session_id,
    OLD.body_format,
    OLD.body,
    'local'
  );

  DELETE FROM session_document_versions
  WHERE document_id = OLD.id
    AND id NOT IN (
      SELECT id FROM session_document_versions
      WHERE document_id = OLD.id
      ORDER BY created_at DESC, id DESC
      LIMIT 50
    );
END;

INSERT INTO search_index_state (id, projection_version) VALUES ('default', 0);
