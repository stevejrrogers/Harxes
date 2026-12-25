use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    /// The whole prompt, including what the cache handled.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    /// Part of the prompt read from the cache.
    #[serde(default)]
    pub cached_tokens: u64,
    /// Part of the prompt written to the cache.
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// What the provider says it charged, in billionths of a US dollar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed_nano_usd: Option<u64>,
}

impl TokenUsage {
    pub fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            total_tokens: input_tokens + output_tokens,
            ..Self::default()
        }
    }

    pub fn with_cache(mut self, read: u64, written: u64) -> Self {
        self.cached_tokens = read;
        self.cache_write_tokens = written;
        self
    }

    pub fn with_billed_usd(mut self, usd: Option<f64>) -> Self {
        let usd = usd.filter(|usd| usd.is_finite() && *usd >= 0.0);
        self.billed_nano_usd = usd.map(|usd| (usd * 1e9).round() as u64);
        self
    }
}
