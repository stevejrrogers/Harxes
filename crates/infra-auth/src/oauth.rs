//! Signing in through the browser, for the providers that offer it to other
//! apps: OAuth with PKCE, answered on a loopback address.
//!
//! Claude and Gemini are not here on purpose: both allow other apps only API
//! keys.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD as BASE64};
use harxes_core_domain::ports::ApiKeyPort;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::EnvSecretsVault;

pub const OPENROUTER_KEY: &str = "OPENROUTER_API_KEY";
const CHATGPT_LOGIN: &str = "HARXES_CHATGPT_LOGIN";
const LITELLM_LOGIN: &str = "HARXES_LITELLM_LOGIN";
const HOST_ID: &str = "HARXES_HOST_ID";
const CHATGPT: &str = "https://auth.openai.com";
const CHATGPT_API: &str = "https://api.openai.com/v1";
const PLAN_USE: &str = "chatgpt.tokens.use.direct";
/// How long the user has to approve in the browser.
const PATIENCE: Duration = Duration::from_secs(600);

/// Where to sign in.
#[derive(Debug, Clone, PartialEq)]
pub enum Service {
    ChatGpt,
    OpenRouter,
    /// A LiteLLM proxy with single sign-on, by its address.
    LiteLlm(String),
}

/// A signed-in account, kept as JSON in the system's credential store.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Login {
    access_token: String,
    refresh_token: Option<String>,
    /// Seconds since 1970.
    expires_at: u64,
    client_id: String,
    token_url: String,
    revoke_url: String,
    /// The service the tokens are for; they are never sent elsewhere.
    resource: String,
    account: String,
    /// Shown when signing in again, so the same account is offered.
    id_token: Option<String>,
}

/// Sign in, calling `open` with the page to show in the browser. Returns the
/// account's name where the service tells it.
pub async fn sign_in(service: &Service, open: impl Fn(String)) -> Result<String, String> {
    let vault = EnvSecretsVault;
    match service {
        Service::OpenRouter => {
            let key = openrouter("https://openrouter.ai", open).await?;
            vault.set_secret(OPENROUTER_KEY, &key)?;
            Ok("OpenRouter".into())
        }
        Service::ChatGpt => {
            let login = chatgpt(CHATGPT, load(CHATGPT_LOGIN), &host_id()?, open).await?;
            store(CHATGPT_LOGIN, &login)?;
            Ok(login.account)
        }
        Service::LiteLlm(address) => {
            let login = litellm(address, open).await?;
            store(LITELLM_LOGIN, &login)?;
            Ok(login.account)
        }
    }
}

/// Who is signed in, if anyone.
pub fn account(service: &Service) -> Option<String> {
    match service {
        Service::OpenRouter => EnvSecretsVault
            .has_stored_secret(OPENROUTER_KEY)
            .then(|| "OpenRouter".to_string()),
        Service::ChatGpt => load(CHATGPT_LOGIN).map(|login| login.account),
        Service::LiteLlm(address) => {
            let login = load(LITELLM_LOGIN)?;
            (login.resource == origin(address).ok()?).then_some(login.account)
        }
    }
}

/// Forget the account here, and tell the service to end the sign-in.
pub async fn sign_out(service: &Service) -> Result<(), String> {
    let name = match service {
        Service::OpenRouter => return EnvSecretsVault.delete_secret(OPENROUTER_KEY),
        Service::ChatGpt => CHATGPT_LOGIN,
        Service::LiteLlm(_) => LITELLM_LOGIN,
    };
    let login = load(name);
    EnvSecretsVault.delete_secret(name)?;
    let Some((login, token)) = login.and_then(|l| l.refresh_token.clone().map(|t| (l, t))) else {
        return Ok(());
    };
    let form = [
        ("token", token.as_str()),
        ("token_type_hint", "refresh_token"),
        ("client_id", &login.client_id),
    ];
    let sent = http().post(&login.revoke_url).form(&form).send().await;
    match sent {
        Ok(response) if response.status().is_success() => Ok(()),
        _ => Err(
            "Signed out here, but the service could not be told. You can also remove \
                  Harxes in your account settings there."
                .into(),
        ),
    }
}

/// The access token of a signed-in account, renewed when it runs out.
pub struct LoginKey {
    name: &'static str,
    resource: String,
    /// Only one process may renew at a time: a renewal token works once.
    lock: PathBuf,
    current: tokio::sync::Mutex<Option<Login>>,
}

impl LoginKey {
    /// `None` when nobody is signed in to the service.
    pub fn new(service: &Service, config_dir: impl Into<PathBuf>) -> Option<Self> {
        let (name, resource) = match service {
            Service::OpenRouter => return None,
            Service::ChatGpt => (CHATGPT_LOGIN, CHATGPT_API.to_string()),
            Service::LiteLlm(address) => (LITELLM_LOGIN, origin(address).ok()?),
        };
        load(name)
            .filter(|login| login.resource == resource)
            .map(|login| Self {
                name,
                resource,
                lock: config_dir.into().join(format!("{name}.lock")),
                current: tokio::sync::Mutex::new(Some(login)),
            })
    }
}

#[async_trait::async_trait]
impl ApiKeyPort for LoginKey {
    async fn api_key(&self) -> Result<String, String> {
        let mut current = self.current.lock().await;
        if let Some(login) = current.as_ref().filter(|login| login.is_fresh()) {
            return Ok(login.access_token.clone());
        }
        let path = self.lock.clone();
        let _lock = tokio::task::spawn_blocking(move || {
            let file = std::fs::File::create(path)?;
            file.lock()?;
            Ok::<_, std::io::Error>(file)
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("could not renew the sign-in: {error}"))?;
        // Another window may have renewed it, or signed out, in the meantime.
        let login = load(self.name)
            .filter(|login| login.resource == self.resource)
            .ok_or("you are signed out; sign in again")?;
        let login = if login.is_fresh() {
            login
        } else {
            let renewed = renew(&login).await?;
            store(self.name, &renewed)?;
            renewed
        };
        let token = login.access_token.clone();
        *current = Some(login);
        Ok(token)
    }
}

impl Login {
    fn is_fresh(&self) -> bool {
        self.expires_at > now() + 60
    }
}

async fn renew(login: &Login) -> Result<Login, String> {
    let again = "your sign-in has expired; sign in again";
    let refresh = login.refresh_token.as_deref().ok_or(again)?;
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("client_id", &login.client_id),
        ("resource", &login.resource),
    ];
    let reply = match post_form(&login.token_url, &form).await {
        Ok(reply) => reply,
        // Refused, rather than out of reach.
        Err(Failure::Refused(_)) => return Err(again.into()),
        Err(Failure::Unreachable(error)) => return Err(error),
    };
    let tokens = Tokens::read(&reply)?;
    Ok(Login {
        access_token: tokens.access,
        refresh_token: tokens.refresh.or(login.refresh_token.clone()),
        expires_at: tokens.expires_at,
        id_token: tokens.id.or(login.id_token.clone()),
        ..login.clone()
    })
}

// ---- The services ----

async fn openrouter(site: &str, open: impl Fn(String)) -> Result<String, String> {
    let callback = Callback::listen("localhost", 0).await?;
    let (verifier, state) = (secret()?, secret()?);
    let page = page(
        &format!("{site}/auth"),
        &[
            ("callback_url", &callback.address),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("key_label", "Harxes"),
            ("state", &state),
        ],
    )?;
    open(page);
    let answer = callback.answer(&state).await?;
    let body = json!({
        "code": answer.get("code")?,
        "code_verifier": verifier,
        "code_challenge_method": "S256",
    });
    let request = http().post(format!("{site}/api/v1/auth/keys")).json(&body);
    let reply = read(request).await.map_err(Failure::text)?;
    let key = reply["key"].as_str().filter(|key| !key.is_empty());
    key.map(str::to_string)
        .ok_or_else(|| "OpenRouter sent no key".to_string())
}

async fn chatgpt(
    site: &str,
    earlier: Option<Login>,
    host_id: &str,
    open: impl Fn(String),
) -> Result<Login, String> {
    // The documented port; another one if it is taken.
    let callback = match Callback::listen("127.0.0.1", 1455).await {
        Ok(callback) => callback,
        Err(_) => Callback::listen("127.0.0.1", 0).await?,
    };
    // The first sign-in registers this app and is given an id to keep.
    let known = earlier.map(|login| (login.client_id, login.id_token));
    match chatgpt_once(site, &callback, known, host_id, &open).await {
        // OpenAI's advice for a refused code: ask again, as the app it has
        // just registered. Once only, or the browser would keep opening.
        Err(ChatGptFailure::CodeRefused { client_id }) => {
            let known = Some((client_id, None));
            chatgpt_once(site, &callback, known, host_id, &open).await
        }
        result => result,
    }
    .map_err(|failure| match failure {
        ChatGptFailure::CodeRefused { .. } => {
            "ChatGPT refused to finish the sign-in (invalid_grant). Your ChatGPT plan may \
             not allow use in other apps; its approval page says so"
                .into()
        }
        ChatGptFailure::Other(error) => error,
    })
}

enum ChatGptFailure {
    CodeRefused { client_id: String },
    Other(String),
}

impl From<String> for ChatGptFailure {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl From<&str> for ChatGptFailure {
    fn from(error: &str) -> Self {
        Self::Other(error.into())
    }
}

/// `known` is this app's id, and the account that used it before.
async fn chatgpt_once(
    site: &str,
    callback: &Callback,
    known: Option<(String, Option<String>)>,
    host_id: &str,
    open: impl Fn(String),
) -> Result<Login, ChatGptFailure> {
    let (verifier, state, nonce) = (secret()?, secret()?, secret()?);
    let scope = format!("openid profile email offline_access resource.invoke {PLAN_USE}");
    let challenge = challenge(&verifier);
    let mut query = vec![
        ("ext_agent_host_id", host_id),
        ("response_type", "code"),
        ("redirect_uri", &callback.address),
        ("scope", &scope),
        ("resource", CHATGPT_API),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ];
    match &known {
        Some((client_id, id_token)) => {
            query.push(("client_id", client_id));
            if let Some(id_token) = id_token {
                query.push(("id_token_hint", id_token));
            }
        }
        None => {
            query.push(("client_id", "dynamic_agent_client"));
            query.push(("agent_name_hint", "Harxes"));
        }
    }
    open(page(&format!("{site}/api/accounts/authorize"), &query)?);
    let answer = callback.answer(&state).await?;
    if answer.get("iss").is_ok_and(|issuer| issuer != site) {
        return Err("the answer did not come from ChatGPT".into());
    }
    let client_id = match (&known, answer.get("client_id")) {
        (Some((known, _)), Ok(given)) if given != known.as_str() => {
            return Err("ChatGPT answered for another app".into());
        }
        (Some((known, _)), _) => known.clone(),
        (None, given) => given?.to_string(),
    };
    let token_url = format!("{site}/api/accounts/oauth/token");
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", &client_id),
        ("code", answer.get("code")?),
        ("code_verifier", &verifier),
        ("redirect_uri", &callback.address),
        ("resource", CHATGPT_API),
    ];
    let reply = match post_form(&token_url, &form).await {
        Err(Failure::Refused(text)) if text.contains("invalid_grant") => {
            return Err(ChatGptFailure::CodeRefused { client_id });
        }
        reply => reply.map_err(Failure::text)?,
    };
    let tokens = Tokens::read(&reply)?;
    let id_token = tokens.id.ok_or("ChatGPT sent no account")?;
    let claims = claims(&id_token, site, &client_id, &nonce)?;
    let granted = reply["scope"].as_str().unwrap_or_default();
    if !granted.split(' ').any(|scope| scope == PLAN_USE) {
        return Err("ChatGPT did not allow Harxes to use your plan".into());
    }
    let account = claims["email"].as_str().or(claims["name"].as_str());
    Ok(Login {
        access_token: tokens.access,
        refresh_token: tokens.refresh,
        expires_at: tokens.expires_at,
        client_id,
        token_url,
        revoke_url: format!("{site}/api/accounts/oauth/revoke"),
        resource: CHATGPT_API.into(),
        account: account.unwrap_or("ChatGPT").to_string(),
        id_token: Some(id_token),
    })
}

async fn litellm(address: &str, open: impl Fn(String)) -> Result<Login, String> {
    let proxy = origin(address)?;
    let request = http().get(format!("{proxy}/.well-known/litellm-cli-auth"));
    let about = read(request).await.map_err(|failure| match failure {
        Failure::Refused(_) => {
            "this proxy has no browser sign-in; enter a key from its administrator".to_string()
        }
        Failure::Unreachable(error) => error,
    })?;
    if about["contract_version"] != 1 {
        return Err("this proxy uses a newer kind of sign-in; enter a key instead".into());
    }
    let endpoint = |name: &str| {
        let url = about[name].as_str().unwrap_or_default();
        // The proxy says where to send secrets; only itself will do.
        match origin(url) {
            Ok(found) if found == proxy => Ok(url.to_string()),
            _ => Err(format!(
                "the proxy names another address for signing in ({url}); use that address"
            )),
        }
    };
    let (authorize_url, token_url) = (
        endpoint("authorization_endpoint")?,
        endpoint("token_endpoint")?,
    );
    let (register_url, revoke_url) = (
        endpoint("registration_endpoint")?,
        endpoint("revocation_endpoint")?,
    );
    let resource = about["resource"].as_str().unwrap_or(&proxy).to_string();
    let callback = Callback::listen("127.0.0.1", 0).await?;
    let register = http().post(register_url).json(&json!({
        "client_name": "Harxes",
        "redirect_uris": [callback.address],
        "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
    }));
    let registered = read(register).await.map_err(Failure::text)?;
    let client_id = registered["client_id"]
        .as_str()
        .ok_or("the proxy did not accept Harxes")?
        .to_string();
    let (verifier, state) = (secret()?, secret()?);
    open(page(
        &authorize_url,
        &[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", &callback.address),
            ("state", &state),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("resource", &resource),
        ],
    )?);
    let answer = callback.answer(&state).await?;
    let form = [
        ("grant_type", "authorization_code"),
        ("code", answer.get("code")?),
        ("redirect_uri", &callback.address),
        ("client_id", &client_id),
        ("code_verifier", &verifier),
        ("resource", &resource),
    ];
    let reply = post_form(&token_url, &form).await.map_err(Failure::text)?;
    let tokens = Tokens::read(&reply)?;
    Ok(Login {
        access_token: tokens.access,
        refresh_token: tokens.refresh,
        expires_at: tokens.expires_at,
        client_id,
        token_url,
        revoke_url,
        resource: proxy,
        account: reply["user_id"].as_str().unwrap_or("LiteLLM").to_string(),
        id_token: None,
    })
}

// ---- Shared steps ----

struct Tokens {
    access: String,
    refresh: Option<String>,
    id: Option<String>,
    expires_at: u64,
}

impl Tokens {
    fn read(reply: &Value) -> Result<Self, String> {
        let text = |key: &str| {
            let text = reply[key].as_str().filter(|text| !text.is_empty());
            text.map(str::to_string)
        };
        Ok(Self {
            access: text("access_token").ok_or("the sign-in gave no access")?,
            refresh: text("refresh_token"),
            id: text("id_token"),
            expires_at: now() + reply["expires_in"].as_u64().unwrap_or(3600),
        })
    }
}

/// Read an ID token. It came straight from the issuer over TLS, for which
/// OpenID Connect (Core 3.1.3.7) lets the connection stand in for checking the
/// signature; who it is for and from still has to be right.
fn claims(token: &str, issuer: &str, client: &str, nonce: &str) -> Result<Value, String> {
    let wrong = |what: &str| format!("the sign-in answer has a wrong {what}");
    let body = token.split('.').nth(1).unwrap_or_default();
    let claims: Value = BASE64
        .decode(body)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| wrong("format"))?;
    let audience = &claims["aud"];
    let for_us = audience == client
        || matches!(audience, Value::Array(all) if all.len() == 1 && all[0] == client);
    if claims["iss"] != issuer {
        Err(wrong("issuer"))
    } else if !for_us {
        Err(wrong("audience"))
    } else if claims["nonce"] != nonce {
        Err(wrong("nonce"))
    } else if claims["exp"].as_u64().unwrap_or(0) + 60 < now() {
        Err(wrong("date"))
    } else {
        Ok(claims)
    }
}

/// The page the browser returns to.
struct Callback {
    listener: TcpListener,
    address: String,
}

const CALLBACK_PATH: &str = "/auth/callback";

struct Answer(Vec<(String, String)>);

impl Answer {
    fn get(&self, name: &str) -> Result<&str, String> {
        let found = self.0.iter().find(|(key, _)| key == name);
        found
            .map(|(_, value)| value.as_str())
            .ok_or_else(|| format!("the sign-in answer has no {name}"))
    }
}

impl Callback {
    /// `host` is the name to give the service; only this computer can connect.
    async fn listen(host: &str, port: u16) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("could not wait for the browser: {error}");
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        Ok(Self {
            listener,
            address: format!("http://{host}:{port}{CALLBACK_PATH}"),
        })
    }

    async fn answer(&self, state: &str) -> Result<Answer, String> {
        let waiting = async {
            loop {
                let Ok((stream, _)) = self.listener.accept().await else {
                    continue;
                };
                // Anything else on this computer can connect too, so a request
                // that is not the answer is turned away and waiting goes on.
                let visit = tokio::time::timeout(Duration::from_secs(5), visit(stream, state));
                if let Ok(Some(answer)) = visit.await {
                    return answer;
                }
            }
        };
        tokio::time::timeout(PATIENCE, waiting)
            .await
            .unwrap_or_else(|_| Err("nobody approved the sign-in in time".into()))
    }
}

/// Handle one request to the callback page. `None` when it is not the answer.
async fn visit(mut stream: TcpStream, state: &str) -> Option<Result<Answer, String>> {
    let mut request = Vec::new();
    while !request.windows(4).any(|end| end == b"\r\n\r\n") && request.len() < 16 * 1024 {
        if stream.read_buf(&mut request).await.ok()? == 0 {
            break;
        }
    }
    let request = String::from_utf8_lossy(&request);
    let answer = read_answer(request.lines().next().unwrap_or_default(), state);
    let (status, text) = match &answer {
        Some(Ok(_)) => (
            "200 OK",
            "Signed in. You can close this page and go back to Harxes.",
        ),
        Some(Err(_)) => (
            "200 OK",
            "Not signed in. You can close this page and go back to Harxes.",
        ),
        None => ("404 Not Found", "Nothing here."),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>Harxes</title>\
         <body style=\"font:18px system-ui;margin:20vh auto;max-width:30em;text-align:center\">{text}"
    );
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
    answer
}

/// Read `GET /auth/callback?... HTTP/1.1`.
fn read_answer(line: &str, state: &str) -> Option<Result<Answer, String>> {
    let target = line.strip_prefix("GET ")?.split(' ').next()?;
    let url = Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    if url.path() != CALLBACK_PATH {
        return None;
    }
    let answer = Answer(url.query_pairs().into_owned().collect());
    let given = answer.get("state").ok().map(str::to_string);
    if given.as_deref().is_some_and(|given| given != state) {
        return None;
    }
    if let Ok(error) = answer.get("error") {
        let detail = answer.get("error_description").unwrap_or(error);
        let detail: String = detail.chars().take(200).collect();
        return Some(Err(match error {
            "access_denied" => "the sign-in was refused in the browser".to_string(),
            _ => format!("the sign-in failed: {detail}"),
        }));
    }
    // Without our own state it may be someone else's sign-in being slipped in.
    given.is_some().then_some(Ok(answer))
}

enum Failure {
    Refused(String),
    Unreachable(String),
}

impl Failure {
    fn text(self) -> String {
        match self {
            Self::Refused(text) | Self::Unreachable(text) => text,
        }
    }
}

async fn post_form(url: &str, form: &[(&str, &str)]) -> Result<Value, Failure> {
    read(http().post(url).form(form)).await
}

async fn read(request: reqwest::RequestBuilder) -> Result<Value, Failure> {
    let unreachable =
        |error: reqwest::Error| Failure::Unreachable(format!("could not reach it: {error}"));
    let response = request.send().await.map_err(unreachable)?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_default();
    if status.is_success() {
        return Ok(body);
    }
    let reason = ["/error_description", "/error/message", "/message", "/error"]
        .iter()
        .find_map(|path| body.pointer(path)?.as_str())
        .unwrap_or("no reason given");
    let text = format!(
        "the sign-in was refused (HTTP {}): {reason}",
        status.as_u16()
    );
    Err(if status.is_client_error() && status.as_u16() != 429 {
        Failure::Refused(text)
    } else {
        Failure::Unreachable(text)
    })
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        // Tokens go only where they were meant to.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

fn page(address: &str, query: &[(&str, &str)]) -> Result<String, String> {
    Url::parse_with_params(address, query)
        .map(String::from)
        .map_err(|error| format!("wrong sign-in address: {error}"))
}

/// `https://proxy:4000` of any address on that proxy.
fn origin(address: &str) -> Result<String, String> {
    let address = address.trim();
    let url = Url::parse(address).map_err(|_| format!("{address:?} is not a web address"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{address:?} is not a web address"));
    }
    Ok(url.origin().ascii_serialization())
}

fn challenge(verifier: &str) -> String {
    BASE64.encode(Sha256::digest(verifier))
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| format!("no randomness: {error}"))?;
    Ok(bytes)
}

fn secret() -> Result<String, String> {
    Ok(BASE64.encode(random::<32>()?))
}

/// An id for this computer that says nothing about it.
fn host_id() -> Result<String, String> {
    if let Some(id) = EnvSecretsVault.get_stored_secret(HOST_ID) {
        return Ok(id);
    }
    let id = uuid(random()?);
    EnvSecretsVault.set_secret(HOST_ID, &id)?;
    Ok(id)
}

fn uuid(mut bytes: [u8; 16]) -> String {
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn load(name: &str) -> Option<Login> {
    serde_json::from_str(&EnvSecretsVault.get_stored_secret(name)?).ok()
}

fn store(name: &str, login: &Login) -> Result<(), String> {
    let text = serde_json::to_string(login).map_err(|error| error.to_string())?;
    EnvSecretsVault
        .set_secret(name, &text)
        .map_err(|error| format!("could not save the sign-in: {error}"))
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map(|time| time.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests;
