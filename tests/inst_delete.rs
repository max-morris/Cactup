//! `cactup inst delete` of an installation made with `--install-prefix $HOME`,
//! whose `.cactup/` is then cactup's own home: the real commands, each test
//! with its own scratch `HOME` and `CACTUP_HOME`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const CACTUP: &str = env!("CARGO_BIN_EXE_cactup");

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home {
        let home = Home { dir: tempfile::tempdir().unwrap() };
        fs::create_dir(home.path()).unwrap();
        // Nothing to fetch: no network, no git.
        fs::write(home.thornlist(), "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n").unwrap();
        home
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn cactup_home(&self) -> PathBuf {
        self.path().join(".cactup")
    }

    fn thornlist(&self) -> PathBuf {
        self.dir.path().join("empty.th")
    }

    fn output(&self, args: &[&str]) -> Output {
        Command::new(CACTUP)
            .args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.path())
            .env("CACTUP_HOME", self.cactup_home())
            .env("NO_COLOR", "1")
            .output()
            .unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.output(args);
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?} failed:\nstdout: {stdout}\nstderr: {stderr}");
        stdout.into_owned()
    }

    fn install(&self, alias: &str, prefix: Option<&Path>) {
        let thornlist = self.thornlist();
        let mut args =
            vec!["install", "--thornlist", thornlist.to_str().unwrap(), "--alias", alias, "--silent", "--no-symlink"];
        if let Some(prefix) = prefix {
            args.extend(["--install-prefix", prefix.to_str().unwrap()]);
        }
        self.run(&args);
    }
}

#[test]
fn deleting_the_installation_in_home_keeps_cactups_home() {
    let home = Home::new();
    home.install("other", None);
    home.install("et", Some(&home.path()));
    let cactup_home = home.cactup_home();
    assert!(cactup_home.join("installation.toml").is_file(), "the state directory is cactup's home");
    let run = cactup_home.join("simulations/et/sim/bbh");
    fs::create_dir_all(&run).unwrap();
    let mine = home.path().join("imports/mine");
    fs::create_dir_all(&mine).unwrap();

    let said = home.run(&["inst", "delete", "et", "--force"]);
    assert!(said.contains("it is cactup's home"), "{said}");
    assert!(said.contains("imports': it may hold files not put there by cactup"), "{said}");
    assert!(mine.is_dir() && !home.path().join("Cactus").exists());
    assert!(!cactup_home.join("installation.toml").exists() && !cactup_home.join("fetch-state.toml").exists());
    assert!(cactup_home.join("machines").is_dir() && run.is_dir());
    assert!(cactup_home.join("cacti/other/Cactus").is_dir());
    let listed = home.run(&["list"]);
    assert!(listed.contains("other") && !listed.contains("et "), "{listed}");

    // The same place works again, and is deletable again.
    home.install("et", Some(&home.path()));
    home.run(&["inst", "delete", "et", "--force"]);
    assert!(cactup_home.join("cacti/other/Cactus").is_dir());
}

/// Where the state directory is cactup's home too, only the entries listed by
/// `Installation::state_entries` go: whatever the commands put there must be
/// in that list.
#[test]
fn all_that_the_commands_put_in_the_state_directory_goes() {
    let home = Home::new();
    let prefix = home.dir.path().join("private");
    fs::create_dir(&prefix).unwrap();
    home.install("et", Some(&prefix));
    home.run(&["inst", "refetch", home.thornlist().to_str().unwrap(), "--silent"]);
    // A built config, as far as `sim create` looks.
    let (tree, state) = (prefix.join("Cactus"), prefix.join(".cactup"));
    let config = tree.join("configs/sim");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(tree.join("exe")).unwrap();
    fs::write(tree.join("exe/cactus_sim"), "").unwrap();
    for file in ["cactup-optionlist.cfg", "cactup-optionlist.toml", "cactup-thornlist.th", "cactup-thornlist.src.th"] {
        fs::write(config.join(file), "").unwrap();
    }
    fs::write(
        config.join("cactup-config.toml"),
        "name = \"sim\"\nflavor = \"default\"\nthornlist = \"installation-default.th\"\nmachine = \"generic\"\n\
         config-id = \"config-sim-1\"\nbuild-id = \"build-sim-1\"\n",
    )
    .unwrap();
    let parfile = home.dir.path().join("bbh.par");
    fs::write(&parfile, "x\n").unwrap();
    home.run(&["sim", "create", "bbh", parfile.to_str().unwrap(), "--config", "sim", "--ignore-machine"]);
    for made in ["installation.toml", "fetch-state.toml", "simulations.toml"] {
        assert!(state.join(made).is_file(), "{made}");
    }

    fs::write(state.join("database.json"), "").unwrap();
    home.run(&["inst", "delete", "et", "--force"]);
    let left: Vec<_> = fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["database.json"], "not in Installation::state_entries");
}

/// A `.sim` is anyone's file, and its name becomes a config's and a
/// simulation's directory.
#[test]
fn an_import_does_not_follow_the_name_in_its_file_out_of_the_tree() {
    let home = Home::new();
    let sim = |name: &str| {
        format!(
            "format = 1\n[sim]\nname = \"{name}\"\nroot = \"Cactus\"\n\
             [thornlist]\nfilename = \"x.th\"\ntext = \"!CRL_VERSION = 1.0\\n!DEFINE ROOT = Cactus\\n\"\n\
             [parfile]\nfilename = \"x.par\"\nkind = \"par\"\ntext = \"\"\n"
        )
    };
    let file = home.dir.path().join("x.sim");
    for (name, args, refused) in [
        ("../../x", &[][..], "\"../../x\" cannot name a config"),
        ("../../x", &["--config", "x"], "\"../../x\" cannot name a simulation"),
        ("x", &["--sim", ".."], "\"..\" cannot name a simulation"),
    ] {
        fs::write(&file, sim(name)).unwrap();
        let out = home.output(&[&["import", file.to_str().unwrap(), "-y"], args].concat());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains(refused), "{name} {args:?}: {stderr}");
    }
}
