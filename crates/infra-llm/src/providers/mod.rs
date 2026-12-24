pub mod anthropic;
pub mod openai;

/// A refused request, with the wait the provider asks for when it names one.
fn rate_limited(response: &reqwest::Response) -> harxes_core_domain::ports::LlmError {
    let header = response.headers().get(reqwest::header::RETRY_AFTER);
    harxes_core_domain::ports::LlmError::RateLimited {
        retry_after: header.and_then(|value| value.to_str().ok()?.trim().parse().ok()),
    }
}

/// An image as base64 for a request. None when its file is gone, which must
/// not make the whole chat unusable.
fn image_data(image: &harxes_core_domain::domain::value_objects::ImageRef) -> Option<String> {
    use base64::prelude::{Engine as _, BASE64_STANDARD};
    let bytes = std::fs::read(&image.path).ok()?;
    Some(BASE64_STANDARD.encode(bytes))
}

const IMAGE_GONE: &str = "[an image that was here is no longer available]";
