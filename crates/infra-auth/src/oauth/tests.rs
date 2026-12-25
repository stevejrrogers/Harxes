use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;

/// A small web service: answers by path, and remembers what it was sent.
struct Fake {
    site: String,
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

async fn fake(replies: impl Fn(&str, &str) -> (u16, Value) + Send + Sync + 'static) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    let (seen, here) = (requests.clone(), site.clone());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut text = String::new();
            let mut buffer = [0; 4096];
            loop {
                let count = stream.read(&mut buffer).await.unwrap();
                text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head.lines().find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                });
                if count == 0 || body.len() >= length.unwrap_or(0) {
                    break;
                }
            }
            let path = text.split(' ').nth(1).unwrap().to_string();
            let body = text.split_once("\r\n\r\n").unwrap().1.to_string();
            let (status, reply) = replies(&path, &here);
            seen.lock().unwrap().push((path, body));
            let reply = reply.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    Fake { site, requests }
}

fn query(url: &str) -> HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// Play the browser: approve, coming back with `extra` in the address.
fn approve(back: &'static str, extra: &'static str) -> (impl Fn(String), Arc<Mutex<String>>) {
    let opened: Arc<Mutex<String>> = Default::default();
    let page = opened.clone();
    let open = move |url: String| {
        let asked = query(&url);
        *page.lock().unwrap() = url;
        tokio::spawn(async move {
            let callback = asked[back].replace("localhost", "127.0.0.1");
            // Someone else's answer must not end the wait.
            let forged = format!("{callback}?code=evil&state=guess");
            assert_eq!(http().get(forged).send().await.unwrap().status(), 404);
            let answer = format!("{callback}?code=C1&state={}{extra}", asked["state"]);
            http().get(answer).send().await.unwrap();
        });
    };
    (open, opened)
}

fn form(body: &str) -> HashMap<String, String> {
    query(&format!("http://x/?{body}"))
}

#[tokio::test]
async fn openrouter_gives_a_key_for_the_code() {
    let fake = fake(|_, _| (200, json!({"key": "sk-or-1"}))).await;
    let (open, opened) = approve("callback_url", "");
    assert_eq!(openrouter(&fake.site, open).await.unwrap(), "sk-or-1");
    let (path, body) = fake.requests.lock().unwrap()[0].clone();
    assert_eq!(path, "/api/v1/auth/keys");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["code"], "C1");
    let asked = query(&opened.lock().unwrap());
    let verifier = body["code_verifier"].as_str().unwrap();
    assert_eq!(asked["code_challenge"], challenge(verifier));
}

#[tokio::test]
async fn litellm_registers_signs_in_and_renews() {
    let fake = fake(|path, site| match path {
        "/.well-known/litellm-cli-auth" => (
            200,
            json!({
                "contract_version": 1, "resource": site,
                "authorization_endpoint": format!("{site}/authorize"),
                "token_endpoint": format!("{site}/token"),
                "registration_endpoint": format!("{site}/register"),
                "revocation_endpoint": format!("{site}/revoke"),
            }),
        ),
        "/register" => (200, json!({"client_id": "llm_1"})),
        _ => (
            200,
            json!({"access_token": "A", "refresh_token": "R2", "expires_in": 30, "user_id": "me"}),
        ),
    })
    .await;
    let (open, _) = approve("redirect_uri", "");
    let login = litellm(&format!("{}/v1/chat/completions", fake.site), open)
        .await
        .unwrap();
    assert_eq!(
        (login.account.as_str(), login.resource.as_str()),
        ("me", fake.site.as_str())
    );
    // Half a minute left is too little to start a reply with.
    assert!(!login.is_fresh());
    let earlier = Login {
        refresh_token: Some("R1".into()),
        ..login
    };
    let renewed = renew(&earlier).await.unwrap();
    assert_eq!(renewed.refresh_token.as_deref(), Some("R2"));
    let sent = form(&fake.requests.lock().unwrap().last().unwrap().1);
    assert_eq!(sent["refresh_token"], "R1");
    assert_eq!(sent["resource"], fake.site);
}

#[tokio::test]
async fn a_proxy_cannot_send_the_sign_in_elsewhere() {
    let fake = fake(|_, _| {
        (
            200,
            json!({
                "contract_version": 1,
                "authorization_endpoint": "https://evil.example/authorize",
            }),
        )
    })
    .await;
    let error = litellm(&fake.site, |_| panic!("opened a page")).await;
    assert!(error.unwrap_err().contains("evil.example"));
}

#[tokio::test]
async fn a_refused_renewal_asks_to_sign_in_again() {
    let fake = fake(|_, _| (400, json!({"error": "invalid_grant"}))).await;
    let login = Login {
        access_token: "A".into(),
        refresh_token: Some("R".into()),
        expires_at: 0,
        client_id: "c".into(),
        token_url: fake.site.clone(),
        revoke_url: String::new(),
        resource: String::new(),
        account: String::new(),
        id_token: None,
    };
    assert!(renew(&login).await.unwrap_err().contains("sign in again"));
}

fn id_token(claims: Value) -> String {
    format!("h.{}.s", BASE64.encode(claims.to_string()))
}

#[test]
fn an_id_token_must_be_for_this_sign_in() {
    let good = json!({"iss": "i", "aud": "c", "nonce": "n", "exp": now() + 100, "email": "a@b"});
    let check = |claims: &Value| claims_of(claims);
    fn claims_of(value: &Value) -> Result<Value, String> {
        claims(&id_token(value.clone()), "i", "c", "n")
    }
    assert_eq!(check(&good).unwrap()["email"], "a@b");
    for (key, value) in [
        ("iss", json!("x")),
        ("aud", json!("x")),
        ("aud", json!(["c", "x"])),
        ("nonce", json!("x")),
        ("exp", json!(1)),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(check(&bad).is_err(), "{key}");
    }
}

#[tokio::test]
async fn chatgpt_keeps_the_client_id_it_is_given() {
    // The nonce is only known once the page is opened, so the reply takes it
    // from there.
    let nonce: Arc<Mutex<String>> = Default::default();
    let told = nonce.clone();
    let fake = fake(move |_, site| {
        let token = id_token(json!({
            "iss": site, "aud": "oaiapp_1", "exp": now() + 100,
            "nonce": *told.lock().unwrap(), "email": "me@example.com"
        }));
        (
            200,
            json!({
                "access_token": "A", "refresh_token": "R", "id_token": token, "expires_in": 3600,
                "scope": "openid chatgpt.tokens.use.direct"
            }),
        )
    })
    .await;
    let (open, opened) = approve("redirect_uri", "&client_id=oaiapp_1");
    let first = move |url: String| {
        *nonce.lock().unwrap() = query(&url)["nonce"].clone();
        open(url);
    };
    let login = chatgpt(&fake.site, None, "urn:uuid:1", first)
        .await
        .unwrap();
    assert_eq!(login.client_id, "oaiapp_1");
    assert_eq!(login.account, "me@example.com");
    assert!(login.is_fresh());
    let asked = query(&opened.lock().unwrap());
    assert_eq!(asked["client_id"], "dynamic_agent_client");
    assert_eq!(asked["resource"], CHATGPT_API);
    let sent = form(&fake.requests.lock().unwrap()[0].1);
    assert_eq!(sent["client_id"], "oaiapp_1");
}

#[test]
fn only_our_own_answer_counts() {
    let read = |line: &str| read_answer(line, "S");
    assert!(read("GET /favicon.ico HTTP/1.1").is_none());
    assert!(read("GET /auth/callback?code=1 HTTP/1.1").is_none());
    assert!(read("GET /auth/callback?code=1&state=X HTTP/1.1").is_none());
    assert!(read("POST /auth/callback?code=1&state=S HTTP/1.1").is_none());
    let answer = read("GET /auth/callback?code=a%2Fb&state=S HTTP/1.1").unwrap();
    assert_eq!(answer.unwrap().get("code"), Ok("a/b"));
    let refused = read("GET /auth/callback?error=access_denied HTTP/1.1").unwrap();
    assert!(refused.is_err());
    assert_eq!(
        origin("http://localhost:4000/v1/x").unwrap(),
        "http://localhost:4000"
    );
    assert!(origin("localhost:4000").is_err());
    assert!(uuid([255; 16]).starts_with("urn:uuid:ffffffff-ffff-4fff-bfff-"));
}

#[tokio::test]
async fn chatgpt_asks_once_more_when_the_code_is_refused() {
    let fake = fake(|_, _| (400, json!({ "error": "invalid_grant" }))).await;
    let (approve, _) = approve("redirect_uri", "&client_id=oaiapp_1");
    let pages: Arc<Mutex<Vec<String>>> = Default::default();
    let seen = pages.clone();
    let open = move |url: String| {
        seen.lock().unwrap().push(url.clone());
        approve(url);
    };
    let result = chatgpt(&fake.site, None, "urn:uuid:1", open).await;
    assert!(result.err().unwrap().contains("invalid_grant"));
    let pages = pages.lock().unwrap();
    assert_eq!(pages.len(), 2);
    let (first, second) = (query(&pages[0]), query(&pages[1]));
    assert_eq!(first["client_id"], "dynamic_agent_client");
    assert_eq!(second["client_id"], "oaiapp_1");
    assert_ne!(first["state"], second["state"]);
    assert_ne!(first["code_challenge"], second["code_challenge"]);
}
