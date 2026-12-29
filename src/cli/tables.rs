//! What the help says beyond the clap definitions (spec §3, "Help"): which
//! commands lead a list, the usage lines, the examples, and which options a
//! command does not show.
//!
//! The documentation generator includes this file too
//! (`cactupdocs/src/introspect/cli.rs`), so it uses nothing of the crate. A
//! path names a command from the root, without `cactup`; the root's own path is
//! empty. The tests of this module check every name and example here against
//! the command tree.
//!
//! The command lists do not show a `visible_alias`, and the documentation
//! generator reads one only as `visible_alias = "x"`.

/// The commands under "Common commands". What is not named here is listed under
/// "Other commands" by itself. A command without an entry gets a single list.
pub const COMMON: &[(&[&str], &[&str])] = &[
    (&[], &["build", "config", "inst", "install", "show", "sim", "test"]),
    (&["build"], &["list", "log", "run", "show", "stop", "submit"]),
    (&["config"], &["list", "show", "use"]),
    (&["inst"], &["list", "refetch", "show", "use"]),
    (&["sim"], &["list", "log", "run", "show", "stop", "submit"]),
    (&["test"], &["list", "log", "run", "show", "stop", "submit"]),
];

/// The usage lines of a command with subcommands. Without an entry:
/// `cactup … <VERB> [ARGUMENTS] [OPTIONS]`. A command that also works without
/// a verb needs one.
pub const USAGE: &[(&[&str], &[&str])] = &[
    (&[], &["cactup <SUBJECT> <VERB> [NAME] [OPTIONS]", "cactup <COMMAND> [ARGUMENTS] [OPTIONS]"]),
    (&["build"], &["cactup build [CONFIG] [OPTIONS]", "cactup build <VERB> [CONFIG] [OPTIONS]"]),
    (
        &["claims", "override"],
        &["cactup claims override <VERB> [ARGUMENTS] [OPTIONS]", "cactup claims override --remove <KEY>"],
    ),
    (&["config"], &["cactup config <VERB> [CONFIG] [OPTIONS]"]),
    (&["inst"], &["cactup inst <VERB> [NAME] [OPTIONS]"]),
    (&["knob"], &["cactup knob [NAME] [VALUE] [OPTIONS]", "cactup knob <VERB> <NAME>"]),
    (&["machine"], &["cactup machine <VERB> [MACHINE] [OPTIONS]"]),
    (&["sim"], &["cactup sim <VERB> [SIM] [OPTIONS]"]),
];

/// Examples as (command line, what it does).
pub const EXAMPLES: &[(&[&str], &[(&str, &str)])] = &[
    (
        &[],
        &[
            ("cactup install", "Install the newest release"),
            ("cactup build myconfig", "Create and build the config \"myconfig\""),
            ("cactup sim submit bbh bbh.par", "Create the simulation \"bbh\" and submit it"),
            ("cactup sim log bbh -f", "Follow its output"),
        ],
    ),
    (
        &["build"],
        &[
            ("cactup build myconfig --debug", "Build \"myconfig\" with debugging"),
            ("cactup build log myconfig -f", "Follow its newest build"),
        ],
    ),
    (
        &["config"],
        &[
            ("cactup build myconfig", "Create the config \"myconfig\" and build it"),
            ("cactup config use myconfig", "Make \"myconfig\" the active config"),
        ],
    ),
    (
        &["inst"],
        &[
            ("cactup inst use ET_2026_05_v0", "Make \"ET_2026_05_v0\" the active installation"),
            ("cactup inst refetch", "Update the sources of the active installation"),
        ],
    ),
    (
        &["sim"],
        &[
            ("cactup sim submit bbh bbh.par", "Create the simulation \"bbh\" and submit it"),
            ("cactup sim run bbh", "Run an existing simulation here"),
        ],
    ),
    (
        &["test"],
        &[
            ("cactup test run", "Run every test of the active config"),
            ("cactup test submit McLachlan/ML_BSSN_Test", "Submit the tests of one thorn"),
        ],
    ),
];

/// Options left out of the help of one command, though it takes them: they do
/// nothing there, or only set a knob or a variable that is about a queued job
/// (the run scripts of two machines read `allocation` all the same, a parfile
/// may read `@JOB_NAME@`, and a run script `@WALLTIME@`). By argument id.
pub const HIDDEN: &[(&[&str], &[&str])] = &[
    // A build writes the files of its attempt, whoever runs it.
    (&["build"], &["out", "err"]),
    (
        &["build", "run"],
        &[
            "allocation",
            "queue",
            "mail",
            "mail_type",
            "nodes",
            "tasks",
            "tpn",
            "cpus",
            "gpu",
            "gpus_per_task",
            "job_name",
            "wall_time",
            "out",
            "err",
            // Refused, not ignored.
            "block",
        ],
    ),
    // The first is refused there, too.
    (&["build", "submit"], &["virtual_executable", "out", "err"]),
    (&["sim", "run"], &["allocation", "mail", "mail_type", "job_name", "out", "err"]),
    // Nothing ends a test suite at its walltime but the scheduler.
    (&["test", "run"], &["allocation", "mail", "mail_type", "job_name", "wall_time", "out", "err"]),
    // It cancels the job either way.
    (&["test", "stop"], &["force"]),
];

/// The global options in the help of every command: each one reads knobs.
pub const EVERYWHERE: &[&str] = &["knob"];

const RISKY: &str = "risky_allow_untrusted_artifacts";
const CERTS: &str = "no_validate_certs";
/// Finding out which machine this is, which may run a machine's `discover.py`.
const HOST: &[&str] = &["verbose", "machine", "hostname", "mdb_path", "trace"];
/// The machine and the installation.
const HERE: &[&str] = &["verbose", "installation", "machine", "hostname", "mdb_path", "trace"];
/// The same, and what a `.sim` file names on Cactarium.
const START: &[&str] = &["verbose", "installation", "machine", "hostname", "mdb_path", "trace", RISKY, CERTS];

/// The global options read by each command that does something, by argument
/// id, beside [`EVERYWHERE`]. Its help shows these; the others are accepted
/// and do nothing. A command with subcommands shows what any of them shows.
/// Left out as too rare to show: what only an installation without homes
/// (`use`), `--input-url` (`sim export`, `sim pack`), or an update before the
/// command reads (`--no-validate-certs` holds for every connection), and
/// `update --mdb-path`, which leaves the machine database alone.
pub const GLOBALS: &[(&[&str], &[&str])] = &[
    (&["add"], &["installation", RISKY, CERTS]),
    (&["build"], HERE),
    (&["build", "list"], HERE),
    (&["build", "log"], &["installation"]),
    (&["build", "prune"], HERE),
    (&["build", "run"], HERE),
    (&["build", "show"], HERE),
    (&["build", "stop"], HERE),
    (&["build", "submit"], HERE),
    (&["bundle", "import"], &[RISKY, CERTS]),
    (&["bundle", "install"], &["manifest_url", RISKY, CERTS]),
    (&["cache", "doctor"], HERE),
    (&["cache", "gc"], HOST),
    (&["cache", "inputs"], HOST),
    (&["cache", "report"], &["installation"]),
    (&["cache", "stats"], HOST),
    (&["cache", "verify"], HOST),
    (&["claims", "check"], &["installation", RISKY, CERTS]),
    (&["claims", "list"], &["installation"]),
    (&["claims", "override"], &["installation", RISKY, CERTS]),
    (&["claims", "override", "add"], &["installation", RISKY, CERTS]),
    (&["claims", "override", "drop"], &["installation", RISKY, CERTS]),
    (&["claims", "override", "needs"], &["installation", RISKY, CERTS]),
    (&["claims", "override", "satisfies"], &["installation", RISKY, CERTS]),
    (&["config", "delete"], &["installation"]),
    (&["config", "delta"], &["verbose", "installation"]),
    (&["config", "list"], &["installation"]),
    (&["config", "show"], &["installation"]),
    (&["config", "use"], &["installation"]),
    (&["download", "submit"], &[CERTS]),
    (&["import"], START),
    (&["inst", "cp"], HOST),
    (&["inst", "delete"], &[]),
    (&["inst", "delta"], &["verbose", "installation"]),
    (&["inst", "list"], &["verbose"]),
    (&["inst", "refetch"], &["verbose", "installation", "manifest_url", "trace", RISKY, CERTS]),
    (&["inst", "reify"], &[]),
    (&["inst", "show"], &["installation", CERTS]),
    (&["inst", "use"], &[]),
    (&["install"], &["verbose", "machine", "hostname", "mdb_path", "manifest_url", "trace", RISKY, CERTS]),
    // Without a `mail` knob, the address is asked of git.
    (&["knob"], &["trace"]),
    (&["knob", "delete"], &[]),
    (&["list"], &["verbose"]),
    (&["login"], &[]),
    (&["machine", "create"], &["hostname", "mdb_path", "trace"]),
    (&["machine", "delete"], &["mdb_path"]),
    (&["machine", "forget"], &[]),
    (&["machine", "list"], &["mdb_path"]),
    (&["machine", "show"], HOST),
    (&["package", "init"], &["installation", CERTS]),
    (&["refresh"], &[CERTS]),
    (&["releases"], &["manifest_url", CERTS]),
    (&["remove"], &["installation", RISKY, CERTS]),
    (&["show"], &["installation", "machine", "mdb_path", CERTS]),
    (&["sim", "clean"], HERE),
    (&["sim", "create"], START),
    (&["sim", "delete"], HERE),
    (&["sim", "export"], &["installation", CERTS]),
    (&["sim", "list"], HERE),
    (&["sim", "log"], &["installation"]),
    (&["sim", "pack"], &["installation", CERTS]),
    (&["sim", "publish"], &[CERTS]),
    (&["sim", "run"], START),
    (&["sim", "show"], HERE),
    (&["sim", "stop"], HERE),
    (&["sim", "submit"], START),
    (&["sim", "unpack"], &[]),
    (&["stack", "init"], &["installation", CERTS]),
    (&["stack", "publish"], &[CERTS]),
    (&["test", "clean"], &["installation"]),
    (&["test", "delete"], HERE),
    (&["test", "list"], HERE),
    (&["test", "log"], &["installation"]),
    (&["test", "run"], HERE),
    (&["test", "show"], HERE),
    (&["test", "stop"], HERE),
    (&["test", "submit"], HERE),
    (&["update"], &[CERTS]),
    (&["use"], &[]),
    (&["wisdom"], &[]),
];

/// The entry of the command at `path` in one of the tables.
pub fn entry<T: ?Sized>(
    table: &'static [(&'static [&'static str], &'static T)],
    path: &[String],
) -> Option<&'static T> {
    table.iter().find(|(at, _)| at.iter().eq(path.iter())).map(|(_, entry)| *entry)
}

/// The usage lines of a command with subcommands.
pub fn usage(path: &[String]) -> Vec<String> {
    match entry(USAGE, path) {
        Some(lines) => lines.iter().map(|line| (*line).to_owned()).collect(),
        None => vec![format!("cactup {} <VERB> [ARGUMENTS] [OPTIONS]", path.join(" "))],
    }
}
