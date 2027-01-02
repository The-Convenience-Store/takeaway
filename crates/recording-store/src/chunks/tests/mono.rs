use super::*;

/// Seconds and channels of an MP3 file.
fn played(path: &Path) -> (f64, u16) {
    use takeaway_audio_utils::Source;
    let source = takeaway_audio_utils::source_from_path(path).unwrap();
    let (rate, channels) = (
        u32::from(source.sample_rate()),
        u16::from(source.channels()),
    );
    let seconds = source.count() as f64 / f64::from(rate) / f64::from(channels);
    (seconds, channels)
}

#[test]
fn mono_mp3_killed_halfway_is_recovered_whole_and_joins() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(uuid::Uuid::new_v4().to_string());
    let config = PersistConfig::new(Format::Mp3Mono, Arc::new(|_| {}));
    let mut sink = ChunkedSink::new(&dir, 123, 0, true, false, config).unwrap();
    let samples = vec![0.1; SAMPLE_RATE as usize];
    for _ in 0..70 {
        sink.write(&samples, &samples).unwrap();
    }
    sink.barrier().unwrap();
    sink.chunk.take();
    sink.archive.take();
    sink.ops.take();
    assert!(sink.persistence.take().unwrap().join().unwrap().is_err());
    drop(sink);
    recover_interrupted_captures(root.path()).unwrap();

    let chunks = list_recovery_chunks(&dir).unwrap();
    assert_eq!(chunks.len(), 2);
    let joined = root.path().join("joined.mp3");
    let mut bytes = std::fs::read(&chunks[0].path).unwrap();
    bytes.extend(std::fs::read(&chunks[1].path).unwrap());
    std::fs::write(&joined, bytes).unwrap();
    let (first, second) = (
        played(Path::new(&chunks[0].path)).0,
        played(Path::new(&chunks[1].path)).0,
    );
    let (whole, channels) = played(&joined);
    assert_eq!(channels, 1);
    assert!(
        (whole - first - second).abs() < 0.2,
        "{whole} {first} {second}"
    );
    let (kept, channels) = played(&dir.join("audio.mp3"));
    assert_eq!(channels, 1);
    assert!((69.0..=70.2).contains(&kept), "{kept}");
}
