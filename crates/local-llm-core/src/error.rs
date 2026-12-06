#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    TakeawayFileError(#[from] takeaway_file::Error),
    #[error(transparent)]
    IoError(#[from] std::io::Error),
    #[error(transparent)]
    LmStudioError(#[from] takeaway_lmstudio::Error),
    #[error("Model not downloaded")]
    ModelNotDownloaded,
    #[error("Other error: {0}")]
    Other(String),
}
