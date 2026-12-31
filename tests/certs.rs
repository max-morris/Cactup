//! `--no-validate-certs`, driven through the cactup binary against an HTTPS
//! server whose certificate is wrong in every way: self-signed, expired, and
//! for another host.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const CACTUP: &str = env!("CARGO_BIN_EXE_cactup");
/// Made with `openssl req -x509 -newkey ec -subj /CN=elsewhere.invalid`, valid
/// in 2000 only; the key protects nothing.
const CERT: &[u8] = include_bytes!("certs/cert.der");
const KEY: &[u8] = include_bytes!("certs/key.der");
const PASSWORD: &str = "pw-of-the-test";
/// `me:` and [`PASSWORD`].
const BASIC: &str = "Basic bWU6cHctb2YtdGhlLXRlc3Q=";
const FLAG: &str = "--no-validate-certs";

/// Serves the git repositories under `root` (through `git http-backend`), and
/// any other file there as it is. `/moved/<path>` redirects to `/<path>` and
/// `/login/…` to a page; `/private/…` wants [`PASSWORD`].
struct Server {
    url: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(root: &Path) -> Server {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CERT.into()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(KEY.into()),
            )
            .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://localhost:{}", listener.local_addr().unwrap().port());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (root, log) = (root.to_owned(), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (root, log, config) = (root.clone(), log.clone(), config.clone());
                std::thread::spawn(move || {
                    let tls = rustls::ServerConnection::new(config).unwrap();
                    // A client that refuses the certificate ends it with an error.
                    let _ = answer(rustls::StreamOwned::new(tls, stream.unwrap()), &root, &log);
                });
            }
        });
        Server { url, asked }
    }

    /// The requests that got past the certificate since the last call.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

type Tls = rustls::StreamOwned<rustls::ServerConnection, TcpStream>;

/// One request on one connection.
fn answer(stream: Tls, root: &Path, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next().unwrap_or("").to_owned(), words.next().unwrap_or("").to_owned());
    let mut headers = std::collections::HashMap::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line)?;
        let Some((name, value)) = line.split_once(':') else { break };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let header = |name: &str| headers.get(name).cloned().unwrap_or_default();
    let mut body = vec![0; header("content-length").parse().unwrap_or(0)];
    stream.read_exact(&mut body)?;
    log.lock().unwrap().push(format!("{method} {target}"));

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let (head, body) = if let Some(to) = target.strip_prefix("/moved/") {
        (format!("302 Found\r\nLocation: /{to}"), Vec::new())
    } else if target.starts_with("/login/") {
        ("302 Found\r\nLocation: /signin".to_owned(), Vec::new())
    } else if target.starts_with("/private/") && header("authorization") != BASIC {
        ("401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"".to_owned(), Vec::new())
    } else if path.contains(".git/") {
        let mut git = Command::new("git")
            .arg("http-backend")
            .env("GIT_PROJECT_ROOT", root)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("PATH_INFO", path)
            .env("QUERY_STRING", query)
            .env("REQUEST_METHOD", &method)
            .env("CONTENT_TYPE", header("content-type"))
            .env("CONTENT_LENGTH", body.len().to_string())
            .env("GIT_PROTOCOL", header("git-protocol"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        git.stdin.take().unwrap().write_all(&body)?;
        let out = git.wait_with_output()?.stdout;
        let end = out.windows(4).position(|w| w == b"\r\n\r\n").expect("a CGI answer");
        let head = String::from_utf8_lossy(&out[..end]).into_owned();
        let status = head.lines().find_map(|l| l.strip_prefix("Status: ")).unwrap_or("200 OK").to_owned();
        (format!("{status}\r\n{head}"), out[end + 4..].to_vec())
    } else {
        match std::fs::read(root.join(path.trim_start_matches('/'))) {
            Ok(body) => ("200 OK".to_owned(), body),
            Err(_) => ("404 Not Found".to_owned(), Vec::new()),
        }
    };
    let stream = stream.get_mut();
    write!(stream, "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(&body)?;
    stream.conn.send_close_notify();
    stream.flush()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// `<root>/<name>`, a repository on `branch` with `files` in one commit.
fn repo(root: &Path, name: &str, branch: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", branch]);
    commit(&dir, files);
    dir
}

fn commit(dir: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "c"]);
}

struct World {
    home: tempfile::TempDir,
    root: tempfile::TempDir,
    server: Server,
}

impl World {
    fn new() -> World {
        let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let server = Server::start(root.path());
        World { home, root, server }
    }

    fn cactup(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(CACTUP);
        command
            .args(["--mdb-path", concat!(env!("CARGO_MANIFEST_DIR"), "/mdb"), "--machine", "generic"])
            .args(args)
            .current_dir(self.home.path())
            .env("HOME", self.home.path())
            .env("CACTUP_HOME", self.home.path().join("cactup"))
            .env("NO_PROXY", "*")
            .env_remove("GIT_CONFIG_GLOBAL")
            // Nobody to ask for a password.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_ASKPASS")
            .env_remove("SSH_ASKPASS")
            .env_remove("XDG_CONFIG_HOME")
            // cargo sets both for what it runs.
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSL_CERT_DIR")
            .stdin(Stdio::null());
        command
    }

    /// `args` fails on the certificate, at once, and says so with a hint;
    /// nothing is asked of the server.
    fn refuses(&self, args: &[&str]) {
        let started = std::time::Instant::now();
        let out = self.cactup(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?} trusted the certificate: {err}");
        let said = format!("{}{err}", String::from_utf8_lossy(&out.stdout));
        assert!(said.contains("invalid certificate (expired)"), "{args:?}: {said}");
        assert!(err.ends_with("Skip the validation with --no-validate-certs.\n"), "{args:?}: {err}");
        assert!(!err.contains("gave up after"), "{args:?} was retried for {:?}: {err}", started.elapsed());
        assert_eq!(self.server.asked(), Vec::<String>::new(), "{args:?}: {err}");
    }

    /// `args` succeeds with the flag; what it asked of the server, and what it
    /// printed.
    fn accepts(&self, args: &[&str]) -> (Vec<String>, String) {
        let out = self.cactup(&[&[FLAG], args].concat());
        let (stdout, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {stdout}{err}");
        (self.server.asked(), format!("{stdout}{err}"))
    }
}

/// The manifest is cloned, then fetched: gix opens the connection itself for
/// the one and is given it for the other.
#[test]
fn the_manifest_is_cloned_and_fetched() {
    let w = World::new();
    let manifest = repo(w.root.path(), "manifest.git", "master", &[("einsteintoolkit.th", "!CRL_VERSION = 1.0\n")]);
    git(&manifest, &["tag", "ET_2026_05_v0"]);
    let url = format!("{}/manifest.git", w.server.url);
    let args = ["--manifest-url", url.as_str(), "releases", "--all"];
    w.refuses(&args);

    let (asked, said) = w.accepts(&args);
    assert!(asked.iter().any(|a| a == "POST /manifest.git/git-upload-pack"), "{asked:?}");
    assert!(said.contains("ET_2026_05_v0"), "{said}");

    commit(&manifest, &[("more", "x")]);
    git(&manifest, &["tag", "ET_2026_11_v0"]);
    let (asked, said) = w.accepts(&args);
    assert!(asked.iter().any(|a| a == "POST /manifest.git/git-upload-pack"), "{asked:?}");
    assert!(said.contains("ET_2026_11_v0"), "{said}");
}

/// Components of a thornlist: a repository, one behind a redirect, and a
/// download.
#[test]
fn a_thornlist_is_installed_and_refetched() {
    let w = World::new();
    for name in ["flesh", "moved"] {
        repo(w.root.path(), &format!("{name}.git"), "master", &[("README", name)]);
    }
    std::fs::write(w.root.path().join("data.txt"), "data").unwrap();
    let base = &w.server.url;
    let list = w.home.path().join("x.th");
    std::fs::write(
        &list,
        format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n\n\
             !TARGET = $ROOT\n!TYPE = git\n!URL = {base}/flesh.git\n!NAME = flesh\n!CHECKOUT = README\n\n\
             !TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = {base}/moved/moved.git\n!CHECKOUT = README\n\n\
             !TARGET = $ROOT/files\n!TYPE = https\n!URL = {base}\n!CHECKOUT = data.txt\n"
        ),
    )
    .unwrap();
    let args = ["install", "--no-prompt", "--thornlist", list.to_str().unwrap(), "--alias", "x"];
    w.refuses(&args);
    // What was made for it stays after a failed install.
    std::fs::remove_dir_all(w.home.path().join("cactup")).unwrap();

    let (asked, _) = w.accepts(&args);
    for want in ["POST /flesh.git/git-upload-pack", "GET /moved/moved.git/info/refs?service=git-upload-pack", "POST /moved.git/git-upload-pack", "GET /data.txt"] {
        assert!(asked.iter().any(|a| a == want), "no {want}: {asked:#?}");
    }
    let installed = w.home.path().join("cactup/cacti/x/Cactus");
    let read = |path: &str| std::fs::read_to_string(installed.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    assert_eq!(read("README"), "flesh");
    assert_eq!(read("files/data.txt"), "data");

    commit(&w.root.path().join("flesh.git"), &[("README", "newer")]);
    w.accepts(&["installation", "refetch", "--quiet"]);
    assert_eq!(read("README"), "newer");
}

/// A private repository: the server asks who is there, and git's stored
/// password is given.
#[test]
fn a_repository_behind_a_password() {
    let w = World::new();
    let manifest = repo(w.root.path(), "private/m.git", "master", &[("einsteintoolkit.th", "!CRL_VERSION = 1.0\n")]);
    git(&manifest, &["tag", "ET_2026_05_v0"]);
    let host = w.server.url.strip_prefix("https://").unwrap();
    std::fs::write(w.home.path().join("creds"), format!("https://me:{PASSWORD}@{host}\n")).unwrap();
    let helper = format!("[credential]\n\thelper = store --file={}\n", w.home.path().join("creds").display());
    std::fs::write(w.home.path().join(".gitconfig"), helper).unwrap();
    let url = format!("{}/private/m.git", w.server.url);
    let (_, said) = w.accepts(&["--manifest-url", &url, "releases", "--all"]);
    assert!(said.contains("ET_2026_05_v0"), "{said}");
}

/// The same with no password stored.
#[test]
fn a_repository_that_wants_a_login() {
    let w = World::new();
    let url = format!("{}/private/m.git", w.server.url);
    let err = String::from_utf8_lossy(&w.cactup(&[FLAG, "--manifest-url", &url, "releases"]).stderr).into_owned();
    assert!(err.ends_with("Error: Failed to fetch manifest: login required, or no such repository\n"), "{err}");
    let url = format!("{}/none.git", w.server.url);
    let err = String::from_utf8_lossy(&w.cactup(&[FLAG, "--manifest-url", &url, "releases"]).stderr).into_owned();
    assert!(err.contains("Failed to fetch manifest: localhost:") && err.ends_with(": HTTP status 404 Not Found\n"), "{err}");
}

/// A redirect to a page that is no repository fails at once, as without the
/// flag: asking again cannot help.
#[test]
fn a_redirect_to_a_login_page_is_not_retried() {
    let w = World::new();
    std::fs::write(w.root.path().join("signin"), "<html>").unwrap();
    let url = format!("{}/login/m.git", w.server.url);
    let out = w.cactup(&[FLAG, "--manifest-url", &url, "releases"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("is not a git repository"), "{err}");
    assert_eq!(w.server.asked().len(), 2, "the request and its redirect: {err}");
}

/// Both clients that speak to Cactarium.
#[test]
fn cactarium_is_asked() {
    let w = World::new();
    let knob = format!("cactarium-url={}", w.server.url);
    for args in [["-K", &knob, "install", "o/s", "--no-prompt"].as_slice(), &["-K", &knob, "import", "o/n"]] {
        let out = w.cactup(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains("certificate"), "{err}");
        assert_eq!(w.server.asked(), Vec::<String>::new());
        // No Cactarium lives there, so it fails either way; but it was asked.
        let out = w.cactup(&[&[FLAG], args].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!w.server.asked().is_empty() && !err.contains("certificate"), "{err}");
    }
}

/// `SSL_CERT_FILE` naming nothing is an error that says so, not a panic, and
/// no matter with the flag.
#[test]
fn no_ca_certificates() {
    let w = World::new();
    let knob = format!("cactarium-url={}", w.server.url);
    let run = |args: &[&str]| {
        let out = w.command(args).env("SSL_CERT_FILE", "/nonexistent").output().unwrap();
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = run(&["-K", &knob, "install", "o/s", "--no-prompt"]);
    assert!(err.contains("No CA certificates found.\nCheck SSL_CERT_FILE") && !err.contains("panicked"), "{err}");
    run(&[FLAG, "-K", &knob, "install", "o/s", "--no-prompt"]);
    assert!(!w.server.asked().is_empty());
}

/// Nothing in cactup opens a connection around `src/tls.rs`, which is what
/// makes the flag cover everything: elsewhere, the ways to make a client or
/// to connect a gix remote are not to be named at all, and each gix clone is
/// configured.
#[test]
fn every_client_honors_the_flag() {
    fn walk(dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found);
                continue;
            }
            let test = path.file_name().is_some_and(|n| n.to_string_lossy().contains("tests"));
            if path.extension().is_none_or(|e| e != "rs") || test || path.ends_with("src/tls.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            // Not the tests' own, at the end of a file.
            let code: Vec<&str> = (text.lines())
                .take_while(|l| !l.trim().ends_with("mod tests {"))
                .map(|l| l.split("//").next().unwrap())
                .collect();
            let (mut clones, mut configured) = (0, 0);
            for (i, line) in code.iter().enumerate() {
                let makes = ["ClientBuilder::", "Client::builder", "reqwest::Client", "blocking::Client::new", "blocking::get", "PrepareFetch"];
                let named = makes.iter().any(|s| line.contains(s))
                    || line.contains(".connect(")
                    || line.contains("to_connection")
                    || line.contains("use reqwest::blocking");
                if named {
                    found.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                }
                clones += line.matches("prepare_clone").count();
                configured += line.matches(".configure_connection(crate::tls::configure_clone)").count();
            }
            if clones != configured {
                found.push(format!("{}: {clones} clones, {configured} configured", path.display()));
            }
        }
    }
    let mut found = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
    assert!(found.is_empty(), "connections that ignore --no-validate-certs:\n{}", found.join("\n"));
}
