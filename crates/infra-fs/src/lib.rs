//! Driven-port adapter (hexagonal infrastructure ring): reads and writes files
//! on the host filesystem for the [`FileSystemPort`].

pub mod context;

use async_trait::async_trait;
use harxes_core_domain::ports::{FileSystemPort, FsError, TextMatch, TextSearchResult};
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
}

/// Filesystem adapter that confines file-tool paths to a selected workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceFileSystem {
    root: PathBuf,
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
        self.ensure_within_workspace(path, &canonical)?;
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
    async fn read(&self, path: &str) -> Result<String, FsError> {
        let resolved = self.resolve_read(path).await?;
        tokio::fs::read_to_string(resolved)
            .await
            .map_err(|error| FsError::Io(error.to_string()))
    }

    async fn write(&self, path: &str, content: &str) -> Result<(), FsError> {
        let resolved = self.resolve_write(path).await?;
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
