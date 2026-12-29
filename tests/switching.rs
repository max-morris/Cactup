//! Switching to a new installation or config, and `use --pin`, as a user
//! sees them: through the cactup binary, in a scratch CACTUP_HOME. What
//! `use` does to the pin under `-K` can only be tested here in whole.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Home {
    dir: tempfile::TempDir,
}

/// Exit status, stdout, and stderr of one command.
type Said = (Option<i32>, String, String);

impl Home {
    /// Installations `a` (active) and `b`, with no config.
    fn new() -> Home {
        let home = Home { dir: tempfile::tempdir().unwrap() };
        let mut entries = Vec::new();
        for alias in ["a", "b"] {
            let root = home.path(alias);
            std::fs::create_dir_all(root.join(".cactup")).unwrap();
            std::fs::write(
                root.join(".cactup/installation.toml"),
                format!("schema = 1\nsim-home = \"{0}/sims\"\ntest-home = \"{0}/tests\"\n", root.display()),
            )
            .unwrap();
            std::fs::create_dir_all(root.join("Cactus/thornlists")).unwrap();
            for list in ["Cactus/thornlists/installation-default.th", "installation-source.th"] {
                std::fs::write(root.join(list), "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n").unwrap();
            }
            entries.push(format!(r#""{alias}": {{"alias": "{alias}", "release": null, "path": "{}"}}"#, root.display()));
        }
        std::fs::write(
            home.path("database.json"),
            format!(
                r#"{{"schema": 1, "cactup-version": "0.1.0", "installations": {{{}}},
                    "active-installation": "a", "knobs": {{"wisdom-frequency": "off"}}}}"#,
                entries.join(", ")
            ),
        )
        .unwrap();
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, args: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cactup"));
        command
            .args(["--mdb-path", concat!(env!("CARGO_MANIFEST_DIR"), "/mdb"), "--machine", "generic"])
            .args(args.split_whitespace())
            .env("CACTUP_HOME", self.dir.path())
            .env("HOME", self.dir.path())
            .env_remove("CLICOLOR_FORCE")
            .env_remove("NO_COLOR")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &str) -> Said {
        let out = self.command(args).output().unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (out.status.code(), text(out.stdout), text(out.stderr))
    }

    /// The stdout of a command that must succeed.
    fn ok(&self, args: &str) -> String {
        let (status, out, err) = self.run(args);
        assert_eq!(status, Some(0), "{args}: {out}{err}");
        out
    }

    /// A build of config `name` in installation `alias` that takes no
    /// compiler; what it says of switching.
    fn build(&self, alias: &str, args: &str, name: &str) -> String {
        let configured = self.path(alias).join(format!("Cactus/configs/{name}/config-data"));
        std::fs::create_dir_all(&configured).unwrap();
        std::fs::write(configured.join("cctk_Config.h"), "").unwrap();
        let out = self.ok(&format!("{args} {name} --virtual-executable /bin/true"));
        assert!(out.contains("Built config"), "{out}");
        let about = |l: &&str| l.starts_with("Switch") || l.contains("pinned") || l.contains("is active");
        out.lines().filter(about).map(|l| format!("{l}\n")).collect()
    }

    fn database(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.path("database.json")).unwrap()).unwrap()
    }

    /// The active installation, and the stored values of the two pins.
    fn state(&self) -> (String, Option<String>, Option<String>) {
        let db = self.database();
        let knob = |name: &str| db["knobs"][name].as_str().map(str::to_owned);
        (db["active-installation"].as_str().unwrap_or("-").to_owned(), knob("pin-inst"), knob("pin-config"))
    }
}

fn active_config(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(".cactup/installation.toml")).unwrap();
    text.lines().find_map(|l| l.strip_prefix("active-config = \"")?.strip_suffix('"').map(str::to_owned))
}

/// `use` and `installation use`, with every value of the knob.
#[test]
fn use_switches_and_pins() {
    let pin = |value: &str| Some(value.to_owned());
    for verb in ["use", "inst use", "installation use"] {
        let home = Home::new();
        let say = |args: &str| home.ok(&format!("{verb} {args}"));
        assert_eq!(say("b --pin"), "Switched to installation b.\nPinned installation b.\n", "{verb}");
        assert_eq!(home.state(), ("b".to_owned(), pin("once"), None));
        assert_eq!(home.ok("list"), "- a (custom)\n- b (custom) (active, pinned)\n");
        assert_eq!(say("a"), "Switched to installation a.\nThe pin is cleared.\n");
        assert_eq!(home.state(), ("a".to_owned(), None, None), "a `use` without --pin clears it");
        assert_eq!(say(""), "Installation a is active.\n");
        assert_eq!(say("--pin"), "Pinned installation a.\n");
        assert_eq!(home.state(), ("a".to_owned(), pin("once"), None));
        assert_eq!(say(""), "Unpinned installation a.\n");
        assert_eq!(home.state(), ("a".to_owned(), None, None));

        // `always`: every `use` pins, and none changes the knob.
        home.ok("knob pin-inst always");
        let always = "The knob pin-inst is set to always.\n";
        assert_eq!(say("b"), format!("Switched to installation b.\n{always}"));
        assert_eq!(say("a --pin"), format!("Switched to installation a.\n{always}"));
        assert_eq!(say(""), format!("Installation a stays pinned.\n{always}"));
        assert_eq!(say("--pin"), format!("Installation a stays pinned.\n{always}"));
        assert_eq!(home.state(), ("a".to_owned(), pin("always"), None));

        // For one command: --pin is implied, and the value is not stored.
        home.ok("knob delete pin-inst");
        assert_eq!(say("b -K pin-inst=always"), "Switched to installation b.\nPinned installation b.\n");
        assert_eq!(home.state(), ("b".to_owned(), pin("once"), None));

        // An error changes nothing, the pin included.
        let (status, out, err) = home.run(&format!("{verb} nope"));
        assert_eq!((status, out.as_str()), (Some(1), ""));
        assert_eq!(err, "Error: No installation named \"nope\" (see `cactup list`)\n");
        assert_eq!(home.state(), ("b".to_owned(), pin("once"), None));
    }
}

#[test]
fn use_without_a_name_needs_an_active_one() {
    let home = Home::new();
    let (status, out, err) = home.run("config use --pin");
    assert_eq!((status, out.as_str()), (Some(1), ""));
    assert_eq!(err, "Error: No active config\nName one: `cactup config use NAME`.\n");
    let db = home.path("database.json");
    let text = std::fs::read_to_string(&db).unwrap();
    std::fs::write(&db, text.replace(r#""active-installation": "a""#, r#""active-installation": null"#)).unwrap();
    let (status, out, err) = home.run("use --pin");
    assert_eq!((status, out.as_str()), (Some(1), ""));
    assert_eq!(err, "Error: No active installation\nName one: `cactup use NAME`.\n");
    assert_eq!(home.state(), ("-".to_owned(), None, None));
}

/// `installation cp` makes an installation as `install` does.
#[test]
fn a_new_installation_becomes_active_unless_pinned() {
    let home = Home::new();
    let copy = |name: &str, more: &str| {
        let args = format!("inst cp b {name} --install-prefix {}{more}", home.path(name).display());
        home.ok(&args).lines().skip(1).map(|l| format!("{l}\n")).collect::<String>()
    };
    assert_eq!(copy("c", ""), "Switched to installation c.\n");
    assert_eq!(home.state().0, "c");
    home.ok("use a --pin");
    let kept = "Installation a is pinned and stays active.\nSwitch with `cactup use d`.\n";
    assert_eq!(copy("d", ""), kept);
    assert_eq!(home.state(), ("a".to_owned(), Some("once".to_owned()), None), "the pin stays");
    // The override outranks the knob, for this command.
    assert_eq!(copy("e", " -K pin-inst=never"), "Switched to installation e.\n");
    home.ok("use a");
    let kept = "Installation a is pinned and stays active.\nSwitch with `cactup use f`.\n";
    assert_eq!(copy("f", " -K pin-inst=always"), kept);
    assert_eq!(copy("g", ""), "Switched to installation g.\n");
}

#[test]
fn a_new_config_becomes_active_unless_pinned() {
    let home = Home::new();
    let active = |alias: &str| active_config(&home.path(alias)).unwrap_or_default();
    assert_eq!(home.build("a", "build", "one"), "Switched to config one.\nConfig one is active.\n");
    assert_eq!(home.build("a", "build run", "two"), "Switched to config two.\nConfig two is active.\n");
    assert_eq!(home.build("a", "build -f", "one"), "", "a rebuild switches nothing");
    assert_eq!(active("a"), "two");

    assert_eq!(home.ok("config use one --pin"), "Switched to config one.\nPinned config one.\n");
    let list = home.ok("config list");
    assert!(list.lines().any(|l| l.starts_with("- one [") && l.ends_with("] (active, pinned)")), "{list}");
    let kept = "Config one is pinned and stays active.\nSwitch with `cactup config use three`.\n";
    assert_eq!(home.build("a", "build", "three"), kept.repeat(2), "at the start and at the end");
    assert_eq!(active("a"), "one");

    // The knob is one for all installations. In one with no config there is
    // nothing to keep. The active installation is never changed by it.
    let switched = "Switched installation b to config four.\nConfig four is active in installation b.\n";
    assert_eq!(home.build("b", "-I b build", "four"), switched);
    let kept = "Config four is pinned and stays active.\nSwitch with `cactup -I b config use five`.\n";
    assert_eq!(home.build("b", "-I b build", "five"), kept.repeat(2));
    assert_eq!(home.ok("-I b config use five"), "Switched installation b to config five.\nThe pin is cleared.\n");
    assert_eq!((active("a").as_str(), active("b").as_str()), ("one", "five"));
    assert_eq!(home.state(), ("a".to_owned(), None, None));

    assert_eq!(home.ok("config use"), "Config one is active.\n");
    assert_eq!(home.ok("config use --pin"), "Pinned config one.\n");
    assert_eq!(home.ok("config use"), "Unpinned config one.\n");
    home.ok("knob pin-config always");
    let always = "Switched to config two.\nThe knob pin-config is set to always.\n";
    assert_eq!(home.ok("config use two"), always);
    assert_eq!(home.state(), ("a".to_owned(), None, Some("always".to_owned())));
    let (status, _, err) = home.run("config use nope");
    assert_eq!(status, Some(1));
    assert_eq!(err, "Error: No config named \"nope\" in this installation (see `cactup config list`)\n");
}

/// A config whose build failed is the active one, or can be made it, and
/// what needs its binary says what to do.
#[test]
fn an_unbuilt_active_config_says_what_to_do() {
    let home = Home::new();
    home.build("a", "build", "one");
    // It has no config-data, which a prebuilt executable needs.
    let (status, out, _) = home.run("build two --virtual-executable /bin/true");
    assert_eq!(status, Some(1));
    assert!(out.contains("Switched to config two.\n") && out.ends_with("Config two is active.\n"), "{out}");
    let (_, out, _) = home.run("build two --virtual-executable /bin/true");
    assert!(!out.contains("two."), "it was active before: {out}");
    std::fs::write(home.path("p.par"), "ActiveThorns = \"\"\n").unwrap();
    let never = "Error: Config \"two\" has never been built\nBuild it with `cactup build two`.\n\
                 To use another config, name it with --config (see `cactup config list`).\n";
    for args in ["sim create s PAR", "sim submit s PAR", "test submit"] {
        let (status, _, err) = home.run(&args.replace("PAR", &home.path("p.par").display().to_string()));
        assert_eq!((status, err.as_str()), (Some(1), never), "{args}");
    }
    let shown = home.ok("config show");
    assert!(shown.starts_with("two (active)\n") && shown.contains("status: incomplete"), "{shown}");
    home.ok("config use one");
    assert_eq!(home.ok("config use two"), "Switched to config two.\n");
}

/// `-I` names what `use` acts on.
#[test]
fn use_takes_the_installation_from_the_global_option() {
    let home = Home::new();
    assert_eq!(home.ok("-I b use --pin"), "Switched to installation b.\nPinned installation b.\n");
    assert_eq!(home.ok("-I a inst use a"), "Switched to installation a.\nThe pin is cleared.\n");
    let (status, out, err) = home.run("-I b use a");
    assert_eq!((status, out.as_str()), (Some(1), ""));
    assert_eq!(err, "Error: Two installations named: b with -I, and a\nName one.\n");
    assert_eq!(home.state(), ("a".to_owned(), None, None));

    home.build("b", "-I b build", "one");
    assert_eq!(home.ok("-I b config use"), "Config one is active in installation b.\n");
    assert_eq!(home.ok("-I b config use --pin"), "Pinned config one of installation b.\n");
    assert_eq!(home.ok("-I b config use"), "Unpinned config one of installation b.\n");
    home.ok("knob pin-config always");
    let always = "Config one of installation b stays pinned.\nThe knob pin-config is set to always.\n";
    assert_eq!(home.ok("-I b config use"), always);
}

/// Nobody chose what follows a pinned one: `once` goes with it.
#[test]
fn a_pin_goes_with_what_it_pinned() {
    let home = Home::new();
    for name in ["one", "two", "three"] {
        home.build("a", "build", name);
    }
    home.ok("config use one --pin");
    assert!(!home.ok("config delete three").contains("pin"), "three was not the pinned one");
    assert_eq!(home.state().2.as_deref(), Some("once"));
    let out = home.ok("config delete one");
    assert!(out.starts_with("Active config switched to two; the pin is cleared.\n"), "{out}");
    assert_eq!(home.state().2, None);
    home.ok("knob pin-config always");
    assert!(home.ok("config delete two").starts_with("No configs left.\n"));
    assert_eq!(home.state().2.as_deref(), Some("always"));

    // Gone without cactup: there is nothing to pin.
    home.ok("knob delete pin-config");
    home.build("a", "build", "four");
    std::fs::remove_dir_all(home.path("a/Cactus/configs/four")).unwrap();
    let gone = "Error: No config named \"four\" in this installation (see `cactup config list`)\n";
    for args in ["config use --pin", "config use"] {
        assert_eq!(home.run(args), (Some(1), String::new(), gone.to_owned()));
    }
    assert_eq!(home.state().2, None);

    home.ok("use a --pin");
    assert!(!home.ok("inst delete b -f").contains("pin"));
    let out = home.ok("inst delete a -f");
    assert!(out.contains("It was the active installation; the pin is cleared.\n"), "{out}");
    assert_eq!(home.state(), ("-".to_owned(), None, None));
}

/// `install` and `import`, from a thornlist without repos: no network, and
/// no build can succeed in what they install, which has no Makefile.
#[test]
fn install_and_import_switch_unless_pinned() {
    let home = Home::new();
    let file = |name: &str| home.path(name).display().to_string();
    let to = |name: &str| format!("--install-prefix {} --no-symlink", file(name));
    std::fs::write(home.path("list.th"), "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n").unwrap();
    std::fs::write(home.path("p.par"), "ActiveThorns = \"\"\n").unwrap();
    let install = |name: &str| home.ok(&format!("install --thornlist {} -a {name} {} -s", file("list.th"), to(name)));
    assert!(install("c").ends_with("Switched to installation c.\n"));
    home.ok("use a --pin");
    let kept = "Installation a is pinned and stays active.\nSwitch with `cactup use d`.\n";
    let out = install("d");
    assert!(out.ends_with(kept), "{out}");

    // An import that installs, and stops in the build: the summary says what
    // is active, the installation and the config.
    home.ok(&format!("sim pack {} {} {}", file("list.th"), file("p.par"), file("p.sim")));
    let (status, out, err) = home.run(&format!("import {} -y --new-installation -a e {}", file("p.sim"), to("e")));
    assert_eq!(status, Some(1), "{out}{err}");
    let kept = "Installation a is pinned and stays active.\nSwitch with `cactup use e`.\n\
                Config p is active in installation e.\n";
    assert!(out.ends_with(kept), "{out}");
    home.ok("use");
    let (status, out, _) = home.run(&format!("import {} -y --new-installation -a f {}", file("p.sim"), to("f")));
    assert_eq!(status, Some(1));
    assert!(out.ends_with("Installation f is active.\nConfig p is active.\n"), "{out}");

    // Into an existing installation: only its config is new.
    let import = |config: &str| {
        let dir = home.path("b/Cactus/configs").join(config).join("config-data");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cctk_Config.h"), "").unwrap();
        let args = format!("--config {config} --sim {config} --virtual-executable /bin/true");
        let out = home.ok(&format!("-I b import {} -y --in-place {args}", file("p.sim")));
        out[out.find("Imported:").unwrap()..].to_owned()
    };
    let out = import("one");
    assert!(out.contains("Config one is active in installation b.\n") && !out.contains("Installation"), "{out}");
    home.ok("-I b config use --pin");
    let out = import("two");
    let kept = "Config one is pinned and stays active.\nSwitch with `cactup -I b config use two`.\n";
    assert!(out.contains(kept), "{out}");
    assert_eq!(home.state().0, "f");
}

/// Ctrl-C while a build waits for the installation's lock: it stops there,
/// and leaves nothing that would keep the config from being a new one.
#[test]
fn an_interrupt_ends_the_wait_for_the_lock() {
    use std::io::{BufRead, BufReader, Read};
    let home = Home::new();
    home.build("a", "build", "one");
    let lock = home.path("a/.cactup/.cactup-install.lock");
    std::fs::write(&lock, "another-host.example\n1\n").unwrap();
    let started = std::time::Instant::now();
    let mut child = home
        .command("build two --virtual-executable /bin/true")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.starts_with("Waiting") {
        line.clear();
        assert_ne!(err.read_line(&mut line).unwrap(), 0, "it never waited");
    }
    assert_eq!(line, "Waiting for another cactup working on installation a…\n");
    let pid = rustix::process::Pid::from_child(&child);
    rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
    let mut rest = String::new();
    err.read_to_string(&mut rest).unwrap();
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{out}{rest}");
    assert!(started.elapsed().as_secs() < 8, "it did not wait to the end");
    assert!(rest.contains("Interrupted") && !rest.contains("Warning"), "{rest}");
    assert!(!out.contains("two."), "{out}");
    assert_eq!(active_config(&home.path("a")).as_deref(), Some("one"));
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(home.build("a", "build", "two"), "Switched to config two.\nConfig two is active.\n");
}

/// A switch is bright green, a pin that held is yellow; only where stdout
/// takes colors.
#[test]
fn colors() {
    let home = Home::new();
    let colored = |args: &str| {
        let out = home.command(args).env("CLICOLOR_FORCE", "1").output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    for args in ["use b --pin", "use", "use --pin", "config use"] {
        assert!(!home.run(args).1.contains('\u{1b}'), "{args}");
    }
    let out = colored("use b --pin");
    assert!(out.lines().count() == 2 && out.lines().all(|l| l.starts_with("\u{1b}[92m")), "{out:?}");
    let copy = format!("inst cp a c --install-prefix {}", home.path("c").display());
    let out = colored(&copy);
    let kept: Vec<&str> = out.lines().skip(1).collect();
    assert!(kept[0].starts_with("\u{1b}[33m") && kept[1].starts_with("Switch with"), "{out:?}");
}

/// What another cactup stored in the knob, or removed from it, stops nothing.
#[test]
fn an_unknown_pin_is_no_pin() {
    let home = Home::new();
    let db = home.path("database.json");
    let text = std::fs::read_to_string(&db).unwrap();
    std::fs::write(&db, text.replace(r#""knobs": {"#, r#""knobs": {"pin-inst": "until-friday", "#)).unwrap();
    assert_eq!(home.ok("list"), "- a (custom) (active)\n- b (custom)\n");
    let out = home.ok(&format!("inst cp b c --install-prefix {}", home.path("c").display()));
    assert!(out.ends_with("Switched to installation c.\n"), "{out}");
    assert_eq!(home.state().1.as_deref(), Some("until-friday"), "only `use` changes it");
    assert_eq!(home.ok("use a"), "Switched to installation a.\n");
    assert_eq!(home.state().1, None);
}
