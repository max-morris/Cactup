//! CLI surface (spec §3). Global flags + the full command tree; topology
//! flags per §8.5, compute-node flags per §8.3.1, restart flags per §8.8.

use crate::walltime::Walltime;
use clap::{ArgAction, Parser, Subcommand};
use std::ffi::OsString;
use std::path::PathBuf;

// §5.1
/// One `-K NAME=VALUE` knob override, validated at parse time: the name must
/// be a knob identifier and, for a standard knob, the value must pass that
/// knob's own validation. `value` is the stored form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KnobOverride {
    pub name: String,
    pub value: String,
}

/// clap adapter for `-K`: `NAME=VALUE` (the `NAME VALUE` spelling is folded
/// into this form by [`normalize_knob_args`] before clap sees it).
fn parse_knob_override(s: &str) -> Result<KnobOverride, String> {
    let Some((name, value)) = s.split_once('=') else {
        return Err(format!(
            "expected NAME=VALUE (or NAME VALUE), got \"{s}\"; e.g. -K allocation=hpc_xxx"
        ));
    };
    let value = crate::database::knob_stored_form(name, value).map_err(|e| e.to_string())?;
    Ok(KnobOverride { name: name.to_owned(), value })
}

/// A flag cactup once accepted and has since renamed. Retired flags are never
/// declared to clap, so no help text, completion, or "did you mean" can
/// mention them; `retired_flag_notice` catches them on the raw arguments
/// before clap parses anything, so the user gets the rename notice whatever
/// else is wrong with the line. Keep these indefinitely — at least one user
/// still types `--variant` from habit.
struct RetiredFlag {
    /// The exact subcommand path the flag was accepted under. `build` alone
    /// is the bare `cactup build [<name>]`; `build run`/`build submit` are
    /// listed separately, so `build log --variant` stays an ordinary error.
    path: &'static [&'static str],
    flag: &'static str,
    retirement: Retirement,
}

enum Retirement {
    /// Renamed: the notice rewrites the flag to its new spelling.
    Renamed(&'static str),
    /// Removed with nothing in its place: the notice says why and drops the
    /// flag (and its value) from the suggested command.
    Removed(&'static str),
}

const RETIRED_FLAGS: &[RetiredFlag] = &[
    RetiredFlag { path: &["build"], flag: "--variant", retirement: Retirement::Renamed("--flavor") },
    RetiredFlag { path: &["build", "run"], flag: "--variant", retirement: Retirement::Renamed("--flavor") },
    RetiredFlag { path: &["build", "submit"], flag: "--variant", retirement: Retirement::Renamed("--flavor") },
    RetiredFlag { path: &["test", "run"], flag: "--variant", retirement: Retirement::Removed(TEST_SCRIPTS_BY_QUEUE) },
    RetiredFlag { path: &["test", "submit"], flag: "--variant", retirement: Retirement::Removed(TEST_SCRIPTS_BY_QUEUE) },
    RetiredFlag { path: &["machine", "show"], flag: "--variants", retirement: Retirement::Renamed("--flavors") },
];

const TEST_SCRIPTS_BY_QUEUE: &str =
    "the queue now picks the test scripts; choose a different queue with -q";

/// The rename notice for a retired flag on this command line, if any: the
/// command line rewritten with the replacement, for the user to re-run.
/// `args` includes the program name, as `std::env::args_os` yields it.
pub(crate) fn retired_flag_notice(args: &[OsString]) -> Option<String> {
    use clap::CommandFactory;
    let args: Vec<String> = args.iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let before_passthrough = &args[..end];

    // The subcommand path, found the way clap finds it: walk the command
    // tree, skipping flags (and the value of each that takes one, by the
    // definitions of the command reached so far — global flags included, as
    // they may sit at any level) and descending while a word names a
    // subcommand. The first word that does not is a positional, so the path
    // ends there.
    let root = Args::command();
    let takes_value = |cmd: &clap::Command, token: &str| {
        cmd.get_arguments().chain(root.get_arguments()).any(|a| {
            a.get_action().takes_values()
                && (a.get_long().is_some_and(|l| token == format!("--{l}"))
                    || a.get_short().is_some_and(|c| token == format!("-{c}")))
        })
    };
    let mut path: Vec<&str> = Vec::new();
    let mut cmd = &root;
    let mut i = 0;
    while i < before_passthrough.len() {
        let token = before_passthrough[i].as_str();
        if token.starts_with('-') {
            i += if takes_value(cmd, token) { 2 } else { 1 };
            continue;
        }
        match cmd.find_subcommand(token) {
            Some(sub) => {
                path.push(sub.get_name());
                cmd = sub;
                i += 1;
            }
            None => break,
        }
    }

    let retired = RETIRED_FLAGS.iter().find(|r| {
        r.path == path.as_slice()
            && before_passthrough.iter().any(|a| a == r.flag || a.starts_with(&format!("{}=", r.flag)))
    })?;

    let mut rewritten = vec!["cactup".to_owned()];
    let mut k = 0;
    while k < args.len() {
        let a = &args[k];
        let spelled = k < end && a == retired.flag;
        let joined = k < end && a.starts_with(&format!("{}=", retired.flag));
        match &retired.retirement {
            Retirement::Renamed(new) if spelled => rewritten.push(new.to_string()),
            Retirement::Renamed(new) if joined => {
                rewritten.push(shell_quote(&format!("{new}{}", &a[retired.flag.len()..])))
            }
            // A removed flag goes, and so does its value when it was given
            // as the next word.
            Retirement::Removed(_) if spelled => {
                if args.get(k + 1).is_some_and(|v| k + 1 < end && !v.starts_with('-')) {
                    k += 1;
                }
            }
            Retirement::Removed(_) if joined => {}
            _ => rewritten.push(shell_quote(a)),
        }
        k += 1;
    }
    let what = match &retired.retirement {
        Retirement::Renamed(new) => format!("{} has been renamed {new}", retired.flag),
        Retirement::Removed(why) => format!("{} has been removed: {why}", retired.flag),
    };
    Some(format!("{what}. Run instead:\n  {}", rewritten.join(" ")))
}

/// Single-quote `s` for a shell when it holds anything but plain word
/// characters, so a rewritten command line can be pasted back as-is.
fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_=./:,@+%".contains(c));
    if plain { s.to_owned() } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

/// Fold the two-token spelling of a knob override — `-K NAME VALUE`,
/// `-KNAME VALUE`, `--knob NAME VALUE` — into the one-token `-K NAME=VALUE`
/// clap parses. A `NAME` that already carries `=` is left alone, as is
/// everything after a bare `--`. Non-UTF-8 arguments pass through untouched.
pub(crate) fn normalize_knob_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut out = Vec::new();
    let mut args = args.into_iter().peekable();
    let mut passthrough = false;
    while let Some(arg) = args.next() {
        if passthrough {
            out.push(arg);
            continue;
        }
        let Some(s) = arg.to_str() else {
            out.push(arg);
            continue;
        };
        if s == "--" {
            passthrough = true;
            out.push(arg);
            continue;
        }
        // The flag and its NAME may be one token (`-Kfoo`) or two (`-K foo`,
        // `--knob foo`); either way, a NAME without `=` takes the next
        // token as its VALUE.
        let (prefix, name) = if s == "-K" || s == "--knob" {
            match args.peek().and_then(|n| n.to_str()) {
                Some(n) if !n.contains('=') && !n.starts_with('-') => {
                    let name = args.next().expect("peeked");
                    (format!("{s} "), name.to_str().expect("checked utf-8").to_owned())
                }
                _ => {
                    out.push(arg);
                    continue;
                }
            }
        } else if let Some(name) = s.strip_prefix("-K").filter(|n| !n.is_empty() && !n.contains('=')) {
            ("-K".to_owned(), name.to_owned())
        } else {
            out.push(arg);
            continue;
        };
        let Some(value) = args.peek().and_then(|v| v.to_str()).filter(|v| !v.starts_with('-')) else {
            // No value to pair with: hand clap the pieces and let it complain.
            match prefix.strip_suffix(' ') {
                Some(flag) => {
                    out.push(flag.into());
                    out.push(name.into());
                }
                None => out.push(format!("{prefix}{name}").into()),
            }
            continue;
        };
        let value = value.to_owned();
        args.next();
        match prefix.strip_suffix(' ') {
            Some(flag) => {
                out.push(flag.into());
                out.push(format!("{name}={value}").into());
            }
            None => out.push(format!("{prefix}{name}={value}").into()),
        }
    }
    out
}

// §8.5
/// clap adapter for the canonical walltime grammar.
fn parse_walltime(s: &str) -> Result<Walltime, String> {
    Walltime::parse(s).map_err(|e| e.to_string())
}

// §7.6
/// `-j` / `--make-jobs` value: an explicit count, or `max` for "all threads
/// available in whatever universe/context the build runs in". `Max` is
/// resolved at build time (as a shell `$(nproc)`) so it reflects the wrapped
/// build context — e.g. an `srun`/`singularity` allocation — not the login node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MakeJobs {
    Count(u32),
    Max,
}

impl std::fmt::Display for MakeJobs {
    /// The `-j` word that parses back to this value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MakeJobs::Count(n) => write!(f, "{n}"),
            MakeJobs::Max => f.write_str("max"),
        }
    }
}

/// clap adapter for `-j`: a positive integer or the word `max`.
fn parse_make_jobs(s: &str) -> Result<MakeJobs, String> {
    if s.eq_ignore_ascii_case("max") {
        return Ok(MakeJobs::Max);
    }
    match s.parse::<u32>() {
        Ok(n) if n >= 1 => Ok(MakeJobs::Count(n)),
        _ => Err(format!("expected a positive integer or \"max\", got \"{s}\"")),
    }
}

#[derive(Parser, Debug)]
#[command(name = "cactup")]
#[command(version = crate::build_info::LONG_VERSION)]
#[command(about = "The best way to install Cactus", long_about = None)]
pub(crate) struct Args {
    #[clap(flatten, next_help_heading = "Global options")]
    pub globals: GlobalOpts,
    #[clap(subcommand)]
    pub command: Commands,
}

impl Args {
    /// This command's knob overlay (§5.1): every `-K NAME=VALUE`, plus the
    /// topology flags that are shorthand for one: `-a ACCOUNT` for `-K
    /// allocation=ACCOUNT`, `--mail` for `-K mail=`, `-M` for `-K
    /// mail-type=`. Both spellings are equally explicit, so a command that
    /// gives both with different values is refused before anything happens;
    /// the same value given both ways is fine.
    pub fn knob_overlay(&self) -> anyhow::Result<indexmap::IndexMap<String, String>> {
        let mut overlay: indexmap::IndexMap<String, String> =
            self.globals.knob.iter().map(|k| (k.name.clone(), k.value.clone())).collect();
        let Some(topology) = self.command.topology() else { return Ok(overlay) };
        // The long flags: `cactup import` spells `--allocation` only that way.
        for (flag, knob, value) in [
            ("allocation", "allocation", &topology.allocation),
            ("mail", "mail", &topology.mail),
            ("mail-type", "mail-type", &topology.mail_type),
        ] {
            let Some(value) = value.as_deref() else { continue };
            match overlay.get(knob) {
                Some(other) if other != value => anyhow::bail!(
                    "--{flag} {value} and -K {knob}={other} disagree; give the {knob} knob one way"
                ),
                _ => {
                    overlay.insert(knob.to_owned(), value.to_owned());
                }
            }
        }
        Ok(overlay)
    }
}

#[derive(clap::Args, Debug, Clone)]
pub(crate) struct GlobalOpts {
    // In the order of the help: what is used most comes first.
    /// Show more detail
    #[clap(short, long, global = true)]
    pub verbose: bool,
    /// Use this installation instead of the active one
    #[clap(short = 'I', long, global = true, value_name = "NAME")]
    pub installation: Option<String>,
    // §5.1
    /// Set a knob for this command only (repeatable)
    #[clap(
        short = 'K',
        long = "knob",
        global = true,
        value_name = "NAME=VALUE",
        value_parser = parse_knob_override,
        action = ArgAction::Append
    )]
    pub knob: Vec<KnobOverride>,
    // §4.3
    /// Use this machine instead of detecting one
    #[clap(long, global = true, value_name = "NAME")]
    pub machine: Option<String>,
    // §4.3
    /// Detect the machine for this hostname
    #[clap(long, global = true, value_name = "NAME")]
    pub hostname: Option<String>,
    // §2.2
    /// Use this machine database
    #[clap(long, global = true, value_name = "DIR")]
    pub mdb_path: Option<PathBuf>,
    /// Read Einstein Toolkit releases from this repository
    #[clap(
        long,
        global = true,
        value_name = "URL",
        default_value = "https://bitbucket.org/einsteintoolkit/manifest.git",
        hide_default_value = true
    )]
    pub manifest_url: String,
    /// Print every shell command run by cactup
    #[clap(long, global = true)]
    pub trace: bool,
    /// Accept untrusted and unreviewed code without asking
    #[clap(long, global = true)]
    pub risky_allow_untrusted_artifacts: bool,
    // §2.6
    /// Skip all HTTPS certificate validation (insecure)
    #[clap(long, global = true)]
    pub no_validate_certs: bool,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Commands {
    /// List Einstein Toolkit releases
    Releases {
        #[clap(short, long, help = "List all releases, not only the newest")]
        all: bool,
    },
    /// List installations (same as `inst list`)
    List,
    /// Show the active installation, config, and machine
    Show,
    /// Set the active installation (same as `inst use`)
    Use {
        #[clap(value_name = "NAME", help = "Installation to activate")]
        alias: String,
    },
    /// Install a Cactus release, stack, or thornlist
    Install(InstallArgs),
    // §8.9
    /// Reproduce a .sim file
    ///
    /// Installs its sources, builds them, and creates the simulation.
    // `-a` is `--alias` here, as in `install`: the flattened TOPOLOGY
    // allocation keeps its long form only.
    #[command(mut_arg("allocation", |a| a.short(None)))]
    Import(ImportArgs),
    // §8.13
    /// Bundle downloads for a machine without internet access
    #[clap(subcommand)]
    Bundle(BundleCommand),
    // §8.11
    /// Add Cactarium packages
    Add {
        /// Packages to add: owner/name[/Thorn][@version|#commit]
        #[clap(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Replace a repo already in the thornlist
        #[clap(long)]
        replace: bool,
        /// Overwrite hand edits to the thornlist
        #[clap(short, long)]
        force: bool,
        /// Move installed packages to the versions needed
        #[clap(long)]
        upgrade: bool,
        /// Move every package to its newest version
        #[clap(long)]
        upgrade_all: bool,
        /// Add only these packages, without dependencies
        #[clap(long)]
        no_deps: bool,
        /// Ignore claims of a package (repeatable)
        #[clap(long, value_name = "OWNER/PKG[:KIND:TARGET]", action = ArgAction::Append)]
        ignore_claim: Vec<String>,
        /// Do not ask for confirmation
        #[clap(short, long, alias = "no-prompt")]
        yes: bool,
        /// Show the plan and change nothing
        #[clap(long)]
        dry_run: bool,
    },
    // §8.11
    /// Remove packages added with `cactup add`
    ///
    /// Restores the repos replaced by them, and removes the dependencies that
    /// nothing else needs.
    Remove {
        /// Packages to remove: owner/name
        #[clap(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Overwrite hand edits to the thornlist
        #[clap(short, long)]
        force: bool,
        /// Remove only the packages named, without checking dependents
        #[clap(long)]
        no_deps: bool,
        /// Do not ask for confirmation
        #[clap(short, long, alias = "no-prompt")]
        yes: bool,
        /// Show the plan and change nothing
        #[clap(long)]
        dry_run: bool,
    },
    // §4.4 of the dependency plan
    /// Inspect and correct package claims
    ///
    /// A claim is what a package says about another: a dependency, an
    /// incompatibility, or a fork.
    #[clap(subcommand)]
    Claims(ClaimsCommand),
    // Plan §4.7
    /// Write or register a cactarium.toml
    #[clap(subcommand)]
    Package(PackageCommand),
    // §8.10
    /// Write or publish a Cactarium stack
    #[clap(subcommand)]
    Stack(StackCommand),
    // §8.10
    /// Ask Cactarium to check for new releases
    Refresh {
        /// Package or stack: owner/name
        target: String,
    },
    // §8.10
    /// Submit downloads to Cactarium for review
    #[clap(subcommand)]
    Download(DownloadCommand),
    // §8.10
    /// Store a Cactarium API token
    ///
    /// Create one on the settings page of Cactarium.
    Login {
        /// Token to store (default: ask for it)
        #[clap(long, value_name = "TOKEN")]
        token: Option<String>,
    },
    /// Manage installations
    ///
    /// An installation is a Cactus tree with its configs and simulations. Make one with `cactup install`.
    ///
    /// `cactup installation` is the same command.
    #[clap(subcommand, visible_alias = "installation")]
    Inst(InstallationCommand),
    // §7
    /// Manage configs
    ///
    /// A config is one build of Cactus, with its own thornlist and options.
    /// Make one with `cactup build`.
    #[clap(subcommand)]
    Config(ConfigCommand),
    /// Build a config, or manage builds
    ///
    /// Without a verb, builds here or submits to the queue, as the machine
    /// prefers.
    #[command(args_conflicts_with_subcommands = true)]
    Build {
        #[clap(flatten)]
        start: Box<BuildStartArgs>,
        #[clap(subcommand)]
        command: Option<BuildCommand>,
    },
    // §8
    /// Create, run, and manage simulations
    #[clap(subcommand)]
    Sim(SimCommand),
    // §11
    /// Run thorn test suites
    #[clap(subcommand)]
    Test(TestCommand),
    // §5
    /// Print or set default values
    ///
    /// Create a custom knob with -c. Scripts, optionlists, and parfiles read one
    /// as @KNOB(name)@.
    #[command(args_conflicts_with_subcommands = true)]
    Knob {
        /// Knob to print or set (default: print all)
        name: Option<String>,
        /// Value to set (default: print the knob)
        value: Option<String>,
        /// Create a custom knob
        #[clap(short, long)]
        custom: bool,
        #[clap(subcommand)]
        command: Option<KnobCommand>,
    },
    // §4
    /// Manage machine definitions
    #[clap(subcommand)]
    Machine(MachineCommand),
    // §16, §5
    /// Print a piece of cactup wisdom
    ///
    /// Knobs:
    ///   wisdom-frequency  after a command: off, rare, normal, chatty, or always
    ///   wisdom-kind       relevant (cactup tips only) or all
    #[clap(verbatim_doc_comment)]
    Wisdom,
    // §18.5
    /// Inspect and clean the build cache
    ///
    /// Knobs:
    ///   build-cache           serve: reuse compiled objects, off: do not
    ///   build-cache-home      directory of the cache
    ///   build-cache-relocate  yes, or no: share only within a config
    ///   build-cache-size      a build reports a cache larger than this
    #[clap(verbatim_doc_comment)]
    #[clap(subcommand)]
    Cache(CacheCommand),
    // §17, §5
    /// Update cactup and its machine database
    ///
    /// A cactup built from source does not update itself.
    ///
    /// Knobs:
    ///   autoupdate  auto, notify, or off
    ///   update-url  where builds are published
    ///   mdb-url     git repository of the machine database
    #[clap(verbatim_doc_comment)]
    Update {
        /// Only report the installed and published builds
        #[clap(long, conflicts_with = "prune")]
        check: bool,
        /// Also remove builds retired over 30 days ago, even if a job needs one
        #[clap(long)]
        prune: bool,
        // §17.4: what cactup-init.sh runs from the offline archive.
        /// Only install the machine database in this git repository.
        #[clap(long, value_name = "DIR", hide = true, conflicts_with_all = ["check", "prune"])]
        mdb_from: Option<PathBuf>,
    },
}

// §5
#[derive(Subcommand, Debug)]
pub(crate) enum KnobCommand {
    /// Delete a custom knob, or reset a standard one
    Delete {
        /// Knob to delete or reset
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum InstallationCommand {
    /// List installations
    List,
    /// Show an installation
    Show {
        /// Installation to show (default: the active one)
        #[clap(value_name = "NAME")]
        alias: Option<String>,
    },
    /// Set the active installation
    Use {
        /// Installation to activate
        #[clap(value_name = "NAME")]
        alias: String,
    },
    /// Update the sources, or move to another release
    Refetch(RefetchArgs),
    /// Show source changes since the last fetch
    Delta {
        /// Installation to inspect (default: the active one)
        #[clap(value_name = "NAME")]
        alias: Option<String>,
    },
    // §3.1
    /// Delete an installation with its configs and builds
    ///
    /// Keeps simulation and test output.
    Delete {
        /// Installation to delete
        #[clap(value_name = "NAME")]
        alias: String,
        /// Do not ask, and delete even while a build is running
        #[clap(short, long)]
        force: bool,
    },
    // §3.1
    /// Copy an installation
    ///
    /// Configs, builds, simulations, and test runs are not copied.
    Cp {
        /// Installation to copy
        source: String,
        /// Name of the copy
        #[clap(value_name = "NAME")]
        new_name: String,
        /// Directory to copy into (default: one named NAME in install-home)
        #[clap(long, value_name = "DIR")]
        install_prefix: Option<String>,
        /// Link to the files of the source instead of copying them
        #[clap(short, long)]
        symbolic: bool,
    },
    // §3.1
    /// Replace a symbolic copy's links with real files
    Reify {
        /// The symbolic copy
        #[clap(value_name = "NAME")]
        alias: String,
        /// Files and directories to convert (default: everything)
        #[clap(value_name = "PATH")]
        paths: Vec<std::path::PathBuf>,
    },
}

#[derive(clap::Args, Debug)]
pub(crate) struct RefetchArgs {
    /// Thornlist file to fetch (default: the installation's own)
    pub thornlist: Option<PathBuf>,
    /// Release or stack to move to (see `cactup releases`)
    #[clap(long, value_name = "RELEASE", conflicts_with = "thornlist")]
    pub release: Option<String>,
    /// Do not ask, and overwrite local changes and thornlist edits
    #[clap(short, long)]
    pub force: bool,
    /// Overwrite local changes in every repo (a backup is kept)
    #[clap(long)]
    pub overwrite_modified: bool,
    /// Overwrite local changes in these repos or thorns (repeatable)
    #[clap(long, value_name = "NAMES")]
    pub overwrite: Vec<String>,
    /// Discard hand edits to the thornlist (a backup is kept)
    #[clap(long)]
    pub replace_thornlist: bool,
    /// Remove repos and thorn links no longer in the thornlist
    #[clap(long)]
    pub prune: bool,
    /// Print only the number of skipped repos
    #[clap(long)]
    pub quiet: bool,
    /// The old name of `--quiet`: works, and [`Commands::silent_means`] says so.
    #[clap(short, long, hide = true)]
    pub silent: bool,
    /// Show what would happen and change nothing
    #[clap(short = 'n', long, conflicts_with_all = ["quiet", "silent"])]
    pub dry_run: bool,
    /// Set by `import --in-place` of a bundle, as `install`'s is.
    #[clap(skip)]
    pub bundle: Option<std::sync::Arc<crate::bundle::Bundle>>,
}

impl RefetchArgs {
    /// Whether `--quiet` was given, by either name.
    pub fn quiet(&self) -> bool {
        self.quiet || self.silent
    }
}

#[derive(clap::Args, Debug)]
pub(crate) struct InstallArgs {
    /// Release, `master`, owner/stack[@version], or bundle (default: the newest release)
    pub release: Option<String>,
    #[clap(long, value_name = "FILE", conflicts_with = "release", help = "Install this thornlist instead of a release")]
    pub thornlist: Option<PathBuf>,
    // §8.9
    #[clap(long, value_name = "FILE", conflicts_with_all = ["release", "thornlist"], help = "Install the sources pinned by this .sim file")]
    pub simfile: Option<PathBuf>,
    #[clap(short, long, value_name = "NAME", help = "Name of the installation (default: the release's name)")]
    pub alias: Option<String>,
    /// Use defaults instead of asking
    #[clap(long)]
    pub no_prompt: bool,
    /// The old name of `--no-prompt`: works, and [`Commands::silent_means`] says so.
    #[clap(short, long, hide = true)]
    pub silent: bool,
    #[clap(long, value_name = "DIR", help = "Directory to install in")]
    pub install_prefix: Option<String>,
    #[clap(long, help = "Do not create a symlink")]
    pub no_symlink: bool,
    #[clap(long, value_name = "DIR", help = "Directory for the symlink (default: your home directory)")]
    pub symlink_prefix: Option<String>,
    #[clap(long, value_name = "NAME", help = "Name of the symlink (default: the source tree's, e.g. Cactus)")]
    pub symlink_name: Option<String>,
    /// Set by `import`, which settles the .sim's inputs before installing: the
    /// install then has no inputs left to point out.
    #[clap(skip)]
    pub inputs_settled: bool,
    /// The bundle to take sources from: set by `import` of one, and by
    /// `install` itself.
    #[clap(skip)]
    pub bundle: Option<std::sync::Arc<crate::bundle::Bundle>>,
}

impl InstallArgs {
    /// Whether `--no-prompt` was given, by either name.
    pub fn no_prompt(&self) -> bool {
        self.no_prompt || self.silent
    }
}

// §4.8
/// `--universe U | --no-universe`, shared by build/submit/run commands.
#[derive(clap::Args, Debug, Clone, Default)]
pub(crate) struct UniverseFlags {
    // §4.8
    /// Run inside this universe (see `cactup machine show`)
    #[clap(long, value_name = "UNIVERSE", conflicts_with = "no_universe")]
    pub universe: Option<String>,
    /// Run outside any universe
    #[clap(long)]
    pub no_universe: bool,
}

impl UniverseFlags {
    /// These flags as the command line that parses back to them.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(u) = &self.universe {
            args.extend(["--universe".to_owned(), u.clone()]);
        }
        if self.no_universe {
            args.push("--no-universe".to_owned());
        }
        args
    }
}

/// For what is declared after a `#[clap(flatten, next_help_heading = …)]` in
/// the same struct, or in one that flattens it: the heading would hold for it
/// too.
const NO_HEADING: Option<&str> = None;

// §8.5
/// The TOPOLOGY flag set, shared by `sim submit/run` and `test run/submit`.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct TopologyFlags {
    /// Account to charge (default: the allocation knob)
    #[clap(short, long, value_name = "ACCOUNT")]
    pub allocation: Option<String>,
    /// Queue (default: the queue or build-queue knob, else the machine's)
    #[clap(short, long, value_name = "QUEUE")]
    pub queue: Option<String>,
    /// Notification address (default: the mail knob)
    #[clap(short, long, value_name = "ADDRESS")]
    pub mail: Option<String>,
    /// Notification type, in the scheduler's words (e.g. END,FAIL)
    #[clap(short = 'M', long, value_name = "TYPE")]
    pub mail_type: Option<String>,
    /// Nodes (default: as many as the tasks need, else 1)
    #[clap(short, long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub nodes: Option<u32>,
    /// Total tasks (MPI ranks; default: fill the nodes, or 2 for tests)
    #[clap(short = 'T', long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub tasks: Option<u32>,
    /// Tasks per node (default: fill the node)
    #[clap(short, long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub tpn: Option<u32>,
    /// CPUs (threads) per task (default: the machine's, else 1)
    #[clap(short, long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub cpus: Option<u32>,
    /// Use GPUs (default: if the queue has them)
    #[clap(short, long)]
    pub gpu: bool,
    /// GPUs per task (default: the machine's, else 1)
    #[clap(short = 'G', long, value_name = "N")]
    pub gpus_per_task: Option<u32>,
    /// Job name (default: named for the simulation, build, or test run)
    // `-J` (not `-j`): `-j`/`--make-jobs` already claims `-j` in `BuildOpts`,
    // which `build`'s subcommands flatten alongside this struct — `-J` is
    // SLURM's own spelling for a job name, and free across this CLI.
    #[clap(short = 'J', long, value_name = "NAME")]
    pub job_name: Option<String>,
    // §8.8
    /// Total walltime (default: the queue's limit)
    #[clap(short, long, value_name = "[D-]H:M:S", value_parser = parse_walltime)]
    pub wall_time: Option<Walltime>,
    /// File for stdout
    #[clap(short, long, value_name = "FILE")]
    pub out: Option<String>,
    /// File for stderr
    #[clap(short, long, value_name = "FILE")]
    pub err: Option<String>,
}

impl TopologyFlags {
    /// These flags as the command line that parses back to them (long
    /// forms, so it reads the same under `import`, where `-a` is `--alias`).
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut add = |flag: &str, value: Option<String>| {
            if let Some(value) = value {
                args.extend([format!("--{flag}"), value]);
            }
        };
        add("allocation", self.allocation.clone());
        add("queue", self.queue.clone());
        add("mail", self.mail.clone());
        add("mail-type", self.mail_type.clone());
        add("nodes", self.nodes.map(|n| n.to_string()));
        add("tasks", self.tasks.map(|n| n.to_string()));
        add("tpn", self.tpn.map(|n| n.to_string()));
        add("cpus", self.cpus.map(|n| n.to_string()));
        add("gpus-per-task", self.gpus_per_task.map(|n| n.to_string()));
        add("job-name", self.job_name.clone());
        add("wall-time", self.wall_time.map(|w| w.canonical()));
        add("out", self.out.clone());
        add("err", self.err.clone());
        if self.gpu {
            args.push("--gpu".to_owned());
        }
        args
    }

    /// The flags given here, by their long names, in the order of the help.
    fn given(&self) -> Vec<&'static str> {
        // Every field, so that a new flag cannot be left out.
        let TopologyFlags {
            allocation,
            queue,
            mail,
            mail_type,
            nodes,
            tasks,
            tpn,
            cpus,
            gpu,
            gpus_per_task,
            job_name,
            wall_time,
            out,
            err,
        } = self;
        let flags = [
            ("--allocation", allocation.is_some()),
            ("--queue", queue.is_some()),
            ("--mail", mail.is_some()),
            ("--mail-type", mail_type.is_some()),
            ("--nodes", nodes.is_some()),
            ("--tasks", tasks.is_some()),
            ("--tpn", tpn.is_some()),
            ("--cpus", cpus.is_some()),
            ("--gpu", *gpu),
            ("--gpus-per-task", gpus_per_task.is_some()),
            ("--job-name", job_name.is_some()),
            ("--wall-time", wall_time.is_some()),
            ("--out", out.is_some()),
            ("--err", err.is_some()),
        ];
        flags.into_iter().filter(|(_, given)| *given).map(|(flag, _)| flag).collect()
    }

    /// For a simulation or a test that runs here (§8.4): drop the flags that
    /// only a queued job has a use for, and return the warning to print when
    /// one was given. The output goes to the terminal and to the default
    /// files, which are where `sim log` and `test log` look. The job name
    /// stays: a parfile or a run script may read `@JOB_NAME@`.
    pub fn run_here(&mut self) -> Option<String> {
        let mut given = self.given();
        given.retain(|flag| FILE_FLAGS.contains(flag));
        (self.out, self.err) = (None, None);
        ignored_in_the_foreground(&given)
    }

    /// The warnings to print for a build (§7.9). One that runs `here` reads
    /// none of these flags; a queued one reads all but the files, since every
    /// build writes the `build.out` and `build.err` of its attempt.
    pub fn build_warnings(&self, here: bool) -> Vec<String> {
        let mut given = self.given();
        given.retain(|flag| !KNOB_FLAGS.contains(flag));
        let (files, rest): (Vec<&str>, Vec<&str>) = given.into_iter().partition(|flag| FILE_FLAGS.contains(flag));
        let files = (!files.is_empty()).then(|| format!("Warning: ignored by builds: {}", files.join(", ")));
        let rest = if here { ignored_in_the_foreground(&rest) } else { None };
        files.into_iter().chain(rest).collect()
    }
}

/// The flags that stand for a knob, wherever they are given (§5.1).
const KNOB_FLAGS: [&str; 3] = ["--allocation", "--mail", "--mail-type"];

/// The flags that name the files of a job's output: read by nothing in a
/// simulation or a test that runs here, nor in any build.
const FILE_FLAGS: [&str; 2] = ["--out", "--err"];

fn ignored_in_the_foreground(flags: &[&str]) -> Option<String> {
    (!flags.is_empty()).then(|| format!("Warning: ignored in the foreground: {}", flags.join(", ")))
}

// §7.1, §7.6, §7.7
/// Build flags for `cactup build`.
#[derive(clap::Args, Debug)]
pub(crate) struct BuildOpts {
    #[clap(flatten)]
    pub flags: BuildFlagArgs,
    // §7.4
    /// Rebuild a config that was built for another machine
    #[clap(long)]
    pub ignore_machine: bool,
    /// Use this thornlist (default: the one of the last build)
    #[clap(long, value_name = "FILE")]
    pub thornlist: Option<PathBuf>,
    #[clap(flatten)]
    pub universe: UniverseFlags,
}

// §7.6, §8.9
/// What to build and how: the flags that `cactup build` and `cactup import`
/// share. A new build flag goes here, unless it makes no sense for an import
/// (the thornlist is the .sim's).
#[derive(clap::Args, Debug, Clone, Default)]
pub(crate) struct BuildFlagArgs {
    /// Rebuild from scratch
    #[clap(short, long)]
    pub force: bool,
    // §4.4
    /// Flavor to build (see `cactup machine show --flavors`)
    #[clap(long, value_name = "FLAVOR")]
    pub flavor: Option<String>,
    // §4.4, §7.8
    /// Use this optionlist instead of a flavor
    #[clap(long, value_name = "FILE", conflicts_with = "flavor")]
    pub optionlist: Option<PathBuf>,
    /// Debug build (off: --no-debug)
    #[clap(long, overrides_with_all = ["debug", "no_debug"])]
    pub debug: bool,
    #[clap(long = "no-debug", hide = true, overrides_with_all = ["debug", "no_debug"])]
    pub no_debug: bool,
    /// Optimized build, the default (off: --no-optimize)
    #[clap(long, overrides_with_all = ["optimize", "no_optimize"])]
    pub optimize: bool,
    #[clap(long = "no-optimize", hide = true, overrides_with_all = ["optimize", "no_optimize"])]
    pub no_optimize: bool,
    /// Set UNSAFE=yes (off: --no-unsafe)
    #[clap(long = "unsafe", overrides_with_all = ["unsafe_build", "no_unsafe_build"])]
    pub unsafe_build: bool,
    #[clap(long = "no-unsafe", hide = true, overrides_with_all = ["unsafe_build", "no_unsafe_build"])]
    pub no_unsafe_build: bool,
    /// Profiling build (off: --no-profile)
    #[clap(long, overrides_with_all = ["profile", "no_profile"])]
    pub profile: bool,
    #[clap(long = "no-profile", hide = true, overrides_with_all = ["profile", "no_profile"])]
    pub no_profile: bool,
    // §7.8
    /// Configure again, then build what changed
    #[clap(long)]
    pub reconfig: bool,
    /// Clean the config before building
    #[clap(long)]
    pub clean: bool,
    // §7.6
    /// Parallel make jobs (default: the machine's make-jobs, else 1)
    #[clap(long, short = 'j', value_name = "N|max", value_parser = parse_make_jobs)]
    pub make_jobs: Option<MakeJobs>,
    // §7.7
    /// Use this executable instead of building one
    #[clap(long, alias = "virtual", value_name = "FILE")]
    pub virtual_executable: Option<PathBuf>,
}

// §7.6
/// The build flags kept by a config. Each argument overrides itself and its
/// opposite, so that the last one on the line counts, and at most one of a
/// pair is set. `None`: neither was given.
impl BuildFlagArgs {
    pub fn debug(&self) -> Option<bool> {
        chosen(self.debug, self.no_debug)
    }
    pub fn optimize(&self) -> Option<bool> {
        chosen(self.optimize, self.no_optimize)
    }
    pub fn unsafe_build(&self) -> Option<bool> {
        chosen(self.unsafe_build, self.no_unsafe_build)
    }
    pub fn profile(&self) -> Option<bool> {
        chosen(self.profile, self.no_profile)
    }
}

fn chosen(on: bool, off: bool) -> Option<bool> {
    (on || off).then_some(on)
}

#[cfg(test)]
impl BuildOpts {
    /// An all-defaults instance for unit tests (clap normally builds these).
    pub(crate) fn default_for_tests() -> BuildOpts {
        BuildOpts {
            flags: BuildFlagArgs::default(),
            ignore_machine: false,
            thornlist: None,
            universe: UniverseFlags { universe: None, no_universe: false },
        }
    }
}

// §7, §8.3.1
/// Shared surface of the bare `cactup build`, `build run`, and `build submit`.
#[derive(clap::Args, Debug)]
pub(crate) struct BuildStartArgs {
    /// Config to build (default: the active config)
    #[clap(value_name = "CONFIG")]
    pub name: Option<String>,
    #[clap(flatten)]
    pub opts: BuildOpts,
    #[clap(flatten, next_help_heading = "Job options (queued builds)")]
    pub topology: TopologyFlags,
    // §8.3.1
    /// Config directory, for compute-node runs (requires --attempt-id).
    #[clap(long, value_name = "PATH", requires = "attempt_id", help_heading = NO_HEADING, hide = true)]
    pub config_dir: Option<PathBuf>,
    /// Build attempt to run, for compute-node runs (requires --config-dir).
    #[clap(long, value_name = "N", requires = "config_dir", help_heading = NO_HEADING, hide = true)]
    pub attempt_id: Option<u32>,
    // §7.9. Lives here rather than on `BuildSubmitArgs` so the bare `cactup
    // build` — which only decides between running and submitting once it has
    // read the MDB — can accept it too. `build run` accepts it as far as clap
    // is concerned and then rejects it by hand, which is what lets the error
    // say *why* there was no queue wait to do.
    /// Wait for the queued build to finish
    #[clap(long, help_heading = NO_HEADING)]
    pub block: bool,
}

#[derive(clap::Args, Debug)]
pub(crate) struct BuildSubmitArgs {
    #[clap(flatten)]
    pub start: BuildStartArgs,
    /// Print the build's output until it finishes
    // Conflicts with --block rather than composing with it: on a machine that
    // declares [scheduler].blocking-submit the submit command holds the
    // terminal for the whole build, so there is nothing to stream alongside
    // it. A flag pair whose combinability depends on the MDB entry is worse
    // than one that simply never combines — and `--follow` already waits.
    #[clap(long, conflicts_with = "block", help_heading = NO_HEADING)]
    pub follow: bool,
}

impl Commands {
    // §3
    /// What the deprecated `--silent` stands for on this command, when given.
    pub fn silent_means(&self) -> Option<&'static str> {
        let (silent, new) = match self {
            Commands::Install(args) => (args.silent, "--no-prompt"),
            Commands::Machine(MachineCommand::Create { silent, .. }) => (*silent, "--no-prompt"),
            Commands::Inst(InstallationCommand::Refetch(args)) => (args.silent, "--quiet"),
            Commands::Sim(SimCommand::Submit(args)) => (args.silent, "--quiet"),
            Commands::Sim(SimCommand::Run(args)) => (args.start.silent, "--quiet"),
            Commands::Test(TestCommand::Run(args) | TestCommand::Submit(args)) => (args.silent, "--quiet"),
            _ => return None,
        };
        silent.then_some(new)
    }

    // §3
    /// Whether the command was told not to ask: by `--no-prompt` or `--yes`.
    pub fn asks_nothing(&self) -> bool {
        match self {
            Commands::Install(args) => args.no_prompt(),
            Commands::Machine(MachineCommand::Create { no_prompt, silent, .. }) => *no_prompt || *silent,
            Commands::Add { yes, .. } | Commands::Remove { yes, .. } => *yes,
            Commands::Import(args) => args.yes,
            Commands::Bundle(BundleCommand::Import(args)) => args.yes,
            Commands::Sim(SimCommand::Export(args)) => args.describe.yes,
            Commands::Sim(SimCommand::Pack(args)) => args.describe.yes,
            _ => false,
        }
    }

    /// The TOPOLOGY flags (§8.5) of a command that takes them.
    pub fn topology(&self) -> Option<&TopologyFlags> {
        match self {
            Commands::Build { start, command: None } => Some(&start.topology),
            Commands::Build { command: Some(BuildCommand::Run(start)), .. } => Some(&start.topology),
            Commands::Build { command: Some(BuildCommand::Submit(submit)), .. } => Some(&submit.start.topology),
            Commands::Sim(SimCommand::Submit(start)) => Some(&start.topology),
            Commands::Sim(SimCommand::Run(run)) => Some(&run.start.topology),
            Commands::Test(TestCommand::Run(start) | TestCommand::Submit(start)) => Some(&start.topology),
            // What import passes to the `sim submit`/`sim run` it starts.
            Commands::Import(args) => Some(&args.topology),
            _ => None,
        }
    }
}

#[derive(Subcommand, Debug)]
pub(crate) enum BuildCommand {
    /// Build here
    Run(BuildStartArgs),
    /// Submit a build to the queue
    Submit(BuildSubmitArgs),
    /// List builds
    List {
        #[clap(long, help = "Show more about each attempt")]
        long: bool,
        #[clap(long, help = "List the builds of every installation")]
        all: bool,
    },
    /// Show a config's newest build
    Show {
        /// Config to inspect (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
        #[clap(long, help = "Show more about each attempt")]
        long: bool,
    },
    /// Print a build's output
    Log {
        /// Config to inspect (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
        #[clap(short, long, conflicts_with_all = ["follow_out", "follow_err"], help = "Follow stdout and stderr side by side")]
        follow: bool,
        #[clap(short = 'o', long, conflicts_with = "follow_err", help = "Follow stdout only")]
        follow_out: bool,
        #[clap(short = 'e', long, help = "Follow stderr only")]
        follow_err: bool,
    },
    /// Stop a running or queued build
    Stop {
        /// Config whose build to stop (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
        #[clap(short, long, help = "Kill the build instead of stopping it gracefully")]
        force: bool,
    },
    /// Remove old build attempts
    Prune {
        /// Config whose attempts to remove (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
        #[clap(long, value_name = "N", help = "Newest attempts to keep (default: 10)")]
        keep: Option<u32>,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum CacheCommand {
    /// Summarize a build's compiles, or compare two builds
    ///
    /// Needs a build made with the knob build-cache set to record.
    ///
    ///   cactup -K build-cache=record build sim
    ///   cactup cache report sim
    ///   cactup cache report sim --against sim-debug
    #[clap(verbatim_doc_comment)]
    Report {
        /// Config whose build to report on (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
        /// Attempt to report on (default: the newest recorded)
        #[clap(long, value_name = "N")]
        attempt: Option<u32>,
        /// Compare with this config (default: the same one)
        #[clap(long, value_name = "CONFIG")]
        against: Option<String>,
        /// Compare with this installation (default: the same one)
        #[clap(long, value_name = "NAME")]
        against_installation: Option<String>,
        /// Compare with this attempt (default: the newest other one)
        #[clap(long, value_name = "N")]
        against_attempt: Option<u32>,
        /// Also list each compile not served by the other build, and why
        #[clap(long)]
        long: bool,
    },
    /// Explain why compiles miss the build cache
    ///
    /// Compiles small probes and runs make to read the make files. Builds nothing.
    #[clap(verbatim_doc_comment)]
    Doctor {
        /// Config to look at (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
        /// Attempt to look at (default: the newest that used the cache)
        #[clap(long, value_name = "N")]
        attempt: Option<u32>,
    },
    /// Show what the build cache holds
    Stats,
    /// Remove unused objects from the build cache
    ///
    ///   cactup cache gc --unused-for 60d
    ///   cactup cache gc --unused-for 30d --to-size 200G --dry-run
    #[clap(verbatim_doc_comment)]
    Gc {
        /// Remove objects unused for this long (e.g. 60d)
        #[clap(long, value_name = "AGE")]
        unused_for: Option<String>,
        /// Remove the least recently used until this size is reached (e.g. 200G)
        #[clap(long, value_name = "SIZE")]
        to_size: Option<String>,
        /// Show what would be removed and change nothing
        #[clap(long)]
        dry_run: bool,
    },
    /// Read every object in the build cache and remove the damaged ones
    Verify,
    /// List or remove inputs downloaded by `cactup import`
    Inputs {
        /// Remove them all, even those that a simulation still reads
        #[clap(long)]
        clear: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum ConfigCommand {
    /// List configs
    List,
    /// Show a config
    Show {
        /// Config to show (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
    },
    /// Set the active config
    Use {
        /// Config to activate
        #[clap(value_name = "CONFIG")]
        name: String,
    },
    // §7.1
    /// Delete a config and its build
    Delete {
        /// Config to delete
        #[clap(value_name = "CONFIG")]
        name: String,
        #[clap(short, long, help = "Delete even if simulations, test runs, or a running build use it")]
        force: bool,
    },
    /// Show source changes since a config was built
    Delta {
        /// Config to inspect (default: the active config)
        #[clap(value_name = "CONFIG")]
        name: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum ClaimsCommand {
    /// Show the overrides and the any-of choices
    List,
    /// Check the installed packages against each other's claims
    ///
    /// Fails if it finds a problem.
    Check,
    /// Change or remove a claim override
    #[command(args_conflicts_with_subcommands = true, arg_required_else_help = true)]
    Override {
        /// Remove the override with this key (see `cactup claims list`)
        #[clap(long, value_name = "KEY")]
        remove: Option<String>,
        #[clap(subcommand)]
        action: Option<OverrideAction>,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum OverrideAction {
    /// Drop a claim: a dependency, incompatible-with, or fork-of
    ///
    ///   cactup claims override drop max/foo:incompatible-with:et/bar
    #[clap(verbatim_doc_comment)]
    Drop {
        /// Claim to drop
        #[clap(value_name = "OWNER/PKG:KIND:TARGET")]
        claim: String,
        /// Reason, shown by `cactup claims list`
        #[clap(long)]
        note: Option<String>,
    },
    /// Add a dependency that the package's manifest lacks
    ///
    ///   cactup claims override add max/foo --dependency et/carpet --needs CarpetSlab
    #[clap(verbatim_doc_comment)]
    Add {
        /// Package that depends
        #[clap(value_name = "OWNER/PKG")]
        package: String,
        /// Package needed by it
        #[clap(long, value_name = "OWNER/PKG[@RANGE]")]
        dependency: String,
        /// Thorns needed, separated by commas
        #[clap(long, required = true, value_delimiter = ',', value_name = "A,B")]
        needs: Vec<String>,
        /// Thorns that need them (default: all)
        #[clap(long, value_delimiter = ',', value_name = "T,U")]
        needed_by: Vec<String>,
    },
    /// Add thorns to a dependency's needs
    ///
    ///   cactup claims override needs max/foo:dependency:et/bar Loop
    #[clap(verbatim_doc_comment)]
    Needs {
        /// Dependency to change
        #[clap(value_name = "OWNER/PKG:dependency:TARGET")]
        claim: String,
        /// Thorns to add to it
        #[clap(required = true, value_name = "THORN")]
        thorns: Vec<String>,
    },
    /// Let one package stand in for another
    ///
    /// Its version is not checked. local:NAME is an unregistered repo.
    ///
    ///   cactup claims override satisfies max/carpet-mp et/carpet
    ///   cactup claims override satisfies local:carpetx et/carpetx
    #[clap(verbatim_doc_comment)]
    Satisfies {
        /// Package or repo that stands in
        #[clap(value_name = "OWNER/PKG|local:NAME")]
        by: String,
        /// Package replaced by it
        #[clap(value_name = "OWNER/PKG")]
        target: String,
    },
}

// Plan §4.7
#[derive(Subcommand, Debug)]
pub(crate) enum PackageCommand {
    /// Write a cactarium.toml for a repo of the installation
    ///
    /// What cactup cannot decide becomes a TODO comment.
    Init(PackageInitArgs),
}

/// `cactup package init`.
#[derive(clap::Args, Debug)]
pub(crate) struct PackageInitArgs {
    /// Repo under repos/ (default: the one of the current directory)
    pub repo: Option<String>,
    /// Name of the package (default: the repo's name, lowercased)
    #[clap(long, conflicts_with = "publish")]
    pub name: Option<String>,
    /// Owner: you or one of your organizations (default: you)
    #[clap(long, value_name = "OWNER")]
    pub owner: Option<String>,
    /// Depend on exactly the versions in the build (=X.Y.Z, not ~X.Y.Z)
    #[clap(long, conflicts_with = "publish")]
    pub exact: bool,
    /// Overwrite an existing cactarium.toml
    #[clap(short, long, conflicts_with = "publish")]
    pub force: bool,
    /// Register the newest pushed release tag with Cactarium, write nothing
    #[clap(long)]
    pub publish: bool,
}

// §8.10
#[derive(Subcommand, Debug)]
pub(crate) enum StackCommand {
    /// Write a cactarium-stack.toml for the installation
    ///
    /// Refused while a repo has uncommitted or unpushed changes.
    Init(StackInitArgs),
    /// Publish a stack release to Cactarium
    Publish {
        /// The stack's cactarium-stack.toml
        #[clap(value_name = "FILE")]
        definition: PathBuf,
        /// Stack to publish it as
        #[clap(value_name = "OWNER/NAME")]
        target: String,
        /// Version of the release: X.Y.Z, or track:X.Y.Z
        #[clap(long, value_name = "VERSION")]
        version: String,
        /// The thornlist named in the definition, if it names one
        #[clap(long, value_name = "FILE")]
        thornlist: Option<PathBuf>,
    },
}

/// `cactup stack init`.
#[derive(clap::Args, Debug)]
pub(crate) struct StackInitArgs {
    /// Directory to write it in (default: the current one)
    pub dir: Option<PathBuf>,
    /// Name of the stack (default: the installation's, lowercased)
    #[clap(long, conflicts_with = "publish")]
    pub name: Option<String>,
    /// Owner (default: you; with --publish, the first one in the file)
    #[clap(long, value_name = "OWNER")]
    pub owner: Option<String>,
    /// Overwrite existing files
    #[clap(short, long, conflicts_with = "publish")]
    pub force: bool,
    /// Publish the cactarium-stack.toml found there, write nothing
    #[clap(long, requires = "version")]
    pub publish: bool,
    /// Version to publish: X.Y.Z, or track:X.Y.Z
    #[clap(long, value_name = "VERSION", requires = "publish")]
    pub version: Option<String>,
}

/// `cactup download`.
// §8.10, plan §6 S9
#[derive(Subcommand, Debug)]
pub(crate) enum DownloadCommand {
    /// Submit a download to Cactarium for review
    ///
    /// Downloads the file once to compute its SHA-256.
    Submit {
        /// URL of the file
        url: String,
        /// What the file is and why to trust it, for the reviewer
        #[clap(long, value_name = "TEXT")]
        note: Option<String>,
    },
}

/// `cactup bundle`: one subcommand per command that can then use the bundle.
// §8.13
#[derive(Subcommand, Debug)]
pub(crate) enum BundleCommand {
    /// Bundle everything downloaded by `cactup import`
    ///
    /// Give the file to `cactup import` on the other machine.
    Import(BundleImportArgs),
    /// Bundle everything downloaded by `cactup install`
    ///
    /// Give the file to `cactup install` on the other machine.
    Install(BundleInstallArgs),
}

/// `cactup bundle install`.
// §8.13
#[derive(clap::Args, Debug)]
pub(crate) struct BundleInstallArgs {
    /// Release, `master`, or owner/stack[@version] (default: the newest release)
    pub release: Option<String>,
    /// Bundle this thornlist instead of a release
    #[clap(long, value_name = "FILE", conflicts_with = "release")]
    pub thornlist: Option<PathBuf>,
    /// File to write (default: NAME.th.gz in the current directory)
    #[clap(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Overwrite the file if it exists
    #[clap(short, long)]
    pub force: bool,
}

/// `cactup bundle import`.
// §8.13
#[derive(clap::Args, Debug)]
pub(crate) struct BundleImportArgs {
    /// .sim file, or Cactarium sim: owner/name[/sim][@version]
    #[clap(value_name = "FILE|SIM")]
    pub simfile: PathBuf,
    /// File to write (default: NAME-VERSION.sim.gz in the current directory)
    #[clap(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Leave the sources out
    #[clap(long)]
    pub no_sources: bool,
    /// Overwrite the file if it exists
    #[clap(short, long)]
    pub force: bool,
    /// Download large inputs without asking
    #[clap(short, long, alias = "no-prompt")]
    pub yes: bool,
}

/// `cactup import`.
// §8.9
#[derive(clap::Args, Debug)]
pub(crate) struct ImportArgs {
    /// .sim file, bundle, or Cactarium sim: owner/name[/sim][@version]
    #[clap(value_name = "FILE|SIM")]
    pub simfile: PathBuf,
    /// Name of the new installation (default: the .sim's name)
    #[clap(short, long, value_name = "NAME")]
    pub alias: Option<String>,
    /// Install the sources even if an installation has them already
    #[clap(long, conflicts_with = "in_place")]
    pub new_installation: bool,
    /// Import into the active installation (or -I), replacing its thornlist
    #[clap(long, conflicts_with_all = ["alias", "install_prefix", "no_symlink"])]
    pub in_place: bool,
    /// Name of the config to build (default: the .sim's name)
    #[clap(long, value_name = "NAME")]
    pub config: Option<String>,
    /// Name of the simulation (default: the .sim's name)
    #[clap(long, value_name = "NAME")]
    pub sim: Option<String>,
    /// Set a parfile knob for this simulation (repeatable)
    #[clap(long = "input", value_name = "KNOB=VALUE")]
    pub inputs: Vec<String>,
    /// Submit the simulation once created
    #[clap(long, conflicts_with = "run")]
    pub submit: bool,
    /// Run the simulation here once created
    #[clap(long)]
    pub run: bool,
    /// Directory to install in
    #[clap(long, value_name = "DIR")]
    pub install_prefix: Option<String>,
    /// Do not create a symlink
    #[clap(long)]
    pub no_symlink: bool,
    /// Take every default without asking
    #[clap(short, long, alias = "no-prompt")]
    pub yes: bool,
    #[clap(flatten, next_help_heading = "Build options")]
    pub build_flags: BuildFlagArgs,
    // `--universe` is the simulation's.
    /// Build inside this universe (see `cactup machine show`)
    #[clap(long, value_name = "UNIVERSE", conflicts_with = "no_build_universe", help_heading = "Build options")]
    pub build_universe: Option<String>,
    /// Build outside any universe
    #[clap(long, help_heading = "Build options")]
    pub no_build_universe: bool,
    // §8.9: what `sim submit`/`sim run` take, passed through to the one
    // started; the .sim's run hints fill in tasks, CPUs and GPUs per task
    // and wall time where these give none. `-a` is `--alias` here, so the
    // allocation is long-only (the `mut_arg` on `Commands::Import`).
    #[clap(flatten, next_help_heading = "With --submit or --run")]
    pub start_flags: StartFlags,
    #[clap(flatten, next_help_heading = "With --submit or --run")]
    pub universe: UniverseFlags,
    #[clap(flatten, next_help_heading = "With --submit or --run")]
    pub topology: TopologyFlags,
}

/// `cactup sim export`. Every field the .sim carries has a default; on a
/// terminal, export asks for each one not given by a flag (`--yes` takes
/// them all as they are).
// §8.9
#[derive(clap::Args, Debug)]
pub(crate) struct SimExportArgs {
    /// Simulation to export
    pub sim: String,
    /// File to write (default: SIM.sim in the current directory)
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub describe: SimDescribeArgs,
    /// Keep only the thorns needed by the parfile
    #[clap(long)]
    pub trim: bool,
}

/// `cactup sim pack`: a .sim from a loose thornlist and parfile.
// §8.9
#[derive(clap::Args, Debug)]
pub(crate) struct SimPackArgs {
    /// Thornlist, in GetComponents format
    pub thornlist: PathBuf,
    /// Parfile: .par, or .py that prints one
    pub parfile: PathBuf,
    /// File to write (default: named for the parfile, in the current directory)
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub describe: SimDescribeArgs,
    /// Keep only the thorns needed by the parfile
    #[clap(long)]
    pub trim: bool,
}

/// What a .sim says about itself, shared by `sim export` and `sim pack`.
#[derive(clap::Args, Debug, Default, Clone)]
pub(crate) struct SimDescribeArgs {
    /// Overwrite the file if it exists
    #[clap(short, long)]
    pub force: bool,
    /// Take every default without asking
    #[clap(short, long, alias = "no-prompt")]
    pub yes: bool,
    /// Name for the .sim (default: the simulation's or parfile's)
    #[clap(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Summary (default: first line of the parfile's leading comment)
    #[clap(long, value_name = "TEXT")]
    pub summary: Option<String>,
    /// Description, Markdown (default: the parfile's leading comment)
    #[clap(long, value_name = "TEXT")]
    pub description: Option<String>,
    /// Author (repeatable; default: your git user.name)
    #[clap(long = "author", value_name = "NAME")]
    pub authors: Vec<String>,
    /// SPDX license (default: the default-license knob)
    #[clap(long, value_name = "SPDX")]
    pub license: Option<String>,
    /// https: or mailto: URL for help (default: the default-contact knob)
    #[clap(long, value_name = "URL")]
    pub contact: Option<String>,
    /// Where an input can be downloaded (repeatable)
    #[clap(long = "input-url", value_name = "KNOB=URL")]
    pub input_urls: Vec<String>,
    /// File inside the archive of an input (repeatable)
    #[clap(long = "input-path", value_name = "KNOB=FILE")]
    pub input_paths: Vec<String>,
    /// Skip the checks for sharing (the file cannot be published)
    #[clap(long)]
    pub local: bool,
}

#[derive(Subcommand, Debug)]
pub(crate) enum SimCommand {
    // §8.2
    /// Create a simulation from a parfile
    Create {
        /// Skip all checks, and replace an existing simulation
        #[clap(short, long)]
        force: bool,
        /// Replace an existing simulation
        #[clap(long)]
        overwrite: bool,
        // §8.3
        /// Allow a config that does not match the .sim file
        #[clap(long)]
        no_sim_check: bool,
        // §7.4
        /// Allow a config built for another machine
        #[clap(long)]
        ignore_machine: bool,
        /// Name of the simulation
        sim: String,
        // §6.2
        /// Parfile or .sim file
        parfile: PathBuf,
        /// Config to run (default: the active config)
        #[clap(long, value_name = "CONFIG")]
        config: Option<String>,
        // §8.1
        /// Directory of the simulation (default: under simulation-home)
        #[clap(long, value_name = "DIR")]
        sim_dir: Option<PathBuf>,
    },
    // §8.3
    /// Submit a simulation to the queue
    Submit(SimStartArgs),
    // §8.4
    /// Run a simulation here, without the queue
    Run(SimRunArgs),
    // §8.6
    /// Stop a running or queued simulation
    Stop {
        /// Simulation to stop
        sim: String,
        #[clap(short, long, help = "Kill the job instead of stopping it gracefully")]
        force: bool,
    },
    // §8.6
    /// Clean up aborted restarts
    Clean {
        /// Simulation to clean up
        sim: String,
    },
    // §8.9 (Cactarium .sim files)
    /// Write a simulation as a .sim file
    Export(SimExportArgs),
    // §8.9
    /// Make a .sim file from a thornlist and a parfile
    Pack(SimPackArgs),
    // §8.10
    /// Publish a .sim file to Cactarium
    Publish {
        /// The .sim file
        file: PathBuf,
        /// Name to publish it as
        #[clap(value_name = "OWNER/NAME")]
        target: String,
        /// Version to publish it as (default: the next major version)
        #[clap(long, value_name = "X.Y.Z")]
        version: Option<String>,
    },
    // §8.9
    /// Write the thornlist and parfile of a .sim file
    Unpack {
        /// The .sim file
        file: PathBuf,
        /// Directory to write them in (default: the current one)
        #[clap(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Overwrite files that exist
        #[clap(short, long)]
        force: bool,
    },
    // §8.7
    /// Move a simulation to the trash
    Delete {
        /// Simulation to delete
        sim: String,
        #[clap(short, long, help = "Stop its job and delete it permanently")]
        force: bool,
    },
    /// List simulations
    List {
        #[clap(long, help = "Show more about each simulation")]
        long: bool,
        // §8.1
        #[clap(long, help = "List the simulations of every installation")]
        all: bool,
    },
    /// Show a simulation
    Show {
        /// Simulation to show
        sim: String,
        #[clap(long, help = "Show more about each restart")]
        long: bool,
        #[clap(long, help = "Print only the active (or Nth) restart's output directory")]
        output_dir: bool,
        #[clap(long, value_name = "N", requires = "output_dir", help = "Restart for --output-dir, counted from 0 (default: the active one)")]
        restart_id: Option<u32>,
    },
    /// Print a simulation's output
    Log {
        /// Simulation whose output to print
        sim: String,
        #[clap(short, long, conflicts_with_all = ["follow_out", "follow_err"], help = "Follow stdout and stderr side by side")]
        follow: bool,
        #[clap(short = 'o', long, conflicts_with = "follow_err", help = "Follow stdout only")]
        follow_out: bool,
        #[clap(short = 'e', long, help = "Follow stderr only")]
        follow_err: bool,
    },
}

// §3, §8.3, §8.8
/// Shared surface of `sim submit` and `sim run`.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct SimStartArgs {
    /// Name of the simulation (default: the only one of the active config)
    pub sim: Option<String>,
    // §8.3
    /// Parfile or .sim file, to create the simulation from
    pub parfile: Option<PathBuf>,
    /// Config for a new simulation (default: the active config)
    #[clap(long, value_name = "CONFIG")]
    pub config: Option<String>,
    /// Skip all checks, and replace the simulation if a parfile is given
    #[clap(short, long)]
    pub force: bool,
    /// Replace an existing simulation
    #[clap(long)]
    pub overwrite: bool,
    // §8.3
    /// Allow a config that does not match the .sim file
    #[clap(long)]
    pub no_sim_check: bool,
    // §4.4
    /// Do not report source changes since the build
    #[clap(long)]
    pub quiet: bool,
    /// The old name of `--quiet`: works, and [`Commands::silent_means`] says so.
    #[clap(short, long, hide = true)]
    pub silent: bool,
    /// Set by `import`, which has no `--quiet` to name.
    #[clap(skip)]
    pub by_import: bool,
    #[clap(flatten)]
    pub start_flags: StartFlags,
    #[clap(flatten)]
    pub universe: UniverseFlags,
    #[clap(flatten, next_help_heading = "Job options")]
    pub topology: TopologyFlags,
}

impl SimStartArgs {
    /// Whether `--quiet` was given, by either name.
    pub fn quiet(&self) -> bool {
        self.quiet || self.silent
    }
}

// §4.4, §7.4, §8.8
/// The start flags shared by `sim submit`, `sim run` and `import`, beside the
/// TOPOLOGY and universe flags.
#[derive(clap::Args, Debug, Clone, Default)]
pub(crate) struct StartFlags {
    // §4.4
    /// Allow a queue not meant for the config's flavor
    #[clap(long)]
    pub force_queue: bool,
    // §7.4
    /// Allow a config or simulation made for another machine
    #[clap(long)]
    pub ignore_machine: bool,
    // §8.8
    /// Time reserved for the last checkpoint (default: at least 10 min)
    #[clap(long, value_name = "H:M:S", value_parser = parse_walltime)]
    pub checkpt_buffer: Option<Walltime>,
}

impl StartFlags {
    /// These flags as the command line that parses back to them.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.force_queue {
            args.push("--force-queue".to_owned());
        }
        if self.ignore_machine {
            args.push("--ignore-machine".to_owned());
        }
        if let Some(w) = self.checkpt_buffer {
            args.extend(["--checkpt-buffer".to_owned(), w.canonical()]);
        }
        args
    }
}

#[derive(clap::Args, Debug)]
pub(crate) struct SimRunArgs {
    #[clap(flatten)]
    pub start: SimStartArgs,
    /// Run under the debugger
    #[clap(long, help_heading = NO_HEADING)]
    pub debug: bool,
    // §8.3.1, §8.8
    /// Restart to run, for compute-node runs (requires --sim-dir).
    #[clap(long, value_name = "N", requires = "sim_dir", help_heading = NO_HEADING, hide = true)]
    pub restart_id: Option<u32>,
    // §8.3.1
    /// Absolute simulation directory, for compute-node runs (requires --restart-id).
    #[clap(long, value_name = "PATH", requires = "restart_id", help_heading = NO_HEADING, hide = true)]
    pub sim_dir: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum TestCommand {
    // §11.6
    /// Run tests here
    Run(TestStartArgs),
    // §11.6
    /// Submit tests to the queue
    Submit(TestStartArgs),
    // §11.5
    /// Remove test output left in the Cactus tree
    Clean,
    // §11.7
    /// List test runs
    List {
        #[clap(long, help = "Show more about each test run")]
        long: bool,
        #[clap(long, help = "List the test runs of every installation")]
        all: bool,
    },
    // §11.7
    /// Show a test run
    Show {
        /// Test run to show
        name: String,
    },
    /// Print a test run's output
    Log {
        /// Test run whose output to print
        name: String,
        #[clap(short, long, conflicts_with_all = ["follow_out", "follow_err"], help = "Follow stdout and stderr side by side")]
        follow: bool,
        #[clap(short = 'o', long, conflicts_with = "follow_err", help = "Follow stdout only")]
        follow_out: bool,
        #[clap(short = 'e', long, help = "Follow stderr only")]
        follow_err: bool,
    },
    // §11.7
    /// Stop a submitted test run
    Stop {
        /// Test run to stop
        name: String,
        /// Does nothing: `test stop` always cancels the job
        #[clap(short, long)]
        force: bool,
    },
    // §11.7
    /// Move a test run to the trash
    Delete {
        /// Test run to delete
        name: String,
        /// Cancel its job and delete it permanently
        #[clap(short, long)]
        force: bool,
        #[clap(long, help = "Delete it permanently instead of moving it to the trash")]
        purge: bool,
    },
}

#[derive(clap::Args, Debug)]
pub(crate) struct TestStartArgs {
    /// Config to test (default: the active config)
    #[clap(long, value_name = "CONFIG")]
    pub config: Option<String>,
    /// Skip all checks, stop a queued run, and write over the newest results
    #[clap(short, long)]
    pub force: bool,
    /// Write over the newest results instead of adding new ones
    #[clap(long)]
    pub overwrite: bool,
    // §4.4
    /// Allow a queue not meant for the config's flavor
    #[clap(long)]
    pub force_queue: bool,
    // §7.4
    /// Allow a config built for another machine
    #[clap(long)]
    pub ignore_machine: bool,
    /// Do not report source changes since the build
    #[clap(long)]
    pub quiet: bool,
    /// The old name of `--quiet`: works, and [`Commands::silent_means`] says so.
    #[clap(short, long, hide = true)]
    pub silent: bool,
    #[clap(flatten)]
    pub universe: UniverseFlags,
    #[clap(flatten, next_help_heading = "Job options")]
    pub topology: TopologyFlags,
    // §11.3
    /// Arrangements, thorns, or tests to run (default: all)
    #[clap(help_heading = NO_HEADING)]
    pub tests: Vec<String>,
    // §11.6
    /// Absolute test-run directory, for compute-node runs (requires --results-id).
    #[clap(long, value_name = "PATH", requires = "results_id", help_heading = NO_HEADING, hide = true)]
    pub test_dir: Option<PathBuf>,
    /// Results id to run, for compute-node runs (requires --test-dir).
    #[clap(long, value_name = "N", requires = "test_dir", help_heading = NO_HEADING, hide = true)]
    pub results_id: Option<u32>,
}

impl TestStartArgs {
    /// Whether `--quiet` was given, by either name.
    pub fn quiet(&self) -> bool {
        self.quiet || self.silent
    }
}

#[derive(Subcommand, Debug)]
pub(crate) enum MachineCommand {
    /// List machines
    List,
    // §4.3
    /// Show the machine that this host resolves to, or a named one
    Show {
        /// Machine to show (default: the one of this host)
        #[clap(value_name = "MACHINE")]
        name: Option<String>,
        /// List the machine's flavors
        #[clap(long)]
        flavors: bool,
    },
    // §4.7
    /// Save a machine definition of your own
    Create {
        /// Name of the machine (default: this host's short hostname)
        #[clap(value_name = "MACHINE")]
        name: Option<String>,
        /// Start from this machine (without a value: the detected one)
        #[clap(long, value_name = "MACHINE", num_args = 0..=1)]
        from_existing: Option<Option<String>>,
        /// Kinds, e.g. slurm,cuda (without a value: describe them)
        // An empty value is what the bare flag sends: `kind::parse` answers
        // it with the list of kinds.
        #[clap(
            long,
            value_name = "KIND",
            num_args = 0..=1,
            default_missing_value = "",
            action = clap::ArgAction::Append,
            conflicts_with = "from_existing"
        )]
        kind: Vec<String>,
        /// Use defaults instead of asking
        #[clap(long)]
        no_prompt: bool,
        /// The old name of `--no-prompt`: works, and [`Commands::silent_means`] says so.
        #[clap(long, hide = true)]
        silent: bool,
        /// Never detect this machine (select it with --machine)
        #[clap(long)]
        no_discover: bool,
    },
    // §4.7
    /// Delete a machine definition of your own
    Delete {
        /// Machine to delete
        #[clap(value_name = "MACHINE")]
        name: String,
    },
    // §4.3
    /// Clear the cached detected machine
    Forget,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::path::Path;

    #[test]
    fn cli_is_well_formed() {
        Args::command().debug_assert();
    }

    /// `given` knows every flag by the name that it has, in the order of the
    /// help, and a run here drops the ones that only a queued job has.
    #[test]
    fn a_run_here_drops_the_flags_of_a_queued_job() {
        use clap::Args as _;
        let declared = TopologyFlags::augment_args(clap::Command::new("t"));
        let names: Vec<String> =
            declared.get_arguments().map(|a| format!("--{}", a.get_long().unwrap())).collect();
        let topology = |line: &str| {
            let args = Args::try_parse_from(line.split(' ')).unwrap_or_else(|e| panic!("{line}: {e}"));
            args.command.topology().unwrap().clone()
        };
        let mut all = topology(
            "cactup sim run bbh -a A -q Q -m M -M T -n 1 -T 2 -t 2 -c 1 -g -G 1 -J J -w 1:00:00 -o O -e E",
        );
        assert_eq!(all.given(), names);
        assert_eq!(all.run_here().unwrap(), "Warning: ignored in the foreground: --out, --err");
        let left: Vec<&String> = names.iter().filter(|n| !FILE_FLAGS.contains(&n.as_str())).collect();
        assert_eq!(all.given().iter().collect::<Vec<_>>(), left);
        assert_eq!(left.len() + FILE_FLAGS.len(), names.len());
        assert_eq!(all.run_here(), None);
        // The knobs' shorthands act without a queue, too.
        assert_eq!(topology("cactup test run -a A -m M -M T -n 2").run_here(), None);
        for here in [true, false] {
            assert!(topology("cactup build run -a A -m M -M T").build_warnings(here).is_empty());
        }
        let build = topology("cactup build sim -q Q -n 4 -a A -e E");
        assert_eq!(
            build.build_warnings(true),
            ["Warning: ignored by builds: --err", "Warning: ignored in the foreground: --queue, --nodes"]
        );
        assert_eq!(build.build_warnings(false), ["Warning: ignored by builds: --err"]);
    }

    /// The help hides exactly the job options that the command warns about,
    /// and those that only set a knob or a variable there.
    #[test]
    fn the_help_hides_the_job_options_ignored() {
        use crate::cli::tables;
        let line = "x -a A -q Q -m M -M T -n 1 -T 2 -t 2 -c 1 -g -G 1 -J J -w 1:00:00 -o O -e E";
        let all = |command: &str| {
            let argv = command.split(' ').chain(line.split(' ').skip(1));
            Args::try_parse_from(argv).unwrap().command.topology().unwrap().clone()
        };
        let warned = |warnings: Vec<String>| -> Vec<String> {
            let flags = warnings.iter().flat_map(|w| w.rsplit(": ").next().unwrap().split(", "));
            flags.map(|f| f.trim_start_matches('-').replace('-', "_")).collect()
        };
        for (path, mut ignored, silent) in [
            ("build", warned(all("cactup build").build_warnings(false)), &[][..]),
            ("build submit", warned(all("cactup build submit").build_warnings(false)), &[]),
            ("build run", warned(all("cactup build run").build_warnings(true)), &["allocation", "mail", "mail_type"]),
            (
                "sim run",
                warned(all("cactup sim run").run_here().into_iter().collect()),
                &["allocation", "mail", "mail_type", "job_name"],
            ),
            (
                "test run",
                warned(all("cactup test run").run_here().into_iter().collect()),
                &["allocation", "mail", "mail_type", "job_name", "wall_time"],
            ),
        ] {
            let at: Vec<String> = path.split(' ').map(str::to_owned).collect();
            let hidden = tables::entry(tables::HIDDEN, &at).unwrap();
            let mut hidden: Vec<&str> =
                hidden.iter().copied().filter(|id| !["block", "virtual_executable"].contains(id)).collect();
            ignored.extend(silent.iter().map(|id| (*id).to_owned()));
            ignored.sort();
            hidden.sort();
            assert_eq!(ignored, hidden, "{path}");
        }
    }

    /// Each command with the deprecated `--silent`: its path, what else its line
    /// needs, and the option's new name.
    const SILENT: [(&str, &str, &str); 7] = [
        ("inst refetch", "", "--quiet"),
        ("install", "master", "--no-prompt"),
        ("machine create", "m", "--no-prompt"),
        ("sim run", "s", "--quiet"),
        ("sim submit", "s", "--quiet"),
        ("test run", "", "--quiet"),
        ("test submit", "", "--quiet"),
    ];

    /// Each command with `--yes`, and what else its line needs.
    const YES: [(&str, &str); 6] = [
        ("add", "o/p"),
        ("bundle import", "o/s"),
        ("import", "o/s"),
        ("remove", "o/p"),
        ("sim export", "s"),
        ("sim pack", "x.th x.par"),
    ];

    /// The lists tested below are all there is: a new command with `--yes`,
    /// `--no-prompt`, or `--quiet` has to be in them, and so in
    /// `Commands::asks_nothing` and `Commands::silent_means`.
    #[test]
    fn every_command_that_asks_nothing_is_tested() {
        fn walk(command: &clap::Command, path: &str, found: &mut Vec<(String, String)>) {
            for arg in command.get_arguments() {
                let id = arg.get_id().as_str();
                if ["yes", "no_prompt", "quiet", "silent"].contains(&id) {
                    found.push((id.to_owned(), path.to_owned()));
                }
                if id == "yes" {
                    let aliases = arg.get_all_aliases().unwrap_or_default();
                    assert!(aliases.contains(&"no-prompt"), "`{path} --yes` has no alias --no-prompt");
                }
            }
            for sub in command.get_subcommands() {
                walk(sub, format!("{path} {}", sub.get_name()).trim_start(), found);
            }
        }
        let mut found = Vec::new();
        walk(&<Args as clap::CommandFactory>::command(), "", &mut found);
        let with = |id: &str| {
            let mut paths: Vec<&str> = found.iter().filter(|(i, _)| i == id).map(|(_, path)| path.as_str()).collect();
            paths.sort();
            paths
        };
        let renamed = |new: &str| -> Vec<&str> { SILENT.iter().filter(|s| new.is_empty() || s.2 == new).map(|s| s.0).collect() };
        assert_eq!(with("yes"), YES.map(|y| y.0));
        assert_eq!(with("silent"), renamed(""));
        assert_eq!(with("no_prompt"), renamed("--no-prompt"));
        assert_eq!(with("quiet"), renamed("--quiet"));
    }

    /// A config keeps these flags, so each needs a way back to off. A key is
    /// named like its option; one that is not has to be translated here.
    #[test]
    fn every_stored_build_flag_has_an_opposite() {
        let root = Args::command();
        let stored = toml::Table::try_from(crate::build::BuildFlags::default()).unwrap();
        assert_eq!(stored.len(), 4, "{stored}");
        for name in ["build", "import"] {
            let command = root.find_subcommand(name).unwrap();
            for key in stored.keys() {
                for long in [key.clone(), format!("no-{key}")] {
                    assert!(command.get_arguments().any(|a| a.get_long() == Some(&long)), "{name} has no --{long}");
                }
            }
        }
    }

    /// The last of a flag and its opposite counts, however often each is given.
    #[test]
    fn the_last_build_flag_counts() {
        type Get = fn(&BuildFlagArgs) -> Option<bool>;
        let flags: [(&str, Get); 4] = [
            ("debug", BuildFlagArgs::debug),
            ("optimize", BuildFlagArgs::optimize),
            ("unsafe", BuildFlagArgs::unsafe_build),
            ("profile", BuildFlagArgs::profile),
        ];
        for command in ["build c", "build run c", "build submit c", "import s.sim"] {
            for (name, get) in flags {
                let given = |words: &str| {
                    let line = format!("cactup {command} {words}");
                    let args = Args::try_parse_from(line.split_whitespace()).unwrap_or_else(|e| panic!("{line}: {e}"));
                    match args.command {
                        Commands::Build { start, command: None } => get(&start.opts.flags),
                        Commands::Build { command: Some(BuildCommand::Run(start)), .. } => get(&start.opts.flags),
                        Commands::Build { command: Some(BuildCommand::Submit(submit)), .. } => get(&submit.start.opts.flags),
                        Commands::Import(args) => get(&args.build_flags),
                        other => panic!("{other:?}"),
                    }
                };
                let (on, off) = (format!("--{name}"), format!("--no-{name}"));
                assert_eq!(given(""), None);
                assert_eq!(given(&on), Some(true));
                assert_eq!(given(&off), Some(false));
                assert_eq!(given(&format!("{on} {off}")), Some(false));
                assert_eq!(given(&format!("{off} {on}")), Some(true));
                assert_eq!(given(&format!("{off} {off}")), Some(false));
                assert_eq!(given(&format!("{on} {off} {on}")), Some(true));
            }
        }
    }

    /// Both names of `--no-prompt` and of `--quiet` do the same, and only the
    /// old one is remarked on.
    #[test]
    fn silent_still_works_under_its_new_names() {
        let command = |line: &str| Args::try_parse_from(line.split(' ')).unwrap_or_else(|e| panic!("{line}: {e}")).command;
        for (path, operands, new) in SILENT {
            let line = &format!("cactup {path} {operands}").trim_end().to_owned();
            let set = |c: &Commands| match c {
                Commands::Inst(InstallationCommand::Refetch(args)) => args.quiet(),
                Commands::Sim(SimCommand::Submit(args)) => args.quiet(),
                Commands::Sim(SimCommand::Run(args)) => args.start.quiet(),
                Commands::Test(TestCommand::Run(args) | TestCommand::Submit(args)) => args.quiet(),
                c => c.asks_nothing(),
            };
            let plain = command(line);
            assert!(!set(&plain) && plain.silent_means().is_none(), "{line}");
            let named = command(&format!("{line} {new}"));
            assert!(set(&named) && named.silent_means().is_none(), "{line} {new}");
            // `machine create` never had the short form.
            for old in ["--silent", "-s"].iter().take(if line.contains("machine") { 1 } else { 2 }) {
                let old_name = command(&format!("{line} {old}"));
                assert!(set(&old_name) && old_name.silent_means() == Some(new), "{line} {old}");
                assert_eq!(old_name.asks_nothing(), new == "--no-prompt", "{line} {old}");
            }
        }
    }

    /// `--no-prompt` is taken where `--yes` is, and means the same.
    #[test]
    fn no_prompt_is_yes() {
        for (path, operands) in YES {
            let line = format!("cactup {path} {operands}");
            let asks_nothing = |flag: &str| {
                let argv = line.split(' ').chain(flag.split_whitespace());
                Args::try_parse_from(argv).unwrap_or_else(|e| panic!("{line} {flag}: {e}")).command.asks_nothing()
            };
            assert!(!asks_nothing("") && asks_nothing("-y") && asks_nothing("--yes") && asks_nothing("--no-prompt"), "{line}");
        }
    }

    #[test]
    fn parses_representative_command_lines() {
        for argv in [
            vec!["cactup", "releases", "--all"],
            vec!["cactup", "list"],
            vec!["cactup", "show"],
            vec!["cactup", "installation", "show", "et"],
            vec!["cactup", "inst", "show", "et"],
            vec!["cactup", "inst", "list"],
            vec!["cactup", "installation", "use", "et"],
            vec!["cactup", "inst", "refetch"],
            vec!["cactup", "inst", "refetch", "--release", "ET_2026_11", "-f"],
            vec!["cactup", "inst", "refetch", "--release", "master", "-f"],
            vec!["cactup", "inst", "refetch", "--release", "max/carpetx-mp"],
            vec!["cactup", "add", "max/carpetx/TestReal4", "max/carpetx/Loop", "--replace"],
            vec!["cactup", "remove", "max/carpetx", "max/spacetimex"],
            vec!["cactup", "refresh", "max/carpetx"],
            vec!["cactup", "import", "max/bhns@1", "--new-installation"],
            vec!["cactup", "installation", "refetch", "new.th", "--overwrite-modified", "--prune", "-n"],
            vec!["cactup", "inst", "refetch", "--overwrite", "SpacetimeX Cottonmouth", "-n"],
            vec!["cactup", "inst", "refetch", "--overwrite", "SpacetimeX", "--overwrite", "Cottonmouth", "-n"],
            vec!["cactup", "inst", "delta"],
            vec!["cactup", "installation", "delta", "et"],
            vec!["cactup", "config", "delta"],
            vec!["cactup", "config", "delta", "sim"],
            vec!["cactup", "install", "ET_2025_05", "--no-prompt"],
            vec!["cactup", "install", "master", "--no-prompt"],
            vec!["cactup", "install", "--thornlist", "my/list.th", "--no-prompt"],
            vec!["cactup", "inst", "delete", "old"],
            vec!["cactup", "installation", "delete", "old", "--force"],
            // A bare positional beside an optional subcommand is the likeliest
            // thing to break here: "sim" must land as the config positional,
            // not be mistaken for (or reported as) an unknown subcommand. See
            // `build_bare_positional_is_not_mistaken_for_a_subcommand` below.
            vec!["cactup", "build", "sim", "--flavor", "cuda", "--unsafe", "-j", "8"],
            vec!["cactup", "build", "sim", "--optionlist", "/tmp/my.cfg"],
            vec!["cactup", "build", "sim", "--ignore-machine"],
            vec!["cactup", "build", "run", "sim", "--flavor", "cuda", "--universe", "et-sif"],
            vec![
                "cactup", "build", "run", "--config-dir", "/inst/configs/sim", "--attempt-id", "2",
            ],
            vec!["cactup", "build", "submit", "sim", "--follow"],
            vec!["cactup", "build", "submit", "sim", "--block"],
            // §7.9: --block rides on the shared start args, so the bare form
            // (which only learns whether it is submitting after reading the
            // MDB) has to accept it at parse time too.
            vec!["cactup", "build", "sim", "--block"],
            vec!["cactup", "build", "list", "--long", "--all"],
            vec!["cactup", "build", "show", "sim", "--long"],
            vec!["cactup", "build", "log", "sim", "--follow"],
            vec!["cactup", "build", "stop", "sim", "-f"],
            vec!["cactup", "build", "prune", "sim", "--keep", "3"],
            vec!["cactup", "config", "delete", "sim", "-f"],
            vec![
                "cactup", "sim", "submit", "bbh", "bbh.par", "--config", "sim", "-n", "4", "-w",
                "2-00:00:00", "-q", "checkpt", "--force-queue",
            ],
            vec![
                "cactup", "sim", "run", "bbh", "--restart-id", "3", "--sim-dir", "/scratch/bbh",
                "--machine", "mel5", "--installation", "et",
            ],
            // -s silences the source-divergence notice on both start paths.
            vec!["cactup", "sim", "submit", "bbh", "-s"],
            vec!["cactup", "test", "run", "-s"],
            vec!["cactup", "sim", "show", "bbh", "--output-dir", "--restart-id", "2"],
            vec!["cactup", "sim", "list", "--long", "--all"],
            vec!["cactup", "sim", "show", "bbh", "--long"],
            vec!["cactup", "test", "run", "-n", "1", "McLachlan/ML_BSSN", "TestArrangement"],
            vec![
                "cactup", "test", "run", "tests", "--test-dir", "/work/tests/sim-test/tests",
                "--results-id", "0", "--installation", "et", "--machine", "mel5",
            ],
            vec!["cactup", "test", "delete", "t1", "--purge"],
            vec!["cactup", "test", "log", "sim", "--follow"],
            vec!["cactup", "knob", "allocation", "hpc_xxx"],
            vec!["cactup", "machine", "create", "mylaptop", "--from-existing", "--no-prompt"],
            vec!["cactup", "machine", "list"],
            vec!["cactup", "machine", "show", "--hostname", "mel5.host"],
            vec!["cactup", "knob", "wisdom-frequency", "chatty"],
            vec!["cactup", "wisdom"],
        ] {
            if let Err(e) = crate::cli::try_parse_from(argv.iter().map(OsString::from)) {
                panic!("failed to parse {argv:?}: {e}");
            }
        }
    }

    fn normalized(argv: &[&str]) -> Vec<String> {
        normalize_knob_args(argv.iter().map(OsString::from))
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect()
    }

    #[test]
    fn knob_override_spellings_normalize_to_name_equals_value() {
        // Two-token spellings fold into one.
        assert_eq!(
            normalized(&["cactup", "-K", "queue", "gpu", "sim", "list"]),
            ["cactup", "-K", "queue=gpu", "sim", "list"]
        );
        assert_eq!(
            normalized(&["cactup", "-Kqueue", "gpu", "sim", "list"]),
            ["cactup", "-Kqueue=gpu", "sim", "list"]
        );
        assert_eq!(
            normalized(&["cactup", "--knob", "queue", "gpu", "x"]),
            ["cactup", "--knob", "queue=gpu", "x"]
        );
        // Already-joined spellings are untouched — including a value that
        // itself contains '='.
        assert_eq!(
            normalized(&["cactup", "-K", "queue=gpu", "sim"]),
            ["cactup", "-K", "queue=gpu", "sim"]
        );
        assert_eq!(normalized(&["cactup", "-Kqueue=a=b", "sim"]), ["cactup", "-Kqueue=a=b", "sim"]);
        assert_eq!(
            normalized(&["cactup", "--knob=queue=gpu", "sim"]),
            ["cactup", "--knob=queue=gpu", "sim"]
        );
        // A flag-like next token is never swallowed as the value, and `--`
        // ends processing.
        assert_eq!(normalized(&["cactup", "-K", "queue", "-v"]), ["cactup", "-K", "queue", "-v"]);
        assert_eq!(
            normalized(&["cactup", "--", "-K", "queue", "gpu"]),
            ["cactup", "--", "-K", "queue", "gpu"]
        );
        // Repeatable, anywhere in the line.
        assert_eq!(
            normalized(&[
                "cactup", "sim", "submit", "bbh", "-K", "queue", "gpu", "-K", "kadath-initial-data=/x",
            ]),
            ["cactup", "sim", "submit", "bbh", "-K", "queue=gpu", "-K", "kadath-initial-data=/x"]
        );
    }

    /// `--kind` repeats, and a bare one sends the empty value that asks for
    /// the list of kinds; it never combines with --from-existing.
    #[test]
    fn machine_create_kind_spellings() {
        let kinds = |argv: &[&str]| -> Vec<String> {
            let mut full = vec!["cactup", "machine", "create"];
            full.extend_from_slice(argv);
            match Args::try_parse_from(full).unwrap().command {
                Commands::Machine(MachineCommand::Create { kind, .. }) => kind,
                other => panic!("{other:?}"),
            }
        };
        assert!(kinds(&[]).is_empty());
        assert_eq!(kinds(&["--kind", "cuda,slurm"]), ["cuda,slurm"]);
        assert_eq!(kinds(&["--kind", "cuda", "--kind", "slurm"]), ["cuda", "slurm"]);
        assert_eq!(kinds(&["--kind", "cuda slurm", "box"]), ["cuda slurm"]);
        assert_eq!(kinds(&["--kind=slurm"]), ["slurm"]);
        assert_eq!(kinds(&["--kind"]), [""]);
        assert_eq!(kinds(&["--kind", "--no-prompt"]), [""]);
        assert!(Args::try_parse_from(["cactup", "machine", "create", "--kind", "slurm", "--from-existing", "mike"]).is_err());
    }

    #[test]
    fn knob_override_parses_and_validates() {
        let args = Args::try_parse_from([
            "cactup", "-K", "queue=gpu", "-K", "kadath-initial-data=/x y", "sim", "list",
        ])
        .unwrap();
        assert_eq!(
            args.globals.knob,
            [
                KnobOverride { name: "queue".into(), value: "gpu".into() },
                KnobOverride { name: "kadath-initial-data".into(), value: "/x y".into() },
            ]
        );
        // Global: accepted after the subcommand too.
        assert!(Args::try_parse_from(["cactup", "sim", "list", "-K", "queue=gpu"]).is_ok());
        // A standard knob's own validation applies; a bad name is rejected.
        let parse_err = |argv: &[&str]| Args::try_parse_from(argv).unwrap_err().to_string();
        let err = parse_err(&["cactup", "-K", "wisdom-frequency=loud", "wisdom"]);
        assert!(err.contains("Invalid wisdom-frequency value"), "{err}");
        assert!(Args::try_parse_from(["cactup", "-K", "wisdom-frequency=chatty", "wisdom"]).is_ok());
        let err = parse_err(&["cactup", "-K", "Bad_Name=1", "wisdom"]);
        assert!(err.contains("not a valid knob name"), "{err}");
        // What the updater installs is only ever fetched over https.
        let err = parse_err(&["cactup", "-K", "update-url=http://mirror.example.org", "update"]);
        assert!(err.contains("https is required"), "{err}");
        let err = parse_err(&["cactup", "-K", "queue", "wisdom"]);
        assert!(err.contains("expected NAME=VALUE"), "{err}");
        // `knob -c` creates a custom knob.
        let parsed = Args::try_parse_from(["cactup", "knob", "-c", "kadath-initial-data", "/x"]).unwrap();
        match parsed.command {
            Commands::Knob { name, value, custom, command: None } => {
                assert_eq!(
                    (name.as_deref(), value.as_deref(), custom),
                    (Some("kadath-initial-data"), Some("/x"), true)
                );
            }
            other => panic!("{other:?}"),
        }
        // `knob delete` is a subcommand beside the positionals; a knob name
        // that is not a subcommand still lands as the positional.
        let parsed = Args::try_parse_from(["cactup", "knob", "delete", "kadath-initial-data"]).unwrap();
        match parsed.command {
            Commands::Knob { command: Some(KnobCommand::Delete { name }), .. } => {
                assert_eq!(name, "kadath-initial-data");
            }
            other => panic!("{other:?}"),
        }
        let parsed = Args::try_parse_from(["cactup", "knob", "allocation", "hpc_xxx"]).unwrap();
        assert!(matches!(parsed.command, Commands::Knob { command: None, .. }));
        assert!(Args::try_parse_from(["cactup", "knob", "delete", "x", "-c"]).is_err());
    }

    #[test]
    fn make_jobs_accepts_number_or_max() {
        assert_eq!(parse_make_jobs("8"), Ok(MakeJobs::Count(8)));
        assert_eq!(parse_make_jobs("max"), Ok(MakeJobs::Max));
        assert_eq!(parse_make_jobs("MAX"), Ok(MakeJobs::Max));
        assert!(parse_make_jobs("0").is_err());
        assert!(parse_make_jobs("lots").is_err());
        // Wired through the parser end-to-end.
        assert!(Args::try_parse_from(["cactup", "build", "sim", "-j", "max"]).is_ok());
        assert!(Args::try_parse_from(["cactup", "build", "sim", "-j", "nope"]).is_err());
    }

    fn notice(line: &[&str]) -> Option<String> {
        let argv: Vec<OsString> = std::iter::once("cactup").chain(line.iter().copied()).map(OsString::from).collect();
        retired_flag_notice(&argv)
    }

    /// Every place `--variant` (or `--variants`) used to be accepted stops
    /// with the rename notice and the corrected command line — in either
    /// spelling, bare or with a value, after global flags, and whatever else
    /// on the line clap would have rejected.
    #[test]
    fn retired_flags_short_circuit_with_the_rewritten_command() {
        let cases: &[(&[&str], &str)] = &[
            (&["build", "sim", "--variant", "cuda", "-j", "8"], "cactup build sim --flavor cuda -j 8"),
            (&["build", "run", "--variant=cpu"], "cactup build run --flavor=cpu"),
            (&["build", "submit", "sim", "--variant", "cpu", "-q", "single"], "cactup build submit sim --flavor cpu -q single"),
            (&["--machine", "qbd", "build", "--variant"], "cactup --machine qbd build --flavor"),
            (&["build", "--variant", "x", "--optionlist", "y.cfg", "--bogus"], "cactup build --flavor x --optionlist y.cfg --bogus"),
            (&["test", "run", "--variant", "test", "foo"], "cactup test run foo"),
            (&["test", "submit", "--variant=t", "-q", "gpu"], "cactup test submit -q gpu"),
            (&["machine", "show", "qbd", "--variants"], "cactup machine show qbd --flavors"),
            (&["test", "--machine", "qbd", "run", "--variant", "t"], "cactup test --machine qbd run"),
            (&["build", "--thornlist", "my list.th", "--variant", "a"], "cactup build --thornlist 'my list.th' --flavor a"),
        ];
        for (line, rewritten) in cases {
            let notice = notice(line).unwrap_or_else(|| panic!("no notice for {line:?}"));
            assert!(notice.ends_with(&format!("\n  {rewritten}")), "{line:?}: {notice}");
        }
        assert!(notice(&["build", "--variant", "x"]).unwrap().starts_with("--variant has been renamed --flavor"));
        assert!(notice(&["test", "run", "--variant", "x"]).unwrap().starts_with("--variant has been removed: the queue now picks"));
    }

    /// Only where the flag was really accepted: elsewhere it stays an
    /// ordinary clap error, and nothing after `--` is ever inspected.
    #[test]
    fn retired_flags_are_left_alone_elsewhere() {
        for line in [
            &["sim", "submit", "s", "--variant", "x"][..],
            &["test", "list", "--variant", "x"],
            &["machine", "show", "--variant"],
            &["build", "--flavor", "x"],
            &["sim", "run", "s", "--", "--variant"],
            &["--machine", "build", "sim", "submit", "--variant", "x"],
            &["build", "log", "sim", "--variant", "x"],
            &["build", "list", "--variant", "x"],
        ] {
            assert_eq!(notice(line), None, "{line:?}");
        }
    }

    /// The retired spellings appear in no help text anywhere: they are never
    /// declared to clap, and nothing else in the help may say "variant".
    #[test]
    fn no_help_text_mentions_variant() {
        use clap::CommandFactory;
        fn walk(cmd: &mut clap::Command, path: &str) {
            let help = cmd.render_long_help().to_string();
            assert!(!help.to_lowercase().contains("variant"), "`{path}` help mentions variant:\n{help}");
            for sub in cmd.get_subcommands_mut() {
                let name = format!("{path} {}", sub.get_name());
                walk(sub, &name);
            }
        }
        let mut root = Args::command();
        root.build();
        walk(&mut root, "cactup");
    }

    /// `Commands::Build`'s optional subcommand sits beside a positional
    /// (`<config>`) — the likeliest spot for clap to mistake one for the
    /// other. "sim" here must land as the config, not be treated as an
    /// attempted (and unknown) subcommand name.
    #[test]
    fn build_bare_positional_is_not_mistaken_for_a_subcommand() {
        let args =
            Args::try_parse_from(["cactup", "build", "sim", "--flavor", "cuda", "--unsafe", "-j", "8"])
                .unwrap_or_else(|e| panic!("failed to parse: {e}"));
        match args.command {
            Commands::Build { start, command: None } => {
                assert_eq!(start.name.as_deref(), Some("sim"));
                assert_eq!(start.opts.flags.flavor.as_deref(), Some("cuda"));
                assert!(start.opts.flags.unsafe_build);
                assert_eq!(start.opts.flags.make_jobs, Some(MakeJobs::Count(8)));
            }
            other => panic!("expected a bare build command, got {other:?}"),
        }
    }

    /// `-a ACCOUNT` is shorthand for `-K allocation=ACCOUNT` (§5.1): it joins
    /// the knob overlay on every command with TOPOLOGY flags; given both
    /// ways it must agree.
    #[test]
    fn a_is_the_allocation_knob_for_this_command() {
        let overlay = |argv: &[&str]| Args::try_parse_from(argv).unwrap().knob_overlay();
        let alloc = |argv: &[&str]| overlay(argv).unwrap().get("allocation").cloned();
        for argv in [
            &["cactup", "sim", "submit", "s", "-a", "acct"][..],
            &["cactup", "sim", "run", "s", "-a", "acct"],
            &["cactup", "test", "submit", "-a", "acct"],
            &["cactup", "test", "run", "-a", "acct"],
            &["cactup", "build", "-a", "acct"],
            &["cactup", "build", "run", "-a", "acct"],
            &["cactup", "build", "submit", "-a", "acct"],
        ] {
            assert_eq!(alloc(argv).as_deref(), Some("acct"), "{argv:?}");
        }
        assert_eq!(alloc(&["cactup", "-K", "allocation=acct", "sim", "submit", "s"]).as_deref(), Some("acct"));
        assert_eq!(alloc(&["cactup", "sim", "submit", "s"]), None);
        // The same value both ways is fine; other knobs ride along.
        let both = overlay(&["cactup", "-K", "allocation=acct", "-K", "queue=gpu", "sim", "submit", "s", "-a", "acct"])
            .unwrap();
        assert_eq!(both.get("allocation").map(String::as_str), Some("acct"));
        assert_eq!(both.get("queue").map(String::as_str), Some("gpu"));
        // Different values are refused, naming both.
        let err = overlay(&["cactup", "-K", "allocation=other", "sim", "submit", "s", "-a", "acct"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("--allocation acct") && err.contains("-K allocation=other"), "{err}");
        // `cactup import` passes its --allocation to the sim it starts, so
        // the same holds there (where `-a` is the alias, not the account).
        assert_eq!(alloc(&["cactup", "import", "s.sim", "--submit", "--allocation", "acct"]).as_deref(), Some("acct"));
        assert_eq!(alloc(&["cactup", "import", "s.sim", "--submit", "-a", "mine"]), None);
        assert_eq!(
            alloc(&["cactup", "-K", "allocation=acct", "import", "s.sim", "--submit", "--allocation", "acct"]).as_deref(),
            Some("acct")
        );
        let err = overlay(&["cactup", "-K", "allocation=other", "import", "s.sim", "--submit", "--allocation", "acct"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("--allocation acct") && err.contains("-K allocation=other"), "{err}");
    }

    #[test]
    fn mail_and_mail_type_flags_are_their_knobs_for_this_command() {
        let overlay = |argv: &[&str]| Args::try_parse_from(argv).unwrap().knob_overlay();
        for argv in [
            &["cactup", "sim", "submit", "s", "--mail", "me@example.org", "-M", "END,FAIL"][..],
            &["cactup", "test", "submit", "-m", "me@example.org", "--mail-type", "END,FAIL"],
            &["cactup", "-K", "mail=me@example.org", "-K", "mail-type=END,FAIL", "sim", "submit", "s", "-M", "END,FAIL"],
        ] {
            let knobs = overlay(argv).unwrap();
            assert_eq!(knobs.get("mail").map(String::as_str), Some("me@example.org"), "{argv:?}");
            assert_eq!(knobs.get("mail-type").map(String::as_str), Some("END,FAIL"), "{argv:?}");
        }
        // A blank address is an answer too: no notifications for this run.
        let off = overlay(&["cactup", "sim", "submit", "s", "--mail", ""]).unwrap();
        assert_eq!(off.get("mail").map(String::as_str), Some(""));
        let none = overlay(&["cactup", "sim", "submit", "s"]).unwrap();
        assert!(!none.contains_key("mail") && !none.contains_key("mail-type"), "{none:?}");
        // Different values are refused, naming both.
        let err = overlay(&["cactup", "-K", "mail-type=NONE", "sim", "submit", "s", "-M", "ALL"]).unwrap_err().to_string();
        assert!(err.contains("--mail-type ALL") && err.contains("-K mail-type=NONE"), "{err}");
        let err = overlay(&["cactup", "-K", "mail=a@x", "sim", "submit", "s", "--mail", "b@x"]).unwrap_err().to_string();
        assert!(err.contains("--mail b@x") && err.contains("-K mail=a@x"), "{err}");
    }

    #[test]
    fn rejects_contradictory_flags() {
        // --universe and --no-universe are mutually exclusive (§4.8).
        assert!(Args::try_parse_from(["cactup", "build", "c", "--universe", "u", "--no-universe"]).is_err());
        // --block and --follow both wait for the queued build; only --follow
        // streams it, and on a machine with [scheduler].blocking-submit there
        // is nothing to stream alongside the blocking command (§7.9).
        assert!(
            Args::try_parse_from(["cactup", "build", "submit", "c", "--block", "--follow"]).is_err()
        );
        // The build compute-node pair is all-or-nothing (§8.3.1), same shape
        // as sim run's below.
        assert!(Args::try_parse_from(["cactup", "build", "run", "--config-dir", "/x"]).is_err());
        assert!(Args::try_parse_from(["cactup", "build", "run", "--attempt-id", "3"]).is_err());
        // The compute-node pair is all-or-nothing (§8.3.1): --sim-dir needs a
        // locator, and run_compute is the only path that reads --restart-id, so
        // alone it would parse and then be ignored.
        assert!(Args::try_parse_from(["cactup", "sim", "run", "s", "--sim-dir", "/x"]).is_err());
        assert!(Args::try_parse_from(["cactup", "sim", "run", "s", "--restart-id", "3"]).is_err());
        // Bad walltime grammar is rejected at parse time (§8.5).
        assert!(Args::try_parse_from(["cactup", "sim", "submit", "s", "-w", "1:99:00"]).is_err());
        // --thornlist and a positional release are mutually exclusive (custom
        // vs. release installations).
        assert!(Args::try_parse_from(["cactup", "install", "ET_2025_05", "--thornlist", "x.th"]).is_err());
        // `refetch`'s --release and a positional thornlist are mutually
        // exclusive, same as `install`.
        assert!(
            Args::try_parse_from(["cactup", "inst", "refetch", "x.th", "--release", "ET_2026_11"]).is_err()
        );
        // --dry-run and --quiet are mutually exclusive (§ RefetchArgs).
        assert!(Args::try_parse_from(["cactup", "inst", "refetch", "-n", "--quiet"]).is_err());
        assert!(Args::try_parse_from(["cactup", "inst", "refetch", "-n", "-s"]).is_err());
        // --optionlist displaces the machine's flavor selection entirely, so
        // pairing it with --flavor is a contradiction, not a refinement.
        assert!(
            Args::try_parse_from([
                "cactup", "build", "sim", "--optionlist", "x.cfg", "--flavor", "cuda"
            ])
            .is_err()
        );
    }

    /// `--optionlist` names a user-supplied file in place of the machine's
    /// own flavors; it must land on `BuildOpts` untouched so `build/mod.rs`
    /// can load it (§4.4, §7.8).
    #[test]
    fn optionlist_flag_parses_into_build_opts() {
        let args = Args::try_parse_from(["cactup", "build", "sim", "--optionlist", "/tmp/my.cfg"])
            .unwrap_or_else(|e| panic!("failed to parse: {e}"));
        match args.command {
            Commands::Build { start, command: None } => {
                assert_eq!(start.opts.flags.optionlist.as_deref(), Some(Path::new("/tmp/my.cfg")));
            }
            other => panic!("expected a bare build command, got {other:?}"),
        }
    }

    /// `--overwrite` must collect one value per occurrence without swallowing
    /// the positional THORNLIST that can follow it on the same command line.
    fn refetch_args(argv: &[&str]) -> RefetchArgs {
        match Args::try_parse_from(argv).unwrap_or_else(|e| panic!("failed to parse {argv:?}: {e}")).command {
            Commands::Inst(InstallationCommand::Refetch(args)) => args,
            other => panic!("expected a refetch command, got {other:?}"),
        }
    }

    #[test]
    fn overwrite_flag_parses_repeated_and_space_separated_values() {
        let args = refetch_args(&["cactup", "inst", "refetch", "--overwrite", "SpacetimeX Cottonmouth", "-n"]);
        assert_eq!(args.overwrite, vec!["SpacetimeX Cottonmouth".to_string()]);

        let args = refetch_args(&[
            "cactup", "inst", "refetch", "--overwrite", "SpacetimeX", "--overwrite", "Cottonmouth", "-n",
        ]);
        assert_eq!(args.overwrite, vec!["SpacetimeX".to_string(), "Cottonmouth".to_string()]);
    }

    #[test]
    fn overwrite_flag_does_not_swallow_the_positional_thornlist() {
        let args = refetch_args(&["cactup", "inst", "refetch", "--overwrite", "A", "new.th"]);
        assert_eq!(args.overwrite, vec!["A".to_string()]);
        assert_eq!(args.thornlist, Some(PathBuf::from("new.th")));
    }
}
