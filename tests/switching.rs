//! Switching to a new installation, and `use --pin`, as a user
//! sees them: through the cactup binary, in a scratch CACTUP_HOME. What
//! `use` does to the pin under `-K` can only be tested here in whole.

use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Home {
    dir: tempfile::TempDir,
}

/// Exit status, stdout and stderr of one command.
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
        assert_eq!(say("a"), "Switched to installation a.\n");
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
