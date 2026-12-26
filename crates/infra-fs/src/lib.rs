//! Driven-port adapter (hexagonal infrastructure ring): reads and writes files
//! on the host filesystem for the [`FileSystemPort`].

pub mod checkpoints;
pub mod context;
mod glob;
pub mod images;
pub mod plugins;

use async_trait::async_trait;
use harxes_core_domain::ports::{FileList, FileSystemPort, FsError, TextMatch, TextSearchResult};
use std::path::{Path, PathBuf};

const MAX_SEARCH_RESULTS: usize = 200;
const MAX_SEARCH_FILES: usize = 10_000;
const MAX_SEARCH_FILE_BYTES: u64 = 1_000_000;
const MAX_SEARCH_TOTAL_BYTES: u64 = 50_000_000;
const MAX_MATCH_LINE_CHARS: usize = 500;

fn map_io_error(path: &Path, error: std::io::Error) -> FsError {
    if error.kind() == std::io::ErrorKind::NotFound {
        FsError::NotFound(path.display().to_string())
    } else if error.kind() == std::io::ErrorKind::PermissionDenied {
        FsError::PermissionDenied(path.display().to_string())
    } else {
        FsError::Io(error.to_string())
    }
}

async fn create_new(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    use tokio::io::AsyncWriteExt;
    let mut options = tokio::fs::OpenOptions::new();
    let file = options.write(true).create_new(true).open(path).await;
    let mut file = file.map_err(|error| map_io_error(path, error))?;
    let written = file.write_all(bytes).await;
    written.map_err(|error| map_io_error(path, error))?;
    file.flush()
        .await
        .map_err(|error| map_io_error(path, error))
}

fn ignored_directory(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(".git" | ".harxes" | "target" | "node_modules")
    )
}

async fn search_file(
    root: &Path,
    file: &Path,
    query: &str,
    max_results: usize,
    matches: &mut Vec<TextMatch>,
    incomplete: &mut bool,
    bytes_scanned: &mut u64,
) -> Result<bool, FsError> {
    let metadata = tokio::fs::metadata(file)
        .await
        .map_err(|error| map_io_error(file, error))?;
    if metadata.len() > MAX_SEARCH_FILE_BYTES {
        *incomplete = true;
        return Ok(false);
    }
    if bytes_scanned.saturating_add(metadata.len()) > MAX_SEARCH_TOTAL_BYTES {
        *incomplete = true;
        return Ok(true);
    }
    *bytes_scanned += metadata.len();

    let contents = match tokio::fs::read(file).await {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            *incomplete = true;
            return Ok(false);
        }
        Err(error) => return Err(map_io_error(file, error)),
    };
    let Ok(contents) = String::from_utf8(contents) else {
        *incomplete = true;
        return Ok(false);
    };
    if contents.contains('\0') {
        *incomplete = true;
        return Ok(false);
    }
    let path = file
        .strip_prefix(root)
        .unwrap_or(file)
        .display()
        .to_string();

    for (index, line) in contents.lines().enumerate() {
        if line.contains(query) {
            if matches.len() >= max_results {
                return Ok(true);
            }
            let snippet = line
                .chars()
                .take(MAX_MATCH_LINE_CHARS + 1)
                .collect::<String>();
            let truncated_line = snippet.chars().count() > MAX_MATCH_LINE_CHARS;
            let mut line = snippet
                .chars()
                .take(MAX_MATCH_LINE_CHARS)
                .collect::<String>();
            if truncated_line {
                line.push_str("...");
            }
            matches.push(TextMatch {
                path: path.clone(),
                line_number: index + 1,
                line,
            });
        }
    }
    Ok(false)
}

async fn search_tree(
    root: &Path,
    start: &Path,
    query: &str,
    max_results: usize,
) -> Result<TextSearchResult, FsError> {
    if query.trim().is_empty() {
        return Err(FsError::Io("search query must not be empty".into()));
    }
    if query.len() > 4096 {
        return Err(FsError::Io("search query exceeds 4096 bytes".into()));
    }

    let start = tokio::fs::canonicalize(start)
        .await
        .map_err(|error| map_io_error(start, error))?;
    let metadata = tokio::fs::metadata(&start)
        .await
        .map_err(|error| map_io_error(&start, error))?;
    if metadata.is_file() {
        let mut matches = Vec::new();
        let mut incomplete = false;
        let mut bytes_scanned = 0;
        let result_limit_reached = search_file(
            root,
            &start,
            query,
            max_results.clamp(1, MAX_SEARCH_RESULTS),
            &mut matches,
            &mut incomplete,
            &mut bytes_scanned,
        )
        .await?;
        return Ok(TextSearchResult {
            matches,
            truncated: incomplete || result_limit_reached,
        });
    }
    if !metadata.is_dir() {
        return Err(FsError::Io(format!(
            "search path is not a file or directory: {}",
            start.display()
        )));
    }

    let max_results = max_results.clamp(1, MAX_SEARCH_RESULTS);
    let mut pending = vec![start];
    let mut matches = Vec::new();
    let mut visited_files = 0;
    let mut truncated = false;
    let mut result_limit_reached = false;
    let mut bytes_scanned = 0;

    while let Some(directory) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&directory)
            .await
            .map_err(|error| map_io_error(&directory, error))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| map_io_error(&directory, error))?
        {
            let entry_type = entry
                .file_type()
                .await
                .map_err(|error| map_io_error(&entry.path(), error))?;
            if entry_type.is_symlink() {
                continue;
            }
            if entry_type.is_dir() {
                if !ignored_directory(&entry.file_name()) {
                    pending.push(entry.path());
                }
                continue;
            }
            if !entry_type.is_file() {
                continue;
            }
            if visited_files >= MAX_SEARCH_FILES {
                truncated = true;
                result_limit_reached = true;
                break;
            }
            visited_files += 1;
            if search_file(
                root,
                &entry.path(),
                query,
                max_results,
                &mut matches,
                &mut truncated,
                &mut bytes_scanned,
            )
            .await?
            {
                truncated = true;
                result_limit_reached = true;
                break;
            }
        }
        if result_limit_reached {
            break;
        }
    }

    Ok(TextSearchResult { matches, truncated })
}

async fn find_files(root: PathBuf, pattern: &str) -> Result<FileList, FsError> {
    let pattern = pattern.to_string();
    tokio::task::spawn_blocking(move || glob::find_files(&root, &pattern))
        .await
        .map_err(|error| FsError::Io(error.to_string()))?
}

/// Simple host-filesystem implementation of [`FileSystemPort`].
#[derive(Debug, Clone, Default)]
pub struct HostFileSystem;

#[async_trait]
impl FileSystemPort for HostFileSystem {
    async fn read(&self, path: &str) -> Result<String, FsError> {
        match tokio::fs::read_to_string(path).await {
            Ok(content) => Ok(content),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(FsError::NotFound(path.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(FsError::PermissionDenied(path.to_string()))
            }
            Err(e) => Err(FsError::Io(e.to_string())),
        }
    }

    async fn read_bytes(&self, path: &str) -> Result<Vec<u8>, FsError> {
        tokio::fs::read(path)
            .await
            .map_err(|error| map_io_error(Path::new(path), error))
    }

    async fn create(&self, path: &str, bytes: &[u8]) -> Result<(), FsError> {
        create_new(Path::new(path), bytes).await
    }

    async fn write(&self, path: &str, content: &str) -> Result<(), FsError> {
        tokio::fs::write(path, content)
            .await
            .map_err(|e| FsError::Io(e.to_string()))
    }

    async fn search_text(
        &self,
        query: &str,
        path: Option<&str>,
        max_results: usize,
    ) -> Result<TextSearchResult, FsError> {
        let root = tokio::fs::canonicalize(".")
            .await
            .map_err(|error| map_io_error(Path::new("."), error))?;
        let start = path.map(PathBuf::from).unwrap_or_else(|| root.clone());
        search_tree(&root, &start, query, max_results).await
    }

    async fn find_files(&self, pattern: &str) -> Result<FileList, FsError> {
        find_files(PathBuf::from("."), pattern).await
    }
}

/// Filesystem adapter that confines file-tool paths to a selected workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceFileSystem {
    root: PathBuf,
}

/// One undo checkpoint: the files a single write touched, with their prior
/// contents (None = the file did not exist). Stored newest-last in
/// `.harxes/undo/` as JSON, capped at [`UNDO_CAP`] entries.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct UndoEntry {
    pub path: String,
    /// Prior contents; None when the write created the file.
    pub before: Option<String>,
}

const UNDO_CAP: usize = 50;

/// Keep per-machine agent state out of the project's git history.
pub(crate) fn ignore_in_git(dir: &Path) {
    let marker = dir.join(".gitignore");
    if !marker.exists() {
        let _ = std::fs::write(marker, "*\n");
    }
}

fn undo_dir(root: &Path) -> PathBuf {
    root.join(".harxes").join("undo")
}

/// Record the pre-write state of `path` as a new checkpoint.
fn push_undo(root: &Path, path: &str, before: Option<String>) {
    let dir = undo_dir(root);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    ignore_in_git(&dir);
    let entry = UndoEntry {
        path: path.to_string(),
        before,
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file = dir.join(format!("{stamp}.json"));
    if let Ok(body) = serde_json::to_string(&entry) {
        let _ = std::fs::write(file, body);
    }
    // Cap the stack: drop oldest.
    if let Ok(mut names) = std::fs::read_dir(&dir).map(|rd| {
        rd.flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
            .collect::<Vec<_>>()
    }) {
        names.sort();
        while names.len() > UNDO_CAP {
            let _ = std::fs::remove_file(names.remove(0));
        }
    }
}

/// Undo the most recent checkpoint. Returns a human-readable description,
/// or None when the stack is empty.
pub fn undo_last(root: &Path) -> Option<String> {
    let dir = undo_dir(root);
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
        .collect();
    names.sort();
    let last = names.pop()?;
    let entry: UndoEntry = serde_json::from_str(&std::fs::read_to_string(&last).ok()?).ok()?;
    // Checkpoints are data on disk: never follow one outside the workspace.
    let rel = Path::new(&entry.path);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        let _ = std::fs::remove_file(last);
        return Some(format!("Skipped unsafe undo entry: {}", entry.path));
    }
    let target = root.join(&entry.path);
    let what = match &entry.before {
        Some(old) => {
            std::fs::write(&target, old).ok()?;
            format!("Restored {}", entry.path)
        }
        None => {
            let _ = std::fs::remove_file(&target);
            format!("Removed {} (was created by the agent)", entry.path)
        }
    };
    let _ = std::fs::remove_file(last);
    Some(what)
}

impl WorkspaceFileSystem {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, FsError> {
        let root =
            std::fs::canonicalize(root.as_ref()).map_err(|error| FsError::Io(error.to_string()))?;
        if !root.is_dir() {
            return Err(FsError::Io(format!(
                "workspace is not a directory: {}",
                root.display()
            )));
        }
        Ok(Self { root })
    }

    fn candidate(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        }
    }

    async fn resolve_read(&self, path: &str) -> Result<PathBuf, FsError> {
        let candidate = self.candidate(path);
        let canonical = tokio::fs::canonicalize(&candidate).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound(path.to_string())
            } else if error.kind() == std::io::ErrorKind::PermissionDenied {
                FsError::PermissionDenied(path.to_string())
            } else {
                FsError::Io(error.to_string())
            }
        })?;
        let skills = plugins::skill_folders();
        let skills = skills
            .iter()
            .filter_map(|folder| folder.canonicalize().ok());
        if !skills
            .into_iter()
            .any(|folder| canonical.starts_with(folder))
        {
            self.ensure_within_workspace(path, &canonical)?;
        }
        Ok(canonical)
    }

    pub async fn validate_write_path(&self, path: &str) -> Result<(), FsError> {
        self.resolve_write(path).await.map(|_| ())
    }

    async fn resolve_write(&self, path: &str) -> Result<PathBuf, FsError> {
        let candidate = self.candidate(path);
        let parent = candidate
            .parent()
            .ok_or_else(|| FsError::PermissionDenied(format!("invalid workspace path: {path}")))?;
        let canonical_parent = tokio::fs::canonicalize(parent).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound(parent.display().to_string())
            } else if error.kind() == std::io::ErrorKind::PermissionDenied {
                FsError::PermissionDenied(parent.display().to_string())
            } else {
                FsError::Io(error.to_string())
            }
        })?;
        self.ensure_within_workspace(path, &canonical_parent)?;

        match tokio::fs::symlink_metadata(&candidate).await {
            Ok(_) => {
                let canonical_target =
                    tokio::fs::canonicalize(&candidate).await.map_err(|error| {
                        if error.kind() == std::io::ErrorKind::NotFound {
                            FsError::PermissionDenied(format!(
                                "{path} is a dangling symlink in the selected workspace"
                            ))
                        } else {
                            FsError::Io(error.to_string())
                        }
                    })?;
                self.ensure_within_workspace(path, &canonical_target)?;
                Ok(canonical_target)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let file_name = candidate.file_name().ok_or_else(|| {
                    FsError::PermissionDenied(format!("invalid workspace path: {path}"))
                })?;
                Ok(canonical_parent.join(file_name))
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(FsError::PermissionDenied(path.to_string()))
            }
            Err(error) => Err(FsError::Io(error.to_string())),
        }
    }

    fn ensure_within_workspace(&self, requested: &str, resolved: &Path) -> Result<(), FsError> {
        if resolved.starts_with(&self.root) {
            Ok(())
        } else {
            Err(FsError::PermissionDenied(format!(
                "{requested} is outside the selected workspace"
            )))
        }
    }
}

#[async_trait]
impl FileSystemPort for WorkspaceFileSystem {
    async fn read_bytes(&self, path: &str) -> Result<Vec<u8>, FsError> {
        let path = self.resolve_read(path).await?;
        tokio::fs::read(&path)
            .await
            .map_err(|error| map_io_error(&path, error))
    }

    async fn read(&self, path: &str) -> Result<String, FsError> {
        let resolved = self.resolve_read(path).await?;
        tokio::fs::read_to_string(resolved)
            .await
            .map_err(|error| FsError::Io(error.to_string()))
    }

    async fn create(&self, path: &str, bytes: &[u8]) -> Result<(), FsError> {
        create_new(&self.resolve_write(path).await?, bytes).await
    }

    async fn write(&self, path: &str, content: &str) -> Result<(), FsError> {
        let resolved = self.resolve_write(path).await?;
        // Checkpoint prior state for /undo (skip our own metadata dir). An
        // existing but unreadable/non-UTF-8 file gets NO checkpoint: a
        // `before=None` entry would make /undo delete the original.
        if !path.contains(".harxes") {
            let before = match tokio::fs::read_to_string(&resolved).await {
                Ok(text) => Some(Some(text)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
                Err(_) => None,
            };
            if let Some(before) = before {
                let rel = resolved
                    .strip_prefix(&self.root)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| path.to_string());
                push_undo(&self.root, &rel, before);
            }
        }
        tokio::fs::write(resolved, content)
            .await
            .map_err(|error| FsError::Io(error.to_string()))
    }

    async fn search_text(
        &self,
        query: &str,
        path: Option<&str>,
        max_results: usize,
    ) -> Result<TextSearchResult, FsError> {
        let start = match path.filter(|path| !path.trim().is_empty()) {
            Some(path) => self.resolve_read(path).await?,
            None => self.root.clone(),
        };
        search_tree(&self.root, &start, query, max_results).await
    }

    async fn find_files(&self, pattern: &str) -> Result<FileList, FsError> {
        find_files(self.root.clone(), pattern).await
    }

    async fn validate_write(&self, path: &str) -> Result<(), FsError> {
        self.validate_write_path(path).await
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("harxes-workspace-fs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn undo_restores_prior_content_and_removes_created_files() {
        let root = temp_dir("undo");
        let fs = WorkspaceFileSystem::new(&root).unwrap();
        std::fs::write(root.join("a.txt"), "old").unwrap();
        fs.write("a.txt", "new").await.unwrap();
        fs.write("b.txt", "created").await.unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "new");
        // Undo newest first: b.txt was created, so it is removed.
        assert!(root.join(".harxes/undo/.gitignore").is_file());
        let msg = undo_last(&std::fs::canonicalize(&root).unwrap()).unwrap();
        assert!(msg.contains("b.txt"), "{msg}");
        assert!(!root.join("b.txt").exists());
        let msg = undo_last(&std::fs::canonicalize(&root).unwrap()).unwrap();
        assert!(msg.contains("a.txt"), "{msg}");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "old");
        assert!(undo_last(&std::fs::canonicalize(&root).unwrap()).is_none());
    }

    #[tokio::test]
    async fn creates_new_files_inside_the_workspace_only() {
        let root = temp_dir("create");
        let fs = WorkspaceFileSystem::new(&root).unwrap();
        fs.create("a.png", b"one").await.unwrap();
        assert!(fs.create("a.png", b"two").await.is_err());
        assert_eq!(fs.read_bytes("a.png").await.unwrap(), b"one");
        assert!(fs.create("../harxes-out.png", b"x").await.is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn confines_reads_and_writes_to_workspace() {
        let root = temp_dir("root");
        let outside = temp_dir("outside");
        std::fs::write(root.join("inside.txt"), "inside").unwrap();
        std::fs::write(outside.join("outside.txt"), "outside").unwrap();
        let fs = WorkspaceFileSystem::new(&root).unwrap();
        let outside_path = outside.file_name().unwrap().to_string_lossy();
        let escape_path = format!("../{outside_path}/outside.txt");
        let escape_write_path = format!("../{outside_path}/new.txt");

        assert_eq!(fs.read("inside.txt").await.unwrap(), "inside");
        assert!(matches!(
            fs.read(&escape_path).await,
            Err(FsError::PermissionDenied(_))
        ));
        assert!(matches!(
            fs.write(&escape_write_path, "blocked").await,
            Err(FsError::PermissionDenied(_))
        ));
        #[cfg(unix)]
        {
            let dangling_link = root.join("dangling-link.txt");
            std::os::unix::fs::symlink(outside.join("missing.txt"), &dangling_link).unwrap();
            assert!(matches!(
                fs.write("dangling-link.txt", "blocked").await,
                Err(FsError::PermissionDenied(_))
            ));
            assert!(!outside.join("missing.txt").exists());
        }
        fs.write("created.txt", "inside").await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("created.txt")).unwrap(),
            "inside"
        );

        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[tokio::test]
    async fn searches_text_within_workspace_and_reports_limits() {
        let root = temp_dir("search-root");
        let outside = temp_dir("search-outside");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("src/main.rs"), "needle one\nneedle two\n").unwrap();
        std::fs::write(
            root.join("src/large.txt"),
            vec![b'x'; MAX_SEARCH_FILE_BYTES as usize + 1],
        )
        .unwrap();
        std::fs::write(root.join("target/generated.rs"), "needle hidden\n").unwrap();
        std::fs::write(outside.join("outside.rs"), "needle outside\n").unwrap();
        let fs = WorkspaceFileSystem::new(&root).unwrap();

        let results = fs.search_text("needle", None, 10).await.unwrap();
        assert_eq!(results.matches.len(), 2);
        assert!(results
            .matches
            .iter()
            .all(|found| found.path.starts_with("src/")));
        assert!(results.truncated);

        let limited = fs
            .search_text("needle", Some("src/main.rs"), 1)
            .await
            .unwrap();
        assert_eq!(limited.matches.len(), 1);
        assert!(limited.truncated);

        let outside_path = outside.file_name().unwrap().to_string_lossy();
        let escaped_path = format!("../{outside_path}");
        assert!(matches!(
            fs.search_text("needle", Some(&escaped_path), 10).await,
            Err(FsError::PermissionDenied(_))
        ));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("external-link")).unwrap();
            let symlink_results = fs.search_text("outside", None, 10).await.unwrap();
            assert!(symlink_results.matches.is_empty());
        }

        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }
}
