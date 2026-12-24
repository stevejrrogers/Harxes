//! Web access for the agent: `Fetch` reads a page as text and `WebSearch`
//! queries DuckDuckGo, which needs no key. Output is capped so one page cannot
//! flood the model's context.

use harxes_core_domain::domain::value_objects::ToolSpec;
use harxes_core_domain::ports::{ToolApproval, ToolBackendPort, ToolReply, WEB_NOTICE};
use reqwest::Url;

const MAX_BODY_BYTES: usize = 2_000_000;
const MAX_TEXT_CHARS: usize = 20_000;
const TIMEOUT_SECS: u64 = 30;

pub struct WebBackend {
    http: reqwest::Client,
}

impl Default for WebBackend {
    fn default() -> Self {
        // The user allows one site at a time, so a redirect must not carry the
        // request to another one, such as a server on their own network.
        let same_site = reqwest::redirect::Policy::custom(|attempt| {
            let from = attempt.previous().last().and_then(site);
            if attempt.previous().len() > 5 || from != site(attempt.url()) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        });
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(TIMEOUT_SECS))
                .redirect(same_site)
                .user_agent(concat!("harxes/", env!("CARGO_PKG_VERSION")))
                .build()
                .unwrap_or_default(),
        }
    }
}

/// Host and port, ignoring a leading `www.`; http and https count as the same.
fn site(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// A call's string argument.
fn argument(arguments: &str, key: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let text = value.get(key)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn web_url(arguments: &str) -> Result<Url, String> {
    let text = argument(arguments, "url").ok_or("Fetch needs a 'url'")?;
    let url = Url::parse(&text).map_err(|error| format!("invalid URL '{text}': {error}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(format!(
            "only http and https URLs are supported, got '{text}'"
        ));
    }
    Ok(url)
}

#[async_trait::async_trait]
impl ToolBackendPort for WebBackend {
    fn tool_specs(&self) -> Vec<ToolSpec> {
        let schema = |key: &str, about: &str| {
            serde_json::json!({
                "type": "object",
                "properties": { key: { "type": "string", "description": about } },
                "required": [key],
                "additionalProperties": false
            })
        };
        vec![
            ToolSpec::new("Fetch", "Read a web page or API response as text. Use it for documentation, or for a link the user gave.")
                .with_parameters(schema("url", "Full http or https address.")),
            ToolSpec::new("WebSearch", "Search the web. Returns titles, links and short snippets; read a result with Fetch.")
                .with_parameters(schema("query", "What to search for.")),
        ]
    }

    fn owns(&self, name: &str) -> bool {
        matches!(name, "Fetch" | "WebSearch")
    }

    fn approval(&self, name: &str, arguments: &str) -> Option<ToolApproval> {
        // A call that cannot run only reports what is wrong with it.
        if name == "Fetch" {
            let url = web_url(arguments).ok()?;
            let site = site(&url)?;
            return Some(ToolApproval {
                description: format!("fetch {url}"),
                allow_key: format!("web:{site}"),
            });
        }
        let query = argument(arguments, "query")?;
        Some(ToolApproval {
            description: format!("search the web for {query}"),
            allow_key: name.to_string(),
        })
    }

    async fn call_tool(&self, name: &str, arguments: &str) -> ToolReply {
        let result = if name == "Fetch" {
            self.fetch(arguments).await
        } else {
            self.search(arguments).await
        };
        match result {
            Ok(text) => format!("{WEB_NOTICE}{text}"),
            Err(error) => format!("{} error: {error}", name.to_lowercase()),
        }
        .into()
    }
}

impl WebBackend {
    async fn fetch(&self, arguments: &str) -> Result<String, String> {
        let (body, content_type) = self.get(web_url(arguments)?).await?;
        let readable = ["text", "json", "xml", "javascript"];
        if !content_type.is_empty() && !readable.iter().any(|kind| content_type.contains(kind)) {
            return Ok(format!("[{content_type} content, not shown]"));
        }
        let text = if content_type.contains("html") || looks_like_html(&body) {
            html_to_text(&body)
        } else {
            body
        };
        let capped: String = text.chars().take(MAX_TEXT_CHARS).collect();
        if capped.len() < text.len() {
            return Ok(format!("{capped}\n[cut at {MAX_TEXT_CHARS} characters]"));
        }
        Ok(capped)
    }

    async fn search(&self, arguments: &str) -> Result<String, String> {
        let query = argument(arguments, "query").ok_or("WebSearch needs a 'query'")?;
        let url = format!(
            "https://lite.duckduckgo.com/lite/?q={}",
            percent_encode(&query)
        );
        let url = Url::parse(&url).map_err(|error| error.to_string())?;
        let (html, _) = self.get(url).await?;
        let results = parse_ddg_lite(&html, 8);
        if results.is_empty() {
            return Ok(format!("no results found for '{query}'"));
        }
        let mut out = String::new();
        for (index, (title, link, snippet)) in results.iter().enumerate() {
            out.push_str(&format!("{}. {title}\n   {link}\n", index + 1));
            if !snippet.is_empty() {
                out.push_str(&format!("   {snippet}\n"));
            }
        }
        Ok(out)
    }

    /// Body, at most [`MAX_BODY_BYTES`] of it, and its content type.
    async fn get(&self, url: Url) -> Result<(String, String), String> {
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| format!("request failed: {error}"))?;
        let header = |name| {
            let value = response.headers().get(name);
            value.and_then(|value| value.to_str().ok()).unwrap_or("")
        };
        if response.status().is_redirection() {
            let target = header(reqwest::header::LOCATION);
            return Err(format!(
                "the page moved to {target}; fetch that address instead"
            ));
        }
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let content_type = header(reqwest::header::CONTENT_TYPE).to_lowercase();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("read failed: {error}"))?
        {
            body.extend_from_slice(&chunk);
            if body.len() >= MAX_BODY_BYTES {
                body.truncate(MAX_BODY_BYTES);
                break;
            }
        }
        Ok((String::from_utf8_lossy(&body).into_owned(), content_type))
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parse DuckDuckGo lite results: anchors with `rel="nofollow"` are result
/// links; the following `result-snippet` cell (when present) is the summary.
fn parse_ddg_lite(html: &str, max: usize) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    let mut rest = html;
    while results.len() < max {
        let Some(a) = rest.find("rel=\"nofollow\" href=\"") else {
            break;
        };
        let after = &rest[a + "rel=\"nofollow\" href=\"".len()..];
        let Some(hend) = after.find('"') else { break };
        let href = &after[..hend];
        let after_tag = &after[hend..];
        let title = after_tag
            .find('>')
            .and_then(|o| {
                let t = &after_tag[o + 1..];
                t.find("</a>").map(|e| html_to_text(&t[..e]))
            })
            .unwrap_or_default();
        let tail = &after_tag[after_tag.find("</a>").map(|e| e + 4).unwrap_or(0)..];
        let snippet = tail
            .find("result-snippet")
            .and_then(|s| {
                let t = &tail[s..];
                let start = t.find('>')?;
                let end = t.find("</td>")?;
                Some(html_to_text(&t[start + 1..end]))
            })
            .unwrap_or_default();
        // Skip ad/redirect-less junk links.
        if href.starts_with("http") && !title.trim().is_empty() {
            results.push((title, href.to_string(), snippet));
        }
        rest = tail;
    }
    results
}

fn looks_like_html(s: &str) -> bool {
    let head = s
        .trim_start()
        .get(..256.min(s.trim_start().len()))
        .unwrap_or("");
    let h = head.to_lowercase();
    h.starts_with("<!doctype html") || h.starts_with("<html")
}

/// Reduce HTML to readable text: drop script/style blocks, strip tags, decode
/// common entities, collapse whitespace runs.
fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 4);
    // ASCII only: full lowercasing can change byte offsets.
    let lower = html.to_ascii_lowercase();
    let mut i = 0usize;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Skip script/style wholesale.
            let mut skipped = false;
            for skip in ["script", "style"] {
                let open = format!("<{skip}");
                let close = format!("</{skip}>");
                if lower[i..].starts_with(&open) {
                    match lower[i..].find(&close) {
                        Some(end) => i += end + close.len(),
                        None => i = bytes.len(),
                    }
                    skipped = true;
                    break;
                }
            }
            if skipped {
                continue;
            }
            // Block-level tags become newlines so structure survives.
            for block in [
                "</title>",
                "</p>",
                "<br",
                "</div>",
                "</h",
                "</li>",
                "</tr>",
                "</section>",
            ] {
                if lower[i..].starts_with(block) {
                    out.push('\n');
                    break;
                }
            }
            match html[i..].find('>') {
                Some(end) => i += end + 1,
                None => break,
            }
        } else {
            let ch_end = html[i..]
                .char_indices()
                .nth(1)
                .map(|(o, _)| i + o)
                .unwrap_or(bytes.len());
            out.push_str(&html[i..ch_end]);
            i = ch_end;
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        // Last, so that text about entities is not decoded twice.
        .replace("&amp;", "&");
    // Collapse whitespace: max one blank line, trim line ends.
    let mut lines: Vec<String> = Vec::new();
    for line in decoded.lines() {
        let t = line.trim().to_string();
        if t.is_empty() {
            if lines.last().map(|l: &String| l.is_empty()).unwrap_or(true) {
                continue;
            }
            lines.push(String::new());
        } else {
            lines.push(t);
        }
    }
    lines.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_reduces_to_text() {
        let html = r#"<!doctype html><html><head><title>T</title>
            <style>body{color:red}</style><script>alert(1)</script></head>
            <body><h1>Hello &amp; welcome</h1><p>First para</p>
            <p>Second&nbsp;para</p><div>tail</div></body></html>"#;
        let text = html_to_text(html);
        assert!(text.contains("Hello & welcome"), "{text}");
        assert!(text.contains("First para"));
        assert!(text.contains("Second para"));
        assert!(!text.contains("alert(1)"), "script leaked: {text}");
        assert!(!text.contains("color:red"), "style leaked: {text}");
    }

    #[test]
    fn ddg_lite_results_parse() {
        let html = r#"<table>
          <tr><td>1.</td><td><a rel="nofollow" href="https://www.rust-lang.org/" class='result-link'>Rust Programming Language</a></td></tr>
          <tr><td></td><td class='result-snippet'>A language empowering everyone to build reliable software.</td></tr>
          <tr><td>2.</td><td><a rel="nofollow" href="https://doc.rust-lang.org/book/">The Rust Book</a></td></tr>
        </table>"#;
        let r = parse_ddg_lite(html, 8);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "Rust Programming Language");
        assert_eq!(r[0].1, "https://www.rust-lang.org/");
        assert!(r[0].2.contains("empowering everyone"));
        assert_eq!(r[1].1, "https://doc.rust-lang.org/book/");
    }

    #[test]
    fn percent_encoding() {
        assert_eq!(percent_encode("rust async book"), "rust+async+book");
        assert_eq!(percent_encode("a&b=c"), "a%26b%3Dc");
    }

    #[test]
    fn titles_and_entities_read_as_written() {
        let page = "<title>Notes</title><h1>One</h1>&amp;lt; is &lt;";
        assert_eq!(html_to_text(page), "Notes\nOne\n&lt; is <");
    }

    #[test]
    fn letters_that_grow_in_lowercase_do_not_break_parsing() {
        assert_eq!(html_to_text("<p>İİİ</p><b>é</b>"), "İİİ\né");
    }

    #[test]
    fn approval_names_the_real_host() {
        let ask = |url: &str| {
            let arguments = serde_json::json!({ "url": url }).to_string();
            WebBackend::default()
                .approval("Fetch", &arguments)
                .map(|approval| approval.allow_key)
        };
        assert_eq!(ask("https://www.docs.rs/x").as_deref(), Some("web:docs.rs"));
        assert_eq!(
            ask("https://docs.rs@evil.test/").as_deref(),
            Some("web:evil.test")
        );
        assert_eq!(
            ask("http://localhost:80/").as_deref(),
            Some("web:localhost")
        );
        assert_eq!(ask("file:///etc/passwd"), None);
    }

    #[tokio::test]
    async fn only_web_addresses_are_fetched() {
        let web = WebBackend::default();
        for url in ["file:///etc/passwd", "ftp://x", "nonsense"] {
            let arguments = serde_json::json!({ "url": url }).to_string();
            let output = web.call_tool("Fetch", &arguments).await.text;
            assert!(output.starts_with("fetch error"), "{output}");
        }
    }

    /// A server that answers one request.
    async fn serve_once(response: &'static str) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 2048]).await;
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn redirects_to_another_site_are_not_followed() {
        let port = serve_once(
            "HTTP/1.1 302 Found\r\nlocation: http://other.test/\r\ncontent-length: 0\r\n\r\n",
        )
        .await;
        let arguments = format!(r#"{{"url":"http://127.0.0.1:{port}/"}}"#);
        let output = WebBackend::default()
            .call_tool("Fetch", &arguments)
            .await
            .text;
        assert!(output.contains("moved to http://other.test/"), "{output}");
    }

    #[tokio::test]
    async fn pages_arrive_as_marked_text() {
        let port = serve_once(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 9\r\n\r\n<p>Hi</p>",
        )
        .await;
        let arguments = format!(r#"{{"url":"http://127.0.0.1:{port}/"}}"#);
        let output = WebBackend::default()
            .call_tool("Fetch", &arguments)
            .await
            .text;
        assert!(
            output.starts_with("[From the web") && output.ends_with("\nHi"),
            "{output}"
        );
    }

    /// Needs the network: `cargo test -p harxes-infra-web -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn searches_the_live_web() {
        let web = WebBackend::default();
        let output = web
            .call_tool("WebSearch", r#"{"query":"rust programming language"}"#)
            .await
            .text;
        assert!(
            output.contains("\n1. ") && output.contains("http"),
            "{output}"
        );
        let output = web
            .call_tool("Fetch", r#"{"url":"https://www.rust-lang.org/"}"#)
            .await
            .text;
        assert!(output.contains("Rust"), "{output}");
    }
}
