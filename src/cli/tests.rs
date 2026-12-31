use super::*;
use crate::args::Commands;
use std::path::Path;

/// The error clap ends `line` with, laid out for `width` columns: help is one.
fn outcome_at(width: usize, line: &str) -> clap::Error {
    let words = std::iter::once("cactup").chain(line.split_whitespace());
    decorated(tree(), width).try_get_matches_from(words).expect_err(line)
}

fn output(line: &str) -> String {
    outcome_at(100, line).to_string()
}

/// Every command that has subcommands, by path, with those it lists.
fn parents() -> Vec<(Vec<String>, Vec<String>)> {
    fn walk(command: &Command, path: &mut Vec<String>, out: &mut Vec<(Vec<String>, Vec<String>)>) {
        if command.has_subcommands() {
            let listed = command.get_subcommands().filter(|s| !s.is_hide_set());
            out.push((path.clone(), listed.map(|s| s.get_name().to_owned()).collect()));
        }
        for sub in command.get_subcommands() {
            path.push(sub.get_name().to_owned());
            walk(sub, path, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    walk(&Args::command(), &mut Vec::new(), &mut out);
    out
}

/// Every command, by path.
fn commands() -> Vec<String> {
    let mut out = vec![String::new()];
    for (path, subs) in parents() {
        out.extend(subs.into_iter().map(|s| [path.as_slice(), &[s]].concat().join(" ")));
    }
    out
}

/// The names in the sections of `help` under one of `headings`, in order.
fn listed(help: &str, headings: &[&str]) -> Vec<String> {
    let mut on = false;
    let mut names = Vec::new();
    for line in help.lines() {
        if !line.starts_with(' ') {
            on = headings.contains(&line);
        } else if on && line.starts_with("  ") && !line.starts_with("   ") {
            names.push(line.split_whitespace().next().unwrap().to_owned());
        }
    }
    names
}

const GROUPS: [&str; 3] = ["Commands:", "Common commands:", "Other commands:"];

/// Each command appears exactly once in the help of its parent, in the order
/// of the alphabet within its group, however the help is asked for.
#[test]
fn every_command_is_listed_once() {
    for (path, mut subs) in parents() {
        let path = path.join(" ");
        subs.sort();
        for flag in ["-h", "--help"] {
            let help = output(&format!("{path} {flag}"));
            for group in GROUPS {
                let names = listed(&help, &[group]);
                assert!(names.is_sorted(), "`{path} {flag}`, {group} {names:?}");
            }
            let mut names = listed(&help, &GROUPS);
            names.sort();
            assert_eq!(names, subs, "`{path} {flag}`:\n{help}");
        }
    }
}

/// A command added to the clap definitions needs no entry in the tables.
#[test]
fn a_new_command_lists_itself() {
    let new = || Command::new("brand-new").about("Do something new");
    let args = Args::command().subcommand(new()).mut_subcommand("sim", |sim| sim.subcommand(new()));
    let help = |path: &[&str]| {
        let words = std::iter::once(&"cactup").chain(path);
        let root = decorated(without_idle_options(args.clone()), 100);
        root.clone().try_get_matches_from(words).unwrap_err().to_string()
    };
    for path in [&["-h"][..], &["sim", "-h"]] {
        let help = help(path);
        assert!(listed(&help, &["Other commands:"]).contains(&"brand-new".to_owned()), "{help}");
        assert!(help.contains("Do something new"), "{help}");
    }
    // Nor does it show a global option that it may not read.
    for path in [&["brand-new", "-h"][..], &["sim", "brand-new", "-h"]] {
        let help = help(path);
        assert_eq!(options(&help).1, ["--knob"], "{help}");
    }
}

#[test]
fn tables_name_real_commands() {
    let parents = parents();
    let subs = |path: &[&str]| -> &Vec<String> {
        let found = parents.iter().find(|(p, _)| p.iter().eq(path.iter()));
        &found.unwrap_or_else(|| panic!("no command with subcommands at {path:?}")).1
    };
    for (path, names) in tables::COMMON {
        assert!(names.is_sorted(), "{path:?}: {names:?}");
        for name in *names {
            assert!(subs(path).iter().any(|s| s == name), "{path:?} has no `{name}`");
        }
    }
    let starts = |path: &[&str], line: &str| line.starts_with(&["cactup"].iter().chain(path).copied().collect::<Vec<_>>().join(" "));
    for (path, lines) in tables::USAGE {
        subs(path);
        assert!(lines.iter().all(|line| starts(path, line)), "{lines:?}");
    }
    for (path, _) in tables::EXAMPLES {
        subs(path);
    }
}

/// The usage made up for a command without an entry has a verb in it, which
/// is wrong where the verb is optional.
#[test]
fn optional_verbs_have_usage_lines() {
    for (path, _) in parents() {
        let mut command = Args::command();
        for name in &path {
            command = command.find_subcommand(name).unwrap().clone();
        }
        assert!(
            command.is_subcommand_required_set() || entry(tables::USAGE, &path).is_some(),
            "{path:?} needs its usage lines in tables::USAGE"
        );
    }
}

#[test]
fn examples_parse() {
    for (_, examples) in tables::EXAMPLES {
        for (line, _) in *examples {
            if let Err(e) = try_parse_from(line.split(' ').map(OsString::from)) {
                panic!("`{line}`: {e}");
            }
        }
    }
}

/// What a command list says about a command: short, one sentence without its
/// period, and nothing that clap would take for a tag of the template.
#[test]
fn command_lines_are_short() {
    for path in commands() {
        let mut command = Args::command();
        for name in path.split_whitespace() {
            command = command.find_subcommand(name).unwrap().clone();
        }
        let about = command.get_about().unwrap_or_else(|| panic!("`{path}` has no help")).to_string();
        assert!(about.len() <= 72, "`{path}`: {about}");
        assert!(!about.contains(['{', '}', '§', '\n']) && !about.ends_with('.'), "`{path}`: {about}");
    }
}

/// No line of any help is wider than asked for. In a narrow terminal, only
/// what cannot be broken is: a flag with its value, a line to type.
#[test]
fn help_fits_the_terminal() {
    for path in commands() {
        for flag in ["-h", "--help"] {
            for width in [100, 80] {
                let help = outcome_at(width, &format!("{path} {flag}")).to_string();
                for line in help.lines() {
                    assert!(line.chars().count() <= width, "`{path} {flag}` at {width}: {line}");
                }
            }
        }
    }
    let help = outcome_at(40, "-h").to_string();
    let line = help.lines().position(|l| l == "  inst <VERB>").unwrap_or_else(|| panic!("{help}"));
    assert_eq!(help.lines().nth(line + 1), Some("          Manage installations"), "{help}");
    let line = help.lines().position(|l| l == "  -v, --verbose").unwrap_or_else(|| panic!("{help}"));
    assert_eq!(help.lines().nth(line + 1), Some("          Show more detail"), "{help}");
    // Nothing panics where there is no room at all.
    for width in [1, 5, 12] {
        outcome_at(width, "-h");
        outcome_at(width, "sim --help");
    }
}

#[test]
fn text_wraps_at_spaces_with_its_indent() {
    assert_eq!(wrap("one two three", 7, 4), "one two\n    three");
    assert_eq!(wrap("one two three", 13, 4), "one two three");
    assert_eq!(wrap("unbreakable a", 3, 2), "unbreakable\n  a");
    assert_eq!(wrap("", 3, 2), "");
}

/// The commands with subcommands that do something by themselves.
const RUNS_BY_ITSELF: [&str; 2] = ["build", "knob"];

/// `-h`, `--help`, `help X`, and a bare parent command show the same page.
#[test]
fn every_way_to_help_shows_the_page() {
    for (path, _) in parents() {
        let path = path.join(" ");
        let long = output(&format!("{path} --help"));
        if !path.is_empty() {
            assert_eq!(output(&format!("help {path}")), long, "help {path}");
        }
        if !RUNS_BY_ITSELF.contains(&path.as_str()) {
            let words = std::iter::once("cactup").chain(path.split_whitespace());
            let bare = decorated(tree(), 100).try_get_matches_from(words).err();
            let bare = bare.unwrap_or_else(|| panic!("`cactup {path}` runs by itself; add it to RUNS_BY_ITSELF"));
            assert_eq!(bare.exit_code(), 2, "{path}");
            assert_eq!(bare.to_string(), output(&format!("{path} -h")), "{path}");
        }
    }
    assert_eq!(output("help"), output("--help"));
    assert_eq!(output("installation -h"), output("inst -h"));
}

/// A usage error names the usage of the command it is about, and still finds
/// the command that was meant, though the parser holds them all as hidden.
#[test]
fn usage_errors_name_the_right_usage() {
    let error = output("sim submti");
    assert!(error.contains("'submit'"), "{error}");
    assert!(error.contains("Usage: cactup sim <VERB> [SIM] [OPTIONS]\n"), "{error}");
    let error = output("instal");
    assert!(error.contains("'install'"), "{error}");
    let usage = "Usage: cactup <SUBJECT> <VERB> [NAME] [OPTIONS]\n       cactup <COMMAND> [ARGUMENTS] [OPTIONS]\n";
    assert!(error.contains(usage), "{error}");
    let error = output("cache --bogus");
    assert!(error.contains("Usage: cactup cache <VERB> [ARGUMENTS] [OPTIONS]\n"), "{error}");
    let error = output("sim submit --bogus");
    assert!(error.contains("Usage: cactup sim submit [SIM] [PARFILE] [OPTIONS]\n"), "{error}");
}

/// The page of a verb puts its names before the options, as the page above
/// it does, and what it requires beside them.
#[test]
fn verb_usage_puts_names_first() {
    let usage = |line: &str| {
        let help = output(line);
        // A long one goes on below, up to the empty line.
        let usage = help.lines().skip_while(|l| !l.starts_with("Usage: ")).take_while(|l| !l.is_empty());
        usage.map(|l| l.trim_start_matches("Usage: ").trim()).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(usage("sim create -h"), "cactup sim create <SIM> <PARFILE> [OPTIONS]");
    assert_eq!(usage("add -h"), "cactup add <PACKAGE>... [OPTIONS]");
    assert_eq!(usage("sim list -h"), "cactup sim list [OPTIONS]");
    assert_eq!(usage("stack publish -h"), "cactup stack publish <FILE> <OWNER/NAME> --version <VERSION> [OPTIONS]");
    for path in commands().iter().filter(|p| !defined(p).has_subcommands()) {
        let usage = usage(&format!("{path} -h"));
        assert!(usage.starts_with(&format!("cactup {path} ")), "{usage}");
        assert_eq!(usage.matches("[OPTIONS]").count(), 1, "{usage}");
        assert!(usage.ends_with(" [OPTIONS]"), "{usage}");
    }
    let narrow = outcome_at(50, "stack publish -h").to_string();
    assert!(narrow.contains("Usage: cactup stack publish <FILE> <OWNER/NAME>\n       --version <VERSION> [OPTIONS]\n"), "{narrow}");
}

/// The rules for help texts (spec §3, "Help"): an option says what it does in
/// one line of a page 100 columns wide, and what follows from it is in the
/// documentation. So `--help` has nothing to add to `-h`.
#[test]
fn help_is_terse() {
    let mut wrong = Vec::new();
    for path in commands() {
        let mut command = defined(&path);
        command.build();
        if let Some(about) = command.get_long_about().map(ToString::to_string) {
            let lines = about.lines().skip(2).count();
            if lines > 8 || about.contains(['{', '}', '§']) {
                wrong.push(format!("`{path}`: {lines} lines: {about}"));
            }
        }
        if command.get_about().is_some_and(|a| a.to_string().contains("Einstein Toolkit")) && path != "releases" {
            wrong.push(format!("`{path}` names the Einstein Toolkit"));
        }
        let help = output(&format!("{path} -h"));
        if help != output(&format!("{path} --help")) {
            wrong.push(format!("`{path}`: --help is not the page of -h"));
        }
        let at: Vec<String> = path.split_whitespace().map(str::to_owned).collect();
        let hidden = entry(tables::HIDDEN, &at).unwrap_or_default();
        let own = |a: &&Arg| !hidden.contains(&a.get_id().as_str()) && !["help", "version"].contains(&a.get_id().as_str());
        // The room for the texts beside the widest option of its section, as
        // clap counts it, and how many of them are too long for it: one of them
        // spreads the whole section over two lines each.
        let width = |arg: &Arg| arg.get_help().map_or(0, |h| h.to_string().chars().count());
        let room = |arg: &Arg| {
            let shown = command.get_arguments().filter(|a| !a.is_hide_set() && !hidden.contains(&a.get_id().as_str()));
            let same = |a: &&Arg| (a.get_help_heading(), a.is_positional()) == (arg.get_help_heading(), arg.is_positional());
            let section: Vec<&Arg> = shown.filter(same).collect();
            let widest = section.iter().map(|a| a.to_string().len() + if a.is_positional() { 0 } else { 4 }).max();
            let room = 100 - widest.unwrap_or_default() - 8;
            (room, section.iter().filter(|a| width(a) > room).count())
        };
        for arg in command.get_arguments().filter(|a| !a.is_hide_set()).filter(own) {
            let mut fault = |what: &str| wrong.push(format!("`{path}`, {arg}: {what}"));
            let Some(text) = arg.get_help().map(ToString::to_string) else {
                fault("no help");
                continue;
            };
            let id = arg.get_id().as_str();
            let (room, too_long) = room(arg);
            let alone = help.lines().any(|l| l.contains(&arg.to_string()) && l.ends_with(&format!("  {text}")));
            if !alone && (width(arg) > room || too_long == 0) {
                fault(&format!("not one line of the page ({} columns, {room} available): {text}", width(arg)));
            }
            if arg.get_long_help().is_some() || text.ends_with('.') {
                fault("a second paragraph, or a final period");
            }
            if text.contains(['{', '}', '§']) || (text.contains("Einstein Toolkit") && id != "manifest_url") {
                fault(&text);
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What stands for a value is in capitals on every page, never a field's name.
#[test]
fn placeholders_are_in_capitals() {
    for path in commands() {
        let mut command = defined(&path);
        command.build();
        for arg in command.get_arguments().filter(|a| !a.is_hide_set() && a.get_action().takes_values()) {
            for name in arg.get_value_names().unwrap_or_default() {
                let first = name.trim_start_matches('[').chars().next();
                assert!(first.is_some_and(char::is_uppercase) && !name.contains('_'), "`{path}`: {arg}");
            }
            // The usage lines spell an argument as clap does.
            if arg.is_positional() {
                assert_eq!(in_usage(arg), arg.to_string(), "`{path}`");
            }
        }
    }
    for (path, _) in parents() {
        for line in tables::usage(&path) {
            for word in line.split(' ').filter(|w| w.starts_with(['<', '['])) {
                assert_eq!(word, word.to_uppercase(), "{line}");
            }
        }
    }
}

/// The options that `help` lists, by long name: the command's own, and those
/// under "Global options", which come last.
fn options(help: &str) -> (Vec<String>, Vec<String>) {
    let (own, global) = help.split_once("\nGlobal options:\n").unwrap_or_else(|| panic!("{help}"));
    let longs = |text: &str| -> Vec<String> {
        let rows = text.lines().filter(|l| l.starts_with("  -") || l.starts_with("      --"));
        let long = |l: &str| l.split_whitespace().find(|w| w.starts_with("--")).map(str::to_owned);
        rows.map(|l| long(l).unwrap_or_else(|| panic!("{l}"))).collect()
    };
    (longs(own), longs(global))
}

/// The definition of the command at `path`.
fn defined(path: &str) -> Command {
    path.split_whitespace().fold(Args::command(), |c, name| c.find_subcommand(name).unwrap().clone())
}

/// As the help lists them.
fn longs<'a>(args: impl Iterator<Item = &'a clap::Arg>) -> Vec<String> {
    args.filter_map(|a| a.get_long()).map(|long| format!("--{long}")).collect()
}

/// Whether the command does something by itself, without a verb.
fn acts(command: &Command) -> bool {
    !command.has_subcommands() || !command.is_subcommand_required_set()
}

/// A command shows the global options that its row in the table names, a
/// command with verbs those of its verbs, and nothing else.
#[test]
fn global_options_are_shown_where_the_table_says() {
    let root = Args::command();
    let globals: Vec<&clap::Arg> = root.get_arguments().filter(|a| a.is_global_set()).collect();
    for path in commands() {
        let at: Vec<&str> = path.split_whitespace().collect();
        let rows = tables::GLOBALS.iter().filter(|(row, _)| row.starts_with(&at));
        let ids: Vec<&str> = rows.flat_map(|(_, ids)| *ids).chain(tables::EVERYWHERE).copied().collect();
        let expected = longs(globals.iter().copied().filter(|a| ids.contains(&a.get_id().as_str())));
        for flag in ["-h", "--help"] {
            let (own, global) = options(&output(&format!("{path} {flag}")));
            assert_eq!(global, expected, "`{path} {flag}`");
            assert!(own.contains(&"--help".to_owned()), "`{path} {flag}`: {own:?}");
        }
        if path.is_empty() {
            assert_eq!(expected.len(), globals.len(), "a global option that no command reads");
        }
    }
}

/// Every command that does something says which global options it reads.
#[test]
fn every_command_has_a_row_of_global_options() {
    assert!(tables::GLOBALS.is_sorted_by(|(a, _), (b, _)| a < b), "sorted, each command once");
    let rows: Vec<String> = tables::GLOBALS.iter().map(|(path, _)| path.join(" ")).collect();
    let mut acting: Vec<String> = commands().into_iter().filter(|c| !c.is_empty() && acts(&defined(c))).collect();
    for command in &acting {
        assert!(rows.contains(command), "say in tables::GLOBALS which global options `{command}` reads");
    }
    acting.sort();
    let mut sorted = rows;
    sorted.sort();
    assert_eq!(sorted, acting, "a row for something that is no command");
    let root = Args::command();
    let globals: Vec<&str> = root.get_arguments().filter(|a| a.is_global_set()).map(|a| a.get_id().as_str()).collect();
    for id in tables::GLOBALS.iter().flat_map(|(_, ids)| *ids).chain(tables::EVERYWHERE) {
        assert!(globals.contains(id), "{id}");
    }
}

/// A command shows its own options, except the ones that the table hides
/// there, the ones that only a job script gives (§8.3.1), the opposites named
/// by the line of their flag (`--no-debug`), and `--silent`.
#[test]
fn own_options_are_hidden_only_where_the_table_says() {
    for (path, ids) in tables::HIDDEN {
        let command = defined(&path.join(" "));
        for id in *ids {
            assert!(command.get_arguments().any(|a| a.get_id() == id), "{path:?} has no `{id}`");
        }
    }
    let mut by_scripts = Vec::new();
    for path in commands() {
        let command = defined(&path);
        let (scripts, own): (Vec<&clap::Arg>, Vec<&clap::Arg>) =
            command.get_arguments().filter(|a| !a.is_global_set()).partition(|a| a.is_hide_set());
        // `--no-debug`: named by the line of `--debug`.
        let named = |a: &&clap::Arg| {
            let long = format!("--{}", a.get_long().unwrap_or_default());
            let line = |b: &clap::Arg| b.get_help().is_some_and(|h| h.to_string().ends_with(&format!("(off: {long})")));
            long.starts_with("--no-") && command.get_arguments().any(line)
        };
        let scripts = scripts.into_iter().filter(|a| !named(a));
        // The old name of --no-prompt and --quiet: never shown, and it says so when used.
        let scripts = scripts.filter(|a| a.get_id() != "silent");
        by_scripts.extend(longs(scripts).into_iter().map(|long| format!("{path} {long}")));
        let at: Vec<String> = path.split_whitespace().map(str::to_owned).collect();
        let hidden = entry(tables::HIDDEN, &at).unwrap_or_default();
        let mut expected = longs(own.into_iter().filter(|a| !hidden.contains(&a.get_id().as_str())));
        expected.push("--help".to_owned());
        if path.is_empty() {
            expected.push("--version".to_owned());
        }
        expected.sort();
        for flag in ["-h", "--help"] {
            let (mut shown, _) = options(&output(&format!("{path} {flag}")));
            shown.sort();
            assert_eq!(shown, expected, "`{path} {flag}`");
        }
    }
    by_scripts.sort();
    // An option that does nothing in one command goes into tables::HIDDEN.
    assert_eq!(
        by_scripts,
        [
            "build --attempt-id",
            "build --config-dir",
            "build run --attempt-id",
            "build run --config-dir",
            "build submit --attempt-id",
            "build submit --config-dir",
            "sim run --restart-id",
            "sim run --sim-dir",
            "test run --results-id",
            "test run --test-dir",
            "test submit --results-id",
            "test submit --test-dir",
            "update --mdb-from",
        ],
        "`hide = true` is for what only a job script or the installer gives; tables::HIDDEN hides an option in one command"
    );
}

/// A hidden option parses as before, and a global one takes effect before
/// the command and after it: an alias may give it with every command.
#[test]
fn hidden_flags_still_parse() {
    let all = "--verbose --installation I --machine M --hostname H --mdb-path P --manifest-url U --trace \
               --risky-allow-untrusted-artifacts --no-validate-certs --knob a=b";
    let needed = |command: &Command| {
        let needed = command.get_arguments().filter(|a| a.is_required_set());
        needed.map(|a| a.get_long().map_or("x".to_owned(), |long| format!("--{long} x"))).collect::<Vec<_>>().join(" ")
    };
    for path in commands().iter().filter(|p| !p.is_empty()) {
        let command = defined(path);
        // `claims override` prints its help when nothing follows it.
        if !acts(&command) || command.is_arg_required_else_help_set() {
            continue;
        }
        let needed = needed(&command);
        for line in [format!("{path} {needed} {all}"), format!("{all} {path} {needed}")] {
            let words = std::iter::once("cactup").chain(line.split_whitespace()).map(OsString::from);
            let globals = try_parse_from(words).unwrap_or_else(|e| panic!("`{line}`: {e}")).globals;
            let given = |value: &Option<String>, what: &str| assert_eq!(value.as_deref(), Some(what), "`{line}`");
            given(&globals.installation, "I");
            given(&globals.machine, "M");
            given(&globals.hostname, "H");
            assert_eq!(globals.mdb_path.as_deref(), Some(Path::new("P")), "`{line}`");
            assert_eq!(globals.manifest_url, "U", "`{line}`");
            assert_eq!(globals.knob.len(), 1, "`{line}`");
            assert!(globals.verbose && globals.trace, "`{line}`");
            assert!(globals.risky_allow_untrusted_artifacts && globals.no_validate_certs, "`{line}`");
        }
    }
    for (path, ids) in tables::HIDDEN {
        let command = defined(&path.join(" "));
        for id in *ids {
            let arg = command.get_arguments().find(|a| a.get_id() == id).unwrap();
            let long = format!("--{}", arg.get_long().unwrap());
            let needed = needed(&command);
            let mut words = [&["cactup"], *path].concat();
            words.extend(needed.split_whitespace());
            words.push(&long);
            if arg.get_action().takes_values() {
                words.push(if *id == "wall_time" { "1:00:00" } else { "1" });
            }
            assert!(try_parse_from(words.iter().map(OsString::from)).is_ok(), "{words:?}");
        }
    }
}

/// Under "Job options" are the TOPOLOGY flags and nothing else: a heading
/// given to a flattened group holds for what is declared after it, too.
#[test]
fn job_options_are_the_topology_flags() {
    use clap::Args as _;
    let topology = crate::args::TopologyFlags::augment_args(Command::new("t"));
    let topology: Vec<&str> = topology.get_arguments().map(|a| a.get_id().as_str()).collect();
    let mut seen = 0;
    for path in commands() {
        let mut command = Args::command();
        for name in path.split_whitespace() {
            command = command.find_subcommand(name).unwrap().clone();
        }
        let under = |a: &&clap::Arg| a.get_help_heading().is_some_and(|h| h.starts_with("Job options"));
        let ids: Vec<&str> = command.get_arguments().filter(under).map(|a| a.get_id().as_str()).collect();
        if !ids.is_empty() {
            assert_eq!(ids, topology, "`{path}`");
            seen += 1;
        }
    }
    assert_eq!(seen, 7, "bare build, and run and submit of build, sim, and test");
}

/// The pages of the main commands, as printed. After a change that is meant,
/// `CACTUP_BLESS=1 cargo test help_pages` writes them anew.
#[test]
fn help_pages_are_as_recorded() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/help");
    let mut stale = Vec::new();
    for (name, line) in [
        ("cactup", "-h"),
        ("build", "build -h"),
        ("config", "config -h"),
        ("inst", "inst -h"),
        ("sim", "sim -h"),
        ("test", "test -h"),
    ] {
        let file = dir.join(format!("{name}.txt"));
        let help = output(line);
        if std::env::var_os("CACTUP_BLESS").is_some() {
            std::fs::write(&file, &help).unwrap();
        } else if std::fs::read_to_string(&file).ok().as_deref() != Some(&help) {
            stale.push(format!("{}:\n{help}", file.display()));
        }
    }
    assert!(stale.is_empty(), "not as recorded (CACTUP_BLESS=1 rewrites):\n{}", stale.join("\n"));
}

/// Plain text when the output is not a terminal, which clap decides when it
/// prints (NO_COLOR included): the codes are clap's own, so it can drop them.
#[test]
fn colors_can_be_dropped() {
    let help = outcome_at(100, "sim -h").render();
    let (plain, colored) = (help.to_string(), help.ansi().to_string());
    assert!(!plain.contains('\x1b'));
    assert!(colored.contains("\x1b[1m\x1b[4mCommon commands:\x1b[0m"), "{colored:?}");
    assert!(colored.contains("\x1b[1msubmit\x1b[0m"), "{colored:?}");
}

/// Job scripts call cactup back (§8.3.1), and one that is queued may be months
/// old: every such line in the machine database parses, and is known for the
/// compute-node side of a job (D11).
#[test]
fn job_script_lines_parse() {
    let mdb = Path::new(env!("CARGO_MANIFEST_DIR")).join("mdb");
    let mut lines: Vec<String> = [
        // As the .py scripts put them together.
        "sim run bbh --installation=et --sim-dir=/s/bbh --machine=qbd --restart-id=3",
        "test run t --installation=et --test-dir=/t/t --machine=qbd --results-id=0",
        "build run sim --installation=et --config-dir=/i/configs/sim --machine=qbd --attempt-id=2",
        // The forms that they had, or may have in a user's own script.
        "sim run bbh --installation et --sim-dir /s/bbh --machine qbd --restart-id 3",
        "--machine=qbd --installation=et sim run --sim-dir=/s/bbh --restart-id=3 bbh",
        "build --installation=et --config-dir=/i/configs/sim --machine=qbd --attempt-id=2",
    ]
    .map(str::to_owned)
    .into();
    let written = lines.len();
    for machine in std::fs::read_dir(mdb).unwrap() {
        for kind in ["submitscripts", "buildsubmitscripts"] {
            let Ok(scripts) = std::fs::read_dir(machine.as_ref().unwrap().path().join(kind)) else { continue };
            for script in scripts {
                let script = script.unwrap().path();
                if script.extension().is_none_or(|e| e != "sh") {
                    continue;
                }
                let text = std::fs::read_to_string(&script).unwrap().replace("\\\n", " ");
                let calls = text.lines().filter(|l| !l.trim_start().starts_with('#'));
                lines.extend(calls.filter_map(|l| l.split_once("@CACTUP@ ")).map(|(_, call)| {
                    // Every other piece between `@`s is a variable's name.
                    let pieces = call.split('@').enumerate();
                    pieces.map(|(i, piece)| if i % 2 == 1 { "1" } else { piece }).collect::<String>()
                }));
            }
        }
    }
    assert!(lines.len() > written + 50, "only {} calls found in mdb/", lines.len() - written);
    for line in lines {
        let words = std::iter::once("cactup").chain(line.split_whitespace()).map(OsString::from);
        let args = try_parse_from(words).unwrap_or_else(|e| panic!("`{line}`: {e}"));
        assert!(crate::compute_node_path(&args.command), "`{line}`");
        assert!(args.globals.installation.is_some() && args.globals.machine.is_some(), "`{line}`");
        assert!(matches!(args.command, Commands::Sim(_) | Commands::Test(_) | Commands::Build { .. }), "`{line}`");
    }
}
