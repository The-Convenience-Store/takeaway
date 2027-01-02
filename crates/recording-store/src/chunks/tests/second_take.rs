use super::*;

static SECOND_TAKE_SYNCS: AtomicUsize = AtomicUsize::new(0);

fn fail_second_take_syncs(file: &File) -> std::io::Result<()> {
    if SECOND_TAKE_SYNCS.fetch_add(1, Ordering::SeqCst) < 3 {
        Err(std::io::Error::other("temporary sync failure"))
    } else {
        file.sync_all()
    }
}

#[test]
fn a_storage_error_in_a_second_recording_keeps_the_first_ones_audio() {
    let dir = tempfile::tempdir().unwrap();
    let samples = vec![0.1; SAMPLE_RATE as usize];
    let take = |mut sink: ChunkedSink| {
        for _ in 0..3 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();
        sink.finish().unwrap();
        std::fs::read(dir.path().join("audio.mp3")).unwrap()
    };
    let first = take(new_sink(dir.path(), 123, 0, true).unwrap());
    let mut config = test_config();
    config.sync = fail_second_take_syncs;
    let both = take(ChunkedSink::new(dir.path(), 456, 3_000, true, false, config).unwrap());
    assert!(
        SECOND_TAKE_SYNCS.load(Ordering::SeqCst) > 3,
        "the retry ran"
    );
    assert!(both.len() > first.len() && both.starts_with(&first));
}
