//! Finding files by name pattern.

use harxes_core_domain::ports::{FileList, FsError};
use std::path::Path;
use std::time::SystemTime;

const MAX_RESULTS: usize = 200;
const MAX_VISITED: usize = 50_000;
const MAX_ALTERNATIVES: usize = 64;

/// Match `items` against a pattern where some parts stand for any run.
fn matches<P, T>(
    pattern: &[P],
    items: &[T],
    any_run: impl Fn(&P) -> bool,
    one: impl Fn(&P, &T) -> bool,
) -> bool {
    // reachable[i]: the pattern so far can match exactly the first i items.
    let mut reachable = vec![false; items.len() + 1];
    reachable[0] = true;
    for part in pattern {
        if any_run(part) {
            for i in 1..=items.len() {
                reachable[i] |= reachable[i - 1];
            }
        } else {
            for i in (1..=items.len()).rev() {
                reachable[i] = reachable[i - 1] && one(part, &items[i - 1]);
            }
            reachable[0] = false;
        }
    }
    reachable[items.len()]
}

fn name_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    matches(
        &pattern,
        &name,
        |part| *part == '*',
        |part, letter| *part == '?' || part == letter,
    )
}

/// `src/**/*.{rs,toml}` as one pattern per alternative.
fn expand_braces(pattern: &str) -> Vec<String> {
    let mut ready = Vec::new();
    let mut pending = vec![pattern.to_string()];
    while let Some(pattern) = pending.pop() {
        // The innermost group: the first closing brace and the last opening
        // brace before it.
        let group = pattern.find('}').and_then(|end| {
            let start = pattern[..end].rfind('{')?;
            Some((start, end))
        });
        match group {
            Some((start, end)) if ready.len() + pending.len() < MAX_ALTERNATIVES => {
                for choice in pattern[start + 1..end].split(',') {
                    let (before, after) = (&pattern[..start], &pattern[end + 1..]);
                    pending.push(format!("{before}{choice}{after}"));
                }
            }
            _ => ready.push(pattern),
        }
    }
    ready
}

struct Pattern(Vec<Vec<String>>);

impl Pattern {
    fn new(pattern: &str) -> Self {
        let pattern = pattern.trim();
        let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
        let segments = |pattern: String| {
            let mut segments: Vec<String> = pattern.split('/').map(str::to_string).collect();
            // A bare name such as `*.rs` means that name anywhere.
            if segments.len() == 1 {
                segments.insert(0, "**".into());
            }
            segments
        };
        Self(expand_braces(pattern).into_iter().map(segments).collect())
    }

    fn matches(&self, path: &str) -> bool {
        let path: Vec<&str> = path.split('/').collect();
        self.0.iter().any(|pattern| {
            matches(
                pattern,
                &path,
                |segment| segment == "**",
                |segment, name| name_matches(segment, name),
            )
        })
    }
}

/// Files under `root` whose relative path matches, newest first.
pub(crate) fn find_files(root: &Path, pattern: &str) -> Result<FileList, FsError> {
    if pattern.trim().is_empty() {
        return Err(FsError::Io("pattern must not be empty".into()));
    }
    if pattern.len() > 1024 {
        return Err(FsError::Io("pattern exceeds 1024 bytes".into()));
    }
    if Path::new(pattern.trim()).is_absolute() || pattern.split('/').any(|part| part == "..") {
        return Err(FsError::PermissionDenied(format!(
            "{pattern} (patterns are relative to the workspace)"
        )));
    }
    let pattern = Pattern::new(pattern);
    let mut found: Vec<(SystemTime, String)> = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    let mut visited = 0;
    let mut truncated = false;
    'walk: while let Some(directory) = pending.pop() {
        // A folder that cannot be read has nothing to offer.
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !super::ignored_directory(&entry.file_name()) {
                    pending.push(entry.path());
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            visited += 1;
            if visited > MAX_VISITED {
                truncated = true;
                break 'walk;
            }
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let relative = relative.to_string_lossy().replace('\\', "/");
            if pattern.matches(&relative) {
                let changed = entry.metadata().and_then(|data| data.modified());
                found.push((changed.unwrap_or(SystemTime::UNIX_EPOCH), relative));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    truncated |= found.len() > MAX_RESULTS;
    found.truncate(MAX_RESULTS);
    Ok(FileList {
        paths: found.into_iter().map(|(_, path)| path).collect(),
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_like_a_shell() {
        for (pattern, path, expected) in [
            ("*.rs", "main.rs", true),
            ("*.rs", "src/deep/main.rs", true),
            ("src/*.rs", "src/main.rs", true),
            ("src/*.rs", "src/deep/main.rs", false),
            ("src/**/*.rs", "src/main.rs", true),
            ("src/**/*.rs", "src/a/b/main.rs", true),
            ("./src/**", "src/a/b", true),
            ("**/test_?.py", "a/test_1.py", true),
            ("**/test_?.py", "a/test_12.py", false),
            ("*.{rs,toml}", "crates/a/Cargo.toml", true),
            ("{a,b{c,d}}/x", "bd/x", true),
            ("*.{rs,toml}", "a.md", false),
            ("*é?", "caféx", true),
        ] {
            assert_eq!(
                Pattern::new(pattern).matches(path),
                expected,
                "{pattern} {path}"
            );
        }
        // Many wildcards and alternatives stay quick.
        assert!(!Pattern::new(&"*a".repeat(200)).matches(&"a".repeat(150)));
        assert!(Pattern::new(&"{a,b}".repeat(30)).0.len() <= 2 * MAX_ALTERNATIVES);
    }

    #[test]
    fn lists_newest_first_and_stays_inside() {
        let root = std::env::temp_dir().join(format!("harxes-glob-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        for (name, age) in [("src/old.rs", 60), ("src/new.rs", 0), ("target/x.rs", 0)] {
            let file = std::fs::File::create(root.join(name)).unwrap();
            let time = SystemTime::now() - std::time::Duration::from_secs(age);
            file.set_modified(time).unwrap();
        }
        let list = find_files(&root, "*.rs").unwrap();
        assert_eq!(list.paths, ["src/new.rs", "src/old.rs"]);
        assert!(!list.truncated);
        assert!(find_files(&root, "../*").is_err());
        assert!(find_files(&root, "/etc/*").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
