//! What a build shows on the terminal, wherever it runs: the parallelism of
//! `make`, once, and the build's own output only where it belongs. Driven
//! through the cactup binary, on a machine whose `make` is a script and whose
//! scheduler starts a job in the background.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const CACTUP: &str = env!("CARGO_BIN_EXE_cactup");

/// A cactup home, a system MDB with the one machine `fake`, and a git
/// repository to install from.
struct World {
    tmp: tempfile::TempDir,
}

impl World {
    /// `make` is the machine's make command; `extra` more of its `[build]`.
    fn new(make: &str, extra: &str) -> World {
        let w = World { tmp: tempfile::tempdir().unwrap() };
        w.executable("bin/fakemake", FAKE_MAKE);
        let machine = |file: &str, text: &str| w.write(&format!("mdb/fake/{file}"), text);
        machine(
            "meta.toml",
            &META.replace("@MAKE@", &make.replace("fakemake", &w.path("bin/fakemake").display().to_string()))
                .replace("@EXTRA@", extra),
        );
        machine(
            "optionlists/default.toml",
            "[cactup]\n[cactup.runs-on]\nqueues = [\"local\"]\ngpu = false\n[options]\nVERSION = \"1\"\nCC = \"gcc\"\n",
        );
        machine("runscripts/default.sh", "#!/bin/sh\n");
        machine("submitscripts/default.sh", "#!/bin/sh\n");
        machine(
            "buildsubmitscripts/default.sh",
            "#!/bin/sh\nexec @CACTUP@ build run @CONFIGURATION@ --config-dir=@CONFIG_DIR@ --attempt-id=@ATTEMPT_ID@\n",
        );
        w.write("mdb/GENERATION", include_str!("../mdb/GENERATION"));

        w.write("upstream/README", "a thorn\n");
        w.git(&["init", "-q", "-b", "master"]);
        w.git(&["add", "README"]);
        w.git(&["commit", "-q", "-m", "c"]);
        w
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Made executable by a child, so that no other test thread's child holds
    /// it open for writing when it runs.
    fn executable(&self, rel: &str, text: &str) {
        self.write(&format!("{rel}.new"), text);
        let (new, path) = (self.path(&format!("{rel}.new")), self.path(rel));
        assert!(Command::new("install").args(["-m", "755"]).arg(new).arg(path).status().unwrap().success());
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(self.path("upstream"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        text(&out.stdout).trim().to_owned()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(CACTUP);
        command
            .arg("--mdb-path")
            .arg(self.path("mdb"))
            .args(["--machine", "fake", "-K", "build-cache=off"])
            .args(args)
            .current_dir(self.tmp.path())
            .env("HOME", self.tmp.path())
            .env("CACTUP_HOME", self.path("cactup"))
            .env_remove("MAKEFLAGS")
            .env_remove("GNUMAKEFLAGS")
            .env_remove("TJOBS")
            .env_remove("FJOBS")
            .stdin(Stdio::null());
        command
    }

    fn cactup(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// `args` succeeds; what it printed.
    fn says(&self, args: &[&str]) -> String {
        // A job lets go of the config a moment after it records its outcome,
        // which is all that a wait waits for.
        let lock = self.path("inst/Cactus/configs/bhns/.cactup-build.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while lock.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = self.cactup(args);
        let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "{args:?}: {said}");
        said
    }

    /// The arguments of `cactup import` of a .sim of the repository.
    fn import(&self, more: &[&str]) -> Vec<String> {
        let url = self.path("upstream").display().to_string();
        let commit = self.git(&["rev-parse", "HEAD"]);
        self.write(
            "bhns.sim",
            &format!(
                "format = 1\n[sim]\nname = \"bhns\"\nroot = \"Cactus\"\n\
                 [thornlist]\nfilename = \"bhns.th\"\ntext = \"\"\"\n!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n\
                 !TARGET = $ROOT\n!TYPE = git\n!URL = {url}\n!REPO_BRANCH = master\n!NAME = flesh\n!CHECKOUT = README\n\"\"\"\n\
                 [parfile]\nfilename = \"bhns.par\"\nkind = \"par\"\ntext = \"x\\n\"\n\
                 [[repo]]\nname = \"flesh\"\nurl = \"{url}\"\nref = \"master\"\ncommit = \"{commit}\"\n"
            ),
        );
        let prefix = self.path("inst").display().to_string();
        let args = [&["import", "bhns.sim", "-y", "--no-symlink", "--install-prefix", prefix.as_str()], more].concat();
        args.into_iter().map(str::to_owned).collect()
    }

    fn imports(&self, more: &[&str]) -> String {
        let args = self.import(more);
        self.says(&args.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// The stdout that config `name`'s attempt `id` recorded.
    fn build_out(&self, name: &str, id: u32) -> String {
        std::fs::read_to_string(self.path(&format!("inst/Cactus/configs/{name}/.cactup-builds/{id:04}/build.out"))).unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The lines of `said` that name the parallelism of `make`.
fn jobs(said: &str) -> Vec<&str> {
    said.lines().filter(|l| l.starts_with("Make jobs: ")).collect()
}

/// Makes what cactup looks for in a finished build, and says what it was
/// asked for, as `make` does.
const FAKE_MAKE: &str = r#"#!/bin/sh
echo "fake-make: $*"
# Held, for a minute at most, while the file is there.
for _ in $(seq 600); do [ -e "$0.hold" ] || break; sleep 0.1; done
all=$*
for target; do :; done
case "$all" in
*-config\ *) name=${all%%-config *}; name=${name##* }; mkdir -p "configs/$name/config-data"; : > "configs/$name/config-data/cctk_Config.h" ;;
*-utils|*-clean|*-realclean) ;;
*) mkdir -p exe; echo binary > "exe/cactus_$target"; chmod +x "exe/cactus_$target" ;;
esac
"#;

const META: &str = r#"
[machine]
nickname = "fake"
name = "fake"
description = "a test"

[build]
make = "@MAKE@"
@EXTRA@

[scheduler]
submit = "exec setsid nohup @SCRIPTFILE@ < /dev/null > @STDOUT_FILE@ 2> @STDERR_FILE@ & echo $!"
job-ids = "pids"
submit-pattern = "(.*)"
get-status = "ps @JOB_ID@"
status-pattern = "^ *@JOB_ID@ "
queued-pattern = "$^"
running-pattern = "^"
holding-pattern = "$^"
stop = "true"

[queues.local]
default = true
max-walltime = "8:00:00"

[submitscripts]
"default" = ["local"]
[runscripts]
"default" = ["local"]
[buildsubmitscripts]
"default" = { queues = ["local"] }
"#;

/// A machine whose builds go to the queue unless told otherwise.
fn queueing() -> World {
    World::new("fakemake -j@MAKEJOBS@", "make-jobs = 4")
}

/// An import whose build goes to the queue names the job, how to see its log,
/// and its parallelism, waits for it, and shows none of its output; the
/// simulation is then made from the finished build.
#[test]
fn an_import_does_not_show_the_log_of_a_queued_build() {
    let w = queueing();
    // The build runs until the import has said that it waits.
    w.write("bin/fakemake.hold", "");
    let args = w.import(&[]);
    let mut child = w
        .command(&args.iter().map(String::as_str).collect::<Vec<_>>())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        if line.starts_with("Follow its log with ") {
            std::fs::remove_file(w.path("bin/fakemake.hold")).unwrap();
        }
        said.push_str(&format!("{line}\n"));
    }
    let out = child.wait_with_output().unwrap();
    said.push_str(&text(&out.stderr));
    assert!(out.status.success(), "{said}");
    assert!(said.contains("Submitted build of bhns as job "), "{said}");
    assert!(!said.contains("fake-make"), "the log of a queued build: {said}");
    assert!(said.contains("Follow its log with `cactup -I bhns build log bhns -f`."), "{said}");
    assert_eq!(jobs(&said), ["Make jobs: 4"], "{said}");
    // It waited: the build is over, and the simulation is there.
    assert!(said.contains("Build of bhns complete."), "{said}");
    assert!(said.contains("created at '"), "{said}");
    // The job's own log has all of it.
    let log = w.build_out("bhns", 0);
    assert_eq!(jobs(&log), ["Make jobs: 4"], "{log}");
    assert!(log.contains("fake-make: -j4 bhns\n"), "{log}");
}

/// An import whose queued build fails says where the build's output is, does
/// not show it, and stops there.
#[test]
fn an_import_whose_queued_build_fails_names_the_logs() {
    let w = queueing();
    w.executable("bin/fakemake", "#!/bin/sh\necho 'no such thorn'\nexit 3\n");
    let args = w.import(&["--submit"]);
    let out = w.cactup(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{said}");
    let attempt = "configs/bhns/.cactup-builds/0000";
    assert!(said.contains("Build of bhns failed; see '"), "{said}");
    assert!(said.contains(&format!("{attempt}/build.out'")) && said.contains(&format!("{attempt}/build.err'")), "{said}");
    assert!(said.contains("Import stopped while building."), "{said}");
    assert!(!said.contains("no such thorn"), "the log of a queued build: {said}");
    assert!(w.build_out("bhns", 0).contains("no such thorn"));
    assert!(!said.contains("Created simulation") && !w.path("cactup/simulations").exists(), "{said}");
}

/// An import whose build runs here shows it, as `build run` does.
#[test]
fn an_import_shows_a_build_that_runs_here() {
    let w = World::new("fakemake -j@MAKEJOBS@", "make-jobs = 4\ndefault-action = \"run\"");
    let said = w.imports(&["-j", "3"]);
    assert!(said.contains("fake-make: -j3 bhns\n") && !said.contains("Submitted build"), "{said}");
    assert_eq!(jobs(&said), ["Make jobs: 3"], "{said}");
}

/// Each way to build says the parallelism; a config already up to date
/// runs no make, and says none.
#[test]
fn every_build_says_its_parallelism() {
    let w = queueing();
    w.imports(&["-j", "2"]);

    let said = w.says(&["-I", "bhns", "build", "run", "bhns"]);
    assert!(said.contains("up to date") && jobs(&said).is_empty(), "{said}");
    let said = w.says(&["-I", "bhns", "build", "submit", "bhns"]);
    assert!(said.contains("nothing to submit") && jobs(&said).is_empty(), "{said}");

    // Shown where it runs, before make does, and in its log.
    let said = w.says(&["-I", "bhns", "build", "run", "bhns", "-f", "-j", "7"]);
    assert_eq!(jobs(&said), ["Make jobs: 7"], "{said}");
    assert!(said.find("Make jobs: 7") < said.find("fake-make: -j7"), "{said}");
    assert_eq!(jobs(&w.build_out("bhns", 1)), ["Make jobs: 7"]);

    // Submitted, waited for: the parallelism known then, and no log.
    let said = w.says(&["-I", "bhns", "build", "submit", "bhns", "-f", "-c", "5", "--block"]);
    assert_eq!(jobs(&said), ["Make jobs: 5"], "{said}");
    assert!(!said.contains("fake-make"), "{said}");
    assert_eq!(jobs(&w.build_out("bhns", 2)), ["Make jobs: 5"]);

    // Followed: at the submit, as the job may start much later, and in the log.
    let said = w.says(&["-I", "bhns", "build", "submit", "bhns", "-f", "--follow"]);
    assert_eq!(jobs(&said), ["Make jobs: 4", "Make jobs: 4"], "{said}");
    assert!(said.find("Make jobs: 4") < said.find("Following build"), "{said}");
    assert!(said.contains("fake-make: -j4 bhns\n"), "{said}");

    // All CPUs of the job: only the job can count them.
    let said = w.says(&["-I", "bhns", "build", "bhns", "-f", "-j", "max", "--block"]);
    assert_eq!(jobs(&said), ["Make jobs: counted when the build starts"], "{said}");
    let log = w.build_out("bhns", 4);
    let count = jobs(&log)[0].strip_prefix("Make jobs: ").unwrap();
    assert!(count.parse::<u32>().unwrap() >= 1, "{log}");
    assert!(log.contains(&format!("fake-make: -j{count} bhns\n")), "{log}");
}

/// A machine whose submit command itself waits for the job: `--block` says
/// before that wait what it says on any other machine.
#[test]
fn a_blocking_submit_says_how_to_see_the_log() {
    let w = queueing();
    w.imports(&[]);
    let meta = std::fs::read_to_string(w.path("mdb/fake/meta.toml")).unwrap();
    let blocking = "[scheduler]\nblocking-submit = \"setsid @SCRIPTFILE@ < /dev/null > @STDOUT_FILE@ \
                    2> @STDERR_FILE@ & pid=$!; echo $pid; wait $pid\"";
    w.write("mdb/fake/meta.toml", &meta.replace("[scheduler]", blocking));
    let said = w.says(&["-I", "bhns", "build", "submit", "bhns", "-f", "--block"]);
    let hint = said.find("Follow its log with `cactup -I bhns build log bhns -f`.");
    assert!(said.contains("Submitting build of bhns and waiting for it."), "{said}");
    assert!(hint.is_some() && hint < said.find("The build of bhns is job "), "{said}");
    assert_eq!(jobs(&said), ["Make jobs: 4"], "{said}");
    assert!(!said.contains("fake-make") && said.contains("Build of bhns complete."), "{said}");
}

/// A machine whose make command ignores `--make-jobs`: what it runs with is
/// what is said.
#[test]
fn the_parallelism_is_that_of_the_make_command() {
    let w = World::new("nice fakemake", "make-jobs = 4\ndefault-action = \"run\"");
    let said = w.imports(&["-j", "8"]);
    assert_eq!(jobs(&said), ["Make jobs: 1"], "{said}");
}
