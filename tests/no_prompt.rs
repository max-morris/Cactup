//! Questions and stdin (spec §3, "Questions"): with `--no-prompt` nothing
//! reads it, and without, answers may be piped in, and at its end the
//! defaults are taken.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const CACTUP: &str = env!("CARGO_BIN_EXE_cactup");

/// What stdin holds.
enum Input<'a> {
    /// Nothing, and it stays open: whoever reads it waits forever.
    Open,
    /// This, and then its end.
    Text(&'a str),
}

/// A home with two git repositories and a thornlist for each and for both.
struct World {
    home: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        let world = World { home: tempfile::tempdir().unwrap() };
        for name in ["one", "two"] {
            let dir = world.path(name);
            std::fs::create_dir_all(dir.join(format!("{name}-files"))).unwrap();
            std::fs::write(dir.join(format!("{name}-files/README")), name).unwrap();
            let git = |args: &[&str]| {
                let status = Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.org", "-c", "commit.gpgsign=false"])
                    .args(args)
                    .current_dir(&dir)
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?}");
            };
            git(&["init", "-q", "-b", "master"]);
            git(&["add", "."]);
            git(&["commit", "-q", "-m", "first"]);
        }
        let part = |name: &str| {
            let url = world.path(name);
            format!("!TARGET = $ROOT\n!TYPE = git\n!URL = file://{}\n!CHECKOUT = {name}-files\n\n", url.display())
        };
        let list = |parts: &str| format!("!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n\n{parts}");
        std::fs::write(world.path("one.th"), list(&part("one"))).unwrap();
        std::fs::write(world.path("both.th"), list(&(part("one") + &part("two")))).unwrap();
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn has(&self, name: &str) -> bool {
        self.path(name).exists()
    }

    fn run(&self, input: Input, args: &[&str]) -> Output {
        let mut child = Command::new(CACTUP)
            .args(["--mdb-path", concat!(env!("CARGO_MANIFEST_DIR"), "/mdb"), "--hostname", "box.example.org"])
            .args(args)
            .env("HOME", self.home.path())
            .env("CACTUP_HOME", self.path("cactup"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take();
        if let Input::Text(text) = input {
            // Not all of it need be read.
            let _ = stdin.take().unwrap().write_all(text.as_bytes());
        }
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(60) {
                child.kill().unwrap();
                panic!("{args:?} waits for an answer");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(stdin);
        child.wait_with_output().unwrap()
    }

    /// Runs it to a successful end; its stdout and stderr.
    fn ok(&self, input: Input, args: &[&str]) -> (String, String) {
        let out = self.run(input, args);
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "{args:?}: {stdout}{stderr}");
        (stdout, stderr)
    }

    fn thornlist(&self, name: &str) -> String {
        self.path(name).display().to_string()
    }
}

/// On a terminal, `--silent` says its new name and `--no-prompt` nothing, and
/// neither lets the question deep in the command (which machine this is) out.
#[test]
fn nothing_is_asked_on_a_terminal() {
    if !Command::new("script").arg("--version").output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("util-linux")) {
        eprintln!("skipped: no util-linux `script` to make a terminal with");
        return;
    }
    let w = World::new();
    for name in ["here", "there"] {
        w.ok(Input::Open, &["machine", "create", name, "--kind", "generic,cpu", "--no-prompt"]);
    }
    w.ok(Input::Open, &["machine", "forget"]);
    let on_a_terminal = |flag: &str| {
        let line = format!(
            "{CACTUP} --mdb-path {}/mdb --hostname box.example.org install --thornlist {} --alias x {flag}",
            env!("CARGO_MANIFEST_DIR"),
            w.thornlist("one.th")
        );
        // An empty answer to every question, so that one that is asked shows.
        let mut child = Command::new("script")
            .args(["-qec", &line, "/dev/null"])
            .env("SHELL", "/bin/sh")
            .env("HOME", w.home.path())
            .env("CACTUP_HOME", w.path("cactup"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all("\n".repeat(10).as_bytes());
        let out = child.wait_with_output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    for (flag, notice) in [("--silent", true), ("-s", true), ("--no-prompt", false)] {
        let (ok, said) = on_a_terminal(flag);
        assert_eq!(said.contains("Warning: --silent is deprecated. Use --no-prompt."), notice, "{flag}: {said}");
        assert!(!ok && said.contains("pass --machine <name>") && !said.contains("Which machine"), "{flag}: {said}");
        assert!(!w.has("cactup/cacti/x"), "{flag}");
    }
    // Without the flag it is asked.
    let (_, said) = on_a_terminal("");
    assert!(said.contains("Which machine is this?"), "{said}");
}

/// A default that is refused is asked for again, until nobody can answer.
#[test]
fn a_refused_default_is_not_asked_for_forever() {
    let w = World::new();
    let list = w.thornlist("one.th");
    w.ok(Input::Open, &["install", "--thornlist", &list, "--no-prompt"]);
    for input in ["", "\n\n\n\n", "not valid\n", "one\none\n"] {
        let out = w.run(Input::Text(input), &["install", "--thornlist", &list]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{input:?}");
        assert!(err.contains("No other answer on stdin\nPass an alias with --alias."), "{input:?}: {err}");
    }
    for (input, alias) in [("one\nother\n", "other"), ("\nanother\n", "another")] {
        w.ok(Input::Text(input), &["install", "--thornlist", &list]);
        assert!(w.has(&format!("cactup/cacti/{alias}/Cactus")), "{input:?}");
    }
}

fn meta(home: &Path) -> String {
    std::fs::read_to_string(home.join("cactup/machines/box/meta.toml")).unwrap()
}

/// By its new name and by its old one, which says nothing about itself where
/// no terminal shows it.
#[test]
fn no_prompt_never_reads_stdin() {
    for flag in ["--no-prompt", "--silent"] {
        let w = World::new();
        let (_, err) = w.ok(Input::Open, &["machine", "create", "box", "--kind", "generic,cpu", flag]);
        assert!(!err.contains("deprecated"), "{flag}: {err}");
        assert!(meta(w.home.path()).contains("cactup/simulations"), "{flag}");
        let (out, _) = w.ok(Input::Open, &["install", "--thornlist", &w.thornlist("one.th"), "--alias", "x", flag]);
        assert!(!out.contains("(default:"), "{flag}: {out}");
        assert!(w.has("cactup/cacti/x/Cactus/one-files/README") && w.has("Cactus"), "{flag}");
    }
}

#[test]
fn piped_answers_and_an_empty_stdin_answer_the_questions() {
    // `cactup … < /dev/null`, and `yes '' | cactup …`.
    for input in ["", "\n\n\n\n\n\n\n\n\n\n"] {
        let w = World::new();
        w.ok(Input::Text(input), &["machine", "create", "box", "--kind", "generic,cpu"]);
        assert!(meta(w.home.path()).contains("cactup/simulations"));
        let (out, _) = w.ok(Input::Text(input), &["install", "--thornlist", &w.thornlist("one.th"), "--alias", "x"]);
        assert!(out.contains("Where should the installation live?"), "{out}");
        assert!(w.has("cactup/cacti/x/Cactus/one-files/README") && w.has("Cactus"));
    }

    let w = World::new();
    w.ok(Input::Text("/scratch/sims\n/scratch/cacti\n"), &["machine", "create", "box", "--kind", "generic,cpu"]);
    let made = meta(w.home.path());
    assert!(made.contains("/scratch/sims") && made.contains("/scratch/cacti"), "{made}");
    let prefix = w.path("mine");
    let answers = format!("given\n{}\nno\n", prefix.display());
    w.ok(Input::Text(&answers), &["install", "--thornlist", &w.thornlist("both.th")]);
    assert!(prefix.join("Cactus/two-files/README").exists() && !w.has("Cactus"));

    // Nothing is removed without a yes, which may be piped in.
    let one = w.thornlist("one.th");
    let prune = ["inst", "refetch", &one, "--prune"];
    let (out, _) = w.ok(Input::Text(""), &prune);
    assert!(out.contains("Not pruning.") && prefix.join("Cactus/repos/two").exists(), "{out}");
    w.ok(Input::Text("yes\n"), &prune);
    assert!(!prefix.join("Cactus/repos/two").exists());
    let delete = ["inst", "delete", "given"];
    let (out, _) = w.ok(Input::Text(""), &delete);
    assert!(out.contains("Aborted.") && prefix.join("Cactus").exists(), "{out}");
    w.ok(Input::Text("yes\n"), &delete);
    assert!(!prefix.join("Cactus").exists());
}
