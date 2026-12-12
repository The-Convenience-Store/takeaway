use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use desktop_runtime::Result;
use takeaway_local_model::{AppleSpeechModel, LocalModel, SoniqoModel};

use super::failure;

pub const UNAVAILABLE_ON_PLATFORM: &str = "Unavailable on this platform";

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadStatus {
    Downloading(u8),
    Completed,
    Failed(String),
}

pub struct ModelService {
    /// Download progress seen by the last `state` read, for the app toast.
    progress: Mutex<HashMap<LocalModel, DownloadStatus>>,
    capture_active: Arc<dyn Fn() -> bool + Send + Sync>,
}

#[derive(Clone, Debug)]
pub struct ModelState {
    pub model: LocalModel,
    pub installed: bool,
    pub in_use: bool,
    pub progress: Option<DownloadStatus>,
    /// Why this model can't be downloaded or started here, if it can't.
    pub unavailable: Option<&'static str>,
}

impl Default for ModelService {
    fn default() -> Self {
        Self {
            progress: Mutex::new(HashMap::new()),
            capture_active: Arc::new(|| false),
        }
    }
}

impl ModelService {
    pub fn with_capture_active(
        mut self,
        capture_active: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        self.capture_active = capture_active;
        self
    }

    pub fn is_in_process_busy(&self, _model: &LocalModel) -> bool {
        (self.capture_active)()
    }

    pub fn registry() -> Vec<LocalModel> {
        vec![
            LocalModel::Soniqo(SoniqoModel::ParakeetBatch),
            LocalModel::AppleSpeech(AppleSpeechModel::Default),
        ]
    }

    /// Models downloading, with their percentage, for the app toast.
    pub fn active_downloads(&self) -> Vec<(String, u8)> {
        let mut downloads = self
            .progress
            .lock()
            .map(|progress| {
                progress
                    .iter()
                    .filter_map(|(model, status)| match status {
                        DownloadStatus::Downloading(percent) => {
                            Some((model.display_name(), *percent))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        downloads.sort();
        downloads
    }

    pub fn resolve(key: &str) -> Result<LocalModel> {
        // Older builds offered the streaming model; batch runs always used the batch one.
        let key = if key == SoniqoModel::ParakeetStreaming.as_str() {
            SoniqoModel::ParakeetBatch.as_str()
        } else {
            key
        };
        Self::registry()
            .into_iter()
            .find(|m| m.cli_name() == key)
            .ok_or_else(|| failure("Unknown or unsupported model"))
    }

    pub fn unavailable(&self, model: &LocalModel) -> Option<&'static str> {
        (!model.is_available_on_current_platform()).then_some(UNAVAILABLE_ON_PLATFORM)
    }

    fn ensure_available(&self, model: &LocalModel) -> Result<()> {
        match self.unavailable(model) {
            Some(_) => Err(failure(
                "This model requires Apple Silicon; choose a cloud transcription provider on this platform",
            )),
            None => Ok(()),
        }
    }

    pub async fn state(&self, model: LocalModel) -> Result<ModelState> {
        let unavailable = self.unavailable(&model);
        if unavailable.is_some() {
            return Ok(ModelState {
                model,
                installed: false,
                in_use: false,
                progress: None,
                unavailable,
            });
        }
        let (installed, progress) = match model.clone() {
            LocalModel::Soniqo(native) => {
                let state = tokio::task::spawn_blocking(move || {
                    takeaway_transcribe_soniqo::model_download_state(native)
                })
                .await
                .map_err(failure)?
                .map_err(failure)?;
                (
                    state.status == "ready",
                    download_status(&state.status, state.progress_percent, state.error),
                )
            }
            LocalModel::AppleSpeech(_) => {
                match tokio::task::spawn_blocking(|| {
                    takeaway_transcribe_speechanalyzer::settings_locale().and_then(|locale| {
                        takeaway_transcribe_speechanalyzer::model_download_state(&locale)
                    })
                })
                .await
                .map_err(failure)?
                {
                    Ok(state) => (
                        state.status == "ready",
                        download_status(&state.status, state.progress_percent, state.error),
                    ),
                    Err(
                        error
                        @ takeaway_transcribe_speechanalyzer::Error::NoSupportedSystemLanguage,
                    ) => (false, Some(DownloadStatus::Failed(error.to_string()))),
                    Err(error) => return Err(failure(error)),
                }
            }
        };
        if let Ok(mut seen) = self.progress.lock() {
            match &progress {
                Some(status) => seen.insert(model.clone(), status.clone()),
                None => seen.remove(&model),
            };
        }
        Ok(ModelState {
            in_use: self.is_in_process_busy(&model),
            progress,
            model,
            installed,
            unavailable,
        })
    }

    pub async fn download(&self, model: LocalModel) -> Result<()> {
        self.ensure_available(&model)?;
        match model {
            LocalModel::Soniqo(native) => tokio::task::spawn_blocking(move || {
                takeaway_transcribe_soniqo::start_model_download(native)
            })
            .await
            .map_err(failure)?
            .map_err(failure),
            LocalModel::AppleSpeech(_) => tokio::task::spawn_blocking(|| {
                takeaway_transcribe_speechanalyzer::settings_locale().and_then(|locale| {
                    takeaway_transcribe_speechanalyzer::start_model_download(&locale)
                })
            })
            .await
            .map_err(failure)?
            .map_err(failure),
        }
    }

    pub async fn cancel(&self, model: LocalModel) -> Result<()> {
        if self.is_in_process_busy(&model) {
            return Err(failure(
                "Finish the active recording before changing or resetting this model",
            ));
        }
        match model {
            LocalModel::Soniqo(native) => {
                tokio::task::spawn_blocking(move || takeaway_transcribe_soniqo::reset_model(native))
                    .await
                    .map_err(failure)?
                    .map_err(failure)
            }
            LocalModel::AppleSpeech(_) => tokio::task::spawn_blocking(|| {
                takeaway_transcribe_speechanalyzer::settings_locale()
                    .and_then(|locale| takeaway_transcribe_speechanalyzer::release_locale(&locale))
            })
            .await
            .map_err(failure)?
            .map_err(failure),
        }
    }

    pub async fn delete(&self, model: LocalModel) -> Result<()> {
        if self.is_in_process_busy(&model) {
            return Err(failure(
                "Finish the active recording before deleting this model",
            ));
        }
        self.cancel(model.clone()).await?;
        match model {
            LocalModel::Soniqo(native) => tokio::task::spawn_blocking(move || {
                takeaway_transcribe_soniqo::delete_model(native)
            })
            .await
            .map_err(failure)?
            .map_err(failure),
            LocalModel::AppleSpeech(_) => Ok(()),
        }
    }

    /// Soniqo and Apple Speech transcribe in process, so starting one only checks
    /// availability and download state and returns the local pseudo-URL.
    pub async fn start(&self, model: LocalModel) -> Result<String> {
        self.ensure_available(&model)?;
        if !self.state(model.clone()).await?.installed {
            return Err(failure(
                "Download the model in Manage local models before starting it",
            ));
        }
        Ok(match model {
            LocalModel::Soniqo(_) => takeaway_transcribe_soniqo::LOCAL_BASE_URL,
            LocalModel::AppleSpeech(_) => takeaway_transcribe_speechanalyzer::LOCAL_BASE_URL,
        }
        .into())
    }
}

fn download_status(
    status: &str,
    percent: Option<u8>,
    error: Option<String>,
) -> Option<DownloadStatus> {
    match status {
        "ready" => Some(DownloadStatus::Completed),
        "downloading" => Some(DownloadStatus::Downloading(percent.unwrap_or(0))),
        _ => error.map(DownloadStatus::Failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn soniqo_batch_start_checks_availability_without_opening_live_session() {
        let service = ModelService::default();
        let batch = LocalModel::Soniqo(takeaway_local_model::SoniqoModel::ParakeetBatch);
        match service.start(batch.clone()).await {
            Ok(url) => assert_eq!(url, takeaway_transcribe_soniqo::LOCAL_BASE_URL),
            Err(error) => {
                let message = error.to_string();
                assert!(
                    !message.contains("realtime transcription"),
                    "batch start should not require realtime capability: {message}"
                );
                if batch.is_available_on_current_platform() {
                    assert!(
                        message.contains("Download"),
                        "unexpected error on supported platform: {message}"
                    );
                } else {
                    assert!(
                        message.contains("Apple Silicon"),
                        "unexpected error on unsupported platform: {message}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn in_process_model_delete_and_cancel_reject_while_capture_is_active() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let capturing = Arc::new(AtomicBool::new(true));
        let capture_flag = capturing.clone();
        let service = ModelService::default()
            .with_capture_active(Arc::new(move || capture_flag.load(Ordering::SeqCst)));

        let soniqo = LocalModel::Soniqo(takeaway_local_model::SoniqoModel::ParakeetBatch);
        let apple_speech = LocalModel::AppleSpeech(takeaway_local_model::AppleSpeechModel::Default);
        for model in [soniqo.clone(), apple_speech.clone()] {
            let delete_err = service.delete(model.clone()).await.unwrap_err().to_string();
            assert!(delete_err.contains("recording"), "{delete_err}");
            let cancel_err = service.cancel(model.clone()).await.unwrap_err().to_string();
            assert!(cancel_err.contains("recording"), "{cancel_err}");
            if model.is_available_on_current_platform() {
                assert!(service.state(model.clone()).await.unwrap().in_use);
            }
        }

        capturing.store(false, Ordering::SeqCst);
        for model in [soniqo, apple_speech] {
            if model.is_available_on_current_platform() {
                assert!(!service.state(model).await.unwrap().in_use);
            }
        }
    }
}
