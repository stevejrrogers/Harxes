//! The only way out for a command in the sandbox: a small HTTP proxy that
//! lets it reach a host once the user has allowed it.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harxes_core_domain::ports::PermissionDecider;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Hosts the user allowed, until Harxes is closed.
pub type Allowed = Arc<Mutex<std::collections::BTreeSet<String>>>;

/// How long the user has been asked, which a command's time limit leaves out.
#[derive(Default)]
pub struct Waiting {
    total: Duration,
    since: Option<Instant>,
}

impl Waiting {
    pub fn so_far(&self) -> Duration {
        self.total + self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }
}

pub struct Proxy {
    pub port: u16,
    pub waiting: Arc<Mutex<Waiting>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Guard {
    decider: Arc<dyn PermissionDecider>,
    allowed: Allowed,
    /// Hosts refused for this command. Also held while asking, so that ten
    /// connections to one host are one question.
    refused: tokio::sync::Mutex<BTreeMap<String, ()>>,
    waiting: Arc<Mutex<Waiting>>,
}

impl Proxy {
    pub async fn start(decider: Arc<dyn PermissionDecider>, allowed: Allowed) -> Option<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let guard = Arc::new(Guard {
            decider,
            allowed,
            refused: Default::default(),
            waiting: waiting.clone(),
        });
        let task = tokio::spawn(async move {
            // Dropped with the command, and every connection with it.
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                let guard = guard.clone();
                connections.spawn(async move { guard.serve(stream).await });
                while connections.try_join_next().is_some() {}
            }
        });
        Some(Self {
            port,
            waiting,
            task,
        })
    }
}

impl Guard {
    async fn allows(&self, place: &str) -> bool {
        let known = || self.allowed.lock().is_ok_and(|all| all.contains(place));
        if known() {
            return true;
        }
        let mut refused = self.refused.lock().await;
        if known() || refused.contains_key(place) {
            return known();
        }
        let (decider, asked) = (self.decider.clone(), place.to_string());
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.since = Some(Instant::now());
        }
        let answer = tokio::task::spawn_blocking(move || decider.decide_host(&asked)).await;
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.total = waiting.so_far();
            waiting.since = None;
        }
        if answer.unwrap_or(false) {
            if let Ok(mut allowed) = self.allowed.lock() {
                allowed.insert(place.to_string());
            }
            return true;
        }
        refused.insert(place.to_string(), ());
        false
    }

    async fn serve(&self, mut client: TcpStream) -> Option<()> {
        let head = read_head(&mut client).await?;
        let text = String::from_utf8_lossy(&head).into_owned();
        let (request, rest) = text.split_once("\r\n")?;
        let mut words = request.split(' ');
        let (method, target, version) = (words.next()?, words.next()?, words.next()?);
        let tunnel = method == "CONNECT";
        let (address, path) = if tunnel {
            (target.to_string(), String::new())
        } else {
            let after = target.strip_prefix("http://")?;
            let end = after.find(['/', '?']).unwrap_or(after.len());
            (after[..end].to_string(), after[end..].to_string())
        };
        let (host, port) = split_address(&address, if tunnel { 443 } else { 80 })?;
        let place = match port {
            80 | 443 => host.clone(),
            _ => format!("{host}:{port}"),
        };
        if !self.allows(&place).await {
            let body = format!("Harxes: the user did not allow a connection to {place}\n");
            return refuse(&mut client, "403 Forbidden", &body).await;
        }
        let mut server = match connect(&host, port).await {
            Ok(server) => server,
            Err(error) => {
                let body = format!("Harxes: could not connect to {place}: {error}\n");
                return refuse(&mut client, "502 Bad Gateway", &body).await;
            }
        };
        if tunnel {
            let ready = b"HTTP/1.1 200 Connection established\r\n\r\n";
            client.write_all(ready).await.ok()?;
        } else {
            // One request a connection: the next could name another host.
            let path = if path.starts_with('/') {
                path
            } else {
                format!("/{path}")
            };
            let mut forward = format!("{method} {path} {version}\r\nConnection: close\r\n");
            for line in rest.split("\r\n").take_while(|line| !line.is_empty()) {
                let name = line.split(':').next().unwrap_or_default().to_lowercase();
                if !matches!(name.as_str(), "connection" | "proxy-connection" | "host") {
                    forward.push_str(&format!("{line}\r\n"));
                }
            }
            forward.push_str(&format!("Host: {address}\r\n\r\n"));
            server.write_all(forward.as_bytes()).await.ok()?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        Some(())
    }
}

/// Up to and including the empty line, and nothing after it.
async fn read_head(client: &mut TcpStream) -> Option<Vec<u8>> {
    const LONGEST: usize = 64 * 1024;
    let mut head = Vec::new();
    let mut part = [0; 4096];
    loop {
        let seen = client.peek(&mut part).await.ok().filter(|size| *size > 0)?;
        let start = head.len().saturating_sub(3);
        let known = head.len();
        head.extend_from_slice(&part[..seen]);
        let end = head[start..]
            .windows(4)
            .position(|four| four == b"\r\n\r\n");
        let take = end.map_or(seen, |end| start + end + 4 - known);
        head.truncate(known + take);
        client.read_exact(&mut part[..take]).await.ok()?;
        if end.is_some() {
            return Some(head);
        }
        if head.len() > LONGEST {
            return None;
        }
    }
}

async fn refuse(client: &mut TcpStream, status: &str, body: &str) -> Option<()> {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    client.write_all(reply.as_bytes()).await.ok()
}

fn split_address(address: &str, usual: u16) -> Option<(String, u16)> {
    let (host, port) = match address.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, port.parse().ok()?),
        _ => (address, usual),
    };
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_lowercase();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
    (!host.is_empty() && host.chars().all(plain)).then_some((host, port))
}

/// Connect to a public name, or to an inside address the user saw as such: a
/// name that merely leads to this computer or network is refused.
async fn connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let known = host == "localhost" || host.parse::<IpAddr>().is_ok();
    let found = tokio::net::lookup_host((host, port)).await;
    let found = found.map_err(|error| error.to_string())?;
    let mut failure = "no address found".to_string();
    for address in found {
        if !known && is_inside(address.ip()) {
            failure = "this name leads to a private address".into();
            continue;
        }
        match TcpStream::connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => failure = error.to_string(),
        }
    }
    Err(failure)
}

fn is_inside(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => is_inside(IpAddr::V4(ip)),
            None => {
                let first = ip.segments()[0];
                ip.is_loopback()
                    || ip.is_unspecified()
                    || first & 0xfe00 == 0xfc00
                    || first & 0xffc0 == 0xfe80
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_strictly() {
        let read = |address| split_address(address, 443);
        assert_eq!(read("Example.com."), Some(("example.com".into(), 443)));
        assert_eq!(read("a.dev:8080"), Some(("a.dev".into(), 8080)));
        assert_eq!(read("[::1]:80"), Some(("::1".into(), 80)));
        for bad in ["", ":443", "a.dev:x", "user@a.dev", "a.dev/b", "a\nb"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        for inside in [
            "127.0.0.1",
            "10.1.1.1",
            "169.254.169.254",
            "::1",
            "fd00::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(is_inside(inside.parse().unwrap()), "{inside}");
        }
        assert!(!is_inside("93.184.216.34".parse().unwrap()));
    }
}
