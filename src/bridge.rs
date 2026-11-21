//! Authenticated loopback bridge between the POM proxy and `goose serve`.
//!
//! The node mounts this bridge at `/api/ui/plugins/goose/proxy` (the
//! `ui.upstream` answer) and adds `x-pom-plugin-token`; the bridge refuses
//! anything without it, strips what the browser sent that Goose must not see
//! (cookies, the POM token, `Origin`, forwarding headers), adds Goose's
//! `X-Secret-Key` and passes HTTP and WebSocket traffic to `goose serve` on
//! loopback. Goose's own Origin check only accepts loopback origins; without
//! `Origin` it treats the caller as local, which the POM token proves.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

const DEFAULT_PREFIX: &str = "/api/ui/plugins/goose/proxy";
const MAX_HEAD: usize = 64 * 1024;

/// Request headers never sent to Goose.
const DROPPED_REQUEST: &[&str] = &[
    "host",
    "x-pom-plugin-token",
    "x-secret-key",
    "x-forwarded-prefix",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-real-ip",
    "forwarded",
    "cookie",
    "authorization",
    "origin",
    "referer",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "upgrade",
    "te",
    "sec-fetch-site",
    "sec-fetch-mode",
    "sec-fetch-dest",
    "sec-fetch-user",
];

pub struct Bridge {
    pub port: u16,
    pub token: String,
    stop: Arc<AtomicBool>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Starts the bridge on `127.0.0.1:0` in front of `goose serve` on
/// `upstream`, which requires `secret` in `X-Secret-Key`.
pub fn start(upstream: u16, secret: String) -> io::Result<Bridge> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let token = random_token()?;
    let stop = Arc::new(AtomicBool::new(false));
    let (accept_token, accept_stop) = (token.clone(), Arc::clone(&stop));
    thread::spawn(move || {
        for stream in listener.incoming() {
            if accept_stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let (token, secret) = (accept_token.clone(), secret.clone());
            thread::spawn(move || {
                let _ = handle(stream, upstream, &token, &secret);
            });
        }
    });
    Ok(Bridge { port, token, stop })
}

pub fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| io::Error::other("no system randomness"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Head {
    first: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn read_head(reader: &mut impl BufRead) -> io::Result<Head> {
    let mut first = String::new();
    let mut total = reader.read_line(&mut first)?;
    if total == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        total += read;
        if read == 0 || total > MAX_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    Ok(Head {
        first: first.trim_end_matches(['\r', '\n']).to_owned(),
        headers,
    })
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn cross_site(head: &Head) -> bool {
    head.get("sec-fetch-site")
        .is_some_and(|site| !matches!(site.to_ascii_lowercase().as_str(), "same-origin" | "none"))
}

/// The mount point the node announces, kept only when it is a plain path.
fn clean_prefix(value: Option<&str>) -> String {
    let prefix = value.unwrap_or(DEFAULT_PREFIX).trim_end_matches('/');
    let plain = prefix.starts_with('/')
        && !prefix.starts_with("//")
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte));
    if plain && !prefix.is_empty() {
        prefix.to_owned()
    } else {
        DEFAULT_PREFIX.to_owned()
    }
}

/// The path Goose sees: the request target without the mount point, and
/// without a `token` query a caller may have tried to smuggle.
fn upstream_target(target: &str, prefix: &str) -> String {
    let rest = target.strip_prefix(prefix).unwrap_or(target);
    let rest = if rest.starts_with('/') {
        rest.to_owned()
    } else {
        format!("/{rest}")
    };
    match rest.split_once('?') {
        Some((path, query)) => {
            let kept: Vec<&str> = query
                .split('&')
                .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some("token"))
                .collect();
            if kept.is_empty() {
                path.to_owned()
            } else {
                format!("{path}?{}", kept.join("&"))
            }
        }
        None => rest,
    }
}

fn refuse(writer: &mut TcpStream, status: &str) -> io::Result<()> {
    writer.write_all(
        format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes(),
    )
}

fn handle(client: TcpStream, upstream: u16, token: &str, secret: &str) -> io::Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(client.try_clone()?);
    let head = read_head(&mut reader)?;
    let mut writer = client.try_clone()?;
    let authorized = head
        .get("x-pom-plugin-token")
        .is_some_and(|given| constant_time_eq(given.as_bytes(), token.as_bytes()));
    if !authorized {
        return refuse(&mut writer, "401 Unauthorized");
    }
    if cross_site(&head) {
        return refuse(&mut writer, "403 Forbidden");
    }
    let mut parts = head.first.splitn(3, ' ');
    let (method, target) = (parts.next().unwrap_or("GET"), parts.next().unwrap_or("/"));
    let prefix = clean_prefix(head.get("x-forwarded-prefix"));
    let path = upstream_target(target, &prefix);
    let websocket = head
        .get("upgrade")
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let local = format!("127.0.0.1:{upstream}");

    let mut request =
        format!("{method} {path} HTTP/1.1\r\nhost: {local}\r\nx-secret-key: {secret}\r\n");
    for (name, value) in &head.headers {
        if !DROPPED_REQUEST
            .iter()
            .any(|dropped| name.eq_ignore_ascii_case(dropped))
        {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if websocket {
        request.push_str("connection: Upgrade\r\nupgrade: websocket\r\n\r\n");
    } else {
        request.push_str("connection: close\r\n\r\n");
    }

    let server = match TcpStream::connect(&local) {
        Ok(server) => server,
        Err(_) => return refuse(&mut writer, "502 Bad Gateway"),
    };
    let mut to_server = server.try_clone()?;
    to_server.write_all(request.as_bytes())?;
    client.set_read_timeout(None)?;
    if websocket {
        return pipe_both(reader, client, server);
    }
    // HTTP: the request body (if any) goes up while the reply streams down
    // untouched (ACP over HTTP uses server-sent events).
    let length = head
        .get("content-length")
        .and_then(|value| value.parse::<u64>().ok());
    if length.is_some_and(|length| length > 0) {
        let mut body_target = server.try_clone()?;
        let length = length.unwrap_or(0);
        thread::spawn(move || {
            let _ = io::copy(&mut reader.take(length), &mut body_target);
        });
    }
    let mut from_server = server.try_clone()?;
    io::copy(&mut from_server, &mut writer)?;
    writer.flush()?;
    let _ = server.shutdown(Shutdown::Both);
    let _ = client.shutdown(Shutdown::Both);
    Ok(())
}

fn pipe_both(
    mut from_client: BufReader<TcpStream>,
    client: TcpStream,
    server: TcpStream,
) -> io::Result<()> {
    let mut to_server = server.try_clone()?;
    let (client_end, server_end) = (client.try_clone()?, server.try_clone()?);
    let upward = thread::spawn(move || {
        let _ = io::copy(&mut from_client, &mut to_server);
        let _ = server_end.shutdown(Shutdown::Both);
    });
    let (mut from_server, mut to_client) = (server, client);
    let _ = io::copy(&mut from_server, &mut to_client);
    let _ = client_end.shutdown(Shutdown::Both);
    let _ = upward.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: &str = DEFAULT_PREFIX;

    /// An upstream that echoes what it saw; on a WebSocket upgrade it answers
    /// 101 and then echoes bytes.
    fn upstream_echo() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let head = read_head(&mut reader).unwrap();
                    let mut stream = stream;
                    if head.get("upgrade").is_some() {
                        write!(stream, "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\n\r\n").unwrap();
                        let mut byte = [0u8; 4];
                        reader.read_exact(&mut byte).unwrap();
                        stream.write_all(&byte).unwrap();
                        return;
                    }
                    let seen = format!(
                        "{}|secret={}|cookie={}|token={}|origin={}|fwd={}",
                        head.first,
                        head.get("x-secret-key").unwrap_or("-"),
                        head.get("cookie").unwrap_or("-"),
                        head.get("x-pom-plugin-token").unwrap_or("-"),
                        head.get("origin").unwrap_or("-"),
                        head.get("x-forwarded-for").unwrap_or("-"),
                    );
                    let mut body = vec![
                        0u8;
                        head.get("content-length")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0)
                    ];
                    reader.read_exact(&mut body).unwrap();
                    let body = format!("{seen}|body={}", String::from_utf8_lossy(&body));
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                });
            }
        });
        port
    }

    fn call(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn bridge_refuses_without_plugin_token() {
        let bridge = start(upstream_echo(), "s3cret".into()).unwrap();
        let reply = call(
            bridge.port,
            &format!("GET {P}/acp HTTP/1.1\r\nhost: a\r\n\r\n"),
        );
        assert!(reply.starts_with("HTTP/1.1 401"), "{reply}");
        let reply = call(
            bridge.port,
            &format!("GET {P}/acp HTTP/1.1\r\nx-pom-plugin-token: wrong\r\n\r\n"),
        );
        assert!(reply.starts_with("HTTP/1.1 401"), "{reply}");
    }

    #[test]
    fn bridge_injects_goose_secret_and_strips_pom_headers() {
        let bridge = start(upstream_echo(), "s3cret".into()).unwrap();
        let reply = call(
            bridge.port,
            &format!(
                "POST {P}/acp?token=guess&a=1 HTTP/1.1\r\nhost: pom\r\nx-pom-plugin-token: {}\r\nx-forwarded-prefix: {P}\r\nx-forwarded-for: 10.0.0.9\r\ncookie: s=1\r\norigin: https://pom\r\nx-secret-key: forged\r\ncontent-length: 5\r\n\r\nhello",
                bridge.token
            ),
        );
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.contains("POST /acp?a=1 HTTP/1.1"), "{reply}");
        assert!(reply.contains("secret=s3cret|"), "{reply}");
        assert!(reply.contains("cookie=-|token=-|origin=-|fwd=-"), "{reply}");
        assert!(reply.contains("body=hello"), "{reply}");
    }

    #[test]
    fn bridge_refuses_a_cross_site_request() {
        let bridge = start(upstream_echo(), "s".into()).unwrap();
        let reply = call(
            bridge.port,
            &format!("GET {P}/acp HTTP/1.1\r\nx-pom-plugin-token: {}\r\nsec-fetch-site: cross-site\r\n\r\n", bridge.token),
        );
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    }

    #[test]
    fn bridge_proxies_websocket_upgrade() {
        let bridge = start(upstream_echo(), "s".into()).unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", bridge.port)).unwrap();
        write!(
            stream,
            "GET {P}/acp HTTP/1.1\r\nx-pom-plugin-token: {}\r\nconnection: Upgrade\r\nupgrade: websocket\r\nsec-websocket-key: x\r\n\r\n",
            bridge.token
        )
        .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let head = read_head(&mut reader).unwrap();
        assert!(head.first.contains("101"), "{}", head.first);
        stream.write_all(b"ping").unwrap();
        let mut echoed = [0u8; 4];
        reader.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping");
    }

    #[test]
    fn bridge_answers_502_when_goose_is_down() {
        let dead = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let bridge = start(dead, "s".into()).unwrap();
        let reply = call(
            bridge.port,
            &format!(
                "GET {P}/acp HTTP/1.1\r\nx-pom-plugin-token: {}\r\n\r\n",
                bridge.token
            ),
        );
        assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
    }
}
