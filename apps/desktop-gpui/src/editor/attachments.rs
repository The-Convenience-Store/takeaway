use std::{
    collections::HashMap,
    fs::OpenOptions,
    future::Future,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use desktop_runtime::{CancellationToken, RuntimeHandle, ServiceError, SessionId};
use serde_json::json;
use sha2::{Digest, Sha256};
use takeaway_db_execute::TransactionStatement;
use takeaway_fs_sync_core::FsSyncCore;

pub const MAX_BYTES: u64 = 512 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 64 * 1024;
const CACHE_LIMIT: usize = 128;
const MAX_CONCURRENT_RESOLVES: usize = 3;

static IMPORT_GATES: OnceLock<Mutex<HashMap<PathBuf, GateEntry>>> = OnceLock::new();

enum GateEntry {
    Paused(Arc<ImportGate>),
    Unpaused(Weak<ImportGate>),
}

struct ImportGateState {
    paused: bool,
    active: usize,
    cancel: CancellationToken,
}

struct ImportGate {
    state: Mutex<ImportGateState>,
    drained: tokio::sync::Notify,
    resolve_slots: Arc<tokio::sync::Semaphore>,
}

impl ImportGate {
    fn new(paused: bool) -> Self {
        let cancel = CancellationToken::new();
        if paused {
            cancel.cancel();
        }
        Self {
            state: Mutex::new(ImportGateState {
                paused,
                active: 0,
                cancel,
            }),
            drained: tokio::sync::Notify::new(),
            resolve_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_RESOLVES)),
        }
    }

    fn admit(self: &Arc<Self>) -> Option<(ImportGuard, CancellationToken)> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.paused {
            return None;
        }
        state.active += 1;
        let cancel = state.cancel.clone();
        Some((
            ImportGuard {
                gate: Arc::clone(self),
            },
            cancel,
        ))
    }

    fn pause(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.paused = true;
        state.cancel.cancel();
    }

    fn resume(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.paused = false;
        state.cancel = CancellationToken::new();
    }

    async fn wait_drained(&self) {
        loop {
            let notified = self.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .active
                == 0
            {
                return;
            }
            notified.await;
        }
    }
}

struct ImportGuard {
    gate: Arc<ImportGate>,
}

impl Drop for ImportGuard {
    fn drop(&mut self) {
        let drained = {
            let mut state = self
                .gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.active = state.active.saturating_sub(1);
            state.active == 0
        };
        if drained {
            self.gate.drained.notify_waiters();
        }
    }
}

#[derive(Clone)]
struct CombinedCancel {
    primary: CancellationToken,
    secondary: CancellationToken,
}

impl CombinedCancel {
    fn is_cancelled(&self) -> bool {
        self.primary.is_cancelled() || self.secondary.is_cancelled()
    }

    async fn cancelled(&self) {
        tokio::select! {
            _ = self.primary.cancelled() => {}
            _ = self.secondary.cancelled() => {}
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct CatalogAttachment {
    row_id: String,
    name: String,
    mime: String,
    size: u64,
    local_id: String,
    updated_at: String,
    local_availability: String,
}

enum RecheckStep {
    /// The attachment's file, or `None` when the vault does not hold it.
    Resolved(Option<AttachmentPreview>),
    Retry,
}

#[cfg(test)]
type StageBarrier = (
    std::sync::mpsc::Sender<PathBuf>,
    tokio::sync::oneshot::Receiver<()>,
);

fn import_gates() -> &'static Mutex<HashMap<PathBuf, GateEntry>> {
    IMPORT_GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn normalize_vault_key(vault: &Path) -> PathBuf {
    let mut existing = vault;
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return vault.to_path_buf();
        };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return vault.to_path_buf();
        };
        existing = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
    }
    let mut canonical = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    for component in tail.into_iter().rev() {
        canonical.push(component);
    }
    canonical
}

fn gate_for_vault(vault: &Path) -> Arc<ImportGate> {
    let key = normalize_vault_key(vault);
    let mut map = import_gates()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    map.retain(|_, entry| match entry {
        GateEntry::Paused(_) => true,
        GateEntry::Unpaused(weak) => weak.strong_count() > 0,
    });
    match map.get(&key) {
        Some(GateEntry::Paused(gate)) => Arc::clone(gate),
        Some(GateEntry::Unpaused(weak)) => {
            if let Some(gate) = weak.upgrade() {
                return gate;
            }
            let gate = Arc::new(ImportGate::new(false));
            map.insert(key, GateEntry::Unpaused(Arc::downgrade(&gate)));
            gate
        }
        None => {
            let gate = Arc::new(ImportGate::new(false));
            map.insert(key, GateEntry::Unpaused(Arc::downgrade(&gate)));
            gate
        }
    }
}

enum Source {
    File(PathBuf),
    Bytes {
        name: String,
        bytes: Vec<u8>,
    },
    #[cfg(test)]
    Reader {
        name: String,
        open: Box<dyn FnOnce() -> std::io::Result<Box<dyn Read + Send>> + Send>,
    },
}

type ReadyAttachmentCache = Arc<Mutex<HashMap<(SessionId, String), AttachmentPreview>>>;

#[derive(Clone)]
pub struct AttachmentService {
    runtime: RuntimeHandle,
    vault: Arc<PathBuf>,
    ready_cache: ReadyAttachmentCache,
    import_gate: Arc<ImportGate>,
    resolve_slots: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone)]
pub struct AttachmentPreview {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub path: Arc<PathBuf>,
}

/// The preview, unless it is a picture that must not be drawn.
pub(super) fn shown(preview: AttachmentPreview) -> Result<AttachmentPreview, String> {
    if preview.mime.starts_with("image/")
        && std::fs::read(preview.path.as_ref()).is_ok_and(|bytes| !drawable(&bytes))
    {
        return Err("This picture is damaged and cannot be shown".into());
    }
    Ok(preview)
}

/// False for a GIF that is cut off or ends wrongly: the picture loader never finishes one.
pub(crate) fn drawable(bytes: &[u8]) -> bool {
    !bytes.starts_with(b"GIF8") || whole_gif(bytes).is_some()
}

/// Walks the blocks of a GIF to its end byte, without decoding any picture.
fn whole_gif(bytes: &[u8]) -> Option<()> {
    let colours = |flags: u8| match flags & 0x80 {
        0 => 0,
        _ => 3 << ((flags & 7) + 1),
    };
    let skip_blocks = |mut at: usize| loop {
        let length = usize::from(*bytes.get(at)?);
        at += 1 + length;
        if length == 0 {
            return Some(at);
        }
    };
    let mut at = 13 + colours(*bytes.get(10)?);
    loop {
        at = match *bytes.get(at)? {
            0x3B => return Some(()),
            0x21 => skip_blocks(at + 2)?,
            0x2C => skip_blocks(at + 11 + colours(*bytes.get(at + 9)?))?,
            _ => return None,
        };
    }
}

fn failure(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::Failed(error.to_string().into())
}

struct PartialFileGuard(Option<PathBuf>);

impl PartialFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartialFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn sanitize_filename(filename: &str) -> Result<String, ServiceError> {
    let clean = Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| failure("Invalid filename"))?;
    if clean.is_empty() || clean.contains(['/', '\\', '\0']) || matches!(clean, "." | "..") {
        return Err(failure("Invalid filename"));
    }
    Ok(clean.to_owned())
}

fn create_unique_file(
    dir: &Path,
    safe_filename: &str,
) -> Result<(std::fs::File, PathBuf, String), ServiceError> {
    let path = Path::new(safe_filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(safe_filename);
    let extension = path.extension().and_then(|e| e.to_str());
    let mut counter = 0usize;
    loop {
        let candidate_name = if counter == 0 {
            safe_filename.to_owned()
        } else {
            match extension {
                Some(ext) => format!("{stem} {counter}.{ext}"),
                None => format!("{stem} {counter}"),
            }
        };
        let candidate_path = dir.join(&candidate_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate_path)
        {
            Ok(file) => return Ok((file, candidate_path, candidate_name)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => counter += 1,
            Err(error) => return Err(failure(error)),
        }
    }
}

fn save_reader_streaming(
    vault: &Path,
    session_id: &str,
    name: String,
    input: &mut dyn Read,
    max_bytes: u64,
    cancel: &CombinedCancel,
) -> Result<(AttachmentPreview, String), ServiceError> {
    if cancel.is_cancelled() {
        return Err(ServiceError::Cancelled);
    }
    let safe_name = sanitize_filename(&name)?;

    let core = FsSyncCore::new(vault.to_path_buf());
    let session_dir = core.resolve_session_dir(session_id).map_err(failure)?;
    let attachments_dir = session_dir.join("attachments");
    std::fs::create_dir_all(&attachments_dir).map_err(failure)?;

    let (mut output, dest_path, final_filename) = create_unique_file(&attachments_dir, &safe_name)?;
    let mut guard = PartialFileGuard::new(dest_path.clone());
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; COPY_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        if cancel.is_cancelled() {
            return Err(ServiceError::Cancelled);
        }
        let read = input.read(&mut buffer).map_err(failure)?;
        if read == 0 {
            break;
        }
        total_bytes = total_bytes
            .checked_add(read as u64)
            .ok_or_else(|| failure("Attachment size overflow"))?;
        if total_bytes > max_bytes {
            return Err(failure("Attachments must be smaller than 512 MB"));
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read]).map_err(failure)?;
    }

    output.sync_all().map_err(failure)?;
    guard.disarm();

    let checksum = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mime = mime_guess::from_path(&name)
        .first_or_octet_stream()
        .to_string();
    Ok((
        AttachmentPreview {
            id: final_filename,
            name,
            mime,
            size: total_bytes,
            path: Arc::new(dest_path),
        },
        checksum,
    ))
}

fn save_file_streaming(
    vault: &Path,
    session_id: &str,
    source: &Path,
    max_bytes: u64,
    cancel: &CombinedCancel,
) -> Result<(AttachmentPreview, String), ServiceError> {
    if cancel.is_cancelled() {
        return Err(ServiceError::Cancelled);
    }
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| failure("Invalid filename"))?
        .to_owned();
    let mut input = std::fs::File::open(source).map_err(failure)?;
    let metadata = input.metadata().map_err(failure)?;
    if !metadata.is_file() {
        return Err(failure("Attachment source must be a regular file"));
    }
    if metadata.len() > max_bytes {
        return Err(failure("Attachments must be smaller than 512 MB"));
    }
    save_reader_streaming(vault, session_id, name, &mut input, max_bytes, cancel)
}

impl AttachmentService {
    pub fn new(runtime: RuntimeHandle, vault: PathBuf) -> Self {
        let import_gate = gate_for_vault(&vault);
        Self {
            runtime,
            vault: Arc::new(vault),
            ready_cache: Arc::new(Mutex::new(HashMap::new())),
            resolve_slots: Arc::clone(&import_gate.resolve_slots),
            import_gate,
        }
    }

    /// Blocks new attachment imports for `vault`, cancels already-admitted imports, and returns a
    /// barrier that resolves only after every in-flight import worker and its DB write/cleanup
    /// have completely drained.
    pub fn pause_imports(vault: &Path) -> impl Future<Output = ()> + Send + 'static {
        let key = normalize_vault_key(vault);
        let gate = {
            let mut map = import_gates()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let gate = match map.get(&key) {
                Some(GateEntry::Paused(gate)) => Arc::clone(gate),
                Some(GateEntry::Unpaused(weak)) => weak
                    .upgrade()
                    .unwrap_or_else(|| Arc::new(ImportGate::new(true))),
                None => Arc::new(ImportGate::new(true)),
            };
            gate.pause();
            map.insert(key, GateEntry::Paused(Arc::clone(&gate)));
            gate
        };
        async move {
            gate.wait_drained().await;
        }
    }

    /// Re-enables attachment imports for `vault` after `pause_imports`.
    pub fn resume_imports(vault: &Path) {
        let key = normalize_vault_key(vault);
        let mut map = import_gates()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(entry) = map.get(&key) else {
            return;
        };
        let gate = match entry {
            GateEntry::Paused(gate) => Arc::clone(gate),
            GateEntry::Unpaused(weak) => match weak.upgrade() {
                Some(gate) => gate,
                None => {
                    map.remove(&key);
                    return;
                }
            },
        };
        gate.resume();
        let weak = Arc::downgrade(&gate);
        map.remove(&key);
        drop(gate);
        if weak.strong_count() > 0 {
            map.insert(key, GateEntry::Unpaused(weak));
        }
    }

    #[cfg(test)]
    pub(crate) async fn import_reader_for_test(
        &self,
        session: SessionId,
        name: String,
        open: Box<dyn FnOnce() -> std::io::Result<Box<dyn Read + Send>> + Send>,
    ) -> Result<AttachmentPreview, String> {
        self.import_source_with_max_bytes_inner(
            session,
            Source::Reader { name, open },
            MAX_BYTES,
            None,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn import_bytes_with_stage_barrier_for_test(
        &self,
        session: SessionId,
        name: String,
        bytes: Vec<u8>,
        staged_tx: std::sync::mpsc::Sender<PathBuf>,
        release_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<AttachmentPreview, String> {
        self.import_source_with_max_bytes_inner(
            session,
            Source::Bytes { name, bytes },
            MAX_BYTES,
            Some((staged_tx, release_rx)),
        )
        .await
    }

    pub(crate) fn vault(&self) -> &Path {
        self.vault.as_ref()
    }

    pub async fn import(
        &self,
        session: SessionId,
        source: PathBuf,
    ) -> Result<AttachmentPreview, String> {
        self.import_source_with_max_bytes(session, Source::File(source), MAX_BYTES)
            .await
    }

    pub async fn import_bytes(
        &self,
        session: SessionId,
        name: String,
        bytes: Vec<u8>,
    ) -> Result<AttachmentPreview, String> {
        self.import_source_with_max_bytes(session, Source::Bytes { name, bytes }, MAX_BYTES)
            .await
    }

    async fn import_source_with_max_bytes(
        &self,
        session: SessionId,
        source: Source,
        max_bytes: u64,
    ) -> Result<AttachmentPreview, String> {
        #[cfg(test)]
        {
            self.import_source_with_max_bytes_inner(session, source, max_bytes, None)
                .await
        }
        #[cfg(not(test))]
        {
            self.import_source_with_max_bytes_inner(session, source, max_bytes)
                .await
        }
    }

    async fn import_source_with_max_bytes_inner(
        &self,
        session: SessionId,
        source: Source,
        max_bytes: u64,
        #[cfg(test)] stage_barrier: Option<StageBarrier>,
    ) -> Result<AttachmentPreview, String> {
        let Some((import_guard, pause_cancel)) = self.import_gate.admit() else {
            return Err(ServiceError::Busy.to_string());
        };
        let vault = self.vault.clone();
        // Run file I/O, SHA-256 hashing, and fsync on a service worker outside the sequential
        // database queue so large imports never stall unrelated note reads or saves.
        self.runtime
            .service(move |services| async move {
                let _import_guard = import_guard;
                let cancel = CombinedCancel {
                    primary: services.shutdown_requested.clone(),
                    secondary: pause_cancel,
                };
                let worker_session = session.clone();
                let worker_vault = vault.clone();
                let worker_cancel = cancel.clone();
                let (preview, checksum) = tokio::task::spawn_blocking(move || match source {
                    Source::File(source) => save_file_streaming(
                        &worker_vault,
                        &worker_session.0,
                        &source,
                        max_bytes,
                        &worker_cancel,
                    ),
                    Source::Bytes { name, bytes } => {
                        if worker_cancel.is_cancelled() {
                            return Err(ServiceError::Cancelled);
                        }
                        if bytes.len() as u64 > max_bytes {
                            return Err(failure("Attachments must be smaller than 512 MB"));
                        }
                        let checksum = Sha256::digest(&bytes)
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>();
                        let mime = mime_guess::from_path(&name)
                            .first_or_octet_stream()
                            .to_string();
                        let saved = FsSyncCore::new((*worker_vault).clone())
                            .attachment_save(&worker_session.0, &bytes, &name)
                            .map_err(failure)?;
                        Ok((
                            AttachmentPreview {
                                id: saved.attachment_id,
                                name,
                                mime,
                                size: bytes.len() as u64,
                                path: Arc::new(saved.path.into()),
                            },
                            checksum,
                        ))
                    }
                    #[cfg(test)]
                    Source::Reader { name, open } => {
                        let mut reader = open().map_err(failure)?;
                        save_reader_streaming(
                            &worker_vault,
                            &worker_session.0,
                            name,
                            reader.as_mut(),
                            max_bytes,
                            &worker_cancel,
                        )
                    }
                })
                .await
                .map_err(failure)??;

                #[cfg(test)]
                if let Some((staged_tx, release_rx)) = stage_barrier {
                    let _ = staged_tx.send(preview.path.as_ref().clone());
                    let _ = release_rx.await;
                }

                let metadata_id = uuid::Uuid::new_v4().to_string();
                let db_result = if cancel.is_cancelled() {
                    Err(ServiceError::Cancelled)
                } else {
                    let db_session = session.clone();
                    let db_preview = preview.clone();
                    let db_metadata_id = metadata_id.clone();
                    match services.submit(move |services| async move {
                        let relative = format!("attachments/{}", db_preview.id);
                        let statement =
                            |sql: &str, params, expected_rows_affected| TransactionStatement {
                                sql: sql.into(),
                                params,
                                expected_rows_affected,
                            };
                        services
                            .executor
                            .execute_transaction(vec![
                                statement(
                                    "INSERT INTO session_attachments
                                      (id,session_id,filename,relative_path,content_type,size_bytes,sha256,source_type,source_id)
                                      SELECT ?,id,?,?,?,?,?,'note_upload',? FROM sessions WHERE id=? AND deleted_at IS NULL",
                                    vec![
                                        json!(db_metadata_id),
                                        json!(db_preview.name),
                                        json!(relative),
                                        json!(db_preview.mime),
                                        json!(db_preview.size),
                                        json!(checksum),
                                        json!(db_preview.id),
                                        json!(db_session),
                                    ],
                                    Some(1),
                                ),
                                statement(
                                    "INSERT INTO attachment_local_state (attachment_id,session_id,relative_path,availability)
                                      VALUES (?,?,?,'present')",
                                    vec![json!(db_metadata_id), json!(db_session), json!(relative)],
                                    Some(1),
                                ),
                            ])
                            .await
                            .map_err(failure)?;
                        Ok(())
                    }) {
                        Ok(reply) => reply.receive().await,
                        Err(error) => Err(error),
                    }
                };

                if let Err(error) = db_result {
                    let cleanup_id = preview.id.clone();
                    let cleanup_vault = vault.clone();
                    let cleanup_session = session.clone();
                    if let Err(cleanup_error) = tokio::task::spawn_blocking(move || {
                        FsSyncCore::new((*cleanup_vault).clone())
                            .attachment_remove(&cleanup_session.0, &cleanup_id)
                    })
                    .await
                    .map_err(failure)
                    .and_then(|res| res.map_err(failure))
                    {
                        tracing::warn!(%cleanup_error, "failed to remove staged attachment after DB error");
                    }
                    return Err(error);
                }
                Ok(preview)
            })
            .map_err(|error| error.to_string())?
            .receive()
            .await
            .map_err(|error| error.to_string())
    }

    /// Resolves a catalogued attachment to its file in the vault. Only found files are cached.
    pub async fn resolve(
        &self,
        session: SessionId,
        id: String,
        cancel: CancellationToken,
    ) -> Result<AttachmentPreview, String> {
        let cache_key = (session.clone(), id.clone());
        if let Some(cached) = self
            .ready_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&cache_key)
            .cloned()
            && cached.path.is_file()
        {
            return Ok(cached);
        }
        let preview = self
            .resolve_file(session, id, cancel)
            .await?
            .ok_or_else(|| "Attachment is not available locally".to_string())?;
        let mut cache = self
            .ready_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(cache_key, preview.clone());
        Ok(preview)
    }

    async fn resolve_file(
        &self,
        session: SessionId,
        id: String,
        cancel: CancellationToken,
    ) -> Result<Option<AttachmentPreview>, String> {
        if id.is_empty() || id.contains(['/', '\\', '\0']) || matches!(id.as_str(), "." | "..") {
            return Err("Invalid attachment identity".into());
        }
        if cancel.is_cancelled() {
            return Err(ServiceError::Cancelled.to_string());
        }
        let _resolve_permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ServiceError::Cancelled.to_string()),
            permit = self.resolve_slots.clone().acquire_owned() => {
                permit.map_err(|_| ServiceError::Closed.to_string())?
            }
        };
        let vault = self.vault.clone();
        // Filesystem lookups run on a service worker outside the sequential database queue,
        // with only a short DB read before and after.
        self.runtime
            .service(move |services| async move {
                let cancel = CombinedCancel {
                    primary: cancel,
                    secondary: services.shutdown_requested.clone(),
                };
                for _ in 0..3 {
                    let query_session = session.clone();
                    let query_id = id.clone();
                    let record = run_db_step(&services, &cancel, move |services| async move {
                        load_catalog_attachment(&services, &query_session, &query_id).await
                    })
                    .await?;
                    if record.local_availability == "absent" {
                        return Ok(None);
                    }

                    let check_session = session.clone();
                    let check_vault = vault.clone();
                    let check_local_id = record.local_id.clone();
                    let verify_cancel = cancel.clone();
                    let local_path = tokio::task::spawn_blocking(move || {
                        if verify_cancel.is_cancelled() {
                            return Err(ServiceError::Cancelled);
                        }
                        let core = FsSyncCore::new((*check_vault).clone());
                        let Some(info) = core
                            .attachment_list(&check_session.0)
                            .map_err(failure)?
                            .into_iter()
                            .find(|info| info.attachment_id == check_local_id)
                        else {
                            return Ok(None);
                        };
                        let path = PathBuf::from(info.path).canonicalize().map_err(failure)?;
                        let base = check_vault.canonicalize().map_err(failure)?;
                        let session_base = core
                            .resolve_session_dir(&check_session.0)
                            .map_err(failure)?
                            .join("attachments")
                            .canonicalize()
                            .map_err(failure)?;
                        if !path.starts_with(base) || !path.starts_with(session_base) {
                            return Err(failure("Attachment resolves outside this session"));
                        }
                        Ok(path.is_file().then_some(path))
                    })
                    .await
                    .map_err(failure)??;

                    if cancel.is_cancelled() {
                        return Err(ServiceError::Cancelled);
                    }

                    let recheck_session = session.clone();
                    let recheck_id = id.clone();
                    let expected = record;
                    let outcome = run_db_step(&services, &cancel, move |services| async move {
                        let current =
                            load_catalog_attachment(&services, &recheck_session, &recheck_id)
                                .await?;
                        if current != expected {
                            return Ok(RecheckStep::Retry);
                        }
                        Ok(RecheckStep::Resolved(local_path.map(|path| {
                            AttachmentPreview {
                                id: recheck_id,
                                name: current.name,
                                mime: current.mime,
                                size: current.size,
                                path: Arc::new(path),
                            }
                        })))
                    })
                    .await?;

                    if let RecheckStep::Resolved(resolution) = outcome {
                        return Ok(resolution);
                    }
                }
                Err(failure("Attachment metadata changed during resolution"))
            })
            .map_err(|error| error.to_string())?
            .receive()
            .await
            .map_err(|error| error.to_string())
    }
}

async fn run_db_step<T, F, Fut>(
    services: &desktop_runtime::Services,
    cancel: &CombinedCancel,
    work: F,
) -> Result<T, ServiceError>
where
    T: Send + 'static,
    F: FnOnce(desktop_runtime::Services) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ServiceError>> + Send + 'static,
{
    if cancel.is_cancelled() {
        return Err(ServiceError::Cancelled);
    }
    let step_cancel = cancel.clone();
    let reply = services.submit(move |services| async move {
        tokio::select! {
            biased;
            _ = step_cancel.cancelled() => Err(ServiceError::Cancelled),
            result = work(services) => result,
        }
    })?;
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ServiceError::Cancelled),
        result = reply.receive() => result,
    }
}

async fn load_catalog_attachment(
    services: &desktop_runtime::Services,
    session: &SessionId,
    id: &str,
) -> Result<CatalogAttachment, ServiceError> {
    let rows = services
        .executor
        .execute(
            "SELECT a.id, a.filename, a.content_type, a.size_bytes, a.relative_path, a.updated_at,
                    COALESCE(l.availability, '') AS local_availability
             FROM session_attachments AS a
             LEFT JOIN attachment_local_state AS l
               ON l.attachment_id = a.id
             WHERE a.session_id = ? AND (a.relative_path = ? OR a.id = ?) AND a.deleted_at IS NULL
             ORDER BY a.updated_at DESC, a.id LIMIT 1"
                .into(),
            vec![
                json!(session),
                json!(format!("attachments/{id}")),
                json!(id),
            ],
        )
        .await
        .map_err(failure)?;
    let row = rows
        .first()
        .ok_or_else(|| failure("Attachment is not catalogued in this session"))?;
    let local_id = row["relative_path"]
        .as_str()
        .unwrap_or_default()
        .strip_prefix("attachments/")
        .filter(|local_id| {
            !local_id.is_empty()
                && !local_id.contains(['/', '\\', '\0'])
                && !matches!(*local_id, "." | "..")
        })
        .ok_or_else(|| failure("Attachment has no valid local reference"))?
        .to_owned();
    Ok(CatalogAttachment {
        row_id: row["id"].as_str().unwrap_or_default().to_owned(),
        name: row["filename"].as_str().unwrap_or(id).to_owned(),
        mime: row["content_type"].as_str().unwrap_or("").to_owned(),
        size: row["size_bytes"].as_u64().unwrap_or(0),
        local_id,
        updated_at: row["updated_at"].as_str().unwrap_or_default().to_owned(),
        local_availability: row["local_availability"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use desktop_runtime::{Profile, RuntimeHandle};

    use super::*;

    #[tokio::test]
    async fn streaming_import_enforces_512mib_limit_and_resolves_only_files_in_the_vault() {
        assert_eq!(MAX_BYTES, 512 * 1024 * 1024);

        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: dir.path().join("attachments.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();

        let note = runtime
            .create_note("Attachments".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let session = note.summary.id;
        let vault = dir.path().join("vault");
        let service = AttachmentService::new(runtime.clone(), vault.clone());

        // Multi-chunk (> 64 KiB) streaming import computes exact size and SHA-256.
        let payload = vec![0x5a_u8; 150_000];
        let source = dir.path().join("large-chunk.bin");
        std::fs::write(&source, &payload).unwrap();
        let imported = service.import(session.clone(), source).await.unwrap();
        assert_eq!(imported.size, 150_000);
        assert_eq!(std::fs::read(imported.path.as_ref()).unwrap(), payload);

        // A file edited in place by another app still resolves, with its new content.
        std::fs::write(imported.path.as_ref(), b"edited elsewhere").unwrap();
        let resolved = AttachmentService::new(runtime.clone(), vault.clone())
            .resolve(
                session.clone(),
                imported.id.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(resolved.path.as_ref()).unwrap(),
            b"edited elsewhere"
        );

        // A catalogued attachment whose file is gone reports that instead of a path.
        std::fs::remove_file(imported.path.as_ref()).unwrap();
        assert_eq!(
            service
                .resolve(session.clone(), imported.id, CancellationToken::new())
                .await
                .err()
                .as_deref(),
            Some("Attachment is not available locally")
        );

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn import_rejects_oversized_files_and_cleans_up_on_db_failure() {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: dir.path().join("oversized.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();

        let note = runtime
            .create_note("Size Limits".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let session = note.summary.id;
        let vault = dir.path().join("vault");
        let service = AttachmentService::new(runtime.clone(), vault.clone());

        // Sparse file exceeding the real 512 MiB limit is rejected without touching vault or DB.
        let sparse_path = dir.path().join("over-512mib.bin");
        let sparse = std::fs::File::create(&sparse_path).unwrap();
        sparse.set_len(MAX_BYTES + 1).unwrap();
        drop(sparse);
        let err = service
            .import(session.clone(), sparse_path)
            .await
            .err()
            .expect("file > 512 MiB must be rejected");
        assert!(err.contains("512 MB"), "unexpected error: {err}");

        // Parameterized limit exercises mid-stream chunk-reading enforcement (no pre-known file
        // metadata length) as well as bytes size enforcement.
        struct CountingReader {
            remaining: usize,
            reads: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl Read for CountingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining == 0 {
                    return Ok(0);
                }
                let take = buf.len().min(self.remaining);
                buf[..take].fill(0xab);
                self.remaining -= take;
                self.reads.fetch_add(1, Ordering::AcqRel);
                Ok(take)
            }
        }
        let chunk_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reader_counter = chunk_reads.clone();
        let stream_err = service
            .import_source_with_max_bytes(
                session.clone(),
                Source::Reader {
                    name: "over-custom-limit.bin".into(),
                    open: Box::new(move || {
                        Ok(Box::new(CountingReader {
                            remaining: 150_000,
                            reads: reader_counter,
                        }))
                    }),
                },
                128 * 1024,
            )
            .await
            .err()
            .expect("streaming reader > limit must be rejected mid-stream");
        assert!(
            stream_err.contains("512 MB"),
            "unexpected error: {stream_err}"
        );
        assert!(
            chunk_reads.load(Ordering::Acquire) >= 3,
            "expected multi-chunk streaming read before exceeding 128 KiB limit"
        );
        assert!(
            service
                .import_source_with_max_bytes(
                    session.clone(),
                    Source::Bytes {
                        name: "big.bin".into(),
                        bytes: vec![0xcd_u8; 2048],
                    },
                    1024,
                )
                .await
                .is_err()
        );

        let attachments_dir = FsSyncCore::new(vault.clone())
            .resolve_session_dir(session.0.as_ref())
            .unwrap()
            .join("attachments");
        assert!(
            !attachments_dir.exists()
                || std::fs::read_dir(&attachments_dir)
                    .unwrap()
                    .next()
                    .is_none(),
            "rejected imports must leave no files in vault"
        );

        // Failed DB metadata transaction (missing session) cleans up the copied file on disk.
        let missing_session = SessionId(uuid::Uuid::new_v4().to_string().into());
        let valid_file = dir.path().join("orphan.txt");
        std::fs::write(&valid_file, b"should be cleaned up").unwrap();
        assert!(
            service
                .import(missing_session.clone(), valid_file)
                .await
                .is_err()
        );
        let missing_dir = FsSyncCore::new(vault)
            .resolve_session_dir(missing_session.0.as_ref())
            .unwrap()
            .join("attachments");
        assert!(
            !missing_dir.exists() || std::fs::read_dir(&missing_dir).unwrap().next().is_none(),
            "copied file must be removed when metadata transaction fails"
        );

        let row_count: i64 = runtime
            .read(CancellationToken::new(), move |services| async move {
                Ok(
                    sqlx::query_scalar("SELECT COUNT(*) FROM session_attachments")
                        .fetch_one(services.db.pool())
                        .await
                        .unwrap(),
                )
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(row_count, 0);

        runtime.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod gif_tests {
    use super::drawable;

    #[test]
    fn a_cut_off_gif_is_not_drawn() {
        // One white pixel: header, two colours, one image, end byte.
        let gif: &[u8] =
            b"GIF89a\x01\0\x01\0\x80\0\0\xff\xff\xff\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
        assert!(drawable(gif));
        for length in 4..gif.len() {
            assert!(!drawable(&gif[..length]), "{length}");
        }
        let mut wrong_end = gif.to_vec();
        *wrong_end.last_mut().unwrap() = 0;
        assert!(!drawable(&wrong_end));
        assert!(drawable(b"\x89PNG"));
    }
}
