//! Certificate validation, and the global `--no-validate-certs` that turns it
//! off (spec §2.6).
//!
//! Every HTTP client of cactup starts from [`client_builder`], every gix
//! fetch connects with [`connect`], and every gix clone passes
//! [`configure_clone`] to `configure_connection`, so that the flag covers all
//! of them (`every_client_honors_the_flag` in `tests/certs.rs` looks for
//! others). Without the flag all three do what reqwest and gix do by default.
//!
//! gix has no option for this that works: `http.sslVerify` reaches only its
//! curl backend, and its reqwest backend builds a client of its own out of
//! reach. So the flag swaps the transport of an HTTP connection for one of
//! ours ([`Unvalidated`]) before anything is sent on it. Newer versions of
//! gix-transport can configure the client (`configure_client`); once cactup
//! is on one, that replaces [`Unvalidated`].

use gix::protocol::transport::client::blocking_io::{http, Transport};
use gix::remote::Direction;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Process-global like [`crate::shell::set_trace`]'s flag: connections are
/// opened far from any `Ctx`, some by clients built once per process.
static VALIDATE: AtomicBool = AtomicBool::new(true);

/// Set by `main()` once from `--no-validate-certs`, before anything connects.
pub fn set_validate_certs(on: bool) {
    VALIDATE.store(on, Ordering::Relaxed);
}

/// Are certificates validated (no `--no-validate-certs`)?
pub fn validate_certs() -> bool {
    VALIDATE.load(Ordering::Relaxed)
}

/// What every HTTP client of cactup is built from.
pub fn client_builder() -> reqwest::blocking::ClientBuilder {
    let builder = reqwest::blocking::Client::builder();
    // Only when asked: the call picks a verifier, also when given `false`.
    if validate_certs() { builder } else { builder.tls_danger_accept_invalid_certs(true) }
}

/// A client used for the whole run, or why it could not be built.
pub type Shared = std::sync::LazyLock<Result<reqwest::blocking::Client, String>>;

/// For a [`Shared`]'s initializer.
pub fn build(builder: reqwest::blocking::ClientBuilder) -> Result<reqwest::blocking::Client, String> {
    builder.build().map_err(|e| {
        let said = format!("{:#}", anyhow::Error::new(e));
        // rustls-platform-verifier's words, for a `SSL_CERT_FILE` that names
        // no certificates or a system without any.
        if !said.contains("No CA certificates were loaded") {
            return format!("Failed to set up HTTPS: {said}");
        }
        let hint = if std::env::var_os("SSL_CERT_FILE").is_some() || std::env::var_os("SSL_CERT_DIR").is_some() {
            "Check SSL_CERT_FILE and SSL_CERT_DIR."
        } else {
            "Install the system's CA certificates, or set SSL_CERT_FILE."
        };
        format!("No CA certificates found.\n{hint}")
    })
}

pub fn shared(client: &'static Shared) -> crate::Res<&'static reqwest::blocking::Client> {
    client.as_ref().map_err(|e| anyhow::anyhow!(e.clone()))
}

type BoxedTransport = Box<dyn Transport + Send>;
type Connection<'a, 'repo> = gix::remote::Connection<'a, 'static, 'repo, BoxedTransport>;

/// `remote.connect(Direction::Fetch)`, honoring `--no-validate-certs`.
pub fn connect<'a, 'repo>(
    remote: &'a gix::Remote<'repo>,
) -> Result<Connection<'a, 'repo>, gix::remote::connect::Error> {
    let mut connection = remote.connect(Direction::Fetch)?;
    swap_transport(&mut connection)?;
    Ok(connection)
}

/// For `configure_connection` of a [`gix::prepare_clone`]: [`connect`] for a
/// connection opened by gix. (gix opens one more without asking, when a
/// repository has a branch named `HEAD`; that one is validated.)
pub fn configure_clone(
    connection: &mut gix::remote::Connection<'_, '_, '_, BoxedTransport>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    Ok(swap_transport(connection)?)
}

fn swap_transport(
    connection: &mut gix::remote::Connection<'_, '_, '_, BoxedTransport>,
) -> Result<(), gix::remote::connect::Error> {
    if validate_certs() {
        return Ok(());
    }
    let (url, version) = connection.remote().sanitized_url_and_version(Direction::Fetch)?;
    // http too: it may be redirected to https.
    if matches!(url.scheme, gix::url::Scheme::Https | gix::url::Scheme::Http) {
        *connection.transport_mut() =
            Box::new(http::Transport::new_http(Unvalidated::default(), url, version, false));
    }
    Ok(())
}

/// gix's HTTP transport over a client that accepts any certificate.
///
/// Otherwise like gix's own (`gix-transport`, `http/reqwest/remote.rs`): its
/// timeouts, its redirects (the first request only, to the same host and port
/// or up from http to https, and the later requests go where that led) and
/// its errors, which `fetch::retry` tells apart. A request is sent when its
/// answer is first read, on the thread that reads it.
#[derive(Default)]
struct Unvalidated {
    client: Option<reqwest::blocking::Client>,
    follow: http::options::FollowRedirects,
    session: Arc<Session>,
}

/// What the requests of one connection share.
#[derive(Default)]
struct Session {
    /// May the request in flight be redirected?
    redirects: AtomicBool,
    /// Where the first request was redirected to, in place of the base URL.
    base: Mutex<Option<String>>,
}

impl Unvalidated {
    fn client(&mut self) -> Result<reqwest::blocking::Client, http::Error> {
        if let Some(client) = &self.client {
            return Ok(client.clone());
        }
        let session = self.session.clone();
        let client = client_builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            .http1_title_case_headers()
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let from = attempt.previous().first();
                if !session.redirects.load(Ordering::Relaxed)
                    || from.is_some_and(|from| !same_server(from, attempt.url()))
                {
                    attempt.stop()
                } else if attempt.previous().len() >= 50 {
                    attempt.error("too many redirects")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .map_err(|e| http::Error::InitHttpClient { source: Box::new(e) })?;
        Ok(self.client.insert(client).clone())
    }

    fn exchange(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        upload: Option<Upload>,
    ) -> Result<Arc<Mutex<Exchange>>, http::Error> {
        use http::options::FollowRedirects;
        let redirects = !matches!(self.follow, FollowRedirects::None);
        if matches!(self.follow, FollowRedirects::Initial) {
            self.follow = FollowRedirects::None;
        }
        let headers = headers
            .into_iter()
            .filter_map(|line| {
                let (name, value) = line.as_ref().split_once(':')?;
                Some((name.parse().ok()?, value.trim().parse().ok()?))
            })
            .collect();
        Ok(Arc::new(Mutex::new(Exchange::Ready(Request {
            client: self.client()?,
            session: self.session.clone(),
            redirects,
            base_url: base_url.to_owned(),
            tail: url.strip_prefix(base_url).unwrap_or_default().to_owned(),
            headers,
            upload,
        }))))
    }
}

/// May git be redirected from one to the other: the same host and port, or up
/// from http to https on it?
fn same_server(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    let (from_port, to_port) = (from.port_or_known_default(), to.port_or_known_default());
    from.host_str() == to.host_str()
        && match (from.scheme(), to.scheme()) {
            (a, b) if a == b => from_port == to_port,
            ("http", "https") => from_port == to_port || (from_port, to_port) == (Some(80), Some(443)),
            _ => false,
        }
}

type Upload = Arc<Mutex<Vec<u8>>>;

struct Request {
    client: reqwest::blocking::Client,
    session: Arc<Session>,
    redirects: bool,
    base_url: String,
    /// What follows `base_url` in the URL asked for.
    tail: String,
    headers: reqwest::header::HeaderMap,
    /// The body of a POST, written before the answer is read.
    upload: Option<Upload>,
}

impl Request {
    fn send(self) -> std::io::Result<reqwest::blocking::Response> {
        use std::io::{Error, ErrorKind};
        let base = self.session.base.lock().expect("git session poisoned").clone().unwrap_or(self.base_url);
        let url = format!("{base}{}", self.tail);
        let request = match &self.upload {
            Some(body) => self.client.post(&url).body(std::mem::take(&mut *body.lock().expect("git upload poisoned"))),
            None => self.client.get(&url),
        };
        self.session.redirects.store(self.redirects, Ordering::Relaxed);
        let response = request
            .headers(self.headers)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|e| match e.status() {
                Some(status) => {
                    let kind = match status {
                        reqwest::StatusCode::UNAUTHORIZED => ErrorKind::PermissionDenied,
                        s if s.is_server_error() => ErrorKind::ConnectionAborted,
                        _ => ErrorKind::Other,
                    };
                    Error::new(kind, format!("Received HTTP status {}", status.as_str()))
                }
                None => Error::other(e.to_string()),
            })?;
        let landed = response.url().as_str();
        if landed != url {
            let base = landed
                .strip_suffix(self.tail.as_str())
                // Permanent for `fetch::retry`, unlike an error of kind `Other`.
                .ok_or_else(|| Error::new(ErrorKind::InvalidData, format!("Redirected to {landed}, which is not a git repository")))?;
            *self.session.base.lock().expect("git session poisoned") = Some(base.to_owned());
        }
        Ok(response)
    }
}

/// One request, sent when its answer is first read.
enum Exchange {
    Ready(Request),
    Answered(reqwest::blocking::Response),
    Failed,
}

impl Exchange {
    fn response(&mut self) -> std::io::Result<&mut reqwest::blocking::Response> {
        if let Exchange::Ready(_) = self {
            let Exchange::Ready(request) = std::mem::replace(self, Exchange::Failed) else { unreachable!() };
            *self = Exchange::Answered(request.send()?);
        }
        match self {
            Exchange::Answered(response) => Ok(response),
            _ => Err(std::io::Error::other("The request failed")),
        }
    }
}

/// The head of an answer, one `name: value` a line.
struct Head {
    exchange: Arc<Mutex<Exchange>>,
    lines: Option<Cursor<Vec<u8>>>,
}

impl Read for Head {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.lines.is_none() {
            let mut exchange = self.exchange.lock().expect("git request poisoned");
            let mut lines = Vec::new();
            for (name, value) in exchange.response()?.headers() {
                lines.extend_from_slice(name.as_str().as_bytes());
                lines.push(b':');
                lines.extend_from_slice(value.as_bytes());
                lines.push(b'\n');
            }
            self.lines = Some(Cursor::new(lines));
        }
        self.lines.as_mut().expect("just read").read(buf)
    }
}

/// The body of an answer.
struct Body(Arc<Mutex<Exchange>>);

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.lock().expect("git request poisoned").response()?.read(buf)
    }
}

/// The body of a POST, kept in memory: a fetch uploads only what it wants and
/// has.
struct UploadWriter(Upload);

impl std::io::Write for UploadWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("git upload poisoned").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn readers(exchange: Arc<Mutex<Exchange>>) -> (std::io::BufReader<Head>, std::io::BufReader<Body>) {
    let head = Head { exchange: exchange.clone(), lines: None };
    (std::io::BufReader::new(head), std::io::BufReader::with_capacity(64 * 1024, Body(exchange)))
}

impl http::Http for Unvalidated {
    type Headers = std::io::BufReader<Head>;
    type ResponseBody = std::io::BufReader<Body>;
    type PostBody = UploadWriter;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<http::GetResponse<Self::Headers, Self::ResponseBody>, http::Error> {
        let (headers, body) = readers(self.exchange(url, base_url, headers, None)?);
        Ok(http::GetResponse { headers, body })
    }

    fn post(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        _: http::PostBodyDataKind,
    ) -> Result<http::PostResponse<Self::Headers, Self::ResponseBody, Self::PostBody>, http::Error> {
        let upload = Upload::default();
        let (headers, body) = readers(self.exchange(url, base_url, headers, Some(upload.clone()))?);
        Ok(http::PostResponse { post_body: UploadWriter(upload), headers, body })
    }

    fn configure(
        &mut self,
        config: &dyn std::any::Any,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        if let Some(config) = config.downcast_ref::<http::Options>() {
            self.follow = config.follow_redirects;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where git may be redirected: never to another host, and never down to
    /// http.
    #[test]
    fn redirects_stay_on_the_server() {
        let same = |a: &str, b: &str| same_server(&a.parse().unwrap(), &b.parse().unwrap());
        assert!(same("https://h/a", "https://h/b"));
        assert!(same("https://h/a", "https://h:443/b"));
        assert!(same("http://h/a", "https://h/b"));
        assert!(same("http://h:8080/a", "https://h:8080/b"));
        assert!(!same("https://h/a", "http://h/a"));
        assert!(!same("https://h/a", "https://other/a"));
        assert!(!same("https://h/a", "https://h:444/a"));
        assert!(!same("http://h/a", "https://h:444/a"));
    }
}
