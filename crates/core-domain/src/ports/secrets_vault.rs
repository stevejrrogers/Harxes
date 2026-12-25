/// Driven port (hexagonal): secure storage for provider API keys. Concrete
/// implementors read from keychain / env `.env`, never hardcode secrets.
pub trait SecretsVaultPort: Send + Sync {
    fn get_secret(&self, key: &str) -> Option<String>;
}

/// The credential to send with the next request. A signed-in account's expires,
/// so implementors may renew it first.
#[async_trait::async_trait]
pub trait ApiKeyPort: Send + Sync {
    async fn api_key(&self) -> Result<String, String>;
}

/// A key that stays the same.
#[async_trait::async_trait]
impl ApiKeyPort for String {
    async fn api_key(&self) -> Result<String, String> {
        Ok(self.clone())
    }
}

/// Well-known secret keys.
pub mod keys {
    pub const ANTHROPIC_API_KEY: &str = "ANTHROPIC_API_KEY";
    pub const OPENAI_API_KEY: &str = "OPENAI_API_KEY";
}
