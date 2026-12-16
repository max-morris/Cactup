//! Why an HTTP request failed, in a few words ([`why`]), and the error that
//! carries them ([`Failed`]).
//!
//! reqwest says "error sending request for url (…)" whatever happened, with
//! the cause several errors further down, worded by whichever library hit it.

use std::error::Error as StdError;
use std::io::ErrorKind;

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The server answered, with this status.
    Status(reqwest::StatusCode),
    /// The server's certificate was refused; what is wrong with it.
    Certificate(String),
    /// TLS failed otherwise.
    Tls(String),
    /// No such host, or no DNS server to ask.
    Unresolved,
    TimedOut,
    Refused,
    /// The connection broke off.
    Closed,
    NoRoute,
    /// Anything else, in the words of the innermost error. Transient if the
    /// connection failed, rather than the URL or a redirect being no good.
    Other { said: String, transient: bool },
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Status(status) => write!(f, "HTTP status {status}"),
            Why::Certificate(what) => write!(f, "{BAD_CERTIFICATE} ({what})"),
            Why::Tls(what) => write!(f, "TLS error ({what})"),
            Why::Unresolved => f.write_str("dns lookup failed"),
            Why::TimedOut => f.write_str("timed out"),
            Why::Refused => f.write_str("connection refused"),
            Why::Closed => f.write_str("connection closed"),
            Why::NoRoute => f.write_str("no route to the host"),
            Why::Other { said, .. } => f.write_str(said),
        }
    }
}

/// How a message about a refused certificate starts.
const BAD_CERTIFICATE: &str = "invalid certificate";

impl Why {
    /// Might the same request succeed in a moment?
    pub fn transient(&self) -> bool {
        match self {
            Why::Status(status) => matches!(status.as_u16(), 408 | 429 | 500..600),
            Why::Certificate(_) | Why::Tls(_) => false,
            Why::Other { transient, .. } => *transient,
            Why::Unresolved | Why::TimedOut | Why::Refused | Why::Closed | Why::NoRoute => true,
        }
    }

    /// What helps, if anything the user can do here does.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Why::Certificate(what) if [UNKNOWN_ISSUER, SELF_SIGNED].contains(&what.as_str()) => {
                Some("Set SSL_CERT_FILE to your site's CA certificates, or pass --no-validate-certs.")
            }
            Why::Certificate(_) => Some("Skip the validation with --no-validate-certs."),
            _ => None,
        }
    }
}

const UNKNOWN_ISSUER: &str = "unknown issuer";
const SELF_SIGNED: &str = "self-signed";

/// The hint for the last certificate refused, for `main` to print after a
/// failed command: the errors of a fetch are printed one to a line, by
/// component, far from where a hint would read well.
static HINT: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

/// Takes it, so that it is said once.
pub fn take_hint() -> Option<&'static str> {
    HINT.lock().expect("hint poisoned").take()
}

/// Why `e` happened.
pub fn why(e: &reqwest::Error) -> Why {
    if let Some(status) = e.status() {
        return Why::Status(status);
    }
    let mut innermost = None;
    let mut next: Option<&(dyn StdError + 'static)> = Some(e);
    while let Some(err) = next {
        if let Some(tls) = err.downcast_ref::<rustls::Error>() {
            return of_tls(tls);
        }
        let said = err.to_string();
        if said.starts_with("dns error") || said.starts_with("failed to lookup address") {
            return Why::Unresolved;
        }
        // hyper's words for an answer cut short.
        if said.starts_with("connection closed before") || said.starts_with("end of file before") {
            return Why::Closed;
        }
        next = match err.downcast_ref::<std::io::Error>() {
            Some(io) => {
                // `source()` of an I/O error skips the error that it wraps.
                let inner = io.get_ref().map(|inner| inner as &(dyn StdError + 'static));
                if inner.is_none_or(|inner| !inner.is::<rustls::Error>()) && let Some(why) = of_io(io.kind()) {
                    return why;
                }
                inner
            }
            None => err.source(),
        };
        // reqwest's own words quote the URL, secrets and all.
        if !err.is::<reqwest::Error>() {
            innermost = Some(said);
        }
    }
    if e.is_timeout() {
        return Why::TimedOut;
    }
    Why::Other {
        said: innermost.unwrap_or_else(|| "the request failed".to_owned()),
        transient: e.is_connect() || e.is_request() || e.is_body(),
    }
}

fn of_io(kind: ErrorKind) -> Option<Why> {
    Some(match kind {
        ErrorKind::ConnectionRefused => Why::Refused,
        ErrorKind::TimedOut => Why::TimedOut,
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof
        | ErrorKind::NotConnected => Why::Closed,
        ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable => Why::NoRoute,
        _ => return None,
    })
}

fn of_tls(e: &rustls::Error) -> Why {
    use rustls::CertificateError::*;
    let rustls::Error::InvalidCertificate(bad) = e else { return Why::Tls(e.to_string()) };
    Why::Certificate(match bad {
        Expired | ExpiredContext { .. } => "expired".to_owned(),
        NotValidYet | NotValidYetContext { .. } => "not valid yet".to_owned(),
        NotValidForName | NotValidForNameContext { .. } => "for another host".to_owned(),
        UnknownIssuer => UNKNOWN_ISSUER.to_owned(),
        Revoked => "revoked".to_owned(),
        // webpki's word for most self-signed certificates.
        Other(other) if format!("{other:?}").contains("CaUsedAsEndEntity") => SELF_SIGNED.to_owned(),
        bad => bad.to_string(),
    })
}

/// A failed request. Says why, in a message that names the URL already.
///
/// No `source()`: an error chain printed whole would repeat the cause in the
/// words of every library in between.
#[derive(Debug, Clone)]
pub struct Failed {
    pub why: Why,
    host: Option<String>,
}

impl From<reqwest::Error> for Failed {
    fn from(error: reqwest::Error) -> Failed {
        let why = why(&error);
        if let Some(hint) = why.hint() {
            *HINT.lock().expect("hint poisoned") = Some(hint);
        }
        Failed { why, host: None }
    }
}

impl Failed {
    /// With the host, for a message that may not name it.
    pub fn with_host(error: reqwest::Error) -> Failed {
        let host = error.url().and_then(|url| Some(match url.port() {
            Some(port) => format!("{}:{port}", url.host_str()?),
            None => url.host_str()?.to_owned(),
        }));
        Failed { host, ..Failed::from(error) }
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.host {
            Some(host) => write!(f, "{host}: {}", self.why),
            None => write!(f, "{}", self.why),
        }
    }
}

impl StdError for Failed {}

/// A failed git operation, without gix's layers between what was tried and
/// why it failed ("An IO error occurred when talking to the server").
pub fn of_git(e: anyhow::Error) -> anyhow::Error {
    let failed = e.chain().find_map(|cause| {
        cause.downcast_ref::<std::io::Error>()?.get_ref()?.downcast_ref::<Failed>().cloned().map(anyhow::Error::new)
    });
    let why = failed.or_else(|| {
        use gix::credentials::protocol::Error::IdentityMissing;
        let IdentityMissing { context } = e.chain().find_map(|cause| cause.downcast_ref())? else { return None };
        Some(match context.protocol.as_deref() {
            // gix takes ssh's "Permission denied" for a login wanted.
            Some("ssh") => anyhow::anyhow!("ssh login refused"),
            // Asked for a login, with none stored. GitHub and others answer
            // so for a repository that does not exist.
            _ => anyhow::anyhow!("login required, or no such repository"),
        })
    });
    let Some(why) = why else { return e };
    match e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())) {
        Some(tried) => why.context(tried),
        None => why,
    }
}

/// Reading an answer: reqwest's error is wrapped in the I/O error.
pub fn of_read(e: std::io::Error) -> anyhow::Error {
    match e.downcast::<reqwest::Error>() {
        Ok(e) => Failed::from(e).into(),
        Err(e) => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Why a GET of `url` fails, its body included.
    fn get(url: &str) -> Why {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_millis(500))
            .build()
            .unwrap();
        let answer = match client.get(url).send().and_then(|r| r.error_for_status()) {
            Ok(answer) => answer,
            Err(e) => return why(&e),
        };
        let mut body = Vec::new();
        let e = { answer }.read_to_end(&mut body).expect_err("the request succeeded");
        of_read(e).downcast::<Failed>().expect("a failed request").why
    }

    /// A server that takes one connection, reads the request and answers
    /// `reply`; then it closes, or waits for the client to give up.
    fn server(reply: &'static str, waits: bool) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x?token=secret", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(reply.as_bytes());
            if waits {
                let _ = stream.read(&mut [0; 1]);
            }
        });
        url
    }

    #[test]
    fn each_failure_is_named() {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        assert_eq!(get(&format!("http://{free}/")), Why::Refused);
        assert_eq!(get("http://nowhere.invalid/"), Why::Unresolved);
        assert_eq!(get(&server("", true)), Why::TimedOut);
        assert_eq!(get(&server("", false)), Why::Closed);
        assert_eq!(get(&server("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc", true)), Why::TimedOut);
        assert_eq!(get(&server("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc", false)), Why::Closed);
        assert_eq!(
            get(&server("HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n", false)),
            Why::Status(reqwest::StatusCode::SERVICE_UNAVAILABLE)
        );
        // Not HTTP, and a server without TLS.
        for url in [server("SSH-2.0-x\r\n", false), server("nonsense\r\n\r\n", false).replace("http:", "https:")] {
            let why = get(&url);
            assert!(matches!(why, Why::Other { .. } | Why::Tls(_)), "{why:?}");
            assert!(!why.to_string().contains("secret"), "{why}");
        }
        let no_url = get("http://[secret");
        assert!(!no_url.transient() && !no_url.to_string().contains("secret"), "{no_url:?}");
    }

    #[test]
    fn a_refused_certificate_says_what_is_wrong_with_it() {
        use rustls::CertificateError::*;
        let said = |e| of_tls(&rustls::Error::InvalidCertificate(e));
        assert_eq!(said(UnknownIssuer).to_string(), "invalid certificate (unknown issuer)");
        assert_eq!(said(Expired).to_string(), "invalid certificate (expired)");
        assert_eq!(said(NotValidForName).to_string(), "invalid certificate (for another host)");
        assert!(said(UnknownIssuer).hint().unwrap().contains("SSL_CERT_FILE"));
        assert!(!said(Expired).hint().unwrap().contains("SSL_CERT_FILE"));
        assert!(!said(Expired).transient());
        assert!(Why::Refused.hint().is_none() && Why::Refused.transient());
    }
}
