pub mod anthropic;
pub mod openai;

/// A refused request, with the wait the provider asks for when it names one.
fn rate_limited(response: &reqwest::Response) -> harxes_core_domain::ports::LlmError {
    let header = response.headers().get(reqwest::header::RETRY_AFTER);
    harxes_core_domain::ports::LlmError::RateLimited {
        retry_after: header.and_then(|value| value.to_str().ok()?.trim().parse().ok()),
    }
}
