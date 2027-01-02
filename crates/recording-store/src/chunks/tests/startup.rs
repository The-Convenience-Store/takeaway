use super::*;

#[test]
fn partial_recovery_failure_reports_its_session() {
    let root = tempfile::tempdir().unwrap();
    let session_id = uuid::Uuid::new_v4().to_string();
    let dir = root.path().join(&session_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(RECOVERY_DIR), b"not a directory").unwrap();
    let mut failures = Vec::new();
    assert!(
        recover_interrupted_captures_except(
            root.path(),
            &HashSet::new(),
            &HashSet::new(),
            &mut |id, deleting, result| {
                assert!(!deleting);
                if result.is_err() {
                    failures.push(id.to_string());
                }
            },
        )
        .is_err()
    );
    assert_eq!(failures, vec![session_id]);
}

#[test]
fn cleanup_continues_after_a_session_cannot_be_deleted() {
    let root = tempfile::tempdir().unwrap();
    let broken = root.path().join(uuid::Uuid::new_v4().to_string());
    let zero = root.path().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(broken.join(DELETE_ON_STOP)).unwrap();
    std::fs::create_dir_all(&zero).unwrap();
    std::fs::write(zero.join(DELETE_ON_STOP), b"").unwrap();
    std::fs::write(zero.join("audio.mp3"), b"private").unwrap();
    assert!(recover_interrupted_captures(root.path()).is_err());
    assert!(!zero.join("audio.mp3").exists());
    assert!(broken.join(DELETE_ON_STOP).exists());
}

#[test]
fn startup_removes_only_interrupted_zero_retention_recordings() {
    let dir = tempfile::tempdir().unwrap();
    let zero = dir.path().join(uuid::Uuid::new_v4().to_string());
    let retained = dir.path().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(zero.join(RECOVERY_DIR)).unwrap();
    std::fs::create_dir_all(&retained).unwrap();
    std::fs::write(zero.join(DELETE_ON_STOP), b"").unwrap();
    std::fs::write(
        zero.join(RECOVERY_DIR).join("unfinished.part"),
        b"private audio",
    )
    .unwrap();
    std::fs::write(retained.join("audio.mp3"), b"keep").unwrap();
    recover_interrupted_captures(dir.path()).unwrap();
    assert!(!zero.join(RECOVERY_DIR).exists());
    assert_eq!(std::fs::read(retained.join("audio.mp3")).unwrap(), b"keep");
}
