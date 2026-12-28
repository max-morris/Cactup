//! What the help says beyond the clap definitions (spec §3, "Help"): which
//! commands lead a list, the usage lines, and the examples.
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
/// `cactup … <verb> [arguments] [options]`. A command that also works without
/// a verb needs one.
pub const USAGE: &[(&[&str], &[&str])] = &[
    (&[], &["cactup <subject> <verb> [name] [options]", "cactup <command> [arguments] [options]"]),
    (&["build"], &["cactup build [config] [options]", "cactup build <verb> [config] [options]"]),
    (
        &["claims", "override"],
        &["cactup claims override <verb> [arguments] [options]", "cactup claims override --remove <key>"],
    ),
    (&["config"], &["cactup config <verb> [config] [options]"]),
    (&["inst"], &["cactup inst <verb> [name] [options]"]),
    (&["knob"], &["cactup knob [name] [value] [options]", "cactup knob <verb> <name>"]),
    (&["machine"], &["cactup machine <verb> [machine] [options]"]),
    (&["sim"], &["cactup sim <verb> [simulation] [options]"]),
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
        None => vec![format!("cactup {} <verb> [arguments] [options]", path.join(" "))],
    }
}
