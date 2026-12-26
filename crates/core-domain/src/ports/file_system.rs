use async_trait::async_trait;

#[derive(Debug)]
pub enum FsError {
    NotFound(String),
    PermissionDenied(String),
    Io(String),
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(p) => write!(f, "not found: {p}"),
            Self::PermissionDenied(p) => write!(f, "permission denied: {p}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
        }
    }
}

impl std::error::Error for FsError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMatch {
    pub path: String,
    pub line_number: usize,
    pub line: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextSearchResult {
    pub matches: Vec<TextMatch>,
    pub truncated: bool,
}

/// Files whose path matches a pattern, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileList {
    pub paths: Vec<String>,
    pub truncated: bool,
}

/// Driven port (hexagonal): filesystem abstraction so domain logic can be
/// tested with in-memory or virtual filesystems.
#[async_trait]
pub trait FileSystemPort: Send + Sync {
    async fn read(&self, path: &str) -> Result<String, FsError>;
    /// A file that is not text.
    async fn read_bytes(&self, _path: &str) -> Result<Vec<u8>, FsError> {
        Err(FsError::Io("this filesystem reads only text files".into()))
    }
    async fn write(&self, path: &str, content: &str) -> Result<(), FsError>;
    /// Write a new file that is not text. Never replaces one.
    async fn create(&self, _path: &str, _bytes: &[u8]) -> Result<(), FsError> {
        Err(FsError::Io("this filesystem writes only text files".into()))
    }

    async fn search_text(
        &self,
        _query: &str,
        _path: Option<&str>,
        _max_results: usize,
    ) -> Result<TextSearchResult, FsError> {
        Err(FsError::Io(
            "text search is not supported by this filesystem".into(),
        ))
    }

    async fn find_files(&self, _pattern: &str) -> Result<FileList, FsError> {
        Err(FsError::Io(
            "finding files is not supported by this filesystem".into(),
        ))
    }

    async fn validate_write(&self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }
}
