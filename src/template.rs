//! Literal `@NAME@` substitution engine and the `.py` script calling
//! convention (spec §6.1–§6.3, D7). No expression evaluation; the computed
//! token forms are `@ENV(…)@` and `@KNOB(…)@` with their `-OPTIONAL` and
//! `-OR-DROP-LINE` variants, and a variable's `@VAR-OR-DROP-LINE(NAME)@`.
//!
//! The three namespaces (§6): a variable (`@NAME@`) is a fact of this one
//! invocation, worked out by cactup; a knob (`@KNOB(name)@`) is the user's
//! choice, kept across invocations and carried here as a frozen snapshot; an
//! environment variable (`@ENV(NAME)@`) is read from this process when the
//! text is rendered.
//!
//! Substitution rules (§6.1, kind 1), applied in one left-to-right pass:
//! - `@NAME@` is replaced by the variable's canonical string value.
//! - `@VAR-OR-DROP-LINE(NAME)@` is replaced as `@NAME@` is, except that an empty
//!   value (an empty string, the number 0, or false) removes the line holding
//!   the token, under the rules of the `-OR-DROP-LINE` forms below.
//! - `@ENV(NAME)@` is replaced by the environment variable `NAME`, read at
//!   substitution time; unset or empty is a hard error, never an empty splice.
//! - `@ENV-OPTIONAL(NAME)@` tolerates an unset/empty `NAME` and expands to
//!   the empty string; `@ENV-OPTIONAL(NAME, default)@` expands to `default`
//!   instead. The default is `"double-quoted"`, `'single-quoted'` (quotes
//!   dropped, `\"`/`\'`/`\\` escape) or a bare run of letters and digits.
//! - `@KNOB(name)@`, `@KNOB-OPTIONAL(name)@`, `@KNOB-OPTIONAL(name, default)@`
//!   are the same three forms over the knob snapshot the set carries (§5) —
//!   the effective knob values as of submit time, `-K` overlay included.
//! - `@ENV-OR-DROP-LINE(NAME)@` / `@KNOB-OR-DROP-LINE(name)@` expand like the
//!   required forms when set; unset or empty, the whole source line holding
//!   the token is removed, newline included, as it is when any one of several
//!   such tokens on a line is empty. They are an error in [`Syntax::Plain`]
//!   (a single value has no lines) and on a line that runs on into the next
//!   or continues one (a backslash-newline in shell and optionlist text, a
//!   string spanning lines in a parfile), set or not: dropping half of it
//!   would break the rest.
//! - `@@` collapses to a literal `@` and the result is never re-scanned, so
//!   `@@NAME@@` yields the literal `@NAME@`.
//! - An unknown `@NAME@` token is an error (fixes simfactory's `@QEUEUE@` bug).
//! - A lone `@` that is neither `@@` nor a well-formed token is an error.
//! - Comments are copied through verbatim: no token expands in one, `@@`
//!   does not collapse, a lone `@` is fine. What a comment is depends on the
//!   text's [`Syntax`] — the caller says which it is substituting.
//!
//! `.py` scripts (§6.1, kind 2): `python3` runs the script with a fixed
//! preamble that reads one JSON object from stdin and binds every variable as
//! a module global (canonical string form), plus a `typed` dict carrying
//! native ints/bools and a `knobs` dict (with a `knob(name, default)` helper
//! mirroring the `@KNOB@` forms). The script's stdout is the produced artifact.

// Consumed by the Phase-2/3 streams (CFG, SIM, TEST); unused until then.

use crate::Res;
use anyhow::{Context, anyhow, bail};
use indexmap::IndexMap;
use std::collections::BTreeSet;
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::process::{Command, Stdio};

/// How comments are spelled in a text being substituted (§6.1). A comment
/// is opaque to substitution: it is copied through byte for byte, so a
/// literal `@` in one needs no `@@` escape (and `@@` there stays `@@`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    /// No comment syntax at all — every byte is scanned. Paths, argv words,
    /// anything that is a single value rather than a file.
    Plain,
    /// `#` anywhere on a line starts a comment that runs to the end of it,
    /// with no quoting to hide behind — the native Cactus optionlist rule
    /// (`setup_configuration.pl` strips `#.*` before it even splits `NAME =
    /// value`).
    Hash,
    /// POSIX shell scripts (submitscripts, runscripts). `#` at the start of
    /// a word, outside quotes and heredoc bodies, starts a comment to the end
    /// of the line — except that a line whose first non-blank character is a
    /// `#` glued straight to a word (`#SBATCH`, `#PBS`, `#$`) is a scheduler
    /// directive and is substituted like code.
    Shell,
    /// One shell command (`[scheduler]` commands, `[build].make`, a
    /// universe `wrapper`): comments as in [`Syntax::Shell`], but a command
    /// is not a script of lines, so `-OR-DROP-LINE` tokens are refused.
    ShellLine,
    /// Cactus parameter file (`par.peg`): `#` outside a `"…"` string starts a
    /// comment to the end of the line. Inside a string, `#` on any line after
    /// the string's first also starts a comment (the grammar's
    /// `stringcomment` — how `ActiveThorns` lists are annotated), which ends
    /// at the end of the line or at the closing quote, whichever comes first.
    /// Backslash escapes the next character inside a string.
    Parfile,
}

impl Syntax {
    /// The byte ranges of `text` that are comments, in order, each ending
    /// before its line's newline (the newline itself is code, so it is
    /// always scanned — harmlessly — and line counting stays trivial).
    fn comments(self, text: &str) -> Vec<Range<usize>> {
        match self {
            Syntax::Plain => Vec::new(),
            Syntax::Hash => hash_comments(text),
            Syntax::Shell | Syntax::ShellLine => scan_shell(text).comments,
            Syntax::Parfile => parfile_comments(text),
        }
    }

    /// Per source line, what an `-OR-DROP-LINE` token must not cut in two.
    fn line_joins(self, text: &str, comments: &[Range<usize>]) -> Vec<LineJoin> {
        match self {
            Syntax::Plain => Vec::new(),
            Syntax::Shell | Syntax::ShellLine => scan_shell(text).lines,
            Syntax::Hash => hash_line_joins(text, comments),
            Syntax::Parfile => parfile_line_joins(text),
        }
    }
}

/// How source line `n` hangs together with its neighbors (§6.1
/// `-OR-DROP-LINE`): `joins_next` when line `n + 1` is the rest of the same
/// construct (a continued command, a string still open, a pipeline);
/// `opens_block` when the lines after it belong to it (a heredoc opener).
#[derive(Debug, Default, Clone, Copy)]
struct LineJoin {
    joins_next: bool,
    opens_block: bool,
}

/// End of the line that byte `i` is on (exclusive of the newline).
fn end_of_line(b: &[u8], i: usize) -> usize {
    b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n)
}

/// The 1-based line that byte `pos` of `text` is on.
fn line_of(text: &str, pos: usize) -> usize {
    text[..pos].matches('\n').count() + 1
}

/// The error for a `@` at `pos` that opens nothing. A `#module load foo@bar`
/// line is a commented-out command to its author but a directive to the
/// scanner (see [`Syntax::Shell`]); say so, since "stray @" alone reads as
/// nonsense against a line that plainly starts with `#`.
fn stray_at(text: &str, pos: usize, syntax: Syntax) -> anyhow::Error {
    let line_start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let directive_shaped =
        matches!(syntax, Syntax::Shell | Syntax::ShellLine) && text[line_start..].trim_start().starts_with('#');
    anyhow!(
        "Stray '@' on line {}; write a literal '@' as '@@'{}",
        line_of(text, pos),
        if directive_shaped {
            "\nA '#' glued to a word is a scheduler directive; write a comment as '# '."
        } else {
            ""
        }
    )
}

fn hash_comments(text: &str) -> Vec<Range<usize>> {
    let b = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'#' {
            let end = end_of_line(b, i);
            spans.push(i..end);
            i = end;
        } else {
            i += 1;
        }
    }
    spans
}

/// What [`scan_shell`] finds: the comment spans, and how each line hangs
/// together with the next.
struct ShellScan {
    comments: Vec<Range<usize>>,
    lines: Vec<LineJoin>,
}

/// Shell scanner: tracks `'…'`, `"…"` (backslash-escaped), a backslash
/// outside quotes, and heredoc bodies (`<<`/`<<-`, quoted or bare
/// delimiter), inside all of which `#` is just a character. Elsewhere a `#`
/// that begins a word — at the start of the text, or after whitespace, `;`,
/// `&`, `|` or `(` — opens a comment, unless it is a directive line (see
/// [`Syntax::Shell`]). Backticks and `$(…)` are not modeled: a `#` after
/// whitespace inside them is a comment to the shell too, so treating it as
/// one is right; one inside double quotes is (wrongly) scanned as code, which
/// errs on the side of substituting.
///
/// A line joins the next when it ends inside a quoted string, in a
/// backslash-newline (outside single quotes; in a heredoc body only when
/// the delimiter is unquoted), or in `|`, `&&` or `||` outside a comment. A
/// scheduler directive line is a comment to the shell, so nothing on it
/// joins anything. A line holding a heredoc opener opens a block.
fn scan_shell(text: &str) -> ShellScan {
    #[derive(PartialEq)]
    enum St {
        Code,
        Single,
        Double,
    }
    let b = text.as_bytes();
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut lines = vec![LineJoin::default(); b.iter().filter(|&&c| c == b'\n').count() + 1];
    let mut st = St::Code;
    let mut i = 0;
    // Where the current logical line starts (a backslash-newline does not
    // start one: `#` after it is never a directive), and the physical one.
    let mut line_start = 0;
    let mut phys_start = 0;
    let mut line = 0;
    let mut escaped_newline = false;
    let mut directive = false;
    // Delimiters of heredocs opened on the current line, in order — (word,
    // strip leading tabs, quoted) — whose bodies start on the next line.
    let mut heredocs: Vec<(Vec<u8>, bool, bool)> = Vec::new();

    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            match st {
                St::Single | St::Double => lines[line].joins_next = true,
                St::Code if !directive && !escaped_newline => {
                    let code_end = spans.last().filter(|s| s.start >= phys_start).map_or(i, |s| s.start);
                    let code = text[phys_start..code_end].trim_end();
                    if code.ends_with('|') || code.ends_with("&&") {
                        lines[line].joins_next = true;
                    }
                }
                St::Code => {}
            }
            i += 1;
            line += 1;
            directive = false;
            if !escaped_newline {
                for (delim, strip_tabs, quoted) in heredocs.drain(..) {
                    while i < b.len() {
                        let end = end_of_line(b, i);
                        let mut body = &b[i..end];
                        if strip_tabs {
                            while body.first() == Some(&b'\t') {
                                body = &body[1..];
                            }
                        }
                        let terminator = body == delim.as_slice();
                        // Inside a quoted heredoc a backslash is literal.
                        if !terminator && !quoted && b[i..end].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 1 {
                            lines[line].joins_next = true;
                        }
                        i = (end + 1).min(b.len());
                        if end < b.len() {
                            line += 1;
                        }
                        if terminator {
                            break;
                        }
                    }
                }
                line_start = i;
            }
            phys_start = i;
            escaped_newline = false;
            continue;
        }
        match st {
            St::Single => {
                if c == b'\'' {
                    st = St::Code;
                }
                i += 1;
            }
            St::Double | St::Code if c == b'\\' => {
                if b.get(i + 1) == Some(&b'\n') {
                    // Land on the newline: it ends this physical line.
                    lines[line].joins_next = true;
                    escaped_newline = true;
                    i += 1;
                } else {
                    i += 2;
                }
            }
            St::Double => {
                if c == b'"' {
                    st = St::Code;
                }
                i += 1;
            }
            St::Code => match c {
                b'\'' => {
                    st = St::Single;
                    i += 1;
                }
                b'"' => {
                    st = St::Double;
                    i += 1;
                }
                // `<<WORD`, `<<-WORD`, `<< 'WORD'`, `<<"WORD"` — but not the
                // `<<<` here-string.
                b'<' if b.get(i + 1) == Some(&b'<') && b.get(i + 2) != Some(&b'<') => {
                    let mut j = i + 2;
                    let strip_tabs = b.get(j) == Some(&b'-');
                    if strip_tabs {
                        j += 1;
                    }
                    while matches!(b.get(j), Some(b' ' | b'\t')) {
                        j += 1;
                    }
                    let quote = match b.get(j) {
                        Some(&q @ (b'\'' | b'"')) => {
                            j += 1;
                            Some(q)
                        }
                        _ => None,
                    };
                    let word_start = j;
                    while matches!(b.get(j), Some(c) if c.is_ascii_alphanumeric() || *c == b'_') {
                        j += 1;
                    }
                    let word = &b[word_start..j];
                    if quote.is_some() && b.get(j) == quote.as_ref() {
                        j += 1;
                    }
                    if word.is_empty() {
                        i += 2;
                    } else {
                        heredocs.push((word.to_vec(), strip_tabs, quote.is_some()));
                        lines[line].opens_block = true;
                        i = j;
                    }
                }
                b'#' => {
                    let word_start = i == 0
                        || matches!(b[i - 1], b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(');
                    let at_line_start = b[line_start..i].iter().all(|c| matches!(c, b' ' | b'\t'));
                    let is_directive = at_line_start
                        && matches!(b.get(i + 1), Some(c) if c.is_ascii_alphanumeric() || matches!(c, b'$' | b'@'));
                    if is_directive {
                        // Code, the whole line — but a commented-out `#echo "hi`
                        // must not leave the rest of the file inside a string.
                        directive = true;
                        i = end_of_line(b, i);
                    } else if word_start {
                        let end = end_of_line(b, i);
                        spans.push(i..end);
                        i = end;
                    } else {
                        i += 1;
                    }
                }
                _ => i += 1,
            },
        }
    }
    ShellScan { comments: spans, lines }
}

/// Optionlist lines join with a backslash-newline outside a comment.
fn hash_line_joins(text: &str, comments: &[Range<usize>]) -> Vec<LineJoin> {
    let mut start = 0;
    text.split('\n')
        .map(|line| {
            let range = start..start + line.len();
            start = range.end + 1;
            let commented = comments.iter().any(|c| c.start < range.end && c.end > range.start);
            let trailing = line.bytes().rev().take_while(|&b| b == b'\\').count();
            LineJoin { joins_next: !commented && trailing % 2 == 1, opens_block: false }
        })
        .collect()
}

/// Parfile lines join while a `"…"` string is open: `#` outside a string
/// comments to the end of the line, a backslash inside one escapes the next
/// byte, and a quote inside a string comment still closes the string
/// (`parfile_comments`).
fn parfile_line_joins(text: &str) -> Vec<LineJoin> {
    let b = text.as_bytes();
    let mut lines = Vec::new();
    let mut open = false;
    let mut i = 0;
    while i < b.len() {
        match (open, b[i]) {
            (_, b'\n') => {
                lines.push(LineJoin { joins_next: open, opens_block: false });
                i += 1;
            }
            (false, b'#') => i = end_of_line(b, i),
            (true, b'\\') if b.get(i + 1) != Some(&b'\n') => i += 2,
            (_, b'"') => {
                open = !open;
                i += 1;
            }
            _ => i += 1,
        }
    }
    lines.push(LineJoin::default());
    lines
}

fn parfile_comments(text: &str) -> Vec<Range<usize>> {
    enum St {
        Code,
        /// Inside `"…"`; `continued` once a newline has passed, after which
        /// `#` opens a comment within the string.
        Str { continued: bool },
        /// A comment inside a string: ends at the newline (string goes on)
        /// or at the closing quote (string ends), whichever is first.
        StrComment { start: usize },
    }
    let b = text.as_bytes();
    let mut spans = Vec::new();
    let mut st = St::Code;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match st {
            St::Code => match c {
                b'#' => {
                    let end = end_of_line(b, i);
                    spans.push(i..end);
                    i = end;
                }
                b'"' => {
                    st = St::Str { continued: false };
                    i += 1;
                }
                _ => i += 1,
            },
            St::Str { continued } => match c {
                b'\\' => i += 2,
                b'"' => {
                    st = St::Code;
                    i += 1;
                }
                b'\n' => {
                    st = St::Str { continued: true };
                    i += 1;
                }
                b'#' if continued => {
                    st = St::StrComment { start: i };
                    i += 1;
                }
                _ => i += 1,
            },
            St::StrComment { start } => match c {
                b'\\' => i += 2,
                b'"' => {
                    spans.push(start..i);
                    st = St::Code;
                    i += 1;
                }
                b'\n' => {
                    spans.push(start..i);
                    st = St::Str { continued: true };
                    i += 1;
                }
                _ => i += 1,
            },
        }
    }
    if let St::StrComment { start } = st {
        spans.push(start..b.len());
    }
    spans
}

/// A substitution variable value. Every value has a canonical string form
/// (what `@NAME@` expands to in `.sh`/TOML templates); Int/Bool additionally
/// provide the typed companion for the `.py` convention (§6.1 `typed` dict).
#[derive(Debug, Clone, PartialEq)]
pub enum VarValue {
    Str(String),
    Int(i64),
    Bool(bool),
}

impl VarValue {
    /// Canonical string form: `Str` verbatim, `Int` plain decimal,
    /// `Bool` `"1"`/`"0"` (matching the §6.3 `GPU` convention).
    pub fn canonical(&self) -> String {
        match self {
            VarValue::Str(s) => s.clone(),
            VarValue::Int(v) => v.to_string(),
            VarValue::Bool(b) => if *b { "1" } else { "0" }.to_owned(),
        }
    }
}

impl VarValue {
    /// What `@VAR-OR-DROP-LINE(NAME)@` drops its line for (§6.1): an empty
    /// string, the number 0, or false.
    pub fn is_empty(&self) -> bool {
        match self {
            VarValue::Str(s) => s.is_empty(),
            VarValue::Int(v) => *v == 0,
            VarValue::Bool(b) => !b,
        }
    }
}

impl From<&str> for VarValue {
    fn from(s: &str) -> Self {
        VarValue::Str(s.to_owned())
    }
}
impl From<String> for VarValue {
    fn from(s: String) -> Self {
        VarValue::Str(s)
    }
}
impl From<i64> for VarValue {
    fn from(v: i64) -> Self {
        VarValue::Int(v)
    }
}
impl From<u64> for VarValue {
    fn from(v: u64) -> Self {
        VarValue::Int(v as i64)
    }
}
impl From<bool> for VarValue {
    fn from(v: bool) -> Self {
        VarValue::Bool(v)
    }
}

/// The active variable set for one substitution context (§6.3). Variable names
/// are `UPPER_SNAKE` — the one identifier namespace that keeps underscores.
///
/// `knobs` is the effective knob snapshot `@KNOB(…)@` reads (§5, §6.1):
/// `None` in a context that has no knobs at all (MDB `[paths]` resolution,
/// ad-hoc sets), where any `@KNOB@` token is an error rather than "unset".
#[derive(Debug, Clone, Default)]
pub struct VarSet {
    vars: IndexMap<String, VarValue>,
    knobs: Option<IndexMap<String, String>>,
}

/// Prepended to every `.py` script (§6.1): binds each variable as a module
/// global in canonical-string form and exposes the typed companions as
/// `typed`, the knob snapshot as `knobs`, and a `knob()` accessor.
/// Everything after this marker on stderr is a script's own refusal message,
/// reported to the user verbatim instead of as a Python crash (§6.1).
const PY_ERROR_MARKER: &str = "cactup-script-error:";

const PY_PREAMBLE: &str = "\
import sys as _cactup_sys, json as _cactup_json
_cactup_d = _cactup_json.load(_cactup_sys.stdin)
globals().update(_cactup_d[\"vars\"])
typed = _cactup_d[\"typed\"]
knobs = _cactup_d[\"knobs\"]

class CactupError(Exception):
    \"\"\"Raise to refuse the run with a message shown to the user.

    For a request that this machine cannot serve — a scheduler rule violated
    by the topology, an unsupported combination of variables. cactup prints the
    message and stops; nothing is submitted. Any OTHER exception is treated
    as a bug in the script and reported with its full traceback.
    \"\"\"

_cactup_required = object()

def knob(name, default=_cactup_required):
    \"\"\"The knob's value, like @KNOB(name)@ / @KNOB-OPTIONAL(name, default)@.

    With no default, an unset or empty knob refuses the run (CactupError).
    With one, it is returned instead.
    \"\"\"
    value = knobs.get(name, \"\")
    if value != \"\":
        return value
    if default is _cactup_required:
        raise CactupError(
            f\"knob {name} is unset or empty; set it with `cactup knob {name} VALUE` \"
            f\"(`-c` first for a custom knob) or pass -K {name}=VALUE\"
        )
    return default

def _cactup_excepthook(kind, exc, tb):
    if issubclass(kind, CactupError):
        _cactup_sys.stderr.write(\"cactup-script-error:\" + str(exc))
    else:
        import traceback as _tb
        _tb.print_exception(kind, exc, tb, file=_cactup_sys.stderr)
_cactup_sys.excepthook = _cactup_excepthook
del _cactup_json, _cactup_d
";

/// Where a computed token (§6.1) gets its value: the process environment or
/// the set's knob snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Env,
    Knob,
}

impl Source {
    fn func(self) -> &'static str {
        match self {
            Source::Env => "ENV",
            Source::Knob => "KNOB",
        }
    }

    /// Bytes an argument may consist of: `UPPER_SNAKE` for an environment
    /// variable, the kebab-case knob alphabet for a knob (§5).
    fn is_arg_byte(self, b: u8) -> bool {
        match self {
            Source::Env => VarSet::is_name_byte(b),
            Source::Knob => b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-',
        }
    }

    fn check_arg(self, arg: &str, at: usize, form: &str) -> Res<()> {
        match self {
            Source::Env if arg.is_empty() => {
                bail!("Malformed @{form}(NAME)@ token on line {at} (NAME must be UPPER_SNAKE)")
            }
            Source::Env => Ok(()),
            Source::Knob => crate::database::validate_knob_name(arg)
                .with_context(|| format!("Malformed @{form}(name)@ token on line {at}")),
        }
    }

    /// "environment variable FOO" / "knob foo" — for messages.
    fn what(self, arg: &str) -> String {
        match self {
            Source::Env => format!("environment variable {arg}"),
            Source::Knob => format!("knob {arg}"),
        }
    }

    /// How to supply a missing required value — appended to the error.
    fn hint(self, arg: &str) -> String {
        match self {
            Source::Env => String::new(),
            Source::Knob => {
                // A retired knob is set no longer: name what replaced it.
                if let Some(instead) = crate::database::retired_knob(arg) {
                    return format!("; the {arg} knob is retired. {instead}");
                }
                // A knob a command-line flag also sets says so: `-a` is
                // shorthand for `-K allocation=…`, and so on.
                let flag = match arg {
                    "allocation" => "-a VALUE or ",
                    "mail" => "--mail VALUE or ",
                    "mail-type" => "-M VALUE or ",
                    _ => "",
                };
                // A standard knob always exists; only a custom one needs `-c`.
                let create = match crate::database::knob_spec(arg) {
                    Some(_) => "",
                    None => " (`-c` first for a new custom knob)",
                };
                format!("; set it with `cactup knob {arg} VALUE`{create} or pass {flag}-K {arg}=VALUE for this command")
            }
        }
    }
}

/// A byte cursor over the template text. Every delimiter the grammar cares
/// about (`@ ( ) , " ' \`) is ASCII, so scanning bytes is safe: cuts only
/// ever land on ASCII bytes, never inside a multi-byte character.
struct Cursor<'a> {
    text: &'a str,
    pos: usize,
    /// One past the last byte this cursor may read: the end of the
    /// comment-free stretch it was given.
    end: usize,
}

impl<'a> Cursor<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..self.end]
    }

    fn peek(&self) -> Option<u8> {
        (self.pos < self.end).then(|| self.text.as_bytes()[self.pos])
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_str(&mut self, s: &str) -> bool {
        if self.rest().starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t')) {
            self.pos += 1;
        }
    }

    fn take_while(&mut self, f: impl Fn(u8) -> bool) -> &'a str {
        let start = self.pos;
        while self.peek().is_some_and(&f) {
            self.pos += 1;
        }
        &self.text[start..self.pos]
    }
}

/// Parse the default value of an `-OPTIONAL` token (§6.1): `"…"` or `'…'`
/// with `\"`, `\'` and `\\` escapes (any other backslash is literal), or a
/// bare run of ASCII letters and digits. `cur` sits on its first byte.
fn parse_default(cur: &mut Cursor<'_>, at: usize, form: &str, arg: &str) -> Res<String> {
    match cur.peek() {
        Some(quote @ (b'"' | b'\'')) => {
            cur.bump();
            let mut bytes = Vec::new();
            loop {
                match cur.bump() {
                    None => bail!(
                        "Unterminated quoted default value in @{form}({arg}, …)@ on line {at}"
                    ),
                    Some(b'\\') => match cur.bump() {
                        Some(c @ (b'"' | b'\'' | b'\\')) => bytes.push(c),
                        Some(c) => {
                            bytes.push(b'\\');
                            bytes.push(c);
                        }
                        None => bail!(
                            "Unterminated quoted default value in @{form}({arg}, …)@ on line {at}"
                        ),
                    },
                    Some(b) if b == quote => break,
                    Some(b) => bytes.push(b),
                }
            }
            // Only ASCII bytes were ever removed from valid UTF-8, so the rest
            // is still valid UTF-8.
            String::from_utf8(bytes).context("Default value is not valid UTF-8")
        }
        _ => {
            let bare = cur.take_while(|b| b.is_ascii_alphanumeric());
            // Whatever follows a bare default must close the token (trailing
            // blanks allowed); anything else is a character that needed
            // quoting — a blank included, when more text follows it.
            let next = cur.rest().chars().next();
            let closes = match next {
                Some(')') => true,
                Some(' ' | '\t') => {
                    let mut probe = Cursor { text: cur.text, pos: cur.pos, end: cur.end };
                    probe.skip_ws();
                    probe.peek() == Some(b')')
                }
                _ => false,
            };
            if !closes {
                match next {
                    None => bail!(
                        "Malformed @{form}({arg}, …)@ token on line {at}: expected ')@' to close it"
                    ),
                    Some(c) => bail!(
                        "Unquoted default value in @{form}({arg}, …)@ on line {at} contains \
                         '{c}'; quote it: @{form}({arg}, \"…\")@"
                    ),
                }
            }
            if bare.is_empty() {
                bail!(
                    "Empty default value in @{form}({arg}, )@ on line {at}: write \"\" for an \
                     empty default, or drop the comma"
                );
            }
            Ok(bare.to_owned())
        }
    }
}

/// A drop-line token, for [`Pass::check_drop_line`]'s messages: a knob or
/// environment form (`KNOB-OR-DROP-LINE`, `ENV-OR-DROP-LINE`), or the name
/// in a `VAR-OR-DROP-LINE` token.
enum DropToken<'a> {
    Computed(&'a str),
    Var(&'a str),
}

/// A resolved computed token: its value, or `None` for an
/// `-OR-DROP-LINE` token whose source is unset or empty (its line goes);
/// `drop_line` names the form when it is an `-OR-DROP-LINE` one.
struct Computed {
    value: Option<String>,
    drop_line: Option<String>,
}

/// One substitution pass over a whole text: the output, plus what it takes
/// to drop source lines from it afterward (§6.1 `-OR-DROP-LINE`).
struct Pass<'a> {
    text: &'a str,
    syntax: Syntax,
    comments: &'a [Range<usize>],
    /// Byte offsets of every newline in `text`.
    newlines: Vec<usize>,
    out: String,
    /// For each newline of `text` copied to `out`, in order: the source line
    /// it ends and the offset in `out` just past it.
    copied: Vec<(usize, usize)>,
    /// Source lines (1-based) an empty `-OR-DROP-LINE` token removes.
    drops: BTreeSet<usize>,
    /// [`Syntax::line_joins`], computed the first time a drop token needs it.
    joins: std::cell::OnceCell<Vec<LineJoin>>,
    /// The variables read by the text so far.
    reads: BTreeSet<&'a str>,
}

impl Pass<'_> {
    /// The 1-based source line byte `pos` is on.
    fn line_at(&self, pos: usize) -> usize {
        self.newlines.partition_point(|&n| n < pos) + 1
    }

    /// How 1-based source line `line` hangs together with the next.
    fn join(&self, line: usize) -> LineJoin {
        let joins = self.joins.get_or_init(|| self.syntax.line_joins(self.text, self.comments));
        line.checked_sub(1).and_then(|n| joins.get(n)).copied().unwrap_or_default()
    }

    /// Copy `s`, the source text starting at byte `src`, to the output,
    /// noting where each of its newlines lands.
    fn copy(&mut self, src: usize, s: &str) {
        for (i, _) in s.match_indices('\n') {
            let line = self.line_at(src + i);
            self.copied.push((line, self.out.len() + i + 1));
        }
        self.out.push_str(s);
    }

    /// An `-OR-DROP-LINE` token at byte `pos` must sit on a whole line of
    /// its own in a text made of lines: not in a single value or a single
    /// command, and not on a line that a continued command, an open string,
    /// a pipeline or a heredoc ties to its neighbors, which dropping it
    /// would break.
    fn check_drop_line(&self, pos: usize, token: &DropToken<'_>) -> Res<()> {
        let line = self.line_at(pos);
        let (shown, instead) = match token {
            DropToken::Computed(form) => (format!("@{form}(…)@"), "the plain or -OPTIONAL form".to_owned()),
            DropToken::Var(name) => (format!("@VAR-OR-DROP-LINE({name})@"), format!("@{name}@")),
        };
        match self.syntax {
            Syntax::Plain => bail!("{shown} on line {line}: this value has no lines to drop; use {instead}"),
            Syntax::ShellLine => bail!(
                "{shown} on line {line}: this is a single command, with no lines to drop; use {instead}"
            ),
            _ => {}
        }
        let what = match self.syntax {
            Syntax::Parfile => "a string that spans lines",
            Syntax::Hash => "a line continued with a backslash",
            _ => "a backslash-newline, an unclosed quote, or a trailing |, && or ||",
        };
        let leave = "put the token on a line of its own";
        let here = self.join(line);
        if here.opens_block {
            bail!("{shown} on line {line}: the line opens a heredoc; {leave}");
        }
        if here.joins_next {
            bail!("{shown} on line {line}: the line runs on into the next ({what}); {leave}");
        }
        if self.join(line - 1).joins_next {
            bail!("{shown} on line {line}: the line continues line {} ({what}); {leave}", line - 1);
        }
        Ok(())
    }

    /// The output with every dropped source line removed, newline included.
    /// A source newline swallowed by a token (a quoted default spanning
    /// lines) joins its two lines, which then go or stay together.
    fn finish(self) -> String {
        if self.drops.is_empty() {
            return self.out;
        }
        let mut cut: Vec<Range<usize>> = Vec::new();
        for &line in &self.drops {
            let start = self.copied.iter().rev().find(|(l, _)| *l < line).map_or(0, |&(_, o)| o);
            let end = self.copied.iter().find(|(l, _)| *l >= line).map_or(self.out.len(), |&(_, o)| o);
            match cut.last_mut() {
                Some(last) if start <= last.end => last.end = last.end.max(end),
                _ => cut.push(start..end),
            }
        }
        let mut out = String::with_capacity(self.out.len());
        let mut done = 0;
        for range in cut {
            out.push_str(&self.out[done..range.start]);
            done = range.end;
        }
        out.push_str(&self.out[done..]);
        out
    }
}

impl VarSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, name: &str, value: impl Into<VarValue>) {
        self.vars.insert(name.to_owned(), value.into());
    }

    // Pinned foundation API; production code substitutes whole templates,
    // tests inspect individual values.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn get(&self, name: &str) -> Option<&VarValue> {
        self.vars.get(name)
    }

    /// Iterate the variables in insertion order (used to freeze the set into
    /// `restart.toml` — §9.3).
    pub fn iter(&self) -> impl Iterator<Item = (&str, &VarValue)> {
        self.vars.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Attach the effective knob snapshot `@KNOB(…)@` reads (§5, §6.1) —
    /// `Database::knob_snapshot()` at submit time, or the table thawed from
    /// the restart/build/test metadata on the compute node (D11).
    pub fn set_knobs(&mut self, knobs: IndexMap<String, String>) {
        self.knobs = Some(knobs);
    }

    /// The knob snapshot, if this set carries one (frozen alongside the
    /// variables — §9.3).
    pub fn knobs(&self) -> Option<&IndexMap<String, String>> {
        self.knobs.as_ref()
    }

    fn is_name_byte(b: u8) -> bool {
        b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit()
    }

    /// Substitute every `@NAME@` token in `text` per the module-level rules,
    /// leaving the comments of `syntax` untouched.
    pub fn substitute(&self, text: &str, syntax: Syntax) -> Res<String> {
        self.substitute_impl(text, syntax, false).map(|(out, _)| out)
    }

    /// [`Self::substitute`], also returning the names of the variables that
    /// the text read (`@NAME@` and `@VAR-OR-DROP-LINE(NAME)@`; never one
    /// inside a comment).
    pub fn substitute_reading(&self, text: &str, syntax: Syntax) -> Res<(String, BTreeSet<String>)> {
        self.substitute_impl(text, syntax, false)
    }

    /// Dry-run `text` against this set: every error `substitute` would raise
    /// — a stray `@`, an unknown variable, a malformed token, a required
    /// knob that is unset — except an unset `@ENV(…)@`, which is judged on
    /// the environment the real substitution will run in (a compute node's,
    /// typically — §6.2), not this one's. Lets `sim submit` reject a parfile
    /// before the job is queued rather than hours later. Returns the names
    /// of the variables that the text reads, as `substitute_reading` does.
    pub fn check(&self, text: &str, syntax: Syntax) -> Res<BTreeSet<String>> {
        self.substitute_impl(text, syntax, true).map(|(_, reads)| reads)
    }

    /// The variables of this set that a `.py` script names: each one spelled
    /// as a whole word in its code or its strings, never in a comment. A
    /// script gets every variable as a global, so its source is the only
    /// record of what it reads: a name built at run time goes unseen, and
    /// one in a string that is never printed still counts. An f-string that
    /// reuses its own quote inside a field (Python 3.12) ends early here, so
    /// a `#` after that quote hides the rest of its line.
    pub fn py_reads(&self, source: &str) -> BTreeSet<String> {
        let code = py_without_comments(source);
        let b = code.as_bytes();
        let word = |b: u8| b == b'_' || b.is_ascii_alphanumeric();
        let mut found = BTreeSet::new();
        let mut i = 0;
        while i < b.len() {
            if word(b[i]) && (i == 0 || !word(b[i - 1])) {
                let end = (i..b.len()).find(|&j| !word(b[j])).unwrap_or(b.len());
                let name = &code[i..end];
                if self.vars.contains_key(name) {
                    found.insert(name.to_owned());
                }
                i = end;
            } else {
                i += 1;
            }
        }
        found
    }

    fn substitute_impl(&self, text: &str, syntax: Syntax, env_lenient: bool) -> Res<(String, BTreeSet<String>)> {
        let comments = syntax.comments(text);
        let mut pass = Pass {
            text,
            syntax,
            comments: &comments,
            newlines: text.match_indices('\n').map(|(i, _)| i).collect(),
            out: String::with_capacity(text.len()),
            copied: Vec::new(),
            drops: BTreeSet::new(),
            joins: std::cell::OnceCell::new(),
            reads: BTreeSet::new(),
        };
        let mut done = 0;
        for span in &comments {
            self.substitute_range(&mut pass, done..span.start, env_lenient)?;
            // A comment never holds its line's newline (`Syntax::comments`).
            pass.out.push_str(&text[span.clone()]);
            done = span.end;
        }
        self.substitute_range(&mut pass, done..text.len(), env_lenient)?;
        let reads = std::mem::take(&mut pass.reads).into_iter().map(str::to_owned).collect();
        Ok((pass.finish(), reads))
    }

    /// Substitute `text[range]` — a comment-free stretch — onto `out`.
    /// Positions in errors are reported as lines of the whole `text`.
    fn substitute_range(&self, pass: &mut Pass<'_>, range: Range<usize>, env_lenient: bool) -> Res<()> {
        let (text, syntax) = (pass.text, pass.syntax);
        let mut cur = Cursor { text, pos: range.start, end: range.end };

        loop {
            // Copy everything up to the next `@` verbatim.
            let rest = cur.rest();
            let Some(off) = rest.find('@') else {
                pass.copy(cur.pos, rest);
                break;
            };
            pass.copy(cur.pos, &rest[..off]);
            cur.pos += off;
            let pos = cur.pos;
            let at = line_of(text, pos);
            cur.bump();

            // `@@` → literal `@`, never re-scanned.
            if cur.eat(b'@') {
                pass.out.push('@');
                continue;
            }

            let name = cur.take_while(Self::is_name_byte);

            // `@NAME@` — a variable.
            if cur.eat(b'@') {
                if name.is_empty() {
                    return Err(stray_at(text, pos, syntax));
                }
                match self.vars.get(name) {
                    Some(v) => {
                        pass.out.push_str(&v.canonical());
                        pass.reads.insert(name);
                    }
                    None => bail!("Unknown substitution variable @{name}@ on line {at}"),
                }
                continue;
            }

            // `@VAR-OR-DROP-LINE(NAME)@` — a variable whose empty value drops
            // its line (§6.1).
            if name == "VAR" && matches!(cur.peek(), Some(b'(') | Some(b'-')) {
                let (var, value) = self.var_drop_token(&mut cur, at)?;
                pass.reads.insert(var);
                pass.check_drop_line(pos, &DropToken::Var(var))?;
                if value.is_empty() {
                    pass.drops.insert(pass.line_at(pos));
                } else {
                    pass.out.push_str(&value.canonical());
                }
                continue;
            }

            // `@ENV(…)@` / `@KNOB(…)@` and their `-OPTIONAL` forms — the
            // computed tokens (§6.1).
            let source = match name {
                "ENV" => Some(Source::Env),
                "KNOB" => Some(Source::Knob),
                _ => None,
            };
            if let Some(source) = source
                && matches!(cur.peek(), Some(b'(') | Some(b'-'))
            {
                let computed = self.computed_token(&mut cur, at, source, env_lenient)?;
                if let Some(form) = &computed.drop_line {
                    pass.check_drop_line(pos, &DropToken::Computed(form))?;
                }
                match computed.value {
                    Some(value) => pass.out.push_str(&value),
                    None => {
                        pass.drops.insert(pass.line_at(pos));
                    }
                }
                continue;
            }

            return Err(stray_at(text, pos, syntax));
        }

        Ok(())
    }

    /// Parse one `@VAR-OR-DROP-LINE(NAME)@` token (§6.1) — `cur` sits right
    /// after the `VAR` word, `at` is the line the token opens on. Consumes
    /// through the closing `@` and returns the variable's name and value.
    fn var_drop_token<'t>(&self, cur: &mut Cursor<'t>, at: usize) -> Res<(&'t str, &VarValue)> {
        const FORM: &str = "VAR-OR-DROP-LINE";
        if !(cur.eat(b'-') && cur.eat_str("OR-DROP-LINE")) {
            bail!(
                "Malformed @VAR…@ token on line {at}: the only form is @{FORM}(NAME)@; \
                 use @NAME@ for a value that is never dropped"
            );
        }
        if !cur.eat(b'(') {
            bail!("Malformed @{FORM}(…)@ token on line {at}: expected '(' after {FORM}");
        }
        cur.skip_ws();
        let var = cur.take_while(Self::is_name_byte);
        if var.is_empty() {
            bail!("Malformed @{FORM}(NAME)@ token on line {at} (NAME must be UPPER_SNAKE)");
        }
        cur.skip_ws();
        if cur.peek() == Some(b',') {
            bail!("@{FORM}({var})@ on line {at} takes no default value");
        }
        if !cur.eat(b')') || !cur.eat(b'@') {
            bail!("Malformed @{FORM}({var}…)@ token on line {at}: expected ')@' to close it");
        }
        match self.vars.get(var) {
            Some(value) => Ok((var, value)),
            None => bail!("Unknown substitution variable @{var}@ in @{FORM}({var})@ on line {at}"),
        }
    }

    /// Parse and resolve one computed token (§6.1) — `cur` sits right after
    /// the `ENV`/`KNOB` word, `at` is the line the token opens on (for
    /// error messages). Consumes through the closing `@`. With
    /// `env_lenient` (see [`Self::check`]) an unset required `@ENV(…)@`
    /// expands empty instead of failing.
    fn computed_token(
        &self,
        cur: &mut Cursor<'_>,
        at: usize,
        source: Source,
        env_lenient: bool,
    ) -> Res<Computed> {
        let func = source.func();
        let mut optional = false;
        let mut drop_line = false;
        if cur.eat(b'-') {
            if cur.eat_str("OPTIONAL") {
                optional = true;
            } else if cur.eat_str("OR-DROP-LINE") {
                drop_line = true;
            } else {
                bail!(
                    "Malformed @{func}-…@ token on line {at}: the only suffixes are -OPTIONAL \
                     (@{func}-OPTIONAL(…)@) and -OR-DROP-LINE (@{func}-OR-DROP-LINE(…)@)"
                );
            }
        }
        let form = match (optional, drop_line) {
            (true, _) => format!("{func}-OPTIONAL"),
            (_, true) => format!("{func}-OR-DROP-LINE"),
            _ => func.to_owned(),
        };
        if !cur.eat(b'(') {
            bail!("Malformed @{form}(…)@ token on line {at}: expected '(' after {form}");
        }

        cur.skip_ws();
        let arg = cur.take_while(|b| source.is_arg_byte(b));
        source.check_arg(arg, at, &form)?;
        cur.skip_ws();

        let default = if cur.eat(b',') {
            if !optional {
                bail!(
                    "@{form}({arg})@ on line {at} takes no default value; use \
                     @{func}-OPTIONAL({arg}, …)@ for a default"
                );
            }
            cur.skip_ws();
            let d = parse_default(cur, at, &form, arg)?;
            cur.skip_ws();
            Some(d)
        } else {
            None
        };

        if !cur.eat(b')') || !cur.eat(b'@') {
            bail!("Malformed @{form}({arg}…)@ token on line {at}: expected ')@' to close it");
        }

        let value = match source {
            Source::Env => std::env::var(arg).ok(),
            Source::Knob => {
                let knobs = self.knobs.as_ref().ok_or_else(|| {
                    anyhow!(
                        "@{form}({arg})@ on line {at}: knob values are not available in this \
                         context; only scripts, optionlists and parfiles can read knobs"
                    )
                })?;
                knobs.get(arg).cloned()
            }
        };
        let value = match value.filter(|v| !v.is_empty()) {
            Some(v) => Some(v),
            None if optional => Some(default.unwrap_or_default()),
            None if env_lenient && source == Source::Env => Some(String::new()),
            None if drop_line => None,
            None => bail!("@{func}({arg})@: {} is unset or empty{}", source.what(arg), source.hint(arg)),
        };
        Ok(Computed { value, drop_line: drop_line.then_some(form) })
    }

    /// The JSON object handed to `.py` scripts on stdin: `vars` maps every
    /// variable to its canonical string; `typed` carries native ints/bools for
    /// the Int/Bool variables (§6.1 "Types"); `knobs` is the knob snapshot
    /// (empty when the context carries none).
    pub fn to_py_json(&self) -> serde_json::Value {
        let mut vars = serde_json::Map::new();
        let mut typed = serde_json::Map::new();
        for (name, value) in &self.vars {
            vars.insert(name.clone(), serde_json::Value::String(value.canonical()));
            match value {
                VarValue::Int(v) => {
                    typed.insert(name.clone(), serde_json::json!(v));
                }
                VarValue::Bool(b) => {
                    typed.insert(name.clone(), serde_json::json!(b));
                }
                VarValue::Str(_) => {}
            }
        }
        let knobs: serde_json::Map<String, serde_json::Value> = self
            .knobs
            .iter()
            .flatten()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect();
        serde_json::json!({ "vars": vars, "typed": typed, "knobs": knobs })
    }

    /// Run a `.py` script per the §6.1 calling convention and return its
    /// stdout. The variable set travels as JSON on stdin (keeping values out
    /// of the process table and argv limits); a non-zero exit is an error
    /// surfacing the script's stderr.
    pub fn run_py_script(&self, script: &Path) -> Res<String> {
        let body = std::fs::read_to_string(script)
            .with_context(|| format!("Failed to read Python script '{}'", script.display()))?;

        // The preamble + body run as one program from a temp file (stdin must
        // stay free for the JSON payload).
        let mut tmp = tempfile::NamedTempFile::with_suffix(".py")
            .context("Failed to create temporary file for Python script")?;
        tmp.write_all(PY_PREAMBLE.as_bytes())?;
        tmp.write_all(body.as_bytes())?;
        tmp.flush()?;

        let mut command = Command::new("python3");
        command
            .arg(tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::shell::trace_command(&command);
        let mut child = command
            .spawn()
            .with_context(|| format!("Failed to run python3 for '{}'", script.display()))?;

        child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Failed to open python3 stdin"))?
            .write_all(self.to_py_json().to_string().as_bytes())
            .with_context(|| format!("Failed to send variables to '{}'", script.display()))?;

        let output = child
            .wait_with_output()
            .with_context(|| format!("Failed to wait for python3 running '{}'", script.display()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // A `raise CactupError(...)` is the script refusing the run on
            // purpose (§6.1): report its message as the error, with no Python
            // wrapping — the user asked cactup for something this machine
            // cannot do, which is not a crash.
            if let Some((_, message)) = stderr.split_once(PY_ERROR_MARKER) {
                bail!("{} ('{}')", message.trim(), script.display());
            }
            bail!(
                "Python script '{}' exited unsuccessfully ({}):\n{}",
                script.display(),
                output.status,
                stderr.trim_end()
            );
        }

        String::from_utf8(output.stdout)
            .with_context(|| format!("'{}' produced non-UTF-8 output", script.display()))
    }
}

/// `source`, a Python program, without its comments: each `#` outside a
/// string, to the end of its line. Strings stay whole, triple-quoted ones
/// too, so a `#SBATCH` line in one is text, not a comment.
fn py_without_comments(source: &str) -> String {
    let b = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    // `source[kept..i]` is not copied yet. Every byte that this stops at is
    // ASCII, so each slice falls on a character boundary.
    let (mut i, mut kept) = (0, 0);
    // The open string's quote, and whether it is triple.
    let mut open: Option<(u8, bool)> = None;
    while i < b.len() {
        match open {
            None => match b[i] {
                b'#' => {
                    out.push_str(&source[kept..i]);
                    i = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n);
                    kept = i;
                    continue;
                }
                q @ (b'\'' | b'"') => {
                    let triple = b[i..].starts_with(&[q, q, q]);
                    open = Some((q, triple));
                    i += if triple { 3 } else { 1 };
                    continue;
                }
                _ => {}
            },
            Some((q, triple)) => {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if triple && b[i..].starts_with(&[q, q, q]) {
                    open = None;
                    i += 3;
                    continue;
                }
                // A one-line string ends at its quote, or at the end of a
                // line that leaves it open (an error Python would report).
                if !triple && (b[i] == q || b[i] == b'\n') {
                    open = None;
                }
            }
        }
        i += 1;
    }
    out.push_str(&source[kept..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> VarSet {
        let mut v = VarSet::new();
        v.set("NODES", 4u64);
        v.set("QUEUE", "checkpt");
        v.set("GPU", false);
        v
    }

    #[test]
    fn substitutes_tokens() {
        let out = vars().substitute("srun -N @NODES@ -p @QUEUE@ gpu=@GPU@", Syntax::Plain).unwrap();
        assert_eq!(out, "srun -N 4 -p checkpt gpu=0");
    }

    #[test]
    fn a_substitution_names_the_variables_that_it_read() {
        let mut v = vars();
        v.set("TASKS_PER_NODE", 3u64);
        v.set("GPUS_PER_NODE", 0u64);
        let text = "#SBATCH -N @NODES@\n\
                    #SBATCH --gres=gpu:@VAR-OR-DROP-LINE(GPUS_PER_NODE)@\n\
                    echo @@QUEUE@@ # @TASKS_PER_NODE@ in a comment is not read\n";
        let (out, reads) = v.substitute_reading(text, Syntax::Shell).unwrap();
        assert!(!out.contains("gres"), "the empty drop-line token still drops its line: {out}");
        assert_eq!(reads.into_iter().collect::<Vec<_>>(), ["GPUS_PER_NODE", "NODES"]);
        // `check` reads the same as the substitution would.
        let reads = v.check("-N @NODES@ -p @QUEUE@", Syntax::Plain).unwrap();
        assert_eq!(reads.into_iter().collect::<Vec<_>>(), ["NODES", "QUEUE"]);
    }

    #[test]
    fn a_py_script_reads_the_variables_spelled_in_its_code() {
        let mut v = vars();
        v.set("TASKS_PER_NODE", 3u64);
        v.set("CPUS_PER_NODE", 24u64);
        v.set("MAX_CPUS_PER_NODE", 48u64);
        let source = "# CPUS_PER_NODE, in a comment line, is not read\n\
                      mem = typed['MAX_CPUS_PER_NODE'] * 2  # nor CPUS_PER_NODE here\n\
                      print(f\"-N {NODES}\")\n\
                      x = NODESX + TASKS_PER_NODE_2\n";
        let reads = v.py_reads(source);
        // Whole words only: MAX_CPUS_PER_NODE is not CPUS_PER_NODE, and
        // NODESX is not NODES.
        assert_eq!(reads.into_iter().collect::<Vec<_>>(), ["MAX_CPUS_PER_NODE", "NODES"]);
        // A `#` in a string is text: directives in a triple-quoted string
        // are read, and so is a name after a quoted `#`.
        let source = "print(f\"\"\"#!/bin/bash\n\
                      #SBATCH --ntasks-per-node={TASKS_PER_NODE}\n\
                      \"\"\")\n\
                      tag = '#' + str(typed['CPUS_PER_NODE'])  # QUEUE\n";
        let reads = v.py_reads(source);
        assert_eq!(reads.into_iter().collect::<Vec<_>>(), ["CPUS_PER_NODE", "TASKS_PER_NODE"]);
    }

    #[test]
    fn double_at_escapes_and_never_rescans() {
        assert_eq!(vars().substitute("user@@host", Syntax::Plain).unwrap(), "user@host");
        assert_eq!(vars().substitute("@@NODES@@", Syntax::Plain).unwrap(), "@NODES@");
        assert_eq!(vars().substitute("@@@NODES@", Syntax::Plain).unwrap(), "@4");
    }

    #[test]
    fn unknown_token_and_stray_at_error() {
        assert!(vars().substitute("@QEUEUE@", Syntax::Plain).is_err());
        assert!(vars().substitute("a @ b", Syntax::Plain).is_err());
        assert!(vars().substitute("trailing@", Syntax::Plain).is_err());
        assert!(vars().substitute("@lower@", Syntax::Plain).is_err());
    }

    #[test]
    fn env_token_reads_the_environment() {
        // PATH is set and non-empty in any sane environment.
        let path = std::env::var("PATH").unwrap();
        assert_eq!(vars().substitute("p=@ENV(PATH)@!", Syntax::Plain).unwrap(), format!("p={path}!"));
        // Unset (and empty — same match arm) env vars are a hard error,
        // never an empty splice.
        let err =
            vars().substitute("@ENV(CACTUP_TEST_SURELY_UNSET)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("CACTUP_TEST_SURELY_UNSET"), "{err}");
        // Malformed forms are errors, not pass-through.
        assert!(vars().substitute("@ENV()@", Syntax::Plain).is_err());
        assert!(vars().substitute("@ENV(lower)@", Syntax::Plain).is_err());
        assert!(vars().substitute("@ENV(PATH@", Syntax::Plain).is_err());
        // Without parens, ENV is an ordinary (here unknown) variable.
        assert!(vars().substitute("@ENV@", Syntax::Plain).is_err());
    }

    #[test]
    fn comments_are_verbatim_per_syntax() {
        let v = vars();
        // Plain: nothing is a comment.
        assert!(v.substitute("a # b@c", Syntax::Plain).is_err());
        // Hash: `#` anywhere, no quoting.
        assert_eq!(
            v.substitute("X = \"@NODES@\" # me@here @@ @NODES@\nY = @QUEUE@", Syntax::Hash).unwrap(),
            "X = \"4\" # me@here @@ @NODES@\nY = checkpt"
        );
        // The error names the line.
        let err = v.substitute("X = 1\nY = a@b", Syntax::Hash).unwrap_err().to_string();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn shell_comments() {
        let v = vars();
        let sh = |t: &str| v.substitute(t, Syntax::Shell);
        // Shebang and `# ` comments are verbatim; directives are code.
        let script = "#!/bin/bash\n\
                      #SBATCH -N @NODES@\n\
                      # queue @QUEUE@, mail me@host, @@ stays\n\
                      #PBS -q @QUEUE@\n\
                      echo @NODES@ # trailing @ here\n\
                      x=@NODES@;# after semicolon @\n";
        assert_eq!(
            sh(script).unwrap(),
            "#!/bin/bash\n\
             #SBATCH -N 4\n\
             # queue @QUEUE@, mail me@host, @@ stays\n\
             #PBS -q checkpt\n\
             echo 4 # trailing @ here\n\
             x=4;# after semicolon @\n"
        );
        // Not comments: `#` inside quotes, mid-word, `$#`, escaped.
        assert_eq!(sh("echo \"# @NODES@\" '# @QUEUE@' a#@NODES@ $# \\# @NODES@").unwrap(),
                   "echo \"# 4\" '# checkpt' a#4 $# \\# 4");
        // A commented-out command is directive-shaped, so it is scanned and
        // the error says why.
        let err = sh("#module load foo@bar\n").unwrap_err().to_string();
        assert!(err.contains("line 1") && err.contains("scheduler directive"), "{err}");
        // Heredoc bodies are code, whatever they look like; the terminator
        // ends them and comments resume after.
        let script = "cat <<'EOS'\n# not a comment @NODES@ \"$@@\"\nEOS\n# comment @\n";
        assert_eq!(sh(script).unwrap(), "cat <<'EOS'\n# not a comment 4 \"$@\"\nEOS\n# comment @\n");
        let script = "cat <<-EOS # trailing @\n\t# body @NODES@\n\tEOS\n# done @\n";
        assert_eq!(sh(script).unwrap(), "cat <<-EOS # trailing @\n\t# body 4\n\tEOS\n# done @\n");
        // Two heredocs on one line, and a here-string that is not one.
        let script = "cat <<A <<B\n# @NODES@\nA\n# @NODES@\nB\ncat <<< '#' # c @\n";
        assert_eq!(sh(script).unwrap(), "cat <<A <<B\n# 4\nA\n# 4\nB\ncat <<< '#' # c @\n");
        // An unterminated heredoc runs to the end: still code.
        assert_eq!(sh("cat <<EOS\n# @NODES@\n").unwrap(), "cat <<EOS\n# 4\n");
        // A commented-out command with an unbalanced quote is scanned as
        // code but does not drag the rest of the file into a string.
        assert_eq!(sh("#echo \"@NODES@\n# me@host\n").unwrap(), "#echo \"4\n# me@host\n");
        assert_eq!(sh("#SBATCH -J '@QUEUE@\n# me@host\n").unwrap(), "#SBATCH -J 'checkpt\n# me@host\n");
    }

    #[test]
    fn parfile_comments() {
        let v = vars();
        let par = |t: &str| v.substitute(t, Syntax::Parfile);
        assert_eq!(
            par("# header me@host @@\nIO::out_dir = \"@QUEUE@#@NODES@\" # n=@NODES@ @\n").unwrap(),
            "# header me@host @@\nIO::out_dir = \"checkpt#4\" # n=@NODES@ @\n"
        );
        // Escaped quote keeps the string open.
        assert_eq!(par("x = \"a\\\"# @NODES@\" # @\n").unwrap(), "x = \"a\\\"# 4\" # @\n");
        // Inside a multi-line string, `#` on the first line is text, on
        // later lines a comment that ends at the newline or closing quote.
        let list = "ActiveThorns = \"# @NODES@\n  Carpet # driver me@host\n  IOUtil # last @\"\n# @\n";
        assert_eq!(par(list).unwrap(), "ActiveThorns = \"# 4\n  Carpet # driver me@host\n  IOUtil # last @\"\n# @\n");
        let list = "ActiveThorns = \"\n  Carpet # me@host\n  @QUEUE@\n\"";
        assert_eq!(par(list).unwrap(), "ActiveThorns = \"\n  Carpet # me@host\n  checkpt\n\"");
        // A stray `@` in code still errors, with its line.
        let err = par("# fine @\nx = a@b\n").unwrap_err().to_string();
        assert!(err.contains("line 2"), "{err}");
    }

    /// `vars()` plus a knob snapshot: one standard, one custom, one empty.
    fn vars_with_knobs() -> VarSet {
        let mut v = vars();
        let mut knobs = IndexMap::new();
        knobs.insert("allocation".to_owned(), "hpc_xxx".to_owned());
        knobs.insert("kadath-initial-data".to_owned(), "/scratch/id/bhns.info".to_owned());
        knobs.insert("email".to_owned(), String::new());
        v.set_knobs(knobs);
        v
    }

    #[test]
    fn env_optional_tolerates_unset() {
        let v = vars();
        let path = std::env::var("PATH").unwrap();
        // Set: identical to the required form, default ignored.
        assert_eq!(v.substitute("@ENV-OPTIONAL(PATH)@", Syntax::Plain).unwrap(), path);
        assert_eq!(v.substitute("@ENV-OPTIONAL(PATH, nope)@", Syntax::Plain).unwrap(), path);
        // Unset: empty, or the default.
        assert_eq!(v.substitute("[@ENV-OPTIONAL(CACTUP_TEST_SURELY_UNSET)@]", Syntax::Plain).unwrap(), "[]");
        assert_eq!(
            v.substitute("@ENV-OPTIONAL(CACTUP_TEST_SURELY_UNSET, fallback)@", Syntax::Plain).unwrap(),
            "fallback"
        );
        // Whitespace around the pieces is tolerated.
        assert_eq!(v.substitute("@ENV-OPTIONAL( CACTUP_TEST_SURELY_UNSET , 42 )@", Syntax::Plain).unwrap(), "42");
        // The required form takes no default — that would silently defeat it.
        let err = v.substitute("@ENV(CACTUP_TEST_SURELY_UNSET, x)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("takes no default"), "{err}");
        // Only -OPTIONAL is a suffix.
        assert!(v.substitute("@ENV-MAYBE(PATH)@", Syntax::Plain).is_err());
        assert!(v.substitute("@ENV-OPTIONAL PATH)@", Syntax::Plain).is_err());
        assert!(v.substitute("@ENV-OPTIONAL(PATH, x@", Syntax::Plain).is_err());
    }

    #[test]
    fn default_values_quoted_and_bare() {
        let v = vars();
        let t = |d: &str| v.substitute(&format!("@ENV-OPTIONAL(CACTUP_TEST_SURELY_UNSET, {d})@"), Syntax::Plain);
        // Quotes are dropped; either kind works and may hold anything.
        assert_eq!(t(r#""/path with spaces/x.info""#).unwrap(), "/path with spaces/x.info");
        assert_eq!(t("'a, b) c'").unwrap(), "a, b) c");
        assert_eq!(t(r#""it's""#).unwrap(), "it's");
        assert_eq!(t(r#""ünïcödé →""#).unwrap(), "ünïcödé →");
        // Escapes: \" \' \\ inside quotes; any other backslash is literal.
        assert_eq!(t(r#""say \"hi\"""#).unwrap(), r#"say "hi""#);
        assert_eq!(t(r#"'it\'s'"#).unwrap(), "it's");
        assert_eq!(t(r#""back\\slash""#).unwrap(), r"back\slash");
        assert_eq!(t(r#""tab\tkept""#).unwrap(), r"tab\tkept");
        // Empty default only in quotes.
        assert_eq!(t(r#""""#).unwrap(), "");
        let err = t("").unwrap_err().to_string();
        assert!(err.contains("empty default"), "{err}");
        // Bare: letters and digits only; anything else must be quoted, and
        // the error says which character tripped it.
        assert_eq!(t("abc123").unwrap(), "abc123");
        let err = t("foo bar").unwrap_err().to_string();
        assert!(err.contains("contains ' '") && err.contains("quote it"), "{err}");
        let err = t("/tmp/x").unwrap_err().to_string();
        assert!(err.contains("contains '/'"), "{err}");
        let err = t("a_b").unwrap_err().to_string();
        assert!(err.contains("contains '_'"), "{err}");
        // Unterminated quotes are an error, not a silent swallow.
        assert!(t(r#""open"#).is_err());
        assert!(t(r#""trailing\"#).is_err());
    }

    #[test]
    fn knob_tokens_read_the_snapshot() {
        let v = vars_with_knobs();
        assert_eq!(v.substitute("-A @KNOB(allocation)@", Syntax::Plain).unwrap(), "-A hpc_xxx");
        assert_eq!(
            v.substitute("f = \"@KNOB(kadath-initial-data)@\"", Syntax::Plain).unwrap(),
            "f = \"/scratch/id/bhns.info\""
        );
        // Unset or empty: the required form fails loudly, naming the fix.
        let err = v.substitute("@KNOB(mail)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("knob mail is unset or empty") && err.contains("-K mail=VALUE"), "{err}");
        let err = v.substitute("@KNOB(email)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("knob email is unset or empty"), "{err}");
        // -OPTIONAL: empty, or the default.
        assert_eq!(v.substitute("[@KNOB-OPTIONAL(mail)@]", Syntax::Plain).unwrap(), "[]");
        assert_eq!(v.substitute("@KNOB-OPTIONAL(email, \"a@@b\")@", Syntax::Plain).unwrap(), "a@@b");
        assert_eq!(v.substitute("@KNOB-OPTIONAL(allocation, other)@", Syntax::Plain).unwrap(), "hpc_xxx");
        // Knob names follow the kebab-case rules.
        assert!(v.substitute("@KNOB(Allocation)@", Syntax::Plain).is_err());
        assert!(v.substitute("@KNOB(-x)@", Syntax::Plain).is_err());
        assert!(v.substitute("@KNOB(x-)@", Syntax::Plain).is_err());
        assert!(v.substitute("@KNOB(1x)@", Syntax::Plain).is_err());
        assert!(v.substitute("@KNOB()@", Syntax::Plain).is_err());
        assert!(v.substitute("@KNOB(under_score)@", Syntax::Plain).is_err());
        // Without parens, KNOB is an ordinary (here unknown) variable.
        assert!(v.substitute("@KNOB@", Syntax::Plain).is_err());
        // A set without a snapshot cannot answer any KNOB token — not even
        // an optional one, which would otherwise quietly read as "unset".
        let err = vars().substitute("@KNOB-OPTIONAL(allocation, x)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("not available in this context"), "{err}");
    }

    #[test]
    fn the_mdbs_mail_line_follows_the_mail_knobs() {
        // The line the MDB's Slurm scripts carry: the mail knob decides
        // whether it is there, the mail-type knob what it asks for.
        let line = "#!/bin/sh\n\
                    #SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@\n\
                    exec run\n";
        let render = |knobs: &[(&str, &str)]| {
            let mut v = vars();
            v.set_knobs(knobs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect());
            v.substitute(line, Syntax::Shell).unwrap()
        };
        assert_eq!(
            render(&[("mail", "me@example.org")]),
            "#!/bin/sh\n#SBATCH --mail-type=ALL --mail-user=me@example.org\nexec run\n"
        );
        assert_eq!(
            render(&[("mail", "me@example.org"), ("mail-type", "END,FAIL")]),
            "#!/bin/sh\n#SBATCH --mail-type=END,FAIL --mail-user=me@example.org\nexec run\n"
        );
        // No address, or a blank one: no line, whatever the type.
        for knobs in [&[][..], &[("mail", "")], &[("mail", ""), ("mail-type", "END")]] {
            assert_eq!(render(knobs), "#!/bin/sh\nexec run\n", "{knobs:?}");
        }
    }

    #[test]
    fn drop_line_tokens_replace_or_remove_their_line() {
        let v = vars_with_knobs();
        let text = "#!/bin/sh\n#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@\n#SBATCH --mail-user=@KNOB-OR-DROP-LINE(email)@\nexec run\n";
        // Set: replaced as @KNOB(…)@ would be. Empty or unset: the line and
        // its newline are gone.
        assert_eq!(v.substitute(text, Syntax::Shell).unwrap(), "#!/bin/sh\n#SBATCH -A hpc_xxx\nexec run\n");
        assert_eq!(
            v.substitute("a\nb @KNOB-OR-DROP-LINE(mail)@\nc", Syntax::Hash).unwrap(),
            "a\nc",
            "an unset knob drops like an empty one"
        );
        // The last line, with no newline of its own.
        assert_eq!(v.substitute("a\nb @KNOB-OR-DROP-LINE(mail)@", Syntax::Shell).unwrap(), "a\n");
        assert_eq!(v.substitute("@KNOB-OR-DROP-LINE(mail)@\nrest\n", Syntax::Shell).unwrap(), "rest\n");
        // The ENV form, over the environment.
        let set = "CACTUP_TEST_DROP_SET";
        let unset = "CACTUP_TEST_DROP_UNSET";
        // SAFETY: the variables are this test's own, unique names.
        unsafe {
            std::env::set_var(set, "on");
            std::env::remove_var(unset);
        }
        assert_eq!(
            v.substitute(&format!("x=@ENV-OR-DROP-LINE({set})@\ny=@ENV-OR-DROP-LINE({unset})@\nz\n"), Syntax::Shell)
                .unwrap(),
            "x=on\nz\n"
        );
        // No snapshot at all is an error, as for @KNOB(…)@.
        assert!(vars().substitute("@KNOB-OR-DROP-LINE(allocation)@\n", Syntax::Shell).is_err());
        // A drop form takes no default.
        let err = v.substitute("@KNOB-OR-DROP-LINE(mail, x)@\n", Syntax::Shell).unwrap_err().to_string();
        assert!(err.contains("takes no default value"), "{err}");
        let err = v.substitute("@KNOB-OR-DROP(mail)@\n", Syntax::Shell).unwrap_err().to_string();
        assert!(err.contains("-OR-DROP-LINE"), "{err}");
    }

    #[test]
    fn one_empty_drop_token_drops_the_whole_line() {
        let v = vars_with_knobs();
        let text = "keep\n--a=@KNOB-OR-DROP-LINE(allocation)@ --b=@KNOB-OR-DROP-LINE(email)@\nend\n";
        assert_eq!(v.substitute(text, Syntax::Shell).unwrap(), "keep\nend\n");
        let text = "--a=@KNOB-OR-DROP-LINE(allocation)@ --b=@KNOB-OR-DROP-LINE(kadath-initial-data)@\n";
        assert_eq!(v.substitute(text, Syntax::Shell).unwrap(), "--a=hpc_xxx --b=/scratch/id/bhns.info\n");
    }

    #[test]
    fn a_dropped_line_still_scans_but_leaves_nothing() {
        let v = vars_with_knobs();
        // `@@` and other tokens on a dropped line are substituted and then
        // dropped with it; the lines around it are untouched.
        let text = "a=@NODES@ b=@@x\nmail @@ @NODES@ @KNOB(allocation)@ @KNOB-OR-DROP-LINE(email)@\nc=@@y\n";
        assert_eq!(v.substitute(text, Syntax::Shell).unwrap(), "a=4 b=@x\nc=@y\n");
        // A token on a dropped line is still checked: an unknown one fails.
        assert!(v.substitute("@NOPE@ @KNOB-OR-DROP-LINE(email)@\n", Syntax::Shell).is_err());
        // Several dropped lines in a row, and a value with newlines on a
        // kept line, which stays one source line.
        let mut v2 = v.clone();
        v2.set("ENV_SETUP", "module load a\nmodule load b");
        let text = "@ENV_SETUP@\nx @KNOB-OR-DROP-LINE(email)@\ny @KNOB-OR-DROP-LINE(mail)@\nend\n";
        assert_eq!(v2.substitute(text, Syntax::Shell).unwrap(), "module load a\nmodule load b\nend\n");
    }

    #[test]
    fn drop_line_tokens_have_no_place_in_a_single_value() {
        let v = vars_with_knobs();
        for text in ["@KNOB-OR-DROP-LINE(allocation)@", "@ENV-OR-DROP-LINE(HOME)@"] {
            let err = v.substitute(text, Syntax::Plain).unwrap_err().to_string();
            assert!(err.contains("no lines to drop"), "{err}");
        }
    }

    #[test]
    fn drop_line_tokens_refuse_a_continued_line() {
        let v = vars_with_knobs();
        // Set or not, the token may not sit on a line that a backslash
        // continues, nor on the line that continues one.
        for knob in ["allocation", "email"] {
            let ends = format!("srun -A @KNOB-OR-DROP-LINE({knob})@ \\\n  -n 4 exe\n");
            let err = v.substitute(&ends, Syntax::Shell).unwrap_err().to_string();
            assert!(err.contains("runs on into the next"), "{err}");
            let continues = format!("srun -n 4 \\\n  -A @KNOB-OR-DROP-LINE({knob})@ exe\n");
            let err = v.substitute(&continues, Syntax::Shell).unwrap_err().to_string();
            assert!(err.contains("continues line 1"), "{err}");
        }
        // An escaped backslash ends the line; one in a comment continues
        // nothing.
        assert_eq!(v.substitute("a \\\\\nb @KNOB-OR-DROP-LINE(email)@\n", Syntax::Shell).unwrap(), "a \\\\\n");
        assert_eq!(v.substitute("a # note \\\nb @KNOB-OR-DROP-LINE(email)@\n", Syntax::Shell).unwrap(), "a # note \\\n");
        // Optionlists continue with a backslash too; a parfile line inside a
        // string that spans lines is refused.
        assert!(v.substitute("X = a \\\n  @KNOB-OR-DROP-LINE(email)@\n", Syntax::Hash).is_err());
        let err = v
            .substitute("A::s = \"one\n@KNOB-OR-DROP-LINE(email)@\n\"\n", Syntax::Parfile)
            .unwrap_err()
            .to_string();
        assert!(err.contains("a string that spans lines"), "{err}");
        assert_eq!(
            v.substitute("A::s = \"one\"\nB::t = \"@KNOB-OR-DROP-LINE(email)@\"\n", Syntax::Parfile).unwrap(),
            "A::s = \"one\"\n"
        );
    }

    #[test]
    fn drop_line_tokens_have_no_place_in_a_single_command() {
        let v = vars_with_knobs();
        for text in ["sbatch -A @KNOB-OR-DROP-LINE(allocation)@ @SCRIPTFILE@", "make @KNOB-OR-DROP-LINE(email)@\n"] {
            let err = v.substitute(text, Syntax::ShellLine).unwrap_err().to_string();
            assert!(err.contains("a single command, with no lines to drop"), "{err}");
        }
        // Otherwise a command template is shell: comments stay verbatim.
        assert_eq!(v.substitute("make -j@NODES@ # @@x", Syntax::ShellLine).unwrap(), "make -j4 # @@x");
    }

    #[test]
    fn drop_line_tokens_refuse_lines_shell_ties_together() {
        let v = vars_with_knobs();
        let refused = |text: &str, why: &str| {
            for knob in ["allocation", "email"] {
                let text = text.replace("KNOB", &format!("@KNOB-OR-DROP-LINE({knob})@"));
                let err = v.substitute(&text, Syntax::Shell).unwrap_err().to_string();
                assert!(err.contains(why), "{text:?}: {err}");
            }
        };
        // A quoted string spanning lines, from either end.
        refused("cmd='srun -A KNOB\n -p gpu'\n", "runs on into the next");
        refused("cmd=\"srun\n -A KNOB\"\n", "continues line 1");
        refused("cmd=\"srun\n -A KNOB\n -p gpu\"\n", "runs on into the next");
        // A heredoc opener: its body follows.
        refused("cat <<EOF > KNOB\nbody\nEOF\n", "opens a heredoc");
        // A pipeline or list split after the operator.
        refused("cmd |\n grep KNOB\n", "continues line 1");
        refused("cmd &&\n echo KNOB\n", "continues line 1");
        refused("cmd ||\n echo KNOB\n", "continues line 1");
        refused("echo KNOB |\n grep x\n", "runs on into the next");
        // In an unquoted heredoc a backslash-newline still continues.
        refused("cat <<EOF\na \\\nKNOB\nEOF\n", "continues line 2");
        // A trailing `&` backgrounds a command: the next line is its own.
        assert_eq!(v.substitute("cmd &\nx @KNOB-OR-DROP-LINE(email)@\ny\n", Syntax::Shell).unwrap(), "cmd &\ny\n");
        // An operator in a comment is no operator.
        assert_eq!(v.substitute("cmd # a |\nx @KNOB-OR-DROP-LINE(email)@\n", Syntax::Shell).unwrap(), "cmd # a |\n");
    }

    #[test]
    fn drop_line_tokens_allow_lines_shell_keeps_apart() {
        let v = vars_with_knobs();
        // Inside a quoted heredoc a trailing backslash is literal text.
        assert_eq!(
            v.substitute("cat <<'EOF'\nliteral \\\n@KNOB-OR-DROP-LINE(email)@ x\nEOF\n", Syntax::Shell).unwrap(),
            "cat <<'EOF'\nliteral \\\nEOF\n"
        );
        // A heredoc body line is data: it may go, the first one included.
        assert_eq!(
            v.substitute("cat <<EOF\n@KNOB-OR-DROP-LINE(email)@\nkeep\nEOF\nnext\n", Syntax::Shell).unwrap(),
            "cat <<EOF\nkeep\nEOF\nnext\n"
        );
        // The scheduler does not continue a directive with a backslash, and
        // to the shell the directive is a comment.
        assert_eq!(
            v.substitute("#SBATCH --x=1 \\\n#SBATCH -A @KNOB-OR-DROP-LINE(email)@\nrun\n", Syntax::Shell).unwrap(),
            "#SBATCH --x=1 \\\nrun\n"
        );
        // A string closed on its own line ties nothing.
        assert_eq!(
            v.substitute("a='x y'\nb=\"@KNOB-OR-DROP-LINE(email)@\"\nc\n", Syntax::Shell).unwrap(),
            "a='x y'\nc\n"
        );
    }

    #[test]
    fn a_variables_drop_line_form_replaces_or_removes_its_line() {
        let mut v = vars();
        v.set("EXECHOST", "");
        v.set("CHAINED_JOB_ID", "4242");
        v.set("GPUS_PER_TASK", 0u64);
        let text = "#!/bin/sh\n\
                    #SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@\n\
                    #SBATCH --nodelist=@VAR-OR-DROP-LINE(EXECHOST)@ --exclusive\n\
                    #SBATCH --gpus-per-task=@VAR-OR-DROP-LINE(GPUS_PER_TASK)@\n\
                    #SBATCH -N @VAR-OR-DROP-LINE(NODES)@ -p @QUEUE@\n\
                    #SBATCH --gpu=@VAR-OR-DROP-LINE(GPU)@\n\
                    exec run\n";
        // Set: replaced as @NAME@ would be. An empty string, 0 or false: the
        // line and its newline are gone.
        assert_eq!(
            v.substitute(text, Syntax::Shell).unwrap(),
            "#!/bin/sh\n#SBATCH -d afterany:4242\n#SBATCH -N 4 -p checkpt\nexec run\n"
        );
        v.set("EXECHOST", "node7");
        v.set("CHAINED_JOB_ID", "");
        v.set("GPUS_PER_TASK", 2u64);
        v.set("GPU", true);
        assert_eq!(
            v.substitute(text, Syntax::Shell).unwrap(),
            "#!/bin/sh\n#SBATCH --nodelist=node7 --exclusive\n#SBATCH --gpus-per-task=2\n\
             #SBATCH -N 4 -p checkpt\n#SBATCH --gpu=1\nexec run\n"
        );
        // It mixes with the knob form; any one empty token drops the line.
        let mut k = vars_with_knobs();
        k.set("CHAINED_JOB_ID", "");
        assert_eq!(
            k.substitute("a\nb @KNOB-OR-DROP-LINE(allocation)@ @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@\nc\n", Syntax::Shell)
                .unwrap(),
            "a\nc\n"
        );
        // `check` drops as `substitute` does: there is no leniency for a
        // variable.
        assert!(v.check("x @VAR-OR-DROP-LINE(NODES)@\n", Syntax::Shell).is_ok());
    }

    #[test]
    fn a_variables_drop_line_form_is_checked_like_the_others() {
        let v = vars();
        // An unknown variable fails, set line or not.
        let err = v.substitute("@VAR-OR-DROP-LINE(NOPE)@\n", Syntax::Shell).unwrap_err().to_string();
        assert!(err.contains("Unknown substitution variable @NOPE@ in @VAR-OR-DROP-LINE(NOPE)@"), "{err}");
        // `-OR-DROP-LINE` is the only form of `VAR`.
        for text in ["@VAR(NODES)@\n", "@VAR-OPTIONAL(NODES)@\n", "@VAR-OR-DROP(NODES)@\n"] {
            let err = v.substitute(text, Syntax::Shell).unwrap_err().to_string();
            assert!(err.contains("the only form is @VAR-OR-DROP-LINE(NAME)@"), "{text:?}: {err}");
        }
        for (text, want) in [
            ("@VAR-OR-DROP-LINE@\n", "expected '(' after VAR-OR-DROP-LINE"),
            ("@VAR-OR-DROP-LINE()@\n", "NAME must be UPPER_SNAKE"),
            ("@VAR-OR-DROP-LINE(nodes)@\n", "NAME must be UPPER_SNAKE"),
            ("@VAR-OR-DROP-LINE(NODES, 1)@\n", "takes no default value"),
            ("@VAR-OR-DROP-LINE(NODES\n", "expected ')@' to close it"),
        ] {
            let err = v.substitute(text, Syntax::Shell).unwrap_err().to_string();
            assert!(err.contains(want), "{text:?}: {err}");
        }
        // Spaces inside the parentheses are fine, as in the other forms.
        assert_eq!(v.substitute("n=@VAR-OR-DROP-LINE( NODES )@\n", Syntax::Shell).unwrap(), "n=4\n");
        // `VAR` alone is no variable.
        let err = v.substitute("@VAR@\n", Syntax::Shell).unwrap_err().to_string();
        assert!(err.contains("Unknown substitution variable @VAR@"), "{err}");
        // No place in a single value or command, nor on a continued line.
        let err = v.substitute("@VAR-OR-DROP-LINE(QUEUE)@", Syntax::Plain).unwrap_err().to_string();
        assert!(
            err.contains("@VAR-OR-DROP-LINE(QUEUE)@ on line 1: this value has no lines to drop; use @QUEUE@"),
            "{err}"
        );
        let err = v.substitute("sbatch -p @VAR-OR-DROP-LINE(QUEUE)@", Syntax::ShellLine).unwrap_err().to_string();
        assert!(err.contains("a single command, with no lines to drop; use @QUEUE@"), "{err}");
        let err =
            v.substitute("srun -p @VAR-OR-DROP-LINE(QUEUE)@ \\\n  exe\n", Syntax::Shell).unwrap_err().to_string();
        assert!(err.contains("runs on into the next"), "{err}");
        // A comment is opaque to it too.
        let text = "# @VAR-OR-DROP-LINE(NOPE)@ @VAR-OR-DROP-LINE(GPU)@\n";
        assert_eq!(v.substitute(text, Syntax::Shell).unwrap(), text);
    }

    #[test]
    fn a_drop_line_token_in_a_comment_does_nothing() {
        let v = vars_with_knobs();
        let text = "# -A @KNOB-OR-DROP-LINE(email)@ stays\necho hi # @KNOB-OR-DROP-LINE(email)@\n";
        assert_eq!(v.substitute(text, Syntax::Shell).unwrap(), text);
        let text = "X = 1 # @KNOB-OR-DROP-LINE(email)@\n";
        assert_eq!(v.substitute(text, Syntax::Hash).unwrap(), text);
    }

    #[test]
    fn a_knobs_refusal_names_its_flag() {
        let v = vars_with_knobs();
        let err = v.substitute("@KNOB(mail)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("pass --mail VALUE or -K mail=VALUE"), "{err}");
        let err = v.substitute("@KNOB(mail-type)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("pass -M VALUE or -K mail-type=VALUE"), "{err}");
        let err = v.substitute("@KNOB(queue)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.contains("or pass -K queue=VALUE"), "{err}");
        // A retired knob names what replaced it, not how to set it.
        let err = v.substitute("@KNOB(user)@", Syntax::Plain).unwrap_err().to_string();
        assert!(err.ends_with("; the user knob is retired. cactup uses the login name of whoever runs it."), "{err}");
        let mut empty = VarSet::new();
        empty.set_knobs(IndexMap::new());
        let err = empty.substitute("-A @KNOB(allocation)@", Syntax::Shell).unwrap_err().to_string();
        assert!(err.contains("set it with `cactup knob allocation VALUE` or pass -a VALUE or -K allocation=VALUE"), "{err}");
    }

    #[test]
    fn check_is_substitute_minus_the_environment() {
        let v = vars_with_knobs();
        // An unset required ENV passes the check (the run-time environment
        // is not this one's) …
        v.check("x=@ENV(CACTUP_TEST_SURELY_UNSET)@ n=@NODES@", Syntax::Plain).unwrap();
        // … but every other failure is caught now.
        assert!(v.check("@KNOB(mail)@", Syntax::Plain).is_err());
        assert!(v.check("@NOPE@", Syntax::Plain).is_err());
        assert!(v.check("a @ b", Syntax::Plain).is_err());
        assert!(v.check("@ENV(lower)@", Syntax::Plain).is_err());
        assert!(v.check("@ENV-OPTIONAL(X, a b)@", Syntax::Plain).is_err());
        assert!(vars().check("@KNOB-OPTIONAL(mail)@", Syntax::Plain).is_err(), "no snapshot at all");
    }

    #[test]
    fn py_json_shape() {
        let json = vars().to_py_json();
        assert_eq!(json["vars"]["NODES"], "4");
        assert_eq!(json["typed"]["NODES"], 4);
        assert_eq!(json["typed"]["GPU"], false);
        assert!(json["typed"].get("QUEUE").is_none());
        // No snapshot → an empty knobs dict, never a missing key.
        assert_eq!(json["knobs"], serde_json::json!({}));
        let json = vars_with_knobs().to_py_json();
        assert_eq!(json["knobs"]["allocation"], "hpc_xxx");
        assert_eq!(json["knobs"]["kadath-initial-data"], "/scratch/id/bhns.info");
    }

    #[test]
    fn py_script_sees_knobs() {
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 not found; skipping");
            return;
        }
        let mut f = tempfile::NamedTempFile::with_suffix(".py").unwrap();
        writeln!(
            f,
            "print(knobs['allocation'], knob('kadath-initial-data'), knob('mail', 'none'), \
             repr(knob('email', '')))"
        )
        .unwrap();
        f.flush().unwrap();
        let out = vars_with_knobs().run_py_script(f.path()).unwrap();
        assert_eq!(out.trim(), "hpc_xxx /scratch/id/bhns.info none ''");
        // A required knob that is unset refuses the run like @KNOB(name)@.
        let mut f = tempfile::NamedTempFile::with_suffix(".py").unwrap();
        writeln!(f, "print(knob('mail'))").unwrap();
        f.flush().unwrap();
        let err = vars_with_knobs().run_py_script(f.path()).unwrap_err().to_string();
        assert!(err.starts_with("knob mail is unset or empty"), "{err}");
        assert!(!err.contains("Traceback"), "{err}");
    }

    #[test]
    fn runs_py_variant() {
        // Skip gracefully where python3 isn't available.
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 not found; skipping");
            return;
        }
        let mut f = tempfile::NamedTempFile::with_suffix(".py").unwrap();
        writeln!(f, "print(f\"N={{NODES}} n={{typed['NODES'] + 1}} q={{QUEUE}}\")").unwrap();
        f.flush().unwrap();
        let out = vars().run_py_script(f.path()).unwrap();
        assert_eq!(out.trim(), "N=4 n=5 q=checkpt");
    }

    #[test]
    fn py_script_can_refuse_the_run() {
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 not found; skipping");
            return;
        }
        // A deliberate refusal reaches the user as its own message — no
        // traceback, no "exited unsuccessfully" wrapper.
        let mut f = tempfile::NamedTempFile::with_suffix(".py").unwrap();
        writeln!(f, "raise CactupError(f\"queue {{QUEUE}} allows at most 2 nodes, got {{NODES}}\")").unwrap();
        f.flush().unwrap();
        let err = vars().run_py_script(f.path()).unwrap_err().to_string();
        assert!(err.starts_with("queue checkpt allows at most 2 nodes, got 4"), "{err}");
        assert!(!err.contains("Traceback"), "{err}");

        // Multi-line messages survive intact — a refusal usually wants to say
        // what to do instead.
        let mut f = tempfile::NamedTempFile::with_suffix(".py").unwrap();
        writeln!(f, "raise CactupError('no good\\ntry --tpn 1')").unwrap();
        f.flush().unwrap();
        let err = vars().run_py_script(f.path()).unwrap_err().to_string();
        assert!(err.contains("no good\ntry --tpn 1"), "{err}");

        // A genuine bug is NOT a refusal: it keeps its traceback, so a typo in
        // a submitscript is debuggable rather than disguised as a policy error.
        let mut f = tempfile::NamedTempFile::with_suffix(".py").unwrap();
        writeln!(f, "print(NO_SUCH_VARIABLE)").unwrap();
        f.flush().unwrap();
        let err = vars().run_py_script(f.path()).unwrap_err().to_string();
        assert!(err.contains("Traceback") && err.contains("NameError"), "{err}");
    }
}

