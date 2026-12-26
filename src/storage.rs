use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use tokio::{
    fs::{self, OpenOptions},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore},
};

#[cfg(all(unix, any(not(target_os = "linux"), test)))]
use tokio::fs::File;

#[cfg(not(target_os = "linux"))]
use crate::storage_transaction::SYSTEM_DIR;
use crate::{
    error::{AppError, AppResult},
    storage_transaction::{DeletionObserver, TransactionPaths},
};

mod atomic_write;
mod cleanup;
mod copy;
mod directory_size;
#[cfg(target_os = "linux")]
pub(crate) mod linux_root;
#[cfg(test)]
mod operation_tests;
mod path;
mod read_conditions;
mod write_conditions;
pub(crate) use write_conditions::WriteConditions;
mod response;
mod upload_cleanup;

pub use atomic_write::{AtomicFileWriter, AtomicWriteResult};
pub use cleanup::CleanupStatus;
pub(crate) use path::is_link_or_reparse_point;
use path::reject_root_or_descendant;
#[cfg(any(not(target_os = "linux"), test))]
use path::require_plain_directory;
pub use path::ResolvedPath;
#[cfg(test)]
use read_conditions::parse_range;
pub(crate) use read_conditions::FileValidators;
pub use response::FileResponseMode;
pub(crate) use response::{attachment_header, FileResponsePolicy};
pub use upload_cleanup::UploadCleanupStatus;

pub(crate) struct LocalDirectoryEntry {
    pub(crate) name: OsString,
    pub(crate) metadata: std::fs::Metadata,
}

#[derive(Clone)]
pub struct StorageService {
    root: Arc<PathBuf>,
    io_gate: Arc<Semaphore>,
    upload_gate: Arc<Semaphore>,
    stream_gate: Arc<Semaphore>,
    max_upload_bytes: Arc<AtomicU64>,
    max_list_entries: usize,
    disk_reserve_bytes: u64,
    reserved_upload_bytes: Arc<Mutex<u64>>,
    transactions: Arc<TransactionPaths>,
    mutation_gate: Arc<AsyncMutex<()>>,
    cleanup: cleanup::CleanupWorker,
    upload_cleanup: upload_cleanup::UploadCleanupWorker,
    #[cfg(test)]
    fail_parent_sync: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(target_os = "linux")]
    linux_root: Arc<linux_root::LinuxRoot>,
}

struct DeleteAccounting {
    capacity: Option<crate::capacity::CapacityTracker>,
    cleanup: cleanup::CleanupWorker,
    removed_size: u64,
    publication_started: bool,
    was_published: bool,
    ledger_settled: bool,
}

impl DeletionObserver for DeleteAccounting {
    fn publication_started(&mut self) {
        self.publication_started = true;
    }

    fn published(&mut self, staged: &Path) {
        self.cleanup
            .record_deletion(staged.to_path_buf(), self.removed_size);
        if let Some(capacity) = &self.capacity {
            capacity.remove_used(self.removed_size);
        }
        self.publication_started = false;
        self.was_published = true;
    }
}

impl DeleteAccounting {
    async fn persist(&mut self) -> AppResult<()> {
        if self.publication_started {
            if let Some(capacity) = &self.capacity {
                capacity.mark_uncertain();
            }
            return Ok(());
        }
        if !self.was_published {
            self.ledger_settled = true;
            return Ok(());
        }
        if let Some(capacity) = &self.capacity {
            capacity.persist().await?;
        }
        self.ledger_settled = true;
        Ok(())
    }
}

impl Drop for DeleteAccounting {
    fn drop(&mut self) {
        if self.publication_started || self.was_published && !self.ledger_settled {
            if let Some(capacity) = &self.capacity {
                capacity.mark_uncertain();
            }
        }
    }
}

impl StorageService {
    pub async fn new(
        root: PathBuf,
        max_upload_bytes: u64,
        io_concurrency: usize,
        max_list_entries: usize,
        disk_reserve_bytes: u64,
    ) -> AppResult<Self> {
        let io_gate = Arc::new(Semaphore::new(io_concurrency.max(1)));
        let upload_gate = Arc::new(Semaphore::new(io_concurrency.max(1)));
        Self::initialize(
            root,
            max_upload_bytes,
            io_gate,
            upload_gate,
            max_list_entries,
            disk_reserve_bytes,
            true,
        )
        .await
    }

    pub async fn open_declared(
        root: PathBuf,
        max_upload_bytes: u64,
        io_gate: Arc<Semaphore>,
        upload_gate: Arc<Semaphore>,
        max_list_entries: usize,
        disk_reserve_bytes: u64,
    ) -> AppResult<Self> {
        Self::initialize(
            root,
            max_upload_bytes,
            io_gate,
            upload_gate,
            max_list_entries,
            disk_reserve_bytes,
            false,
        )
        .await
    }

    pub async fn new_with_io_gate(
        root: PathBuf,
        max_upload_bytes: u64,
        io_gate: Arc<Semaphore>,
        upload_gate: Arc<Semaphore>,
        max_list_entries: usize,
        disk_reserve_bytes: u64,
    ) -> AppResult<Self> {
        Self::initialize(
            root,
            max_upload_bytes,
            io_gate,
            upload_gate,
            max_list_entries,
            disk_reserve_bytes,
            true,
        )
        .await
    }

    async fn initialize(
        root: PathBuf,
        max_upload_bytes: u64,
        io_gate: Arc<Semaphore>,
        upload_gate: Arc<Semaphore>,
        max_list_entries: usize,
        disk_reserve_bytes: u64,
        create_root: bool,
    ) -> AppResult<Self> {
        if create_root {
            fs::create_dir_all(&root).await.map_err(|error| {
                AppError::with_source("failed to create storage directory", error)
            })?;
        }
        let root_metadata = fs::symlink_metadata(&root)
            .await
            .map_err(|error| AppError::with_source("declared local mount is unavailable", error))?;
        if !root_metadata.is_dir() || is_link_or_reparse_point(&root_metadata) {
            return Err(AppError::Conflict(
                "Declared local mount must be a plain directory".into(),
            ));
        }
        let root = fs::canonicalize(&root)
            .await
            .map_err(|error| AppError::with_source("failed to resolve storage directory", error))?;

        let transactions = Arc::new(TransactionPaths::initialize(&root).await?);
        #[cfg(target_os = "linux")]
        let linux_root = Arc::new(transactions.linux_root().clone());
        let mutation_gate = Arc::new(AsyncMutex::new(()));
        let cleanup = cleanup::CleanupWorker::start(
            transactions.clone(),
            io_gate.clone(),
            mutation_gate.clone(),
        )
        .await?;
        let upload_cleanup =
            upload_cleanup::UploadCleanupWorker::start(transactions.clone(), io_gate.clone());
        Ok(Self {
            root: Arc::new(root),
            stream_gate: Arc::new(Semaphore::new(io_gate.available_permits().max(1))),
            io_gate,
            upload_gate,
            max_upload_bytes: Arc::new(AtomicU64::new(max_upload_bytes)),
            max_list_entries: max_list_entries.max(1),
            disk_reserve_bytes,
            reserved_upload_bytes: Arc::new(Mutex::new(0)),
            transactions,
            mutation_gate,
            cleanup,
            upload_cleanup,
            #[cfg(test)]
            fail_parent_sync: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(target_os = "linux")]
            linux_root,
        })
    }

    pub fn root(&self) -> &Path {
        self.root.as_path()
    }

    pub fn cleanup_status(&self) -> CleanupStatus {
        self.cleanup.status()
    }

    pub fn upload_cleanup_status(&self) -> UploadCleanupStatus {
        self.upload_cleanup.status()
    }

    pub fn max_upload_bytes(&self) -> u64 {
        self.max_upload_bytes.load(Ordering::Relaxed)
    }

    pub fn set_max_upload_bytes(&self, max_upload_bytes: u64) {
        self.max_upload_bytes
            .store(max_upload_bytes, Ordering::Relaxed);
    }

    pub fn max_list_entries(&self) -> usize {
        self.max_list_entries
    }

    pub async fn metadata(&self, path: &ResolvedPath) -> AppResult<std::fs::Metadata> {
        #[cfg(target_os = "linux")]
        {
            self.linux_root.metadata(path.relative()).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            fs::metadata(path.absolute())
                .await
                .map_err(|error| match error.kind() {
                    std::io::ErrorKind::NotFound => AppError::NotFound,
                    _ => AppError::with_source("failed to read file metadata", error),
                })
        }
    }

    pub(crate) async fn open_file_for_read(&self, path: &ResolvedPath) -> AppResult<fs::File> {
        #[cfg(target_os = "linux")]
        {
            self.linux_root.open_file_for_read(path.relative()).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            fs::File::open(path.absolute())
                .await
                .map_err(|error| AppError::with_source("failed to open file", error))
        }
    }

    pub(crate) async fn scan_directory(
        &self,
        path: &ResolvedPath,
        mut consume: impl FnMut(LocalDirectoryEntry) -> AppResult<bool>,
    ) -> AppResult<()> {
        #[cfg(target_os = "linux")]
        {
            let (mut receiver, task) = self.linux_root.scan_directory(path.relative());
            let mut outcome = Ok(());
            while let Some(entry) = receiver.recv().await {
                match consume(LocalDirectoryEntry {
                    name: entry.name,
                    metadata: entry.metadata,
                }) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
            }
            drop(receiver);
            let scan_result = task.await.map_err(|error| {
                AppError::with_source("local storage listing task failed", error)
            })?;
            outcome?;
            scan_result
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut directory = fs::read_dir(path.absolute())
                .await
                .map_err(|error| AppError::with_source("failed to list directory", error))?;
            while let Some(entry) = directory
                .next_entry()
                .await
                .map_err(|error| AppError::with_source("failed to read directory entry", error))?
            {
                let metadata = fs::symlink_metadata(entry.path()).await.map_err(|error| {
                    AppError::with_source("failed to inspect directory entry", error)
                })?;
                if is_link_or_reparse_point(&metadata) {
                    continue;
                }
                if !consume(LocalDirectoryEntry {
                    name: entry.file_name(),
                    metadata,
                })? {
                    break;
                }
            }
            Ok(())
        }
    }

    pub(crate) async fn recover_quiesced_uploads(
        &self,
        capacity: &crate::capacity::CapacityTracker,
    ) -> AppResult<()> {
        let _mutation = self.mutation_gate.lock().await;
        self.transactions
            .recover(self.root(), || capacity.mark_uncertain())
            .await?;
        self.cleanup.notify();
        Ok(())
    }

    pub(crate) async fn upload_outcome(
        &self,
        path: &str,
        size: u64,
        operation_id: &str,
    ) -> AppResult<Option<crate::error::OperationOutcome>> {
        let _mutation = self.mutation_gate.lock().await;
        self.transactions
            .receipt_outcome(path, size, operation_id)
            .await
    }

    /// Startup-only verdict helper: no receipt file and no journal reference
    /// this operation id. Holds the mutation gate so a concurrent publication
    /// cannot be mistaken for a never-started upload.
    pub(crate) async fn upload_never_published(&self, operation_id: &str) -> AppResult<bool> {
        let _mutation = self.mutation_gate.lock().await;
        self.transactions.upload_never_published(operation_id).await
    }

    #[cfg(test)]
    pub(crate) fn fill_receipt_table_for_test(&self) {
        self.transactions.fill_receipt_table_for_test();
    }

    #[cfg(test)]
    pub(crate) fn clear_receipt_count_for_test(&self) {
        self.transactions.clear_receipt_count_for_test();
    }

    pub(crate) async fn prune_upload_receipts(
        &self,
        retained: &std::collections::HashSet<String>,
    ) -> AppResult<()> {
        let _mutation = self.mutation_gate.lock().await;
        self.transactions.prune_receipts(retained).await
    }

    pub(crate) async fn prune_upload_receipt(&self, operation_id: &str) -> AppResult<()> {
        let _mutation = self.mutation_gate.lock().await;
        self.transactions.prune_receipt(operation_id).await
    }

    pub async fn remove(&self, path: &ResolvedPath) -> AppResult<u64> {
        self.remove_with_capacity(path, None).await
    }

    pub(crate) async fn remove_with_capacity(
        &self,
        path: &ResolvedPath,
        capacity: Option<crate::capacity::CapacityTracker>,
    ) -> AppResult<u64> {
        if path.is_root() {
            return Err(AppError::BadRequest(
                "The storage root cannot be removed".into(),
            ));
        }
        let permit = self.acquire_io().await?;
        let storage = self.clone();
        let path = path.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _mutation = storage.mutation_gate.lock().await;
            storage.metadata(&path).await?;
            let removed_size = storage.path_size(&path).await?;
            let mut accounting = DeleteAccounting {
                capacity,
                cleanup: storage.cleanup.clone(),
                removed_size,
                publication_started: false,
                was_published: false,
                ledger_settled: false,
            };
            let result = storage
                .transactions
                .stage_delete(path.absolute(), removed_size, &mut accounting)
                .await;
            storage.cleanup.notify();
            if let Err(error) = accounting.persist().await {
                if let Some(capacity) = &accounting.capacity {
                    capacity.mark_uncertain();
                }
                if result.is_ok() {
                    return Err(error.with_operation(
                        crate::error::CommitState::Committed,
                        crate::error::CleanupState::Pending,
                    ));
                }
            }
            result.map(|_| removed_size)
        })
        .await
        .map_err(|error| {
            AppError::with_source("delete execution task failed", error).with_operation(
                crate::error::CommitState::Unknown,
                crate::error::CleanupState::Unknown,
            )
        })?
    }

    pub async fn create_directory(&self, path: &ResolvedPath) -> AppResult<()> {
        let _permit = self.acquire_io().await?;
        let _mutation = self.mutation_gate.lock().await;
        self.transactions.settle_publication().await?;
        #[cfg(target_os = "linux")]
        self.linux_root.create_directory(path.relative()).await?;
        #[cfg(not(target_os = "linux"))]
        fs::create_dir(path.absolute())
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AlreadyExists => AppError::DestinationExists,
                std::io::ErrorKind::NotFound => AppError::ParentDirectoryMissing,
                _ => AppError::with_source("failed to create directory", error),
            })?;
        self.sync_committed_parent(path).await
    }

    pub async fn move_path(
        &self,
        source: &ResolvedPath,
        destination: &ResolvedPath,
    ) -> AppResult<()> {
        reject_root_or_descendant(source, destination)?;
        let _permit = self.acquire_io().await?;
        let _mutation = self.mutation_gate.lock().await;
        self.transactions.settle_publication().await?;
        #[cfg(target_os = "linux")]
        self.linux_root
            .rename_noreplace(source.relative(), destination.relative())
            .await?;
        #[cfg(not(target_os = "linux"))]
        {
            if fs::try_exists(destination.absolute())
                .await
                .map_err(|error| AppError::with_source("failed to inspect destination", error))?
            {
                return Err(AppError::DestinationExists);
            }
            require_plain_directory(destination.absolute().parent()).await?;
            fs::rename(source.absolute(), destination.absolute())
                .await
                .map_err(|error| AppError::with_source("failed to move path", error))?;
        }
        self.sync_committed_parent(source).await?;
        self.sync_committed_parent(destination).await
    }

    /// The namespace has already changed when this durability step starts.
    async fn sync_committed_parent(&self, path: &ResolvedPath) -> AppResult<()> {
        let result: AppResult<()> = async {
            #[cfg(test)]
            if self.fail_parent_sync.swap(false, Ordering::SeqCst) {
                return Err(AppError::internal("injected parent sync failure"));
            }
            #[cfg(target_os = "linux")]
            {
                self.linux_root.sync_parent(path.relative()).await
            }
            #[cfg(not(target_os = "linux"))]
            {
                sync_parent_directory(path.absolute()).await
            }
        }
        .await;
        result.map_err(|error| {
            error.with_operation(
                crate::error::CommitState::Committed,
                crate::error::CleanupState::Pending,
            )
        })
    }

    pub async fn ready(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.linux_root
                .metadata("")
                .await
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
        }
        #[cfg(not(target_os = "linux"))]
        {
            fs::metadata(self.root())
                .await
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
        }
    }

    /// Count only user-visible files. The reserved transaction directory is
    /// excluded because it contains temporary copies, backups and trash that
    /// must not consume the logical user quota twice.
    pub async fn user_data_size(&self) -> AppResult<u64> {
        #[cfg(target_os = "linux")]
        {
            self.linux_root.path_size("", true).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let root = self.root.clone();
            tokio::task::spawn_blocking(move || calculate_plain_path_size(&root, true))
                .await
                .map_err(|error| {
                    AppError::with_source("failed to inspect local storage usage", error)
                })?
        }
    }

    /// Take a capacity snapshot at the same mutation boundary used by local
    /// upload, copy and delete publication. Reservations may still exist for
    /// uploads that have not entered publication and remain separately
    /// represented by `CapacityTracker::reserved`.
    pub(crate) async fn reconcile_capacity_snapshot(
        &self,
        capacity: &crate::capacity::CapacityTracker,
    ) -> AppResult<()> {
        let _permit = self.acquire_io().await?;
        let _mutation = self.mutation_gate.lock().await;
        let used = self.user_data_size().await?;
        capacity.persist_reconciled(used).await
    }

    pub async fn path_size(&self, path: &ResolvedPath) -> AppResult<u64> {
        #[cfg(target_os = "linux")]
        {
            self.linux_root.path_size(path.relative(), false).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let absolute = path.absolute.clone();
            tokio::task::spawn_blocking(move || calculate_plain_path_size(&absolute, false))
                .await
                .map_err(|error| {
                    AppError::with_source("failed to inspect local path size", error)
                })?
        }
    }

    pub(crate) async fn acquire_io(&self) -> AppResult<OwnedSemaphorePermit> {
        self.io_gate
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::ServiceUnavailable("Storage is shutting down".into()))
    }
}

#[cfg(not(target_os = "linux"))]
fn calculate_plain_path_size(path: &Path, skip_reserved_root_entry: bool) -> AppResult<u64> {
    let root_metadata = std::fs::symlink_metadata(path)
        .map_err(|error| AppError::with_source("failed to inspect local storage usage", error))?;
    if is_link_or_reparse_point(&root_metadata) {
        return Err(AppError::Forbidden);
    }
    if root_metadata.is_file() {
        return Ok(root_metadata.len());
    }
    if !root_metadata.is_dir() {
        return Err(AppError::Forbidden);
    }

    let root = path.to_path_buf();
    let mut stack = vec![root.clone()];
    let mut total = 0_u64;
    while let Some(directory) = stack.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| AppError::with_source("failed to read local storage usage", error))?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                AppError::with_source("failed to read local storage usage entry", error)
            })?;
            if skip_reserved_root_entry
                && directory == root
                && entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(SYSTEM_DIR)
            {
                continue;
            }
            let metadata = std::fs::symlink_metadata(entry.path()).map_err(|error| {
                AppError::with_source("failed to inspect local storage usage entry", error)
            })?;
            if is_link_or_reparse_point(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                stack.push(entry.path());
            } else if metadata.is_file() {
                total = total
                    .checked_add(metadata.len())
                    .ok_or_else(|| AppError::internal("local storage usage exceeds u64"))?;
            }
        }
    }
    Ok(total)
}

async fn copy_directory_iterative(source: &Path, destination: &Path) -> AppResult<()> {
    let mut pending = vec![(source.to_path_buf(), destination.to_path_buf())];
    while let Some((current_source, current_destination)) = pending.pop() {
        fs::create_dir(&current_destination)
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AlreadyExists => AppError::DestinationExists,
                _ => AppError::with_source("failed to create copied directory", error),
            })?;
        let mut entries = fs::read_dir(&current_source)
            .await
            .map_err(|error| AppError::with_source("failed to read copied directory", error))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| AppError::with_source("failed to read directory entry", error))?
        {
            let source_path = entry.path();
            let destination_path = current_destination.join(entry.file_name());
            let metadata = fs::symlink_metadata(&source_path)
                .await
                .map_err(|error| AppError::with_source("failed to inspect copied entry", error))?;
            if is_link_or_reparse_point(&metadata) {
                return Err(AppError::Forbidden);
            }
            if metadata.is_dir() {
                pending.push((source_path, destination_path));
            } else if metadata.is_file() {
                copy_file_synced(&source_path, &destination_path).await?;
            }
        }
    }
    Ok(())
}

async fn copy_file_synced(source: &Path, destination: &Path) -> AppResult<()> {
    fs::copy(source, destination)
        .await
        .map_err(|error| AppError::with_source("failed to copy file", error))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(destination)
        .await
        .map_err(|error| AppError::with_source("failed to open copied file", error))?;
    file.sync_all()
        .await
        .map_err(|error| AppError::with_source("failed to flush copied file", error))
}

#[cfg(all(unix, any(not(target_os = "linux"), test)))]
async fn sync_parent_directory(path: &Path) -> AppResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::internal("path has no parent directory"))?;
    let file = File::open(parent)
        .await
        .map_err(|error| AppError::with_source("failed to open parent directory", error))?;
    file.sync_all()
        .await
        .map_err(|error| AppError::with_source("failed to flush parent directory", error))
}

#[cfg(not(unix))]
async fn sync_parent_directory(_path: &Path) -> AppResult<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{attachment_header, parse_range, AtomicWriteResult, StorageService};
    use crate::storage_transaction::SYSTEM_DIR;
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
    use bytes::Bytes;
    use std::path::Path;

    #[test]
    fn attachment_header_preserves_utf8_file_names() {
        let value = attachment_header(Path::new("游戏音乐.flac"));
        assert_eq!(
            value.to_str().unwrap(),
            "attachment; filename=\"____.flac\"; filename*=UTF-8''%E6%B8%B8%E6%88%8F%E9%9F%B3%E4%B9%90.flac"
        );
    }

    #[test]
    fn normalizes_safe_relative_paths() {
        assert_eq!(
            StorageService::normalize_relative("//teams/./ops/runbook.md").unwrap(),
            "teams/ops/runbook.md"
        );
        assert!(StorageService::normalize_relative("../secret").is_err());
        assert!(StorageService::normalize_relative("C:/Windows").is_err());
        assert!(StorageService::normalize_relative("folder\\file").is_err());
    }

    #[test]
    fn parses_single_byte_ranges() {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=10-19"));
        assert_eq!(
            parse_range(&headers, 100),
            Ok(Some((10, 10, StatusCode::PARTIAL_CONTENT)))
        );

        headers.insert(header::RANGE, HeaderValue::from_static("bytes=-20"));
        assert_eq!(
            parse_range(&headers, 100),
            Ok(Some((80, 20, StatusCode::PARTIAL_CONTENT)))
        );

        headers.insert(header::RANGE, HeaderValue::from_static("bytes=100-200"));
        assert_eq!(parse_range(&headers, 100), Err(()));
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=nope"));
        assert_eq!(parse_range(&headers, 100), Err(()));
    }

    #[tokio::test]
    async fn declared_local_mount_must_exist_before_startup() {
        let root =
            std::env::temp_dir().join(format!("ycloud-declared-mount-{}", uuid::Uuid::new_v4()));
        let result = StorageService::open_declared(
            root.clone(),
            16,
            std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
            std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
            100,
            0,
        )
        .await;

        assert!(result.is_err());
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn atomic_writer_commits_streamed_chunks() {
        let root = std::env::temp_dir().join(format!("ycloud-storage-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 16, 2, 100, 0)
            .await
            .unwrap();
        tokio::fs::create_dir(root.join("docs")).await.unwrap();
        let mut writer = storage
            .begin_atomic_write("docs/runbook.txt")
            .await
            .unwrap();
        writer
            .write_chunk(&Bytes::from_static(b"stable"))
            .await
            .unwrap();
        writer
            .write_chunk(&Bytes::from_static(b"-write"))
            .await
            .unwrap();
        assert_eq!(
            writer.commit().await.unwrap(),
            AtomicWriteResult {
                size: 12,
                previous_size: 0,
                created: true,
            }
        );
        assert_eq!(
            tokio::fs::read(root.join("docs/runbook.txt"))
                .await
                .unwrap(),
            b"stable-write"
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn dropping_atomic_writer_removes_partial_upload() {
        let root = std::env::temp_dir().join(format!("ycloud-drop-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 16, 2, 100, 0)
            .await
            .unwrap();
        let mut writer = storage
            .begin_atomic_write_with_expected("partial.bin", 8)
            .await
            .unwrap();
        writer
            .write_chunk(&Bytes::from_static(b"partial"))
            .await
            .unwrap();
        drop(writer);
        assert!(!root.join("partial.bin").exists());
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            while storage.upload_cleanup_status().pending_uploads != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let mut entries = tokio::fs::read_dir(root.join(SYSTEM_DIR).join("uploads"))
            .await
            .unwrap();
        assert!(entries.next_entry().await.unwrap().is_none());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn temporary_upload_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("ycloud-private-upload-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 16, 2, 100, 0)
            .await
            .unwrap();
        let writer = storage.begin_atomic_write("private.bin").await.unwrap();
        let mode = tokio::fs::metadata(&writer.temporary)
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        drop(writer);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn atomic_writer_rejects_upload_when_disk_reserve_cannot_be_kept() {
        let root = std::env::temp_dir().join(format!("ycloud-space-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 16, 2, 100, u64::MAX)
            .await
            .unwrap();
        let error = match storage
            .begin_atomic_write_with_expected("blocked.bin", 1)
            .await
        {
            Ok(_) => panic!("upload should be rejected when the reserve cannot be kept"),
            Err(error) => error,
        };
        assert_eq!(error.status(), StatusCode::INSUFFICIENT_STORAGE);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn copy_rejects_destination_below_source() {
        let root = std::env::temp_dir().join(format!("ycloud-copy-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 1024, 2, 100, 0)
            .await
            .unwrap();
        tokio::fs::create_dir_all(root.join("source"))
            .await
            .unwrap();
        let source = storage.resolve_existing("source").await.unwrap();
        let destination = storage.resolve_for_write("source/child").await.unwrap();
        assert_eq!(
            storage
                .copy_path(&source, &destination)
                .await
                .unwrap_err()
                .status(),
            StatusCode::CONFLICT
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn reserved_storage_area_is_not_addressable() {
        let root = std::env::temp_dir().join(format!("ycloud-system-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 1024, 2, 100, 0)
            .await
            .unwrap();
        assert!(StorageService::normalize_relative(".ycloud-system/marker").is_err());
        assert!(storage
            .resolve_existing(".ycloud-system/marker")
            .await
            .is_err());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn upload_never_replaces_a_directory() {
        let root = std::env::temp_dir().join(format!("ycloud-type-{}", uuid::Uuid::new_v4()));
        let storage = StorageService::new(root.clone(), 1024, 2, 100, 0)
            .await
            .unwrap();
        tokio::fs::create_dir(root.join("target")).await.unwrap();
        let mut writer = storage
            .begin_atomic_write_with_expected("target", 4)
            .await
            .unwrap();
        writer
            .write_chunk(&Bytes::from_static(b"data"))
            .await
            .unwrap();
        assert_eq!(
            writer.commit().await.unwrap_err().status(),
            StatusCode::CONFLICT
        );
        assert!(tokio::fs::metadata(root.join("target"))
            .await
            .unwrap()
            .is_dir());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
    async fn phase3_exercise_metadata_with_saturated_upload_gate(
        storage: &StorageService,
        label: &str,
    ) {
        use std::time::Duration;

        let root = storage.root();
        std::fs::create_dir(root.join("move-src")).unwrap();
        std::fs::write(root.join("move-src").join("inside.txt"), b"move").unwrap();
        std::fs::write(root.join("remove-me.txt"), b"remove").unwrap();
        let mkdir_path = storage.resolve_for_write("newdir").await.unwrap();
        let move_source = storage.resolve_existing("move-src").await.unwrap();
        let move_destination = storage.resolve_for_write("move-dst").await.unwrap();
        let remove_path = storage.resolve_existing("remove-me.txt").await.unwrap();

        let started = std::time::Instant::now();
        let created = tokio::time::timeout(
            Duration::from_secs(1),
            storage.create_directory(&mkdir_path),
        )
        .await;
        println!(
            "{label}_CREATE_DIRECTORY within_1s={} elapsed_ms={:.3} outcome={}",
            created.is_ok(),
            started.elapsed().as_secs_f64() * 1000.0,
            match &created {
                Ok(Ok(())) => "ok".to_string(),
                Ok(Err(error)) => return_string(error),
                Err(_) => "timeout".to_string(),
            },
        );
        assert!(
            matches!(&created, Ok(Ok(()))),
            "{label} create_directory must complete while upload_gate is full"
        );

        let started = std::time::Instant::now();
        let moved = tokio::time::timeout(
            Duration::from_secs(1),
            storage.move_path(&move_source, &move_destination),
        )
        .await;
        println!(
            "{label}_MOVE_PATH within_1s={} elapsed_ms={:.3} outcome={}",
            moved.is_ok(),
            started.elapsed().as_secs_f64() * 1000.0,
            match &moved {
                Ok(Ok(())) => "ok".to_string(),
                Ok(Err(error)) => return_string(error),
                Err(_) => "timeout".to_string(),
            },
        );
        assert!(
            matches!(&moved, Ok(Ok(()))),
            "{label} move_path must complete while upload_gate is full"
        );

        let started = std::time::Instant::now();
        let removed =
            tokio::time::timeout(Duration::from_secs(1), storage.remove(&remove_path)).await;
        println!(
            "{label}_REMOVE within_1s={} elapsed_ms={:.3} outcome={}",
            removed.is_ok(),
            started.elapsed().as_secs_f64() * 1000.0,
            match &removed {
                Ok(Ok(bytes)) => format!("ok bytes={bytes}"),
                Ok(Err(error)) => return_string(error),
                Err(_) => "timeout".to_string(),
            },
        );
        assert!(
            matches!(&removed, Ok(Ok(_))),
            "{label} remove must complete while upload_gate is full"
        );
    }

    fn return_string(error: &crate::error::AppError) -> String {
        format!("err:{error}")
    }

    #[tokio::test]
    async fn upload_gate_separates_uncommitted_writers_from_metadata_io() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::sync::Semaphore;

        let root_a = std::env::temp_dir().join(format!(
            "ycloud-audit-upload-gate-a-{}",
            uuid::Uuid::new_v4()
        ));
        let root_b = std::env::temp_dir().join(format!(
            "ycloud-audit-upload-gate-b-{}",
            uuid::Uuid::new_v4()
        ));
        let io_gate = Arc::new(Semaphore::new(2));
        let upload_gate = Arc::new(Semaphore::new(2));
        let a = StorageService::new_with_io_gate(
            root_a.clone(),
            1024 * 1024,
            io_gate.clone(),
            upload_gate.clone(),
            10000,
            0,
        )
        .await
        .unwrap();
        let b = StorageService::new_with_io_gate(
            root_b.clone(),
            1024 * 1024,
            io_gate.clone(),
            upload_gate.clone(),
            10000,
            0,
        )
        .await
        .unwrap();
        println!(
            "UPLOAD_GATE_CAPACITY={} IO_GATE_CAPACITY={}",
            upload_gate.available_permits(),
            io_gate.available_permits()
        );

        let writer_a1 = a.begin_atomic_write("hold-1.bin").await.unwrap();
        let writer_a2 = a.begin_atomic_write("hold-2.bin").await.unwrap();
        println!(
            "AFTER_TWO_UNCOMMITTED_A_WRITERS upload_gate_available_permits={} io_gate_available_permits={}",
            upload_gate.available_permits(), io_gate.available_permits()
        );
        assert_eq!(upload_gate.available_permits(), 0);
        assert_eq!(io_gate.available_permits(), 2);

        phase3_exercise_metadata_with_saturated_upload_gate(&a, "A").await;
        phase3_exercise_metadata_with_saturated_upload_gate(&b, "B").await;

        let started = std::time::Instant::now();
        let blocked_a = tokio::time::timeout(
            Duration::from_secs(1),
            a.begin_atomic_write("blocked-a.bin"),
        )
        .await;
        println!(
            "A_NEW_BEGIN_ATOMIC_WRITE within_1s={} elapsed_ms={:.3} outcome={}",
            blocked_a.is_ok(),
            started.elapsed().as_secs_f64() * 1000.0,
            match &blocked_a {
                Ok(Ok(_)) => "ok".to_string(),
                Ok(Err(error)) => format!("err:{error}"),
                Err(_) => "timeout".to_string(),
            }
        );
        assert!(blocked_a.is_err());

        let started = std::time::Instant::now();
        let blocked_b = tokio::time::timeout(
            Duration::from_secs(1),
            b.begin_atomic_write("blocked-b.bin"),
        )
        .await;
        println!(
            "B_NEW_BEGIN_ATOMIC_WRITE within_1s={} elapsed_ms={:.3} outcome={}",
            blocked_b.is_ok(),
            started.elapsed().as_secs_f64() * 1000.0,
            match &blocked_b {
                Ok(Ok(_)) => "ok".to_string(),
                Ok(Err(error)) => format!("err:{error}"),
                Err(_) => "timeout".to_string(),
            }
        );
        assert!(blocked_b.is_err());

        drop(writer_a1);
        drop(writer_a2);
        let wait_started = std::time::Instant::now();
        while upload_gate.available_permits() != 2
            && wait_started.elapsed() < Duration::from_secs(2)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        println!(
            "AFTER_DROPPING_TWO_WRITERS upload_gate_available_permits={} wait_ms={:.3}",
            upload_gate.available_permits(),
            wait_started.elapsed().as_secs_f64() * 1000.0
        );
        assert_eq!(upload_gate.available_permits(), 2);
        let after = tokio::time::timeout(
            Duration::from_secs(1),
            b.begin_atomic_write("after-release.bin"),
        )
        .await;
        println!(
            "B_NEW_BEGIN_ATOMIC_WRITE_AFTER_RELEASE ok={}",
            after.is_ok()
        );
        assert!(after.is_ok());
        drop(after);

        drop(a);
        drop(b);
        let _ = std::fs::remove_dir_all(&root_a);
        let _ = std::fs::remove_dir_all(&root_b);
    }
}
