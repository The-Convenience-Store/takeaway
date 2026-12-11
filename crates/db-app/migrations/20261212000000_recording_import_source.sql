-- The file an agent asked to import, shown when the person approves the import.
ALTER TABLE local_recording_import_jobs ADD COLUMN source_path TEXT NOT NULL DEFAULT '';
