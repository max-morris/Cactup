//! `build log`, `sim log`, `test log`, and the `show` commands on earlier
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
                get-status = "echo >> {}; cat {}"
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
                at("asked"),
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

    /// Simulation `bbh` with restarts of which each `(ended, chained)`, a
    /// chained one not having started; the first not ended is active.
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
                "schema = 1\ncreated = \"2026-05-01T12:00:00Z\"\nnodes = 2\n\
                 tasks = 8\ntpn = 4\ncpus = 3\nqueue = \"workq\"\nwalltime = \"24:00:00\"\n\
                 checkpt-buffer = \"00:30:00\"\njob-id = \"{}\"\nterminated = {ended}\n",
                70 + id
            );
            if *ended {
                record.push_str(&format!("finished = \"{}\"\n", chrono::Utc::now().to_rfc3339()));
            } else if active.is_none() {
                active = Some(id);
            }
            record.push_str(match chained {
                true => "chained-job-id = \"1\"\n",
                false => "started = \"2026-05-01T12:00:00Z\"\n",
            });
            self.write(&format!("sims/bbh/output-{id:04}/.cactup/restart.toml"), &record);
        }
        if let Some(id) = active {
            let link = self.path(&format!("sims/bbh/output-{id:04}-active"));
            std::os::unix::fs::symlink(format!("output-{id:04}"), link).unwrap();
        }
    }

    /// Let the run of this record have ended before any requeue window.
    fn long_ago(&self, record: &str) {
        let old = text(&self.path(record));
        let lines = old.lines().map(|line| match line.starts_with("finished = ") {
            true => "finished = \"2026-05-01T13:00:00Z\"",
            false => line,
        });
        self.write(record, &lines.collect::<Vec<_>>().join("\n"));
    }

    /// A lock and a heartbeat in `dir`, last written `age` seconds ago by a
    /// run on another host.
    fn beat(&self, dir: &str, age: u64) {
        for (name, content) in [("running.lock", "another-host\n12\n34\n"), ("heartbeat", "")] {
            self.write(&format!("{dir}/{name}"), content);
            let file = fs::File::options().write(true).open(self.path(&format!("{dir}/{name}"))).unwrap();
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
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

    // A newer cactup's record: said, with the log of that attempt where it is
    // by default, never an older attempt's.
    let newest = home.path("et/Cactus/configs/sim/.cactup-builds/0003/build.toml");
    fs::write(&newest, text(&newest).replacen("schema = 1", "schema = 99", 1)).unwrap();
    let err = home.cactup("build show --attempt 3").refused();
    assert!(err.contains("newer cactup"), "{err}");
    for command in ["build log", "build log --attempt 3"] {
        let ran = home.cactup(command).success();
        assert!(ran.out.contains("attempt3 out 299\n") && !ran.out.contains("attempt1"), "{command}: {}", ran.out);
        assert!(ran.err.contains("cannot read the record of sim attempt 0003: "), "{command}: {}", ran.err);
        assert!(ran.err.contains("newer cactup") && ran.err.contains("0003/build.out' and '"), "{command}: {}", ran.err);
    }
    let shown = home.cactup("build show").success().out;
    assert!(shown.contains("BROKEN") && shown.contains("newer cactup"), "{shown}");
}

#[test]
fn an_earlier_restart_is_logged_and_shown() {
    let home = Home::new();
    // 0 has ended, 1 is active, 2 waits chained behind it.
    home.sim(&[(true, false), (false, false), (false, true)]);
    home.write("queue", "71 R\n72 PD\n");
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

    // A record of a newer cactup, a damaged one, none at all: `sim log` says
    // so, and shows that restart's log where it is by default.
    let record = home.path("sims/bbh/output-0000/.cactup/restart.toml");
    let newer = text(&record).replacen("schema = 1", "schema = 99", 1);
    for (broken, said) in [(Some(newer.as_str()), "newer cactup"), (Some("nodes = \n"), "restart.toml"), (None, "no metadata")] {
        match broken {
            Some(broken) => fs::write(&record, broken).unwrap(),
            None => fs::remove_file(&record).unwrap(),
        }
        let err = home.cactup("sim show bbh --restart 0").refused();
        assert!(err.contains(said), "{err}");
        let ran = home.cactup("sim log bbh --restart 0").success();
        assert!(ran.out.contains("restart0 out 299\n") && !ran.out.contains("restart1"), "{}", ran.out);
        assert!(ran.err.contains("cannot read the record of bbh output-0000: "), "{}", ran.err);
        assert!(ran.err.contains(said) && ran.err.contains("output-0000/bbh.out' and '"), "{}", ran.err);
    }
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
    home.long_ago(&format!("{dir}/build.toml"));
    home.long_ago("sims/bbh/output-0000/.cactup/restart.toml");
    home.write("queue", "40 R\n70 R\n");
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
/// Ctrl-C: one whose job is queued or runs, or could not be asked about, and
/// one whose job the scheduler lists as queued again after its end.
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
    let unknown = "cannot tell whether sim attempt 0000 has ended";
    home.write("queue", "timed out\n");
    let err = home.follows("build log -o", &log);
    assert_eq!(err.matches(unknown).count(), 1, "{err}");
    let err = home.follows("--machine no-such-machine build log -o", &log);
    assert!(err.contains(unknown), "{err}");

    home.attempt(0, true);
    home.write("queue", "40 PD\n");
    home.follows("build log -o", &log);
    home.sim(&[(true, false)]);
    home.logs("sims/bbh/output-0000/bbh", "restart0");
    home.write("queue", "70 PD\n");
    home.follows("sim log bbh -o", "sims/bbh/output-0000/bbh.out");
    fs::remove_file(home.path("sims/bbh/output-0000/.cactup/restart.toml")).unwrap();
    let err = home.follows("sim log bbh -o", "sims/bbh/output-0000/bbh.out");
    assert!(err.contains("cannot tell whether bbh output-0000 has ended: its record cannot be read"), "{err}");
}

/// After the recorded end only a job that the scheduler lists is waited for:
/// not a scheduler that does not answer, nor a host that is not recognized.
#[test]
fn an_unanswered_question_does_not_hold_up_a_recorded_end() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.logs(&format!("{dir}/build"), "attempt0");
    home.write("queue", "timed out\n");
    let whole = text(&home.path(&format!("{dir}/build.out")));
    for command in ["build log -o", "--machine no-such-machine build log -o"] {
        let ran = home.cactup(command).success();
        assert_eq!(ran.out, whole, "{command}");
        assert!(ran.err.contains("note: ") && ran.err.contains("sim attempt 0000 has ended"), "{}", ran.err);
    }
}

/// Runs that ended without recording it: a job gone before it started, and an
/// interrupted foreground build, whose heartbeat is still fresh.
#[test]
fn a_run_that_ended_without_saying_so_is_not_waited_on() {
    let home = Home::new();
    let dir = home.attempt(0, false);
    home.logs(&format!("{dir}/build"), "attempt0");
    let whole = text(&home.path(&format!("{dir}/build.out")));
    assert_eq!(home.cactup("build log -o").success().out, whole, "never started");

    let record = home.path(&format!("{dir}/build.toml"));
    let foreground = text(&record)
        .replace("submitted = true\n", "submitted = false\n")
        .replace("submitted = \"", "started = \"");
    fs::write(&record, foreground).unwrap();
    home.write(&format!("{dir}/heartbeat"), "");
    // The scheduler has no say: job 40 is another one there.
    home.write("queue", "40 R\n");
    assert_eq!(home.cactup("build log -o").success().out, whole, "interrupted in the foreground");
}

/// A batch run that recorded its end is asked about once.
#[test]
fn a_finished_batch_run_is_asked_about_once() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.logs(&format!("{dir}/build"), "attempt0");
    assert_eq!(home.cactup("build log -o").success().out, text(&home.path(&format!("{dir}/build.out"))));
    assert_eq!(text(&home.path("asked")).lines().count(), 1);
}

/// A killed job leaves its lock, which counts as held from another host for
/// 15 minutes. That holds nothing up, nor cuts the log short.
#[test]
fn the_lock_of_a_killed_job_does_not_count() {
    let home = Home::new();
    let (stopped, killed) = (home.attempt(0, true), home.attempt(1, false));
    for (id, dir, ages) in [(0, stopped, [10, 1000]), (1, killed, [400, 1000])] {
        home.logs(&format!("{dir}/build"), "killed");
        for age in ages {
            home.beat(&dir, age);
            let out = home.cactup(&format!("build log --attempt {id} -o")).success().out;
            assert_eq!(out, text(&home.path(&format!("{dir}/build.out"))), "{id}, {age} s");
        }
    }
    // Without a recorded end and with a fresh heartbeat, it may be alive.
    let dir = "et/Cactus/configs/sim/.cactup-builds/0001";
    home.beat(dir, 10);
    home.follows("build log --attempt 1 -o", &format!("{dir}/build.out"));
}

/// A follow of a live run starts at its last lines and returns when the run
/// ends, with its last ones.
#[test]
fn a_follow_returns_when_the_run_ends() {
    let home = Home::new();
    let dir = home.attempt(0, false);
    home.logs(&format!("{dir}/build"), "attempt0");
    home.beat(&dir, 0);
    let seen = home.path("seen");
    let child = home.command("build log -o").stdout(fs::File::create(&seen).unwrap()).spawn().unwrap();
    let started = Instant::now();
    while !text(&seen).contains("attempt0 out 299\n") {
        assert!(started.elapsed() < Duration::from_secs(60), "nothing printed");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut log = fs::File::options().append(true).open(home.path(&format!("{dir}/build.out"))).unwrap();
    log.write_all(b"the last line\n").unwrap();
    home.attempt(0, true);
    assert!(finish(child, "build log -o").status.success());
    let out = text(&seen);
    assert!(out.starts_with("attempt0 out 200\n") && out.ends_with("299\nthe last line\n"), "{out}");
}

/// Torque copies the output back after the run has recorded its end, while it
/// lists the job as exiting, a state that no pattern reads.
#[test]
fn a_follow_waits_for_a_log_that_is_copied_back() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.write("queue", "40 R\n");
    let mut child = home.command("build log -o").spawn().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    home.write("queue", "40 E\n");
    std::thread::sleep(Duration::from_secs(11));
    assert!(child.try_wait().unwrap().is_none(), "its job is still listed");
    home.logs(&format!("{dir}/build"), "attempt0");
    home.write("queue", "no such job\n");
    let output = finish(child, "build log -o");
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), text(&home.path(&format!("{dir}/build.out"))));
}

/// Without --machine: the detected machine is asked, silently. A host that
/// the cached machine does not claim, or that several do, is never prompted
/// about, and the cache is left as it was.
#[test]
fn the_log_commands_never_prompt_and_print_only_the_log() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.logs(&format!("{dir}/build"), "attempt0");
    let whole = text(&home.path(&format!("{dir}/build.out")));
    let database = home.path("home/database.json");
    let plain = text(&database);
    let cached = plain.replacen(
        "\"schema\": 1,",
        "\"schema\": 1, \"detected\": {\"name\": \"fake\", \"hostname\": \"elsewhere\", \"session\": \"1:1\"},",
        1,
    );
    let run = |what: &str| {
        let before = text(&database);
        let mut command = Command::new(CACTUP);
        command.arg("--mdb-path").arg(home.path("mdb")).args(["--hostname", "node1", "build", "log", "-o"]);
        command.env("CACTUP_HOME", home.path("home")).env("NO_COLOR", "1");
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = finish(command.spawn().unwrap(), what);
        assert!(output.status.success(), "{what}");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), whole, "{what}");
        assert_eq!(text(&database), before, "{what}: the cache was written");
        String::from_utf8(output.stderr).unwrap()
    };
    fs::write(&database, &cached).unwrap();
    let err = run("no machine claims the host: the cached one stands");
    assert!(!err.contains("note:"), "{err}");
    fs::write(&database, &plain).unwrap();
    home.write("mdb/fake/hostname.regexp", "^node1$\n");
    let err = run("one machine claims the host");
    assert!(!err.contains("note:"), "{err}");
    for part in ["meta.toml", "hostname.regexp"] {
        home.write(&format!("mdb/fake2/{part}"), &text(&home.path(&format!("mdb/fake/{part}"))));
    }
    let err = run("two machines claim the host");
    assert!(err.contains("claimed by several machines (fake, fake2)"), "{err}");
}

/// Following a finished run whose log is gone is an error that names the
/// files; without a flag there is just no output.
#[test]
fn a_finished_run_without_a_log_is_an_error() {
    let home = Home::new();
    let dir = home.attempt(0, true);
    home.long_ago(&format!("{dir}/build.toml"));
    assert!(home.cactup("build log").success().out.contains("No output yet for sim attempt 0000"));
    for command in ["build log -o", "build log -f"] {
        let err = home.cactup(command).refused();
        assert!(err.contains("sim attempt 0000 has no readable log\nLooked for '"), "{command}: {err}");
        assert!(err.contains(&format!("{dir}/build.out'")), "{command}: {err}");
    }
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
