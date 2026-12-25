//! Large files (models, fonts) the app fetches once instead of shipping inside the binary.
//!
//! An asset is found, in order: in `TAKEAWAY_ASSETS_DIR` (a local folder for source builds),
//! at its path in the repository (so clones and tests need no network), or in the cache the app
//! configured. Otherwise a background thread downloads it from the configured base URL, checks
//! its SHA-256, resumes after interruptions and retries with backoff until it lands.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::{StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A folder holding assets by their file names; skips both the cache and the network.
pub const OVERRIDE_ENV: &str = "TAKEAWAY_ASSETS_DIR";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't reach {0}; check the connection and try again")]
    Offline(String),
    #[error("download failed with HTTP {0}")]
    Status(u16),
    #[error("the downloaded file doesn't match its checksum")]
    Checksum,
    #[error("{0} isn't downloaded yet")]
    NotReady(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug)]
pub struct Asset {
    /// Name in the cache and under the base URL: `<sha256>.<ext>`, so a new file never
    /// overwrites an old one any release still asks for.
    pub file: &'static str,
    /// Lowercase hex SHA-256 of the whole file.
    pub sha256: &'static str,
    /// Exact length in bytes.
    pub size: u64,
    /// Where the file sits in the repository this binary was built from, if anywhere.
    pub bundled: Option<&'static str>,
}

struct Config {
    cache: PathBuf,
    base_url: String,
}

/// Per-asset state for this process, keyed by file name.
#[derive(Default)]
struct State {
    /// A download thread is running.
    running: HashSet<&'static str>,
    /// The cached copy was hashed and matched.
    verified: HashSet<&'static str>,
    /// A wait already gave up: later callers skip at once until the file lands.
    unavailable: HashSet<&'static str>,
    /// When the last download attempt failed.
    failed_at: HashMap<&'static str, Instant>,
    /// Bytes so far and the total, if known, of a running download.
    bytes: HashMap<&'static str, (u64, Option<u64>)>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE.lock().unwrap_or_else(|poison| poison.into_inner());
    f(guard.get_or_insert_with(State::default))
}

/// Called once at startup by the app; without it only the override and repository copies count.
pub fn configure(cache: PathBuf, base_url: String) {
    let _ = CONFIG.set(Config {
        cache,
        base_url: base_url.trim_end_matches('/').to_string(),
    });
}

/// The client every download uses. It never follows redirects: a sign-in page in front of
/// the file must read as a failed download, not as bytes that then fail the hash forever.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

/// The asset's path if it is already here. Never touches the network.
pub fn locate(asset: &'static Asset) -> Option<PathBuf> {
    let overridden = std::env::var_os(OVERRIDE_ENV).map(|dir| PathBuf::from(dir).join(asset.file));
    if let Some(path) = overridden
        .into_iter()
        .chain(asset.bundled.map(PathBuf::from))
        .find(|path| path.is_file())
    {
        return Some(path);
    }
    let cached = CONFIG.get()?.cache.join(asset.file);
    cache_is_good(asset, &cached).then_some(cached)
}

/// A cached copy must have the right length; its hash is checked once per process. A damaged
/// copy is deleted so the next prefetch fetches it again.
fn cache_is_good(asset: &'static Asset, path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() == asset.size && state(|state| state.verified.contains(asset.file)) {
        return true;
    }
    let good = meta.len() == asset.size && sha256_sync(path).ok().as_deref() == Some(asset.sha256);
    if good {
        state(|state| state.verified.insert(asset.file));
    } else {
        tracing::warn!(asset = asset.file, "asset_cache_damaged");
        let _ = std::fs::remove_file(path);
    }
    good
}

/// Starts downloading in the background unless the asset is here or already on its way.
pub fn prefetch(asset: &'static Asset) {
    let Some(config) = CONFIG.get() else {
        return;
    };
    if locate(asset).is_some() || !state(|state| state.running.insert(asset.file)) {
        return;
    }
    let url = format!("{}/{}", config.base_url, asset.file);
    let dest = config.cache.join(asset.file);
    let spawned = std::thread::Builder::new()
        .name("asset-download".into())
        .spawn(move || {
            download_with_retry(asset, &url, &dest);
            state(|state| {
                state.bytes.remove(asset.file);
                state.running.remove(asset.file)
            });
        });
    if spawned.is_err() {
        state(|state| state.running.remove(asset.file));
    }
}

/// The asset's path, starting its download if needed and waiting up to `timeout` for it.
/// Gives up early when a download attempt fails meanwhile (offline, refused), and once one wait
/// has given up, later ones return at once until the file arrives. Blocks: call it off async
/// executors.
pub fn wait(asset: &'static Asset, timeout: Duration) -> Result<PathBuf> {
    prefetch(asset);
    let started = Instant::now();
    let deadline = started + timeout;
    loop {
        if let Some(path) = locate(asset) {
            state(|state| state.unavailable.remove(asset.file));
            return Ok(path);
        }
        let failed_since = state(|state| {
            state.unavailable.contains(asset.file)
                || state
                    .failed_at
                    .get(asset.file)
                    .is_some_and(|at| *at >= started)
        });
        if failed_since || Instant::now() >= deadline || CONFIG.get().is_none() {
            state(|state| state.unavailable.insert(asset.file));
            tracing::warn!(asset = asset.file, "asset_not_ready");
            return Err(Error::NotReady(asset.file));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// How far a running download of this asset has got, in percent. `None` when none is running;
/// 0 until the size is known.
pub fn progress_percent(asset: &'static Asset) -> Option<u8> {
    state(|state| {
        if !state.running.contains(asset.file) {
            return None;
        }
        let (done, total) = state.bytes.get(asset.file).copied().unwrap_or((0, None));
        let total = total.unwrap_or(asset.size).max(1);
        Some((done.min(total) * 100 / total) as u8)
    })
}

fn download_with_retry(asset: &'static Asset, url: &str, dest: &Path) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let client = client();
    let mut backoff = Duration::from_secs(5);
    loop {
        match runtime.block_on(fetch(&client, url, asset, dest, |done, total| {
            state(|state| state.bytes.insert(asset.file, (done, total)));
        })) {
            Ok(_) => {
                tracing::info!(asset = asset.file, "asset_downloaded");
                return;
            }
            Err(error) => {
                state(|state| state.failed_at.insert(asset.file, Instant::now()));
                tracing::warn!(asset = asset.file, %error, "asset_download_failed");
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(600));
            }
        }
    }
}

/// Returns `dest` holding the verified file, downloading (or resuming) it from `url` if needed.
/// `progress` gets (bytes so far, total if known). Use [`client`], which doesn't follow
/// redirects. The caller serialises calls per `dest`.
pub async fn fetch(
    client: &reqwest::Client,
    url: &str,
    asset: &Asset,
    dest: &Path,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf> {
    if sha256_file(dest).await.ok().as_deref() == Some(asset.sha256) {
        return Ok(dest.to_path_buf());
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let partial = dest.with_extension("part");
    let mut have = tokio::fs::metadata(&partial).await.map_or(0, |m| m.len());
    // Nothing left to ask for: a Range past the end would only ever get 416.
    if have >= asset.size {
        if have == asset.size && sha256_file(&partial).await? == asset.sha256 {
            return publish(&partial, dest).await;
        }
        tokio::fs::remove_file(&partial).await?;
        have = 0;
    }

    let mut request = client.get(url);
    if have > 0 {
        request = request.header(header::RANGE, format!("bytes={have}-"));
    }
    let response = request
        .send()
        .await
        .map_err(|_| Error::Offline(url.into()))?;
    if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        // The partial file doesn't match what the server has: start over next time.
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(Error::Status(416));
    }
    let resumed = response.status() == StatusCode::PARTIAL_CONTENT;
    if !resumed && response.status() != StatusCode::OK {
        return Err(Error::Status(response.status().as_u16()));
    }
    // A server that ignores Range sends the whole file again: start over.
    let start = if resumed { have } else { 0 };
    let total = response.content_length().map(|len| len + start);
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(&partial)
        .await?;
    let mut done = start;
    progress(done, total);
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| Error::Offline(url.into()))?;
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        progress(done, total);
    }
    file.flush().await?;
    drop(file);

    if sha256_file(&partial).await? != asset.sha256 {
        // Bad bytes can't be resumed into good ones.
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(Error::Checksum);
    }
    publish(&partial, dest).await
}

/// Flushes the verified bytes to disk before the rename makes them the cached copy.
async fn publish(partial: &Path, dest: &Path) -> Result<PathBuf> {
    // Windows refuses to flush a handle that can't write.
    tokio::fs::OpenOptions::new()
        .write(true)
        .open(partial)
        .await?
        .sync_all()
        .await?;
    tokio::fs::rename(partial, dest).await?;
    Ok(dest.to_path_buf())
}

fn sha256_sync(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const BODY: &[u8] = b"model bytes that matter";

    fn asset(sha256: String) -> &'static Asset {
        Box::leak(Box::new(Asset {
            file: "m.onnx",
            sha256: Box::leak(sha256.into_boxed_str()),
            size: BODY.len() as u64,
            bundled: None,
        }))
    }

    #[test]
    fn a_running_download_reports_its_percent_and_a_finished_one_none() {
        let asset: &'static Asset = Box::leak(Box::new(Asset {
            file: "progress-test.onnx",
            sha256: "",
            size: 200,
            bundled: None,
        }));
        assert_eq!(progress_percent(asset), None);
        state(|state| state.running.insert(asset.file));
        assert_eq!(progress_percent(asset), Some(0));
        state(|state| state.bytes.insert(asset.file, (50, Some(200))));
        assert_eq!(progress_percent(asset), Some(25));
        state(|state| {
            state.bytes.remove(asset.file);
            state.running.remove(asset.file)
        });
        assert_eq!(progress_percent(asset), None);
    }

    fn body_asset() -> &'static Asset {
        asset(hex(&Sha256::digest(BODY)))
    }

    fn url(server: &MockServer) -> String {
        format!("{}/m.onnx", server.uri())
    }

    async fn serve(status: u16, body: &[u8]) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status).set_body_bytes(body))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn downloads_verifies_and_then_stays_offline() {
        let server = serve(200, BODY).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.onnx");
        let asset = body_asset();

        fetch(&client(), &url(&server), asset, &dest, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), BODY);
        // Once verified it is used as is, with nothing to reach.
        fetch(
            &client(),
            "http://127.0.0.1:9/m.onnx",
            asset,
            &dest,
            |_, _| {},
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn resumes_from_the_partial_file() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("range", "bytes=6-"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(&BODY[6..]))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.onnx");
        std::fs::write(dest.with_extension("part"), &BODY[..6]).unwrap();

        let mut last = (0, None);
        fetch(
            &client(),
            &url(&server),
            body_asset(),
            &dest,
            |done, total| last = (done, total),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), BODY);
        assert_eq!(last, (BODY.len() as u64, Some(BODY.len() as u64)));
    }

    #[tokio::test]
    async fn a_416_deletes_the_partial_file_and_the_next_try_starts_over() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("range", "bytes=6-"))
            .respond_with(ResponseTemplate::new(416))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.onnx");
        let partial = dest.with_extension("part");
        std::fs::write(&partial, b"stale!").unwrap();

        let error = fetch(&client(), &url(&server), body_asset(), &dest, |_, _| {})
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Status(416)));
        assert!(!partial.exists());
        fetch(&client(), &url(&server), body_asset(), &dest, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), BODY);
    }

    #[tokio::test]
    async fn a_complete_partial_file_is_published_and_a_too_long_one_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.onnx");
        // Complete: no request at all.
        std::fs::write(dest.with_extension("part"), BODY).unwrap();
        fetch(
            &client(),
            "http://127.0.0.1:9/m.onnx",
            body_asset(),
            &dest,
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), BODY);

        let server = serve(200, BODY).await;
        let other = dir.path().join("n.onnx");
        let mut long = BODY.to_vec();
        long.extend_from_slice(b"extra");
        std::fs::write(other.with_extension("part"), long).unwrap();
        fetch(&client(), &url(&server), body_asset(), &other, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), BODY);
    }

    #[tokio::test]
    async fn a_redirect_is_a_failed_download_not_a_page_to_hash() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/login", "https://example.com"))
                    .set_body_string("<html>sign in</html>"),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.onnx");
        let error = fetch(&client(), &url(&server), body_asset(), &dest, |_, _| {})
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Status(302)), "{error}");
        assert!(!dest.with_extension("part").exists());
    }

    #[tokio::test]
    async fn rejects_wrong_bytes_and_keeps_nothing() {
        let server = serve(200, b"tampered".as_slice()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.onnx");
        let error = fetch(&client(), &url(&server), body_asset(), &dest, |_, _| {})
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Checksum));
        assert!(!dest.exists() && !dest.with_extension("part").exists());
    }

    #[tokio::test]
    async fn offline_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let error = fetch(
            &client(),
            "http://127.0.0.1:9/m.onnx",
            asset("00".into()),
            &dir.path().join("m.onnx"),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(error, Error::Offline(_)), "{error}");
    }

    #[test]
    fn a_damaged_cache_copy_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.onnx");
        let asset = body_asset();
        std::fs::write(&path, b"short").unwrap();
        assert!(!cache_is_good(asset, &path));
        assert!(!path.exists());
        let mut flipped = BODY.to_vec();
        flipped[0] ^= 1;
        std::fs::write(&path, flipped).unwrap();
        assert!(!cache_is_good(asset, &path));
        assert!(!path.exists());
        std::fs::write(&path, BODY).unwrap();
        assert!(cache_is_good(asset, &path));
    }

    #[test]
    fn a_repository_copy_is_found_without_any_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repo.onnx");
        std::fs::write(&path, BODY).unwrap();
        let bundled: &'static str = Box::leak(path.to_string_lossy().into_owned().into_boxed_str());
        let asset: &'static Asset = Box::leak(Box::new(Asset {
            file: "absent.onnx",
            sha256: "00",
            size: 0,
            bundled: Some(bundled),
        }));
        assert_eq!(wait(asset, Duration::ZERO).unwrap(), path);
        let missing: &'static Asset = Box::leak(Box::new(Asset {
            file: "absent.onnx",
            sha256: "00",
            size: 0,
            bundled: Some("/nonexistent/repo.onnx"),
        }));
        assert!(matches!(
            wait(missing, Duration::ZERO),
            Err(Error::NotReady("absent.onnx"))
        ));
    }
}

#[cfg(test)]
mod background {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn leak(file: &'static str, body: &[u8]) -> &'static Asset {
        Box::leak(Box::new(Asset {
            file,
            sha256: Box::leak(hex(&Sha256::digest(body)).into_boxed_str()),
            size: body.len() as u64,
            bundled: None,
        }))
    }

    // The only test that calls configure(): CONFIG is process-wide.
    #[tokio::test(flavor = "multi_thread")]
    async fn background_download_lands_and_a_failing_one_is_given_up_fast_and_remembered() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bg.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"speaker model".as_slice()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/gone.onnx"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "https://example.com/"),
            )
            .mount(&server)
            .await;
        let cache = tempfile::tempdir().unwrap();
        configure(cache.path().to_path_buf(), format!("{}/", server.uri()));

        let good = leak("bg.onnx", b"speaker model");
        let path = tokio::task::spawn_blocking(move || wait(good, Duration::from_secs(10)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(path, cache.path().join("bg.onnx"));
        assert_eq!(std::fs::read(path).unwrap(), b"speaker model");

        // A refused download ends the wait as soon as it fails, not at the timeout,
        let gone = leak("gone.onnx", b"never");
        let started = Instant::now();
        let first = tokio::task::spawn_blocking(move || wait(gone, Duration::from_secs(30)))
            .await
            .unwrap();
        assert!(matches!(first, Err(Error::NotReady("gone.onnx"))));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // and the next caller doesn't wait at all.
        let again = Instant::now();
        assert!(wait(gone, Duration::from_secs(30)).is_err());
        assert!(again.elapsed() < Duration::from_millis(100));
    }
}
