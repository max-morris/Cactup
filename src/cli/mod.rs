//! The command line as cactup reads it: the clap tree of [`crate::args`] with
//! the help laid out on top (spec §3, "Help").
//!
//! clap lists all subcommands of a command under one heading, in the order of
//! their definitions. A command with subcommands gets a help template here
//! instead, with the command list written into it: the common ones first,
//! alphabetical in each group. The rows come from the clap tree, so a new
//! command appears without an entry anywhere; [`tables`] only says which ones
//! lead, and adds usage lines and examples. It also says which options a
//! command does nothing with: those are hidden there, and still parse.
//!
//! This runs on every start, compute nodes included (D11): it reads nothing
//! but the size of the terminal.

pub(crate) mod tables;

use crate::args::Args;
use crate::cli::tables::entry;
use clap::builder::styling::{Style, Styles};
use clap::{Arg, ArgAction, Command, CommandFactory, FromArgMatches};
use std::ffi::OsString;
use std::fmt::Write as _;

/// The widest that help gets, also when it does not go to a terminal.
const MAX_WIDTH: usize = 100;

/// Below this width every option gets its text on the next line. clap does so by
/// itself when it is tight, but not once the longest option alone fills the
/// line: then it breaks after every word.
const NARROW: usize = 60;

/// Where the full documentation lives. Named in the help of `cactup` itself.
const DOCS_URL: &str = "https://max-morris.github.io/Cactup";

/// Parse the command line, program name included. Help and usage errors are
/// printed, and end the process.
pub(crate) fn parse(argv: Vec<OsString>) -> Args {
    try_parse_from(argv).unwrap_or_else(|e| e.exit())
}

pub(crate) fn try_parse_from(argv: impl IntoIterator<Item = OsString>) -> clap::error::Result<Args> {
    let mut command = decorated(tree(), terminal_width());
    let matches = command.try_get_matches_from_mut(argv)?;
    Args::from_arg_matches(&matches).map_err(|e| e.format(&mut command))
}

/// The commands and options of cactup, each option hidden where it does
/// nothing ([`tables::HIDDEN`], [`tables::GLOBALS`]).
fn tree() -> Command {
    without_idle_options(Args::command())
}

fn without_idle_options(mut root: Command) -> Command {
    let globals: Vec<Arg> = root.get_arguments().filter(|arg| arg.is_global_set()).cloned().collect();
    hide_idle_options(&mut root, &mut Vec::new(), &globals);
    root
}

/// Hide the idle options of `command` and all below it; the global options
/// left are returned.
fn hide_idle_options(command: &mut Command, path: &mut Vec<String>, globals: &[Arg]) -> Vec<&'static str> {
    let mut shown = [tables::EVERYWHERE, entry(tables::GLOBALS, path).unwrap_or_default()].concat();
    for sub in command.get_subcommands_mut() {
        path.push(sub.get_name().to_owned());
        shown.extend(hide_idle_options(sub, path, globals));
        path.pop();
    }
    // The root's own are the ones that clap hands down.
    if !path.is_empty() {
        let hidden = entry(tables::HIDDEN, path).unwrap_or_default();
        // clap hands a global option down to every command that has none of
        // that id, so a hidden copy put there first stands in for it. Its
        // value reaches `GlobalOpts` all the same.
        let idle = globals.iter().filter(|arg| !shown.contains(&arg.get_id().as_str()));
        *command = std::mem::take(command)
            .mut_args(|arg| if hidden.contains(&arg.get_id().as_str()) { arg.hide(true) } else { arg })
            .args(idle.map(|arg| arg.clone().hide(true)));
    }
    shown
}

/// The columns to lay the help out in. A bare `cactup sim` prints its help on
/// stderr, so either stream counts.
fn terminal_width() -> usize {
    let columns = rustix::termios::tcgetwinsize(std::io::stdout())
        .or_else(|_| rustix::termios::tcgetwinsize(std::io::stderr()))
        .map_or(0, |size| usize::from(size.ws_col));
    // A terminal that does not know its size says 0.
    if columns == 0 { MAX_WIDTH } else { columns.min(MAX_WIDTH) }
}

/// `root` with the help of every command laid out for `width` columns. Nothing
/// about what parses changes.
fn decorated(root: Command, width: usize) -> Command {
    // The name in the usage lines, whatever the binary is called: an
    // installed build is `cactup-<build>`.
    let mut root = root.term_width(width).next_line_help(width < NARROW).bin_name("cactup");
    decorate(&mut root, &mut Vec::new(), width);
    root
}

fn decorate(command: &mut Command, path: &mut Vec<String>, width: usize) {
    for sub in command.get_subcommands_mut() {
        path.push(sub.get_name().to_owned());
        decorate(sub, path, width);
        path.pop();
    }
    // One page, whichever way it is asked for: clap spreads a page with a long
    // text over twice the lines under `--help`, and leaves it out under `-h`.
    if let Some(about) = command.get_long_about().cloned() {
        *command = std::mem::take(command).about(about).long_about(None);
    }
    if !command.has_subcommands() {
        let usage = usage(&[verb_usage(command, path)], command.get_styles(), width);
        *command = std::mem::take(command).override_usage(usage);
    } else {
        let page = Page { command, path, width };
        let (template, usage, footer) = (page.template(), page.usage(), page.footer());
        *command = std::mem::take(command)
            .help_template(template)
            .override_usage(usage)
            .after_help(footer)
            // The template lists them; `{all-args}` would do it again.
            .mut_subcommands(|sub| sub.hide(true));
    }
}

/// The usage line of a command without subcommands, in the order of the grammar:
/// names before options (clap has them the other way round).
fn verb_usage(command: &Command, path: &[String]) -> String {
    let names = command.get_positionals().filter(|arg| !arg.is_hide_set());
    let required = command.get_opts().filter(|arg| arg.is_required_set() && !arg.is_hide_set());
    let mut words = vec!["cactup".to_owned()];
    words.extend(path.iter().cloned());
    words.extend(names.chain(required).map(in_usage));
    // Every command shows the options in `tables::EVERYWHERE`.
    words.push("[OPTIONS]".to_owned());
    words.join(" ")
}

/// An argument as clap writes it, which can do so only once the tree is built.
fn in_usage(arg: &Arg) -> String {
    let value = match arg.get_value_names() {
        Some(names) => names.join("> <"),
        None => arg.get_id().as_str().to_uppercase(),
    };
    let more = if matches!(arg.get_action(), ArgAction::Append) { "..." } else { "" };
    match arg.get_long() {
        Some(long) => format!("--{long} <{value}>"),
        None if arg.is_required_set() => format!("<{value}>{more}"),
        None => format!("[{value}]{more}"),
    }
}

/// Usage lines below each other after clap's "Usage: ".
fn usage(lines: &[String], styles: &Styles, width: usize) -> String {
    const INDENT: usize = 7;
    let wrapped = lines.iter().map(|line| wrap(line, width.saturating_sub(INDENT), 0)).collect::<Vec<_>>().join("\n");
    let lines: Vec<String> = wrapped.lines().map(|line| usage_line(line, styles)).collect();
    lines.join(&format!("\n{:INDENT$}", ""))
}

/// The help of one command that has subcommands.
struct Page<'a> {
    command: &'a Command,
    path: &'a [String],
    width: usize,
}

impl Page<'_> {
    /// clap fills in the braces. The rest is literal, so nothing else in it
    /// may hold one (a test).
    fn template(&self) -> String {
        let mut template = "{about-with-newline}\n{usage-heading} {usage}\n\n".to_owned();
        if let Some(examples) = entry(tables::EXAMPLES, self.path) {
            let rows: Vec<Row> =
                examples.iter().map(|(line, what)| Row { name: line, mark: "", what: (*what).to_owned() }).collect();
            self.section(&mut template, "Examples", &rows, column(&rows));
        }

        let mut rows: Vec<Row> = self
            .command
            .get_subcommands()
            .filter(|sub| !sub.is_hide_set())
            .map(|sub| Row {
                name: sub.get_name(),
                mark: match (sub.has_subcommands(), sub.is_subcommand_required_set()) {
                    (false, _) => "",
                    (true, true) => " <VERB>",
                    (true, false) => " [VERB]",
                },
                what: sub.get_about().and_then(|a| a.to_string().lines().next().map(str::to_owned)).unwrap_or_default(),
            })
            .collect();
        rows.sort_by_key(|row| row.name);
        // One column for both groups.
        let column = column(&rows);
        match entry(tables::COMMON, self.path) {
            Some(names) => {
                let (common, other): (Vec<Row>, Vec<Row>) =
                    rows.into_iter().partition(|row| names.contains(&row.name));
                self.section(&mut template, "Common commands", &common, column);
                self.section(&mut template, "Other commands", &other, column);
            }
            None => self.section(&mut template, "Commands", &rows, column),
        }
        template.push_str("{all-args}{after-help}");
        template
    }

    /// A heading and its rows, laid out as clap lays out options: what a row
    /// says goes beside the name, or below it where that leaves no room.
    fn section(&self, out: &mut String, heading: &str, rows: &[Row], column: usize) {
        if rows.is_empty() {
            return;
        }
        let styles = self.command.get_styles();
        let _ = writeln!(out, "{}", styled(styles.get_header(), &format!("{heading}:")));
        let beside = 2 + column + 2;
        let below = beside * 5 > self.width * 2 && rows.iter().any(|row| beside + row.what.len() > self.width);
        let indent = if below { 10 } else { beside };
        for row in rows {
            let _ = write!(out, "  {}{}", styled(styles.get_literal(), row.name), row.mark);
            let gap = if below { format!("\n{:indent$}", "") } else { " ".repeat(beside - 2 - row.width()) };
            let _ = writeln!(out, "{gap}{}", wrap(&row.what, self.width.saturating_sub(indent), indent));
        }
        out.push('\n');
    }

    fn usage(&self) -> String {
        usage(&tables::usage(self.path), self.command.get_styles(), self.width)
    }

    fn footer(&self) -> String {
        if self.path.is_empty() {
            format!("Run `cactup <COMMAND> --help` for the options of a command.\nDocumentation: {DOCS_URL}")
        } else {
            format!("Run `cactup {} <VERB> --help` for the options of a verb.", self.path.join(" "))
        }
    }
}

struct Row<'a> {
    name: &'a str,
    /// ` <VERB>` after a command that takes one.
    mark: &'static str,
    what: String,
}

impl Row<'_> {
    fn width(&self) -> usize {
        self.name.len() + self.mark.len()
    }
}

fn column(rows: &[Row]) -> usize {
    rows.iter().map(Row::width).max().unwrap_or(0)
}

fn styled(style: &Style, text: &str) -> String {
    format!("{style}{text}{style:#}")
}

/// A usage line in clap's colors: placeholders apart from what is typed.
fn usage_line(line: &str, styles: &Styles) -> String {
    let words: Vec<String> = line
        .split(' ')
        .map(|word| {
            let style = if word.starts_with(['<', '[']) { styles.get_placeholder() } else { styles.get_literal() };
            styled(style, word)
        })
        .collect();
    words.join(" ")
}

/// Break `text` at spaces to fit `width` columns, later lines indented by
/// `indent`. A word wider than that stays whole.
fn wrap(text: &str, width: usize, indent: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        if used > 0 && used + 1 + word.len() > width {
            let _ = write!(out, "\n{:indent$}", "");
            used = 0;
        } else if used > 0 {
            out.push(' ');
            used += 1;
        }
        out.push_str(word);
        used += word.len();
    }
    out
}

#[cfg(test)]
mod tests;
