use super::*;

#[test]
fn an_imported_notes_folder_is_still_skipped_while_it_records() {
    let root = tempfile::tempdir().unwrap();
    let id = "meeting-import:abc";
    let dir = root.path().join(session_dir_name(id).as_ref());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(DELETE_ON_STOP), b"").unwrap();
    let active = HashSet::from([id.to_string()]);
    let deferred = recover_interrupted_captures_except(
        root.path(),
        &active,
        &HashSet::new(),
        &mut |_, _, _| {},
    );
    assert!(deferred.unwrap());
}

#[test]
fn an_imported_notes_kept_audio_survives_recovery() {
    let root = tempfile::tempdir().unwrap();
    let id = "meeting-import:abc";
    let dir = root.path().join(session_dir_name(id).as_ref());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(DELETE_ON_STOP), b"").unwrap();
    std::fs::write(dir.join("audio.mp3"), b"kept").unwrap();
    let protected = HashSet::from([id.to_string()]);
    let mut cleaned = Vec::new();
    recover_interrupted_captures_except(
        root.path(),
        &HashSet::new(),
        &protected,
        &mut |session, deleting, _| cleaned.push((session.to_string(), deleting)),
    )
    .unwrap();
    assert!(dir.join("audio.mp3").exists());
    assert_eq!(cleaned, [(id.to_string(), false)]);
}
