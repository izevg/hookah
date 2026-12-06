//! One HTTP request per connection, on loopback only.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::api::Dashboard;

const MAX_REQUEST: u64 = 8192;
const MAX_CONNECTIONS: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    BadRequest,
    Forbidden,
    NotFound,
    MethodNotAllowed(&'static str),
    TooLarge,
    Internal,
    Busy,
}

impl Error {
    fn response(self) -> Response {
        let status = match self {
            Self::BadRequest => "400 Bad Request",
            Self::Forbidden => "403 Forbidden",
            Self::NotFound => "404 Not Found",
            Self::MethodNotAllowed(_) => "405 Method Not Allowed",
            Self::TooLarge => "413 Payload Too Large",
            Self::Internal => "500 Internal Server Error",
            Self::Busy => "503 Service Unavailable",
        };
        let mut response = Response::json(status, json!({"error": status}));
        if let Self::MethodNotAllowed(method) = self {
            response.allow = method;
        }
        response
    }
}

struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn read(input: impl Read) -> Result<Self, Error> {
        let mut input = BufReader::new(input).take(MAX_REQUEST + 1);
        let mut head = Vec::new();
        loop {
            let offset = head.len();
            let bytes = input
                .read_until(b'\n', &mut head)
                .map_err(|_| Error::BadRequest)?;
            if input.limit() == 0 {
                return Err(Error::TooLarge);
            }
            if bytes == 0 {
                return Err(Error::BadRequest);
            }
            if &head[offset..] == b"\r\n" {
                break;
            }
        }
        let mut request = Self::head(&head)?;
        let length = request
            .headers
            .get("content-length")
            .map_or(Ok(0_u64), |length| {
                if length.bytes().all(|byte| byte.is_ascii_digit()) {
                    length.parse::<u64>().map_err(|_| Error::TooLarge)
                } else {
                    Err(Error::BadRequest)
                }
            })?;
        if length >= input.limit() {
            return Err(Error::TooLarge);
        }
        input
            .take(length)
            .read_to_end(&mut request.body)
            .map_err(|_| Error::BadRequest)?;
        if request.body.len() as u64 != length {
            return Err(Error::BadRequest);
        }
        Ok(request)
    }

    fn head(bytes: &[u8]) -> Result<Self, Error> {
        let text = std::str::from_utf8(bytes).map_err(|_| Error::BadRequest)?;
        let mut lines = text.trim_end_matches("\r\n").split("\r\n");
        let mut parts = lines.next().ok_or(Error::BadRequest)?.split(' ');
        let [Some(method), Some(target), Some(version), None] =
            [parts.next(), parts.next(), parts.next(), parts.next()]
        else {
            return Err(Error::BadRequest);
        };
        if !token(method)
            || !target.starts_with('/')
            || !target.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(Error::BadRequest);
        }
        if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
            return Err(Error::BadRequest);
        }
        let mut headers = BTreeMap::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(Error::BadRequest)?;
            if !token(name)
                || value
                    .bytes()
                    .any(|byte| byte.is_ascii_control() && byte != b'\t')
            {
                return Err(Error::BadRequest);
            }
            let name = name.to_ascii_lowercase();
            if headers
                .insert(name, value.trim_matches([' ', '\t']).into())
                .is_some()
            {
                return Err(Error::BadRequest);
            }
        }
        if headers.contains_key("transfer-encoding") {
            return Err(Error::BadRequest);
        }
        Ok(Self {
            method: method.into(),
            target: target.into(),
            headers,
            body: Vec::new(),
        })
    }

    fn authorize(&self, port: u16, mutating: bool) -> Result<(), Error> {
        let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
        if let Some(host) = self.headers.get("host")
            && !hosts
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(host))
        {
            return Err(Error::Forbidden);
        }
        if mutating {
            if self.headers.get("x-hookah-ui").map(String::as_str) != Some("1") {
                return Err(Error::Forbidden);
            }
            if let Some(origin) = self.headers.get("origin")
                && !hosts
                    .iter()
                    .any(|host| format!("http://{host}").eq_ignore_ascii_case(origin))
            {
                return Err(Error::Forbidden);
            }
        }
        Ok(())
    }
}

fn token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn query_worktree(query: &str) -> Result<Option<String>, Error> {
    query
        .split('&')
        .filter_map(|entry| entry.split_once('='))
        .find(|(key, _)| *key == "worktree")
        .map(|(_, value)| decode(value))
        .transpose()
}

fn decode(value: &str) -> Result<String, Error> {
    let mut bytes = value.bytes();
    let mut result = Vec::new();
    while let Some(byte) = bytes.next() {
        result.push(match byte {
            b'+' => b' ',
            b'%' => {
                let digit = |byte: u8| char::from(byte).to_digit(16).map(|n| n as u8);
                let high = bytes.next().and_then(digit).ok_or(Error::BadRequest)?;
                let low = bytes.next().and_then(digit).ok_or(Error::BadRequest)?;
                (high << 4) + low
            }
            other => other,
        });
    }
    String::from_utf8(result).map_err(|_| Error::BadRequest)
}

fn body_worktree(body: &[u8]) -> Result<Option<String>, Error> {
    if body.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Map<String, Value> =
        serde_json::from_slice(body).map_err(|_| Error::BadRequest)?;
    value
        .get("worktree")
        .map(|path| path.as_str().map(str::to_owned).ok_or(Error::BadRequest))
        .transpose()
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    body: String,
    allow: &'static str,
}

impl Response {
    fn new(status: &'static str, content_type: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type,
            body: body.into(),
            allow: "",
        }
    }

    fn json(status: &'static str, body: Value) -> Self {
        Self::new(status, "application/json; charset=utf-8", body.to_string())
    }

    fn asset(content_type: &'static str, body: &'static str) -> Self {
        Self::new("200 OK", content_type, body)
    }

    fn send(self, mut output: impl Write) -> io::Result<()> {
        let allow = if self.allow.is_empty() {
            String::new()
        } else {
            format!("Allow: {}\r\n", self.allow)
        };
        write!(
            output,
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
            Connection: close\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\n\
            Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
            frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n{allow}\r\n{}",
            self.status,
            self.content_type,
            self.body.len(),
            self.body
        )
    }
}

enum Route {
    Asset(&'static str, &'static str),
    Overview,
    Snapshot,
    Worktrees,
    Check,
    Setup,
}

impl Route {
    fn parse(path: &str) -> Result<Self, Error> {
        Ok(match path {
            "/" => Self::Asset(
                "text/html; charset=utf-8",
                include_str!("assets/index.html"),
            ),
            "/style.css" => {
                Self::Asset("text/css; charset=utf-8", include_str!("assets/style.css"))
            }
            "/app.js" => Self::Asset(
                "application/javascript; charset=utf-8",
                include_str!("assets/app.js"),
            ),
            "/api/overview" => Self::Overview,
            "/api/snapshot" => Self::Snapshot,
            "/api/worktrees" => Self::Worktrees,
            "/api/check" => Self::Check,
            "/api/setup" => Self::Setup,
            _ => return Err(Error::NotFound),
        })
    }

    fn method(&self) -> &'static str {
        match self {
            Self::Check | Self::Setup => "POST",
            _ => "GET",
        }
    }
}

fn dispatch(request: Request, dashboard: &Arc<Dashboard>) -> Result<Response, Error> {
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let route = Route::parse(path);
    let expected = route.as_ref().map(Route::method);
    request.authorize(
        dashboard.port,
        expected == Ok("POST") && request.method == "POST",
    )?;
    let route = route?;
    if request.method != route.method() {
        return Err(Error::MethodNotAllowed(route.method()));
    }
    Ok(match route {
        Route::Asset(kind, bytes) => Response::asset(kind, bytes),
        Route::Overview => Response::json(
            "200 OK",
            dashboard.overview(query_worktree(query)?.as_deref())?,
        ),
        Route::Snapshot => Response::json(
            "200 OK",
            dashboard.snapshot(query_worktree(query)?.as_deref())?,
        ),
        Route::Worktrees => Response::json("200 OK", dashboard.worktrees()),
        Route::Check => {
            let started = dashboard.check(body_worktree(&request.body)?.as_deref())?;
            Response::json(
                if started { "202 Accepted" } else { "200 OK" },
                json!({"started": started}),
            )
        }
        Route::Setup => Response::json(
            "200 OK",
            dashboard.setup(body_worktree(&request.body)?.as_deref())?,
        ),
    })
}

struct Deadline<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let remaining = self
            .until
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(bytes)
    }
}

struct Connection(Arc<AtomicUsize>);

impl Connection {
    fn admit(active: &Arc<AtomicUsize>) -> Option<Self> {
        active
            .try_update(Relaxed, Relaxed, |count| {
                (count < MAX_CONNECTIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(active)))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

pub(super) fn serve(listener: &TcpListener, dashboard: Dashboard) {
    let dashboard = Arc::new(dashboard);
    let active = Arc::new(AtomicUsize::new(0));
    for socket in listener.incoming().flatten() {
        if socket.set_write_timeout(Some(TIMEOUT)).is_err() {
            continue;
        }
        let Some(connection) = Connection::admit(&active) else {
            let _ = Error::Busy.response().send(socket);
            continue;
        };
        let dashboard = Arc::clone(&dashboard);
        let _ = std::thread::Builder::new().spawn(move || {
            let input = Deadline {
                stream: &socket,
                until: Instant::now() + TIMEOUT,
            };
            let response = Request::read(input)
                .and_then(|request| dispatch(request, &dashboard))
                .unwrap_or_else(Error::response);
            let _ = response.send(socket);
            drop(connection);
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_get_and_post_and_preserves_encoded_query() {
        let request = Request::read(&b"GET /api/overview?ignored=1&worktree=%2Ftmp%2F%C3%A4+%2B HTTP/1.1\r\nhOsT:\tLOCALHOST:43117  \r\n\r\n"[..]).unwrap();
        assert_eq!(request.method, "GET");
        let (route, query) = request.target.split_once('?').unwrap();
        assert_eq!(route, "/api/overview");
        assert_eq!(query_worktree(query).unwrap().as_deref(), Some("/tmp/ä +"));
        assert_eq!(request.headers.get("host").unwrap(), "LOCALHOST:43117");
        assert!(request.body.is_empty());
        let request = Request::read(
            &b"POST /api/check HTTP/1.0\r\ncontent-length: 17\r\n\r\n{\"worktree\":\"/r\"}"[..],
        )
        .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(body_worktree(&request.body).unwrap().as_deref(), Some("/r"));
        assert_eq!(body_worktree(b"{}").unwrap(), None);
        assert_eq!(body_worktree(b"").unwrap(), None);
        assert_eq!(query_worktree("ignored=1").unwrap(), None);
        assert_eq!(query_worktree("worktree=").unwrap(), Some(String::new()));
    }

    #[test]
    fn refuses_an_invalid_request_and_selectors() {
        for request in [
            "GET / HTTP/1.1\r\n",
            "G@T / HTTP/1.1\r\n\r\n",
            " / HTTP/1.1\r\n\r\n",
            "GET / HTTP/2.0\r\n\r\n",
            "GET http://localhost/ HTTP/1.1\r\n\r\n",
            "GET /\t HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1 extra\r\n\r\n",
            "GET / HTTP/1.1\r\n Host: x\r\n\r\n",
            "GET / HTTP/1.1\r\nHost\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: \u{0000}\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\nhost: a\r\n\r\n",
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\nx",
            "POST / HTTP/1.1\r\nContent-Length: +1\r\n\r\nx",
        ] {
            assert_eq!(
                Request::read(request.as_bytes()).err(),
                Some(Error::BadRequest),
                "{request:?}"
            );
        }
        assert_eq!(
            Request::read(&b"GET / HTTP/1.1\r\nX: \xff\r\n\r\n"[..]).err(),
            Some(Error::BadRequest)
        );
        for value in ["%", "%a", "%za", "%az", "%ff"] {
            assert_eq!(
                query_worktree(&format!("worktree={value}")),
                Err(Error::BadRequest)
            );
        }
        for value in [
            b"[".as_slice(),
            b"[]",
            b"{\"worktree\":null}",
            b"{\"worktree\":42}",
        ] {
            assert_eq!(body_worktree(value), Err(Error::BadRequest));
        }
    }

    #[test]
    fn limits_the_combined_header_and_body_including_delimiters() {
        let head = "POST / HTTP/1.1\r\nContent-Length: 8000\r\nPad: ";
        for (total, error) in [(8192, None), (8193, Some(Error::TooLarge))] {
            let request = format!(
                "{head}{}\r\n\r\n{}",
                "x".repeat(total - head.len() - 8004),
                "y".repeat(8000)
            );
            assert_eq!(Request::read(request.as_bytes()).err(), error);
        }
        let head = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(8192));
        assert_eq!(Request::read(head.as_bytes()).err(), Some(Error::TooLarge));
        for size in ["8193", "18446744073709551616", ""] {
            let request = format!("POST / HTTP/1.1\r\nContent-Length: {size}\r\n\r\n");
            assert_eq!(
                Request::read(request.as_bytes()).err(),
                Some(Error::TooLarge)
            );
        }
    }

    #[test]
    fn protects_the_host_and_mutating_routes() {
        let authorize = |method: &str, headers: &str| {
            let request = format!("{method} / HTTP/1.1\r\n{headers}\r\n");
            Request::read(request.as_bytes())
                .unwrap()
                .authorize(43117, method == "POST")
        };
        for host in ["", "Host: LOCALHOST:43117\r\n", "Host: 127.0.0.1:43117\r\n"] {
            assert_eq!(authorize("GET", host), Ok(()));
        }
        for host in [
            "evil.test:43117",
            "localhost",
            "127.0.0.1:8080",
            "127.0.0.1:43117.evil.test",
        ] {
            assert_eq!(
                authorize("GET", format!("Host: {host}\r\n").as_str()),
                Err(Error::Forbidden)
            );
        }
        for headers in [
            "",
            "X-Hookah-UI: 0\r\n",
            "X-Hookah-UI: 1\r\nOrigin: https://localhost:43117\r\n",
            "X-Hookah-UI: 1\r\nOrigin: http://localhost:43117/\r\n",
            "X-Hookah-UI: 1\r\nOrigin: http://other.test:43117\r\n",
        ] {
            assert_eq!(authorize("POST", headers), Err(Error::Forbidden));
        }
        for headers in [
            "X-Hookah-UI: 1\r\n",
            "x-hookah-ui: 1\r\nOrigin: http://LOCALHOST:43117\r\n",
            "X-Hookah-UI: 1\r\nOrigin: http://127.0.0.1:43117\r\n",
        ] {
            assert_eq!(authorize("POST", headers), Ok(()));
        }
    }

    #[test]
    fn admits_sixteen_connections_and_releases_capacity_on_drop() {
        let active = Arc::new(AtomicUsize::new(0));
        let mut connections: Vec<_> = (0..16)
            .map(|_| Connection::admit(&active).unwrap())
            .collect();
        assert!(Connection::admit(&active).is_none());
        drop(connections.pop());
        assert!(Connection::admit(&active).is_some());
    }

    #[test]
    fn an_expired_read_deadline_fails_without_touching_the_socket() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut past = Deadline {
            stream: &socket,
            until: Instant::now() - Duration::from_secs(1),
        };
        assert_eq!(
            past.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }
}
