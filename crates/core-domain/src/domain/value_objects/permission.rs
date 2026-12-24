//! File-permission policy used to gate destructive tool operations (write,
//! delete) against a configured allow/deny list of path globs.

use serde::{Deserialize, Serialize};

/// A filesystem operation subject to permission checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsOp {
    Read,
    Write,
}

/// White/black-list policy over path globs. Deny rules take precedence.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionPolicy {
    #[serde(default)]
    pub allow_globs: Vec<String>,
    #[serde(default)]
    pub deny_globs: Vec<String>,
}

impl PermissionPolicy {
    /// Read ops are allowed unless denied; mutating ops (Write) need an allow
    /// glob match and no deny glob match.
    pub fn permits(&self, op: FsOp, path: &str) -> bool {
        // Matching is lexical, so normalize first: `src/../.env` must be
        // judged as `.env`, or deny rules are trivially bypassed.
        let path = &normalize_path(path);
        let denied = self.deny_globs.iter().any(|g| matches_path(g, path));
        if denied {
            return false;
        }
        match op {
            FsOp::Read => true,
            FsOp::Write => self.allow_globs.iter().any(|g| matches_path(g, path)),
        }
    }
}

/// Resolve `.` and `..` segments lexically. A path that escapes upward keeps
/// a leading `..` so it can never match a same-tree allow glob.
fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut escapes = 0usize;
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    escapes += 1;
                }
            }
            s => parts.push(s),
        }
    }
    let mut out = String::new();
    if path.starts_with('/') {
        out.push('/');
    }
    for _ in 0..escapes {
        out.push_str("../");
    }
    out.push_str(&parts.join("/"));
    out
}

/// Minimal glob matcher supporting a trailing `/**` (whole subtree), a trailing
/// `/*` (direct children), a leading/trailing bare `*`, and exact/prefix match.
fn matches_path(glob: &str, path: &str) -> bool {
    // `**/x` also matches a root-level `x` (zero leading segments).
    if let Some(rest) = glob.strip_prefix("**/") {
        if matches_path(rest, path) {
            return true;
        }
    }
    if let Some(rest) = glob.strip_suffix("/**") {
        return path == rest || path.starts_with(&format!("{}/", rest));
    }
    if let Some(prefix) = glob.strip_suffix("/*") {
        if let Some(idx) = path.rfind('/') {
            return &path[..idx] == prefix;
        }
        return false;
    }
    if glob.contains('*') {
        return star(glob.as_bytes(), path.as_bytes());
    }
    glob == path || path.starts_with(&format!("{}/", glob))
}

/// Simple `*` wildcard DP matcher (matches any run of chars, may cross '/').
fn star(p: &[u8], t: &[u8]) -> bool {
    let np = p.len();
    let nt = t.len();
    let mut dp = vec![vec![false; nt + 1]; np + 1];
    dp[0][0] = true;
    for i in 1..=np {
        if p[i - 1] == b'*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=np {
        for j in 1..=nt {
            if p[i - 1] == b'*' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else {
                dp[i][j] = dp[i - 1][j - 1] && (p[i - 1] == t[j - 1]);
            }
        }
    }
    dp[np][nt]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_rules_survive_path_tricks() {
        let p = PermissionPolicy {
            allow_globs: vec!["src/**".into()],
            deny_globs: vec!["**/*.env".into(), ".env".into()],
        };
        assert!(!p.permits(FsOp::Write, "src/../.env"));
        assert!(!p.permits(FsOp::Write, ".env"));
        assert!(!p.permits(FsOp::Write, "config/prod.env"));
        assert!(!p.permits(FsOp::Write, "../outside/src/x.rs"));
        assert!(p.permits(FsOp::Write, "src/lib.rs"));
        assert!(p.permits(FsOp::Write, "src/./sub/../lib.rs"));
    }

    #[test]
    fn read_allowed_by_default() {
        let p = PermissionPolicy::default();
        assert!(p.permits(FsOp::Read, "/etc/passwd"));
    }

    #[test]
    fn write_denied_without_allow() {
        let p = PermissionPolicy::default();
        assert!(!p.permits(FsOp::Write, "/tmp/x.txt"));
    }

    #[test]
    fn write_allowed_in_dir_subtree() {
        let p = PermissionPolicy {
            allow_globs: vec!["/workspace/**".into()],
            deny_globs: vec![],
        };
        assert!(p.permits(FsOp::Write, "/workspace/a/b/c.rs"));
        assert!(!p.permits(FsOp::Write, "/etc/x"));
    }

    #[test]
    fn deny_overrides_allow() {
        let p = PermissionPolicy {
            allow_globs: vec!["/**".into()],
            deny_globs: vec!["**/*.env".into()],
        };
        assert!(p.permits(FsOp::Write, "/ok.txt"));
        assert!(!p.permits(FsOp::Write, "/secret.env"));
        // exact prefix match
        assert!(matches_path("/workspace", "/workspace/app/src/lib.rs"));
    }
}
