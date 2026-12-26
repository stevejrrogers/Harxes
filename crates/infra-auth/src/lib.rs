//! Driven-port adapter (hexagonal infrastructure ring): provides secrets
//! (API keys) to the application from environment variables / keychain.
//!
//! Reads from the process environment, shell rc files, and the OS credential
//! store (Windows Credential Manager, macOS Keychain, or Linux Secret Service).

pub mod oauth;

use std::env;

use harxes_core_domain::ports::{keys, SecretsVaultPort};

const KEYRING_SERVICE: &str = "harxes";

/// Reads secrets from environment variables such as `ANTHROPIC_API_KEY`.
#[derive(Debug, Clone, Default)]
pub struct EnvSecretsVault;

impl SecretsVaultPort for EnvSecretsVault {
    fn get_secret(&self, key: &str) -> Option<String> {
        // Prefer the live environment first.
        if let Ok(v) = env::var(key) {
            if !v.is_empty() {
                return Some(v);
            }
        }
        // Prefer saved credentials over shell rc files, which may contain older keys.
        Self::from_keyring(key).or_else(|| Self::from_shell_rc(key))
    }
}

impl EnvSecretsVault {
    /// Save a secret in the operating system credential store.
    pub fn set_secret(&self, key: &str, value: &str) -> Result<(), String> {
        let value = value.trim();
        if key.trim().is_empty() || value.is_empty() {
            return Err("credential name and value must not be empty".to_string());
        }
        let entry = keyring::Entry::new(KEYRING_SERVICE, key).map_err(|error| error.to_string())?;
        entry.set_password(value).map_err(|error| error.to_string())
    }

    /// Remove a secret saved in the operating system credential store.
    pub fn delete_secret(&self, key: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, key).map_err(|error| error.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Whether a key is set, without reading it: for that the system may ask
    /// the user.
    pub fn knows(&self, key: &str) -> bool {
        let set = std::env::var(key).is_ok_and(|value| !value.is_empty());
        if set || Self::from_shell_rc(key).is_some() {
            return true;
        }
        if !cfg!(target_os = "macos") {
            return self.has_stored_secret(key);
        }
        // Without -g or -w it only looks for the entry.
        let mut look = std::process::Command::new("/usr/bin/security");
        look.args(["find-generic-password", "-s", KEYRING_SERVICE, "-a", key]);
        look.output().is_ok_and(|output| output.status.success())
    }

    pub fn has_stored_secret(&self, key: &str) -> bool {
        Self::from_keyring(key).is_some()
    }

    /// Read a credential from the OS credential store without environment or shell fallback.
    pub fn get_stored_secret(&self, key: &str) -> Option<String> {
        Self::from_keyring(key)
    }

    fn from_keyring(key: &str) -> Option<String> {
        keyring::Entry::new(KEYRING_SERVICE, key)
            .ok()?
            .get_password()
            .ok()
            .filter(|value| !value.is_empty())
    }

    /// Look up an exported variable in the user's shell rc files.
    fn from_shell_rc(var: &str) -> Option<String> {
        for path in ["~/.zshenv", "~/.zprofile", "~/.zshrc"] {
            let expanded = shellexpand_home(path)?;
            if let Ok(content) = std::fs::read_to_string(&expanded) {
                for line in content.lines() {
                    let line = line.trim();
                    let pattern = format!("export {var}=");
                    if let Some(rest) = line.strip_prefix(&pattern) {
                        if let Some(val) = extract_quoted_value(rest).or_else(|| unquoted(rest)) {
                            if !val.is_empty() && !val.starts_with('#') {
                                return Some(val);
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// Convenience accessors for well-known keys.
    pub fn anthropic_key(&self) -> Option<String> {
        self.get_secret(keys::ANTHROPIC_API_KEY)
    }

    pub fn openai_key(&self) -> Option<String> {
        self.get_secret(keys::OPENAI_API_KEY)
    }
}

/// Expand a leading `~` to the user's home directory.
fn shellexpand_home(path: &str) -> Option<std::path::PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        #[cfg(windows)]
        let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
        #[cfg(not(windows))]
        let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
        Some(std::path::PathBuf::from(home).join(rest))
    } else {
        Some(std::path::PathBuf::from(path))
    }
}

/// Pull a value out of `export VAR="..."` or `export VAR='...'`.
fn extract_quoted_value(rest: &str) -> Option<String> {
    let rest = rest.trim_start();
    for q in ['"', '\''] {
        if let Some(stripped) = rest.strip_prefix(q) {
            if let Some(idx) = stripped.find(q) {
                return Some(stripped[..idx].to_string());
            }
        }
    }
    None
}

/// Fallback: an unquoted value up to whitespace / trailing comment.
fn unquoted(rest: &str) -> Option<String> {
    let end = rest.find([' ', '\t', '#']).unwrap_or(rest.len());
    let v = rest[..end].trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_value_extraction() {
        assert_eq!(
            extract_quoted_value("\"sk-abc\"").as_deref(),
            Some("sk-abc")
        );
        assert_eq!(extract_quoted_value("'xyz'").as_deref(), Some("xyz"));
        assert_eq!(unquoted("bare123 # comment").as_deref(), Some("bare123"));
        assert_eq!(unquoted("   "), None);
    }

    #[test]
    fn secret_falls_back_to_shell_rc() {
        // Point HOME at a fake dir with an rc file so we don't touch real env.
        let home = std::env::temp_dir().join(format!("harxes-secret-test-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".zshrc"), "export TEST_KEY=\"sk-from-rc\"\n").unwrap();
        let _guard = EnvGuard {
            old: env::var_os("HOME"),
        };
        env::set_var("HOME", &home);
        // Ensure not present in env.
        env::remove_var("TEST_KEY");
        assert_eq!(
            EnvSecretsVault::from_shell_rc("TEST_KEY").as_deref(),
            Some("sk-from-rc")
        );
    }

    struct EnvGuard {
        old: Option<std::ffi::OsString>,
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(v) => env::set_var("HOME", v),
                None => env::remove_var("HOME"),
            }
            env::remove_var("TEST_KEY");
        }
    }
}
