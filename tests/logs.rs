//! `build log`, `sim log`, `test log` and the `show` commands on earlier
//! attempts and restarts, and the follow flags on runs that have and have not
//! ended: driven through the cactup binary, on hand-built records.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const CACTUP: &str = env!("CARGO_BIN_EXE_cactup");

/// More lines than a tail shows, the first of them unmistakable.
const LINES: usize = 300;

struct Home {
    tmp: tempfile::TempDir,
}

impl Home {
    /// A `CACTUP_HOME` with an installation `et` (active config `sim`) and an
    /// MDB whose one machine, `fake`, answers a status query with the file
    /// `queue`: at first, that it does not know the job.
    fn new() -> Home {
        let home = Home { tmp: tempfile::tempdir().unwrap() };
        let at = |p: &str| home.path(p).display().to_string();
        home.write(
            "home/database.json",
            &format!(
                r#"{{"schema": 1, "cactup-version": "0.1.0", "active-installation": "et",
                "installations": {{"et": {{"alias": "et", "release": "ET_2026_05", "path": "{}"}}}}}}"#,
                at("et")
            ),
        );
        home.write("et/.cactup/installation.toml", "schema = 1\nactive-config = \"sim\"\n");
        let generation = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/mdb/GENERATION")).unwrap();
        home.write("mdb/GENERATION", &generation);
        home.write(
            "mdb/fake/meta.toml",
            &format!(
                r#"
                [machine]
                nickname = "fake"
                [scheduler]
                get-status = "cat {}"
                status-pattern = "^@JOB_ID@ "
                queued-pattern = " PD"
                running-pattern = " R"
                unknown-job-pattern = "no such job"
                [queues.local]
                default = true
                [submitscripts]
                "default" = ["local"]
                [runscripts]
                "default" = ["local"]
                "#,
                at("queue")
            ),
        );
        for kind in ["submitscripts", "runscripts"] {
            home.write(&format!("mdb/fake/{kind}/default.sh"), "#!/bin/sh\n");
        }
        home.write("mdb/fake/optionlists/default.toml", "[options]\nVERSION = \"1\"\n");
        home.write("queue", "no such job\n");
        home
    }

    fn path(&self, p: &str) -> PathBuf {
        self.tmp.path().join(p)
    }

    fn write(&self, p: &str, text: &str) {
        let path = self.path(p);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// `LINES` lines of `<who> <stream> <n>` in both of a run's files.
    fn logs(&self, stem: &str, who: &str) {
        for stream in ["out", "err"] {
            let text: String = (0..LINES).map(|n| format!("{who} {stream} {n}\n")).collect();
            self.write(&format!("{stem}.{stream}"), &text);
        }
    }

    /// Build attempt `id` of `sim`, submitted as job 40+id; `ended`: with its
    /// outcome, recorded just now.
    fn attempt(&self, id: u32, ended: bool) -> String {
        let dir = format!("et/Cactus/configs/sim/.cactup-builds/{id:04}");
        let (finished, outcome) = match ended {
            true => (format!("finished = \"{}\"", chrono::Utc::now().to_rfc3339()), "[outcome]\ncomplete = true\n"),
            false => (String::new(), ""),
        };
        let root = self.path("et").display().to_string();
        let record = format!(
            r#"schema = 1
attempt-id = {id}
config = "sim"
flavor = "default"
machine = "fake"
alias = "et"
config-dir = "{root}/Cactus/configs/sim"
cactus-root = "{root}/Cactus"
install-root = "{root}"
submitted = true
job-id = "{job}"
decision = "reason {id}"
full-rebuild = false
[config-meta]
schema = 2
name = "sim"
flavor = "default"
thornlist = "sim.th"
machine = "fake"
config-id = "c"
build-id = "b"
[config-meta.flags]
debug = false
optimize = true
unsafe = false
profile = false
[timestamps]
created = "2026-05-01T12:00:00Z"
submitted = "2026-05-01T12:00:00Z"
{finished}
{outcome}"#,
            job = 40 + id
        );
        self.write(&format!("{dir}/build.toml"), &record);
        dir
    }

    /// Simulation `bbh` with restarts of which each `(ended, chained)`; the
    /// first not ended is active.
    fn sim(&self, restarts: &[(bool, bool)]) {
        let dir = self.path("sims/bbh").display().to_string();
        self.write(
            "et/.cactup/simulations.toml",
            &format!("schema = 1\n[simulations.bbh]\ndir = \"{dir}\"\nconfig = \"sim\"\ncreated = \"2026-05-01T12:00:00Z\"\n"),
        );
        self.write(
            "sims/bbh/.cactup/simulation.toml",
            "schema = 1\nmachine = \"fake\"\nsimulation-id = \"s\"\nsourcedir = \"/x\"\nconfiguration = \"sim\"\n\
             config-id = \"c\"\nbuild-id = \"b\"\nexecutable = \"/x\"\noptionlist = \"o\"\nthornlist = \"t\"\nparfile = \"bbh.par\"\nalias = \"et\"\n",
        );
        let mut active = None;
        for (id, (ended, chained)) in restarts.iter().enumerate() {
            let mut record = format!(
                "schema = 1\ncreated = \"2026-05-01T12:00:00Z\"\nstarted = \"2026-05-01T12:00:00Z\"\nnodes = 2\n\
                 tasks = 8\ntpn = 4\ncpus = 3\nqueue = \"workq\"\nwalltime = \"24:00:00\"\n\
                 checkpt-buffer = \"00:30:00\"\njob-id = \"{}\"\nterminated = {ended}\n",
                70 + id
            );
            if *ended {
                record.push_str(&format!("finished = \"{}\"\n", chrono::Utc::now().to_rfc3339()));
            } else if active.is_none() {
                active = Some(id);
            }
            if *chained {
                record.push_str("chained-job-id = \"1\"\n");
            }
            self.write(&format!("sims/bbh/output-{id:04}/.cactup/restart.toml"), &record);
        }
        if let Some(id) = active {
            let link = self.path(&format!("sims/bbh/output-{id:04}-active"));
            std::os::unix::fs::symlink(format!("output-{id:04}"), link).unwrap();
        }
    }

    fn command(&self, args: &str) -> Command {
        let mut command = Command::new(CACTUP);
        command
            .arg("--mdb-path")
            .arg(self.path("mdb"))
            .args(if args.contains("--machine") { &[][..] } else { &["--machine", "fake"] })
            .args(args.split_whitespace())
            .env("CACTUP_HOME", self.path("home"))
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// `cactup <args>`, which must end by itself.
    fn cactup(&self, args: &str) -> Ran {
        let output = finish(self.command(args).spawn().unwrap(), args);
        Ran {
            ok: output.status.success(),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// `cactup <args>` with its stdout in a file, which must go on until
    /// Ctrl-C and print what is appended to `log` meanwhile; its Ctrl-C is a
    /// success. What it said on stderr.
    fn follows(&self, args: &str, log: &str) -> String {
        let seen = self.path("seen");
        let mut child = self.command(args).stdout(fs::File::create(&seen).unwrap()).spawn().unwrap();
        let wait_for = |child: &mut Child, text: &str| {
            let started = Instant::now();
            while !fs::read_to_string(&seen).unwrap().contains(text) {
                if let Some(status) = child.try_wait().unwrap() {
                    let mut err = String::new();
                    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
                    panic!("`{args}` ended ({status}) before {text:?}: {err}");
                }
                assert!(started.elapsed() < Duration::from_secs(60), "`{args}` never printed {text:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(&mut child, &format!(" {}\n", LINES - 1));
        let mut log = fs::File::options().append(true).open(self.path(log)).unwrap();
        log.write_all(b"appended later\n").unwrap();
        wait_for(&mut child, "appended later\n");
        let pid = rustix::process::Pid::from_child(&child);
        rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
        let output = finish(child, args);
        let err = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "`{args}`: {err}");
        err
    }
}

struct Ran {
    ok: bool,
    out: String,
    err: String,
}

impl Ran {
    fn success(self) -> Ran {
        assert!(self.ok, "{}\n{}", self.out, self.err);
        self
    }

    /// Failed, printing nothing on stdout; its message.
    fn refused(self) -> String {
        assert!(!self.ok && self.out.is_empty(), "{}\n{}", self.out, self.err);
        self.err
    }
}

/// Collect `child`, killing it (and failing) if it does not end by itself.
fn finish(mut child: Child, args: &str) -> Output {
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take().unwrap());
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = &mut out {
            out.read_to_end(&mut buf).unwrap();
        }
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        err.read_to_end(&mut buf).unwrap();
        buf
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(60) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("`{args}` did not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Output { status, stdout: out.join().unwrap(), stderr: err.join().unwrap() }
}

fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn an_earlier_build_attempt_is_logged_and_shown() {
    let home = Home::new();
    for id in [0, 1, 3] {
        let dir = home.attempt(id, true);
        home.logs(&format!("{dir}/build"), &format!("attempt{id}"));
    }
    // The latest by default, and the last 100 lines of each file.
    let out = home.cactup("build log").success().out;
    assert!(out.contains("attempt3 out 299\n") && out.contains("attempt3 err 299\n"), "{out}");
    assert!(!out.contains("attempt3 out 199\n") && !out.contains("attempt1"), "{out}");
    for number in ["1", "0001"] {
        let out = home.cactup(&format!("build log sim --attempt {number}")).success().out;
        assert!(out.contains("attempt1 out 299\n") && !out.contains("attempt3"), "{out}");
    }
    let shown = home.cactup("build show --attempt 1").success().out;
    assert!(shown.contains("job-id:      41") && shown.contains(".cactup-builds/0001"), "{shown}");
    assert!(shown.contains("0000: BUILT, reason 0") && shown.contains("0003 (latest): BUILT, reason 3"), "{shown}");
    assert!(home.cactup("build show").success().out.contains("job-id:      43"));

    for command in ["build log --attempt 2", "build show --attempt 2", "build log --attempt 2 -o"] {
        let err = home.cactup(command).refused();
        assert!(err.contains("Config \"sim\" has no build attempt 2\nAttempts: 0-1, 3\n"), "{command}: {err}");
    }

    // A newer cactup's record: the upgrade message, never an older attempt.
    let newest = home.path("et/Cactus/configs/sim/.cactup-builds/0003/build.toml");
    fs::write(&newest, text(&newest).replacen("schema = 1", "schema = 99", 1)).unwrap();
    for command in ["build log", "build log --attempt 3", "build show --attempt 3"] {
        let err = home.cactup(command).refused();
        assert!(err.contains("newer cactup"), "{command}: {err}");
    }
    let shown = home.cactup("build show").success().out;
    assert!(shown.contains("BROKEN") && shown.contains("newer cactup"), "{shown}");
}

#[test]
fn an_earlier_restart_is_logged_and_shown() {
    let home = Home::new();
    // 0 has ended, 1 is active, 2 waits chained behind it.
    home.sim(&[(true, false), (false, false), (false, true)]);
    for id in 0..2 {
        home.logs(&format!("sims/bbh/output-{id:04}/bbh"), &format!("restart{id}"));
    }
    assert!(home.cactup("sim log bbh").success().out.contains("restart1 out 299\n"), "the active restart");
    let out = home.cactup("sim log bbh --restart 0").success().out;
    assert!(out.contains("restart0 out 299\n") && !out.contains("restart1"), "{out}");
    // Waiting: no log yet, which is no error.
    assert!(home.cactup("sim log bbh --restart 2").success().out.contains("No output yet"));

    let shown = home.cactup("sim show bbh --restart 1").success().out;
    let dir = home.path("sims/bbh/output-0001").display().to_string();
    for line in [
        "  directory:     ".to_owned() + &home.path("sims/bbh").display().to_string(),
        "  restart 0001 (active):".to_owned(),
        format!("    directory:   {dir}"),
        "    job-id:      71  queue: workq  walltime: ".to_owned(),
        "    layout:      2 node(s), 8 task(s), 3 cpu(s)/task".to_owned(),
        format!("    stdout:      {dir}/bbh.out"),
        format!("    stderr:      {dir}/bbh.err"),
    ] {
        assert!(shown.contains(&line), "{line:?} not in\n{shown}");
    }
    assert!(!shown.contains("output-0000"), "{shown}");
    let all = home.cactup("sim show bbh").success().out;
    assert!(all.contains("output-0000: ") && all.contains("output-0001 (active): "), "{all}");
    for flag in ["--restart", "--restart-id"] {
        let out = home.cactup(&format!("sim show bbh --output-dir {flag} 0")).success().out;
        assert_eq!(out.lines().next(), home.path("sims/bbh/output-0000").to_str());
    }

    for command in ["sim log bbh", "sim show bbh", "sim show bbh --output-dir"] {
        let err = home.cactup(&format!("{command} --restart 7")).refused();
        assert!(err.contains("Simulation \"bbh\" has no restart 7\nRestarts: 0-2\n"), "{command}: {err}");
    }

    // Restart 0's record is a newer cactup's.
    let record = home.path("sims/bbh/output-0000/.cactup/restart.toml");
    fs::write(&record, text(&record).replacen("schema = 1", "schema = 99", 1)).unwrap();
    for command in ["sim log bbh --restart 0", "sim show bbh --restart 0"] {
        let err = home.cactup(command).refused();
        assert!(err.contains("newer cactup"), "{command}: {err}");
    }
    // One without a record still has its log where it is by default.
    fs::remove_file(&record).unwrap();
    assert!(home.cactup("sim log bbh --restart 0").success().out.contains("restart0 out 299\n"));
}

/// The follow flags on a finished run print its log whole and return, the
/// streamed file alone on stdout.
#[test]
fn following_a_finished_run_prints_its_whole_log() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.logs(&format!("{dir}/build"), "attempt0");
    home.sim(&[(true, false), (true, false)]);
    home.logs("sims/bbh/output-0000/bbh", "restart0");
    let files = |stem: &str| (text(&home.path(&format!("{stem}.out"))), text(&home.path(&format!("{stem}.err"))));
    for (command, stem, subject) in [
        ("build log", format!("{dir}/build"), "sim attempt 0000"),
        ("sim log bbh --restart 0", "sims/bbh/output-0000/bbh".to_owned(), "bbh output-0000"),
    ] {
        let (out, err) = files(&stem);
        let ran = home.cactup(&format!("{command} -o")).success();
        assert_eq!(ran.out, out, "{command} -o");
        assert!(ran.err.contains(&format!("{subject} has ended")), "{}", ran.err);
        assert_eq!(home.cactup(&format!("{command} -e")).success().out, err, "{command} -e");
        let both = home.cactup(&format!("{command} -f")).success().out;
        assert!(both.contains(&out) && both.contains(&err), "{command} -f");
        assert_eq!(both.matches("==> ").count(), 2, "{command} -f");
    }
}

/// A run that has not ended, or of which that is not known, is followed until
/// Ctrl-C: one without a recorded end, one whose job the scheduler lists
/// again after it, and one whose job the scheduler could not be asked about.
#[test]
fn following_goes_on_unless_the_run_is_known_to_have_ended() {
    let home = Home::new();
    let dir = home.attempt(0, false);
    let log = format!("{dir}/build.out");
    home.logs(&format!("{dir}/build"), "attempt0");
    home.write("queue", "40 R\n");
    for flag in ["-o", "-f"] {
        let err = home.follows(&format!("build log {flag}"), &log);
        assert!(!err.contains("has ended"), "{err}");
    }

    home.attempt(0, true);
    home.write("queue", "40 PD\n");
    home.follows("build log -o", &log);
    home.write("queue", "timed out\n");
    let err = home.follows("build log -o", &log);
    assert!(err.contains("cannot tell whether sim attempt 0000 has ended"), "{err}");
    let err = home.follows("--machine no-such-machine build log -o", &log);
    assert!(err.contains("cannot tell whether sim attempt 0000 has ended"), "{err}");

    home.sim(&[(true, false)]);
    home.logs("sims/bbh/output-0000/bbh", "restart0");
    home.write("queue", "70 PD\n");
    home.follows("sim log bbh -o", "sims/bbh/output-0000/bbh.out");
    fs::remove_file(home.path("sims/bbh/output-0000/.cactup/restart.toml")).unwrap();
    let err = home.follows("sim log bbh -o", "sims/bbh/output-0000/bbh.out");
    assert!(err.contains("cannot tell whether bbh output-0000 has ended"), "{err}");
}

/// A finished run whose log is gone is an error that names the files.
#[test]
fn a_finished_run_without_a_log_is_an_error() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.sim(&[(true, false)]);
    for command in ["build log", "build log -o", "build log -f"] {
        let err = home.cactup(command).refused();
        assert!(err.contains("sim attempt 0000 has no readable log\nLooked for '"), "{command}: {err}");
        assert!(err.contains(&format!("{dir}/build.out'")), "{command}: {err}");
    }
    let err = home.cactup("sim log bbh").refused();
    assert!(err.contains("bbh output-0000 has no readable log"), "{err}");
}

/// `test log` follows by the same rule.
#[test]
fn a_finished_test_run_is_not_waited_on() {
    let home = Home::new();
    let dir = home.path("tests/sim").display().to_string();
    home.write(
        "et/.cactup/tests.toml",
        &format!("schema = 1\n[tests.sim]\ndir = \"{dir}\"\nconfig = \"sim\"\ncreated = \"2026-05-01T12:00:00Z\"\n"),
    );
    let record = |finished: &str| {
        let text = format!(
            "schema = 1\nname = \"sim\"\nconfig = \"sim\"\nconfig-id = \"c\"\nbuild-id = \"b\"\nmachine = \"fake\"\n\
             alias = \"et\"\ntest-run-id = \"t\"\nselect = \"all\"\nqueue = \"workq\"\nnodes = 1\ntasks = 1\ntpn = 1\n\
             cpus = 1\nwalltime = \"1:00:00\"\njob-id = \"90\"\n[timestamps]\nsubmitted = \"2026-05-01T12:00:00Z\"\n{finished}"
        );
        home.write("tests/sim/.cactup/test.toml", &text);
    };
    home.logs("tests/sim/test", "tests");
    record(&format!("finished = \"{}\"\n", chrono::Utc::now().to_rfc3339()));
    assert_eq!(home.cactup("test log sim -o").success().out, text(&home.path("tests/sim/test.out")));
    record("");
    home.write("queue", "90 R\n");
    home.follows("test log sim -o", "tests/sim/test.out");
}
