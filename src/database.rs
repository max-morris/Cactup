//! The global database, `~/.cactup/database.json` (spec §2.1) — the ONLY
//! global mutable state: installations, the active installation, knobs (§5),
//! and the detected-machine cache with its verification stamp (§4.3). Config
//! metadata and simulation state live on disk next to what they describe
//! (D4, D6), never here.
//!
//! Locking follows §2.3 (D11): every mutation is a self-contained
//! lock → re-read → mutate → persist → unlock via [`Db::update`], so the lock
//! is never held across long-running work and a long command can never
//! clobber an unrelated change made while it worked. Reads take no lock:
//! [`Db::read`] opens the file directly, since `update` only ever renames a
//! complete file into place (§2.3). There is no whole-lifetime lock,
//! and consequently no Drop/signal persistence: in-memory state never
//! outlives the lock, so there is nothing to flush at exit.

use anyhow::{bail, Context};
use indexmap::IndexMap;
use serde_derive::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use crate::format::{self, Format, Json};
use crate::lock::LinkLock;
use crate::Res;

/// `database.json`'s format: version 1, no migrations. Only login binaries
/// write it (D11), so it is not `frozen_read`. An older login binary sharing
/// `~/.cactup` keeps this one's additions when it writes, once it has this
/// module too: binaries from before it drop keys they do not know.
pub static DATABASE: Format<Json> = Format {
    name: "database",
    key: "schema",
    current: 1,
    upgrades: &[],
    downgrades: &[],
    down_floor: 1,
    frozen_read: false,
    legacy: Some(drop_detected_machine),
    // Replaced whole by their writers: a newly detected machine
    // (`commands::machine::remember`), a repo's unfetched record
    // (`refetch`).
    replace_whole: &["detected", "installations.*.unfetched-repos.*"],
};

/// The bare `detected-machine` string (before the stamped `detected` record)
/// was dropped by every write once cactup stopped modeling it; put-back
/// would otherwise keep it forever. Discovery simply runs again.
fn drop_detected_machine(doc: &mut Json) -> Res<()> {
    doc.shift_remove("detected-machine");
    Ok(())
}

/// A knob cactup recognizes (§5): its name plus how to check a value on
/// the way in and how to show the stored form on the way out. Most knobs
/// are free-form ([`KnobSpec::free_form`]); a knob with a closed value set
/// supplies its own `validate`/`render` (see `wisdom-frequency`, which
/// stores an ordinal but always renders the name).
pub struct KnobSpec {
    pub name: &'static str,
    /// Validate + normalize a user-supplied value into the stored form.
    pub validate: fn(&str) -> Res<String>,
    /// Render the stored form for display.
    pub render: fn(&str) -> String,
    /// Part of [`Database::knob_snapshot`], i.e. visible to `@KNOB(name)@`
    /// and frozen into restart/build/test metadata. False only for the
    /// maintenance knobs ([`KnobSpec::maintenance`]).
    pub snapshot: bool,
}

impl KnobSpec {
    const fn free_form(name: &'static str) -> Self {
        Self { name, validate: |v| Ok(v.to_owned()), render: str::to_owned, snapshot: true }
    }

    /// A knob that configures cactup itself (self-update, MDB sync, the
    /// build cache) rather than a value a job's templates read, so it never
    /// enters the knob snapshot. One a build depends on all the same is
    /// resolved and frozen by the code that owns it (`objcache::stage`).
    const fn maintenance(name: &'static str, validate: fn(&str) -> Res<String>) -> Self {
        Self { name, validate, render: str::to_owned, snapshot: false }
    }
}

/// Knobs cactup recognizes (§5). `mail` is derived from `git config
/// user.email` when unset. `mail-type` has no default here: its words are
/// the scheduler's, so each script names its own (`ALL` for Slurm).
pub const KNOWN_KNOBS: &[KnobSpec] = &[
    KnobSpec::free_form("allocation"),
    KnobSpec::free_form("mail"),
    KnobSpec::free_form("mail-type"),
    KnobSpec::free_form("queue"),
    KnobSpec::free_form("build-queue"),
    KnobSpec {
        name: "wisdom-frequency",
        validate: crate::commands::wisdom::validate_frequency,
        render: crate::commands::wisdom::render_frequency,
        snapshot: true,
    },
    KnobSpec {
        name: "wisdom-kind",
        validate: crate::commands::wisdom::validate_kind,
        render: str::to_owned,
        snapshot: true,
    },
    KnobSpec::maintenance("autoupdate", crate::update::validate_autoupdate),
    KnobSpec::maintenance("update-url", crate::update::validate_update_url),
    KnobSpec::maintenance("mdb-url", crate::update::validate_mdb_url),
    KnobSpec::maintenance(crate::cactarium::URL_KNOB, crate::cactarium::validate_url),
    KnobSpec::maintenance("build-cache", crate::objcache::validate_mode),
    KnobSpec::maintenance("build-cache-relocate", crate::objcache::validate_relocate),
    KnobSpec::maintenance("build-cache-preserve-exact-warnings", crate::objcache::validate_exact_warnings),
    KnobSpec::maintenance("build-cache-size", crate::objcache::validate_size),
    KnobSpec::maintenance(PIN_INST, |v| Pin::validate(PIN_INST, v)),
    KnobSpec::maintenance(PIN_CONFIG, |v| Pin::validate(PIN_CONFIG, v)),
    // One knob per `[paths]` key (`mdb::meta::path_fields`), over the
    // machine's value (§4.2, §5).
    KnobSpec::maintenance("install-home", |v| crate::mdb::meta::validate_path_knob("install-home", v)),
    KnobSpec::maintenance("simulation-home", |v| crate::mdb::meta::validate_path_knob("simulation-home", v)),
    KnobSpec::maintenance("test-home", |v| crate::mdb::meta::validate_path_knob("test-home", v)),
    KnobSpec::maintenance("scratch-home", |v| crate::mdb::meta::validate_path_knob("scratch-home", v)),
    KnobSpec::maintenance("build-cache-home", |v| crate::mdb::meta::validate_path_knob("build-cache-home", v)),
    KnobSpec::maintenance("inputs-home", |v| crate::mdb::meta::validate_path_knob("inputs-home", v)),
];

/// The knob that pins the active installation (§3.4).
pub const PIN_INST: &str = "pin-inst";
/// The knob that pins the active config, of every installation (§3.4).
pub const PIN_CONFIG: &str = "pin-config";

/// The values of [`PIN_INST`] and [`PIN_CONFIG`]: whether a new installation
/// (config) leaves the active one active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    Never,
    /// Set by `use --pin`, until a `use` without it.
    Once,
    /// `use` implies `--pin`, and never changes it.
    Always,
}

impl Pin {
    const ALL: [Self; 3] = [Self::Never, Self::Once, Self::Always];

    pub fn name(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Once => "once",
            Self::Always => "always",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pin| pin.name() == value)
    }

    /// Knob validator (§5): stores the name form.
    fn validate(knob: &str, value: &str) -> Res<String> {
        match Self::parse(value.trim()) {
            Some(pin) => Ok(pin.name().to_owned()),
            None => bail!("Invalid {knob} value \"{value}\" (valid: never, once, always)"),
        }
    }

    /// Read leniently, as every knob is: what is not one of the values
    /// (blank, or a newer cactup's) is the default, `never`.
    fn read(value: Option<&str>) -> Self {
        value.and_then(Self::parse).unwrap_or(Self::Never)
    }
}

/// What a `use` did to its pin ([`Database::repin`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repinned {
    Pinned,
    Unpinned,
    /// It was not pinned, and is not.
    NotPinned,
    /// The stored knob is `always`, which `use` never changes.
    Always,
}

/// What became of the active installation (config) when another was made
/// ([`activate_new`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activation {
    Switched,
    /// `active` is pinned and was left active.
    KeptPinned { active: String },
    /// The new one was the active one already.
    AlreadyActive,
}

/// Make `new` the active one (§3.4), unless `pin` holds the one that is. One
/// that no longer `exists` holds nothing: a pin protects a choice, and there
/// is none.
pub fn activate_new(
    active: &mut Option<String>,
    new: &str,
    pin: Pin,
    exists: impl FnOnce(&str) -> bool,
) -> Activation {
    match active.as_deref().filter(|active| exists(active)) {
        Some(active) if active == new => return Activation::AlreadyActive,
        Some(active) if pin != Pin::Never => {
            return Activation::KeptPinned { active: active.to_owned() };
        }
        _ => {}
    }
    *active = Some(new.to_owned());
    Activation::Switched
}

/// Standard knobs of earlier releases, with what replaces each (§5). A
/// stored value stays on disk for an older binary to read, but it is no
/// knob: never in the snapshot, never listed as custom, and setting one is
/// refused. A stored `email` still stands in for an unset `mail`.
pub const RETIRED_KNOBS: &[(&str, &str)] = &[
    ("email", "Use the mail knob instead."),
    ("user", "cactup uses the login name of whoever runs it."),
];

/// What replaces a retired knob, if `name` is one.
pub fn retired_knob(name: &str) -> Option<&'static str> {
    RETIRED_KNOBS.iter().find(|(retired, _)| *retired == name).map(|(_, instead)| *instead)
}

/// The spec for a knob name, if cactup recognizes it.
pub fn knob_spec(name: &str) -> Option<&'static KnobSpec> {
    KNOWN_KNOBS.iter().find(|s| s.name == name)
}

/// Check a knob identifier (§5): kebab-case — lowercase `a-z` only, digits
/// allowed after the first character, dashes allowed anywhere but first and
/// last. Every standard knob name satisfies this; custom knobs must.
pub fn validate_knob_name(name: &str) -> Res<()> {
    let bytes = name.as_bytes();
    let ok = !bytes.is_empty()
        && bytes[0].is_ascii_lowercase()
        && bytes[bytes.len() - 1] != b'-'
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if !ok {
        bail!(
            "\"{name}\" is not a valid knob name; use lowercase letters, digits and dashes, \
             starting with a letter and not ending with a dash"
        );
    }
    // `cactup knob <subcommand>` shares the positional slot with knob names,
    // so a knob by that name could be created but never read or deleted.
    if RESERVED_KNOB_NAMES.contains(&name) {
        bail!("\"{name}\" is a `cactup knob` subcommand and cannot be used as a knob name");
    }
    Ok(())
}

/// Knob names taken by `cactup knob` subcommands (§5).
const RESERVED_KNOB_NAMES: &[&str] = &["delete"];

/// Turn a user-supplied `-K`/`cactup knob` value into the stored form: a
/// standard knob's `validate` (which rejects bad values and normalizes),
/// verbatim for a custom knob (after checking the name).
pub fn knob_stored_form(name: &str, value: &str) -> Res<String> {
    if let Some(instead) = retired_knob(name) {
        bail!("The {name} knob is retired.\n{instead}");
    }
    match knob_spec(name) {
        Some(spec) => (spec.validate)(value),
        None => {
            validate_knob_name(name)?;
            Ok(value.to_owned())
        }
    }
}

/// The stored form for display: a standard knob's `render`, verbatim for a
/// custom knob.
pub fn knob_display_form(name: &str, stored: &str) -> String {
    match knob_spec(name) {
        Some(spec) => (spec.render)(stored),
        None => stored.to_owned(),
    }
}

/// The `-K NAME=VALUE` overlay for this process (§5.1): stored-form values,
/// applied to every snapshot [`Db::read`] hands out and never persisted.
/// Installed once by `main` before the first read.
static KNOB_OVERRIDES: OnceLock<IndexMap<String, String>> = OnceLock::new();

/// Install the `-K` overlay. A second call is a no-op (`main` calls it once).
pub fn set_knob_overrides(overrides: IndexMap<String, String>) {
    let _ = KNOB_OVERRIDES.set(overrides);
}

/// The `-K` overlay, empty when none was given.
pub fn knob_overrides() -> &'static IndexMap<String, String> {
    static EMPTY: LazyLock<IndexMap<String, String>> = LazyLock::new(IndexMap::new);
    KNOB_OVERRIDES.get().unwrap_or(&EMPTY)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct CactusInstallation {
    pub alias: String,
    pub release: Option<String>,
    pub path: String,
    /// For a **custom installation** (`install --thornlist`, where `release` is
    /// `None`): the thornlist file it was installed from. Without it "(custom
    /// installation)" is all we can say about where the tree came from. `None`
    /// for release installs, and for custom ones registered before this was
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thornlist: Option<String>,
    /// For an installation made from a `.sim` file (`install --simfile`,
    /// §8.9): the file it was made from — the third kind of install-time
    /// provenance, beside a release and a custom thornlist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simfile: Option<String>,
    /// For an installation made from a Cactarium stack release (`install
    /// owner/stack@version`, §8.10): the exact release, as `owner/stack@v`
    /// (or `@head`/`@master` for the unpinned forms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    /// Where to report problems with the stack release the tree is on now
    /// (installed, or refetched to), as Cactarium gave it: the stack's
    /// declared contact, else its repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_contact: Option<String>,
    /// What the tree is on *now*, when an `installation refetch` with an
    /// explicit source moved it away from its install-time provenance
    /// (§2.1). `release`/`thornlist` above are never rewritten — they record
    /// how the installation was created; this pair records where a refetch
    /// took it. Absent until the first explicit-source refetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_thornlist: Option<String>,
    /// Repos the last refetch did not fetch — skipped as dirty, or failed —
    /// and why. Non-empty means the tree only *partially* conforms to the
    /// recorded thornlist above: those thorns on disk still hold what they
    /// held before. Recorded because the thornlist is adopted on disk even
    /// when some repos are skipped or a fetch errors, so the DB would
    /// otherwise assert a conformance the tree does not have. Cleared by any
    /// refetch that fetches every repo the list names (e.g. `refetch -f`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub unfetched_repos: IndexMap<String, UnfetchedRepo>,
    /// For an installation made by `installation cp`: the alias of the one it
    /// was copied from, at the time of the copy. Provenance only, like
    /// `release`: the copy owns every file of its tree, and the source may
    /// since have been deleted or replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
}

/// A repo the last refetch did not fetch, and why: a deliberate skip (the
/// repo has local state) or an outright failure (the fetch was attempted and
/// errored). The two are not the same kind of fact — a skip is a supported
/// workflow the user may have intended, a failure is not — so callers must
/// keep them distinguishable rather than lumping both into one count.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct UnfetchedRepo {
    /// Why it did not get fetched — a deliberate skip or an outright error.
    pub reason: UnfetchedReason,
    /// The thorns this repo backs. For a failed download/external component,
    /// which backs no other thorn, this is the component itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thorns: Vec<String>,
    /// For `Skipped`, the dirty-state description (`local commits`, …); for
    /// `Failed`, the error text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum UnfetchedReason {
    /// Left alone deliberately: the repo has local state (modifications,
    /// local commits, a switched branch, an in-progress rebase, …). A
    /// supported workflow, not an error — `--overwrite-modified`/`-f`
    /// fetches over it if that was not what the user wanted.
    Skipped,
    /// The fetch was attempted and errored. The user asked for this repo and
    /// did not get it, so this is an error state, reported more loudly.
    Failed,
}

impl CactusInstallation {
    /// Thorns whose on-disk contents do not conform to the recorded
    /// thornlist, i.e. the thorns backed by every unfetched repo.
    pub fn unfetched_thorn_count(&self) -> usize {
        self.unfetched_repos.values().map(|r| r.thorns.len()).sum()
    }

    /// Repos that errored out — an error state, not a choice, reported more
    /// loudly than a skip.
    pub fn failed_repo_count(&self) -> usize {
        self.unfetched_repos.values().filter(|r| r.reason == UnfetchedReason::Failed).count()
    }

    /// Repos deliberately left alone because they hold local state.
    pub fn skipped_repo_count(&self) -> usize {
        self.unfetched_repos.values().filter(|r| r.reason == UnfetchedReason::Skipped).count()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Database {
    pub cactup_version: String,
    /// alias → installation.
    #[serde(default)]
    pub installations: IndexMap<String, CactusInstallation>,
    /// Default installation to use for most commands.
    #[serde(default)]
    pub active_installation: Option<String>,
    /// Global default values (§5). A `~/.cactup` lives on exactly one
    /// machine, so knobs are a single flat map, not keyed by machine.
    #[serde(default)]
    pub knobs: IndexMap<String, String>,
    /// The discovered machine, stamped with where it was last verified
    /// (§4.3). Absent until discovery first succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected: Option<DetectedMachine>,
    /// The knobs this snapshot's command line laid over the stored ones
    /// (`-K`, and `-a` as `-K allocation=`, §5.1); never stored.
    #[serde(skip)]
    overlaid: Vec<String>,
}

/// The discovery cache (§4.3): which machine this `~/.cactup` resolved to,
/// and the host and login session that last confirmed it. A command whose
/// hostname and session both match the stamp trusts the name outright;
/// anything else re-verifies it against the machine's own matcher first, so
/// a `~/.cactup` shared between clusters cannot carry one cluster's machine
/// onto another unnoticed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct DetectedMachine {
    pub name: String,
    /// The discovery hostname (`--hostname` → `~/.hostname` → system) the
    /// name was last verified for.
    pub hostname: String,
    /// The login session (`<session-id>:<leader-start-time>`, from /proc)
    /// that verification happened in; absent when /proc has no answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

impl DetectedMachine {
    /// Was this record stamped for exactly this host and login session? An
    /// unknown session on either side never counts as current: it costs one
    /// regex (or one python3) to be sure, and being wrong costs a job.
    pub fn is_current(&self, hostname: &str, session: Option<&str>) -> bool {
        self.hostname == hostname && session.is_some() && self.session.as_deref() == session
    }
}

impl Database {
    pub fn new() -> Self {
        Self {
            cactup_version: crate::VERSION.to_owned(),
            installations: IndexMap::new(),
            active_installation: None,
            knobs: IndexMap::new(),
            detected: None,
            overlaid: Vec::new(),
        }
    }

    /// The stored knob value, if set.
    pub fn knob(&self, name: &str) -> Option<&str> {
        self.knobs.get(name).map(String::as_str)
    }

    /// Whether the user has given knob `name` a value, blank included: a
    /// stored value, or for `mail` the retired `email` it derives from. The
    /// setup prompts ask only for a knob not answered yet.
    pub fn knob_answered(&self, name: &str) -> bool {
        self.knob(name).is_some() || (name == "mail" && self.knob("email").is_some())
    }

    /// Remove retired knob `name`: `None` when none is stored, else whether
    /// it moved to `mail`. A stored `email` is what `mail` derives from while
    /// `mail` is unset, so it moves there: removing it neither drops the
    /// address nor turns a blank one (notifications off) into git's address.
    pub fn remove_retired_knob(&mut self, name: &str) -> Option<bool> {
        let value = self.knobs.shift_remove(name)?;
        let moved = name == "email" && !self.knobs.contains_key("mail");
        if moved {
            self.knobs.insert("mail".to_owned(), value);
        }
        Some(moved)
    }

    /// The effective knob value: stored → built-in/derived default (§5).
    pub fn knob_or_default(&self, name: &str) -> Option<String> {
        if let Some(v) = self.knob(name) {
            return Some(v.to_owned());
        }
        match name {
            // The retired `email` knob, as an older release stored it, then
            // the git identity.
            "mail" => self.knob("email").map(str::to_owned).or_else(git_config_email),
            // Stored form (§5): frequency is an ordinal, 2 = "normal".
            "wisdom-frequency" => Some("2".to_owned()),
            "wisdom-kind" => Some("all".to_owned()),
            "autoupdate" => Some(crate::update::AutoUpdate::Auto.name().to_owned()),
            "update-url" => Some(crate::update::DEFAULT_UPDATE_URL.to_owned()),
            "mdb-url" => Some(crate::update::DEFAULT_MDB_URL.to_owned()),
            crate::cactarium::URL_KNOB => Some(crate::cactarium::DEFAULT_URL.to_owned()),
            "build-cache" => Some(crate::objcache::Mode::Serve.name().to_owned()),
            "build-cache-relocate" => Some("yes".to_owned()),
            "build-cache-preserve-exact-warnings" => Some("false".to_owned()),
            PIN_INST | PIN_CONFIG => Some(Pin::Never.name().to_owned()),
            _ => None,
        }
    }

    pub fn set_knob(&mut self, name: &str, value: String) {
        self.knobs.insert(name.to_owned(), value);
    }

    /// The pin in force for `knob` ([`PIN_INST`] or [`PIN_CONFIG`]): this
    /// command's `-K`, else the stored one. Asked explicitly, since a
    /// [`Db::update`] closure sees no overlay.
    pub fn pin(&self, knob: &str) -> Pin {
        self.pin_under(knob, knob_overrides())
    }

    fn pin_under(&self, knob: &str, overlay: &IndexMap<String, String>) -> Pin {
        Pin::read(overlay.get(knob).map(String::as_str).or(self.knob(knob)))
    }

    /// What `use` does to pin `knob` (§3.4), inside a [`Db::update`] closure:
    /// `pin` is its `--pin`, implied where the pin in force is `always`. A
    /// stored `always` stays; `never` is stored as no value.
    pub fn repin(&mut self, knob: &str, pin: bool) -> Repinned {
        self.repin_under(knob, pin, knob_overrides())
    }

    fn repin_under(&mut self, knob: &str, pin: bool, overlay: &IndexMap<String, String>) -> Repinned {
        let stored = Pin::read(self.knob(knob));
        if stored == Pin::Always {
            return Repinned::Always;
        }
        if pin || self.pin_under(knob, overlay) == Pin::Always {
            self.set_knob(knob, Pin::Once.name().to_owned());
            return Repinned::Pinned;
        }
        self.knobs.shift_remove(knob);
        if stored == Pin::Once { Repinned::Unpinned } else { Repinned::NotPinned }
    }

    /// The pinned one is gone: a `once` was for it alone, and must not pin
    /// what becomes active next (§3.4). Whether there was one to clear. Inside
    /// a [`Db::update`] closure, like [`Self::repin`].
    pub fn clear_once(&mut self, knob: &str) -> bool {
        let once = Pin::read(self.knob(knob)) == Pin::Once;
        if once {
            self.knobs.shift_remove(knob);
        }
        once
    }

    /// Register installation `alias` and make it the active one, unless the
    /// active one is pinned (§3.4). Called inside a [`Db::update`] closure.
    pub fn insert_new(&mut self, alias: &str, entry: CactusInstallation) -> Activation {
        let pin = self.pin(PIN_INST);
        let activation = activate_new(&mut self.active_installation, alias, pin, |a| self.installations.contains_key(a));
        self.installations.insert(alias.to_owned(), entry);
        activation
    }

    /// The stored custom knobs (§5) — every entry that is not a standard
    /// knob — in insertion order.
    pub fn custom_knobs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.knobs
            .iter()
            .filter(|(name, _)| knob_spec(name).is_none() && retired_knob(name).is_none())
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// Lay the `-K` overlay (§5.1) over the stored knobs. Applied to read
    /// snapshots only — a `Db::update` closure sees the disk state, so an
    /// override is never written back.
    fn apply_knob_overrides(&mut self) {
        self.apply_overlay(knob_overrides());
    }

    /// Lay a command-line knob overlay over this snapshot, remembering
    /// which knobs it names ([`Self::is_overlaid`]).
    pub fn apply_overlay(&mut self, overlay: &IndexMap<String, String>) {
        for (name, value) in overlay {
            self.knobs.insert(name.clone(), value.clone());
            self.overlaid.push(name.clone());
        }
    }

    /// Whether this command's overlay set knob `name`: the command line
    /// outranks a simulation's own value of it (§5.1).
    pub fn is_overlaid(&self, name: &str) -> bool {
        self.overlaid.iter().any(|n| n == name)
    }

    /// The effective knob values as `@KNOB(name)@` sees them (§6.1): every
    /// standard knob that has a stored or derived value, in display form,
    /// plus every custom knob. Frozen into restart/build/test metadata at
    /// submit time so the compute node never reads the DB (D11). The
    /// maintenance knobs (self-update, MDB sync) are left out.
    pub fn knob_snapshot(&self) -> IndexMap<String, String> {
        let mut out = IndexMap::new();
        for spec in KNOWN_KNOBS.iter().filter(|spec| spec.snapshot) {
            if let Some(stored) = self.knob_or_default(spec.name) {
                out.insert(spec.name.to_owned(), (spec.render)(&stored));
            }
        }
        for (name, value) in self.custom_knobs().filter(|(_, v)| !v.is_empty()) {
            out.insert(name.to_owned(), value.to_owned());
        }
        out
    }

    /// Read `path` through [`DATABASE`] (a newer file is refused before the
    /// typed parse), or build a fresh one if the file doesn't exist.
    fn read_from(path: &Path) -> Res<Self> {
        Ok(format::read(path, &DATABASE)?.unwrap_or_else(Self::new))
    }
}

/// Lock-free reads of the database retry this many times on a stale NFS
/// file handle (the file was renamed over mid-read) or a file whose JSON does
/// not parse before falling back to the locked read.
const UNLOCKED_READ_ATTEMPTS: u32 = 3;

/// Handle to the on-disk global DB. Cheap to construct; owns no lock. All
/// access goes through [`Db::read`] / [`Db::update`].
#[derive(Clone)]
pub struct Db {
    path: PathBuf,
    lock_path: PathBuf,
}

impl Db {
    /// Only the knobs of a database this cactup cannot read as a whole
    /// (written by a newer one): taken from the raw JSON, whatever else it
    /// holds, for updating, which is the way out of that refusal and must
    /// still honor the user's update settings (`autoupdate`, `update-url`,
    /// `mdb-url`). Knobs that are not strings are skipped.
    pub fn knobs_only(&self) -> Res<Database> {
        let text = fs::read_to_string(&self.path).with_context(|| format!("Failed to read '{}'", self.path.display()))?;
        let raw: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("Failed to parse '{}'", self.path.display()))?;
        let mut db = Database::new();
        if let Some(knobs) = raw.get("knobs").and_then(|k| k.as_object()) {
            for (name, value) in knobs {
                if let Some(value) = value.as_str() {
                    db.knobs.insert(name.clone(), value.to_owned());
                }
            }
        }
        Ok(db)
    }
}

impl Db {
    /// The production handle under `~/.cactup`.
    pub fn open() -> Res<Db> {
        Ok(Self::in_dir(&crate::CACTUP_ROOT))
    }

    /// A handle rooted at an explicit directory (tests, tools).
    pub fn in_dir(dir: &Path) -> Db {
        Db {
            path: dir.join("database.json"),
            lock_path: dir.join("database.lock"),
        }
    }

    /// Take a snapshot. A snapshot is for reading only — never persist one
    /// (that would be the stale-clobber §2.3 forbids); mutate through
    /// [`Db::update`] instead.
    ///
    /// Reads take no lock (§2.3): the only writer is [`Db::update`], which
    /// renames a complete, fsynced file into place, so the path always names
    /// one whole version and a read sees it or its successor, never a mix.
    /// Locking here only cost every command several synchronous round trips
    /// on NFS (and made a read racing an update fail outright). Anything odd
    /// falls back to the locked read, so the worst case is the old behavior.
    pub fn read(&self) -> Res<Database> {
        let _span = crate::timing::span("Db::read");
        let mut db = match self.read_unlocked() {
            Some(db) => db?,
            None => self.read_locked()?,
        };
        // The `-K` overlay (§5.1) lives on snapshots only: `update` below
        // re-reads the disk state, so an override can never be persisted.
        db.apply_knob_overrides();
        Ok(db)
    }

    /// The lock-free read: `None` means "use the locked read instead". A
    /// missing file goes there at once (no write has happened yet — or this
    /// host still caches a negative lookup from before another host's first
    /// write, which the lock's directory updates normally revalidate). A stale NFS file
    /// handle (the file was renamed over while we read it) or JSON that does
    /// not parse is retried briefly first. Every other verdict is final — a
    /// newer file's upgrade error above all: the locked read could only
    /// repeat it.
    fn read_unlocked(&self) -> Option<Res<Database>> {
        for attempt in 1..=UNLOCKED_READ_ATTEMPTS {
            match fs::read_to_string(&self.path) {
                Ok(contents) => match format::parse(&contents, &self.path, &DATABASE) {
                    Err(e) if format::is_unparsable(&e) => {}
                    result => return Some(result),
                },
                Err(e) if e.kind() == std::io::ErrorKind::StaleNetworkFileHandle => {}
                Err(_) => return None,
            }
            if attempt < UNLOCKED_READ_ATTEMPTS {
                std::thread::sleep(Duration::from_millis(10 * u64::from(attempt)));
            }
        }
        None
    }

    /// The locked read: lock, read, release.
    fn read_locked(&self) -> Res<Database> {
        self.ensure_dir()?;
        let _lock = LinkLock::acquire(&self.lock_path)?;
        Database::read_from(&self.path)
    }

    /// The §2.3 field-scoped read-modify-write: acquire the lock, re-read the
    /// on-disk DB, apply `mutate` (touching only the keys the caller owns),
    /// persist, release. Callers must keep the closure brief — long-running
    /// work happens strictly outside.
    ///
    /// The file is read once: the write puts back the keys this binary does
    /// not model from that same read, and replaces the file atomically (temp
    /// file + fsync + rename), so a kill mid-write never leaves a torn DB.
    pub fn update<T>(&self, mutate: impl FnOnce(&mut Database) -> Res<T>) -> Res<T> {
        let _span = crate::timing::span("Db::update");
        self.ensure_dir()?;
        let _lock = LinkLock::acquire(&self.lock_path)?;
        let (db, on_disk) = format::read_for_write(&self.path, &DATABASE)?;
        let mut db = db.unwrap_or_else(Database::new);
        let result = mutate(&mut db)?;
        db.cactup_version = crate::VERSION.to_owned();
        format::write_over(&self.path, &db, &DATABASE, &on_disk)?;
        Ok(result)
    }

    fn ensure_dir(&self) -> Res<()> {
        let dir = self.path.parent().expect("database path has a parent");
        fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create cactup directory '{}'", dir.display()))
    }
}

fn git_config_email() -> Option<String> {
    let mut command = std::process::Command::new("git");
    command.args(["config", "user.email"]);
    crate::shell::trace_command(&command);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let email = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!email.is_empty()).then_some(email)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_is_a_scoped_rmw_and_read_sees_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());

        db.update(|d| {
            d.active_installation = Some("et".to_owned());
            Ok(())
        })
        .unwrap();
        // A second, field-scoped update must not clobber the first field.
        db.update(|d| {
            d.set_knob("queue", "local".to_owned());
            Ok(())
        })
        .unwrap();

        let snapshot = db.read().unwrap();
        assert_eq!(snapshot.active_installation.as_deref(), Some("et"));
        assert_eq!(snapshot.knob("queue"), Some("local"));
        // The version belongs to the file, first.
        let raw = fs::read_to_string(dir.path().join("database.json")).unwrap();
        assert!(raw.starts_with("{\n  \"schema\": 1,\n  \"cactup-version\""), "{raw}");
        // No lock is left behind by read/update.
        assert!(!dir.path().join("database.lock").exists());
    }

    /// The stamped record round-trips, and a DB written before the stamp
    /// existed (a bare `detected-machine` string) reads as "not detected" —
    /// discovery simply runs again; no migration (§2.1).
    #[test]
    fn detected_machine_record_round_trips_and_old_key_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        fs::write(
            dir.path().join("database.json"),
            r#"{ "cactup-version": "0.1.0", "detected-machine": "mike" }"#,
        )
        .unwrap();
        assert_eq!(db.read().unwrap().detected, None);

        let record = DetectedMachine {
            name: "mike".into(),
            hostname: "mike1.hpc.lsu.edu".into(),
            session: Some("7:42".into()),
        };
        db.update(|d| {
            d.detected = Some(record.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(db.read().unwrap().detected, Some(record.clone()));
        let text = fs::read_to_string(dir.path().join("database.json")).unwrap();
        assert!(text.contains("\"detected\": {") && !text.contains("detected-machine"), "{text}");
        assert!(record.is_current("mike1.hpc.lsu.edu", Some("7:42")));
        assert!(!record.is_current("mike2.hpc.lsu.edu", Some("7:42")));
        assert!(!record.is_current("mike1.hpc.lsu.edu", Some("8:42")));
        assert!(!record.is_current("mike1.hpc.lsu.edu", None));
        let unknown = DetectedMachine { session: None, ..record };
        assert!(!unknown.is_current("mike1.hpc.lsu.edu", None));
    }

    /// Every field set, every collection non-empty, and no `..`: a new field
    /// fails to compile here, and the shape pin then says what to do.
    /// Every value of every enum the database holds, in a match with no
    /// wildcard: a new value fails to compile here until it is in the sample
    /// (an older binary meeting it would fail to read the whole database).
    fn every_unfetched_reason() -> [UnfetchedReason; 2] {
        // Each value's place in `all`: a new value fails to compile here until
        // it is given the next place — and then goes into `all` too, which
        // must hold every place exactly once (checked below; Rust cannot list
        // an enum's values, so the place given is what this relies on).
        let place = |reason: &UnfetchedReason| match reason {
            UnfetchedReason::Skipped => 0,
            UnfetchedReason::Failed => 1,
        };
        let all = [UnfetchedReason::Skipped, UnfetchedReason::Failed];
        let mut places: Vec<usize> = all.iter().map(place).collect();
        places.sort();
        assert_eq!(places, (0..all.len()).collect::<Vec<_>>(), "every UnfetchedReason, once");
        all
    }

    fn exhaustive_sample() -> Database {
        let mut unfetched_repos = IndexMap::new();
        for (i, reason) in every_unfetched_reason().into_iter().enumerate() {
            unfetched_repos.insert(
                format!("CarpetX{i}"),
                UnfetchedRepo {
                    reason,
                    thorns: vec!["CarpetX/Algo".to_owned(), "CarpetX/Loop".to_owned()],
                    detail: Some("local modifications (Loop/src/loop.cxx)".to_owned()),
                },
            );
        }
        let mut installations = IndexMap::new();
        installations.insert(
            "et".to_owned(),
            CactusInstallation {
                alias: "et".to_owned(),
                release: Some("ET_2026_05".to_owned()),
                path: "/home/user/.cactup/cacti/et".to_owned(),
                thornlist: Some("/home/user/lists/mine.th".to_owned()),
                current_release: Some("master".to_owned()),
                current_thornlist: Some(
                    "/home/user/.cactup/cacti/et/Cactus/thornlists/mine.th".to_owned(),
                ),
                simfile: Some("/home/user/sims/bbh.sim".to_owned()),
                stack: Some("et/et-stack@2026.5.0".to_owned()),
                stack_contact: Some("https://github.com/EinsteinToolkit/manifest/issues".to_owned()),
                unfetched_repos,
                copied_from: Some("et-old".to_owned()),
            },
        );
        let mut knobs = IndexMap::new();
        knobs.insert("queue".to_owned(), "workq".to_owned());
        Database {
            cactup_version: "0.1.0".to_owned(),
            installations,
            active_installation: Some("et".to_owned()),
            knobs,
            detected: Some(DetectedMachine {
                name: "workstation".to_owned(),
                hostname: "workstation".to_owned(),
                session: Some("4242:1234567".to_owned()),
            }),
            // Never stored (`serde(skip)`), so it plays no part in the shape.
            overlaid: Vec::new(),
        }
    }

    #[test]
    fn database_format_generic_tests() {
        use crate::format::testing::*;
        let fixtures = fixture_dir("database");
        descriptor_is_consistent(&DATABASE);
        shape_is_pinned(&DATABASE, &fixtures, &exhaustive_sample());
        every_fixture_loads::<Database, _>(&DATABASE, &fixtures);
        let invalid = r#"{"installations": 7}"#;
        newer_is_refused::<Database, _>(&DATABASE, "database.json", invalid, &exhaustive_sample());
        unknown_keys_survive(
            &DATABASE,
            "database.json",
            &exhaustive_sample(),
            &["installations", "et"],
            |d: &mut Database| d.detected = None,
            &["detected"],
        );
    }

    /// The shipped shapes read as what they recorded: a file from before the
    /// `schema` key, and one from before the stamped `detected` record.
    #[test]
    fn old_database_shapes_read() {
        let dir = database_fixtures();
        let noschema = Database::read_from(&dir.join("v1-noschema.json")).unwrap();
        assert_eq!(noschema.installations["ET_2026_05"].release.as_deref(), Some("ET_2026_05"));
        assert_eq!(noschema.active_installation.as_deref(), Some("ET_2026_05"));
        assert!(noschema.knobs.is_empty() && noschema.detected.is_none());
        let detected_machine = Database::read_from(&dir.join("v1-detected-machine.json")).unwrap();
        assert_eq!(detected_machine.detected, None);
        // A custom installation registered before cactup recorded the thornlist
        // it came from still reads; `show`/`list` just cannot name the source.
        assert_eq!(detected_machine.installations["ET_2026_05"].thornlist, None);
        assert_eq!(detected_machine.installations["custom"].failed_repo_count(), 1);
        assert_eq!(detected_machine.knob("queue"), Some("workq"));
    }

    fn database_fixtures() -> PathBuf {
        crate::format::testing::fixture_dir("database")
    }

    /// A newer database is refused by the lock-free read itself, without
    /// falling back to the locked read (a held lock would fail that one with
    /// "locked by …"); every path leaves the file untouched.
    #[test]
    fn newer_database_is_refused_without_the_locked_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        let path = dir.path().join("database.json");
        let newer = r#"{ "schema": 2, "cactup-version": "99.0.0", "installations": 7 }"#;
        fs::write(&path, newer).unwrap();
        let held = LinkLock::acquire(&dir.path().join("database.lock")).unwrap();
        let err = format!("{:#}", db.read().unwrap_err());
        assert!(err.contains(&format!("'{}' was written by a newer cactup", path.display())), "{err}");
        assert!(err.contains("database schema 2") && err.contains("reads up to 1"), "{err}");
        drop(held);
        let err = format!("{:#}", db.update(|_| Ok(())).unwrap_err());
        assert!(err.contains("upgrade cactup"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    }

    /// JSON that does not parse is still retried and then handed to the
    /// locked read (here it meets the held lock); the lock-free read itself
    /// answers "fall back".
    #[test]
    fn unparsable_database_falls_back_to_the_locked_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        fs::write(dir.path().join("database.json"), "{ \"schema\": 1, ").unwrap();
        assert!(db.read_unlocked().is_none());
        let held = LinkLock::acquire(&dir.path().join("database.lock")).unwrap();
        let err = format!("{:#}", db.read().unwrap_err());
        assert!(err.contains("is locked by"), "{err}");
        drop(held);
    }

    /// `Db::update` keeps what this binary does not model — at the top level
    /// and inside an installation — in place, and the file's key order.
    #[test]
    fn update_keeps_unknown_keys_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        let path = dir.path().join("database.json");
        fs::write(
            &path,
            r#"{
  "schema": 1,
  "cactup-version": "0.0.1",
  "future": {"x": 1},
  "installations": {
    "et": {"alias": "et", "release": "ET_2026_05", "future-field": 2, "path": "/x"},
    "gone": {"alias": "gone", "release": null, "path": "/y", "future-field": 3}
  },
  "active-installation": "gone",
  "knobs": {}
}"#,
        )
        .unwrap();
        db.update(|d| {
            d.installations.shift_remove("gone");
            d.active_installation = None;
            d.set_knob("queue", "workq".to_owned());
            Ok(())
        })
        .unwrap();
        let doc: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let keys: Vec<_> = doc.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["schema", "cactup-version", "future", "installations", "active-installation", "knobs"]
        );
        assert_eq!(doc["future"], serde_json::json!({"x": 1}));
        let et: Vec<_> = doc["installations"]["et"].as_object().unwrap().keys().collect();
        assert_eq!(et, ["alias", "release", "future-field", "path"]);
        // What the writer removed stays removed, unknown keys and all.
        assert!(doc["installations"].get("gone").is_none());
        assert_eq!(doc["active-installation"], serde_json::Value::Null);
        assert_eq!(doc["cactup-version"], crate::VERSION);
    }

    /// A sub-record its writer replaces whole (a newly detected machine, a
    /// repo's unfetched record) does not inherit the old one's unknown keys.
    #[test]
    fn records_replaced_whole_keep_no_stale_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        let path = dir.path().join("database.json");
        fs::write(
            &path,
            r#"{"schema": 1, "cactup-version": "0.0.1",
  "installations": {"et": {"alias": "et", "release": null, "path": "/x", "future-field": 2,
    "unfetched-repos": {"CarpetX": {"reason": "skipped", "thorns": [], "verified-by": "old"}}}},
  "knobs": {},
  "detected": {"name": "mike", "hostname": "mike1", "verified-by": "old"}}"#,
        )
        .unwrap();
        db.update(|d| {
            d.detected = Some(DetectedMachine { name: "qbd".into(), hostname: "qbd2".into(), session: None });
            let et = d.installations.get_mut("et").unwrap();
            et.unfetched_repos.insert(
                "CarpetX".into(),
                UnfetchedRepo { reason: UnfetchedReason::Failed, thorns: vec![], detail: None },
            );
            Ok(())
        })
        .unwrap();
        let doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(doc["detected"].get("verified-by").is_none(), "{doc}");
        assert!(doc["installations"]["et"]["unfetched-repos"]["CarpetX"].get("verified-by").is_none(), "{doc}");
        assert_eq!(doc["installations"]["et"]["future-field"], 2, "an edited record keeps its keys");
    }

    /// Reads take no lock: a read succeeds while another process holds the
    /// database lock (it used to fail with "locked by …"), and leaves no
    /// lock or temp files behind.
    #[test]
    fn read_needs_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        db.update(|d| {
            d.set_knob("queue", "local".to_owned());
            Ok(())
        })
        .unwrap();
        let held = LinkLock::acquire(&dir.path().join("database.lock")).unwrap();
        assert_eq!(db.read().unwrap().knob("queue"), Some("local"));
        drop(held);
        let names: Vec<_> =
            fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["database.json"]);
    }

    /// No database yet: the read falls back to the locked path and returns a
    /// fresh one, as before.
    #[test]
    fn read_of_a_missing_database_is_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(&dir.path().join("not-yet"));
        let snapshot = db.read().unwrap();
        assert!(snapshot.installations.is_empty() && snapshot.knobs.is_empty());
        // The locked read ran: it creates the directory, and releases its lock.
        assert!(dir.path().join("not-yet").is_dir());
        assert!(!dir.path().join("not-yet/database.lock").exists());
    }

    /// A file that never parses is retried, then reported by the locked read
    /// exactly as before.
    #[test]
    fn unparsable_database_still_reports_the_parse_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("database.json"), "{ not json").unwrap();
        let err = format!("{:#}", Db::in_dir(dir.path()).read().unwrap_err());
        assert!(err.contains("Failed to parse database"), "{err}");
    }

    /// Reads racing a stream of updates always see one whole version.
    #[test]
    fn reads_racing_updates_never_fail() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        db.update(|_| Ok(())).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for i in 0..200 {
                    db.update(|d| {
                        d.set_knob("queue", format!("q{i}"));
                        Ok(())
                    })
                    .unwrap();
                }
            });
            for _ in 0..500 {
                db.read().unwrap();
            }
        });
        assert_eq!(db.read().unwrap().knob("queue"), Some("q199"));
    }

    /// A custom installation's thornlist provenance survives a write/read
    /// round-trip — it is the only thing that identifies such an installation,
    /// since it has no release name.
    #[test]
    fn custom_installation_records_its_thornlist() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        db.update(|d| {
            d.installations.insert(
                "custom".to_owned(),
                CactusInstallation {
                    alias: "custom".to_owned(),
                    release: None,
                    path: "/x".to_owned(),
                    thornlist: Some("/home/u/lists/mine.th".to_owned()),
                    simfile: None,
                    stack: None,
                    current_release: None,
                    current_thornlist: None,
                    stack_contact: None,
                    unfetched_repos: IndexMap::new(),
                    copied_from: None,
                },
            );
            Ok(())
        })
        .unwrap();

        let snapshot = db.read().unwrap();
        let entry = &snapshot.installations["custom"];
        assert_eq!(entry.release, None);
        assert_eq!(entry.thornlist.as_deref(), Some("/home/u/lists/mine.th"));
        // Release installs stay clean: the key is skipped when unset, so
        // existing database.json files gain nothing.
        let raw = fs::read_to_string(dir.path().join("database.json")).unwrap();
        assert!(raw.contains("mine.th"), "{raw}");
    }

    /// `unfetched_repos` — the partial-conformance marker — survives a
    /// write/read round-trip with its order and contents intact (a `Skipped`
    /// and a `Failed` entry alike), and stays invisible in the JSON (no key
    /// emitted) when empty, so pre-existing `database.json` files gain
    /// nothing from this field.
    #[test]
    fn unfetched_repos_records_partial_conformance() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        let mut unfetched = IndexMap::new();
        unfetched.insert(
            "carpetx".to_owned(),
            UnfetchedRepo {
                reason: UnfetchedReason::Skipped,
                thorns: vec!["CarpetX/Algo".to_owned(), "CarpetX/BoxUtils".to_owned()],
                detail: Some("local commits".to_owned()),
            },
        );
        unfetched.insert(
            "openpmd-api".to_owned(),
            UnfetchedRepo {
                reason: UnfetchedReason::Failed,
                thorns: vec!["ExternalLibraries/openPMD".to_owned()],
                detail: Some("connection reset by peer".to_owned()),
            },
        );
        db.update(|d| {
            d.installations.insert(
                "et".to_owned(),
                CactusInstallation {
                    alias: "et".to_owned(),
                    release: Some("ET_2026_05".to_owned()),
                    path: "/x".to_owned(),
                    thornlist: None,
                    simfile: None,
                    stack: None,
                    current_release: None,
                    current_thornlist: None,
                    stack_contact: None,
                    unfetched_repos: unfetched,
                    copied_from: None,
                },
            );
            Ok(())
        })
        .unwrap();

        let snapshot = db.read().unwrap();
        let entry = &snapshot.installations["et"];
        let carpetx = &entry.unfetched_repos["carpetx"];
        assert_eq!(carpetx.reason, UnfetchedReason::Skipped);
        assert_eq!(carpetx.thorns, vec!["CarpetX/Algo".to_owned(), "CarpetX/BoxUtils".to_owned()]);
        assert_eq!(carpetx.detail.as_deref(), Some("local commits"));
        let openpmd = &entry.unfetched_repos["openpmd-api"];
        assert_eq!(openpmd.reason, UnfetchedReason::Failed);
        assert_eq!(openpmd.thorns, vec!["ExternalLibraries/openPMD".to_owned()]);
        assert_eq!(openpmd.detail.as_deref(), Some("connection reset by peer"));
        assert_eq!(entry.unfetched_thorn_count(), 3);
        assert_eq!(entry.failed_repo_count(), 1);
        assert_eq!(entry.skipped_repo_count(), 1);
        let raw = fs::read_to_string(dir.path().join("database.json")).unwrap();
        assert!(raw.contains("unfetched-repos"), "{raw}");

        // A separate DB with only an empty map: the key is skipped entirely
        // — existing database.json files gain nothing from this field.
        let dir2 = tempfile::tempdir().unwrap();
        let db2 = Db::in_dir(dir2.path());
        db2.update(|d| {
            d.installations.insert(
                "clean".to_owned(),
                CactusInstallation {
                    alias: "clean".to_owned(),
                    release: Some("ET_2026_05".to_owned()),
                    path: "/y".to_owned(),
                    thornlist: None,
                    simfile: None,
                    stack: None,
                    current_release: None,
                    current_thornlist: None,
                    stack_contact: None,
                    unfetched_repos: IndexMap::new(),
                    copied_from: None,
                },
            );
            Ok(())
        })
        .unwrap();
        let raw2 = fs::read_to_string(dir2.path().join("database.json")).unwrap();
        assert!(!raw2.contains("unfetched-repos"), "{raw2}");
    }

    #[test]
    fn knob_defaults() {
        let db = Database::new();
        // The scheduler's word, so a script's default, not cactup's.
        assert_eq!(db.knob_or_default("mail-type"), None);
        assert_eq!(db.knob_or_default("allocation"), None);
        // Wisdom defaults (§5): stored forms — the frequency ordinal 2 is
        // rendered as "normal" by the KnobSpec, and kind defaults to "all".
        assert_eq!(db.knob_or_default("wisdom-frequency").as_deref(), Some("2"));
        assert_eq!(db.knob_or_default("wisdom-kind").as_deref(), Some("all"));
        let mut db = db;
        db.set_knob("mail-type", "none".to_owned());
        assert_eq!(db.knob_or_default("mail-type").as_deref(), Some("none"));
    }

    #[test]
    fn retired_knobs_are_no_knobs_but_email_stands_in_for_mail() {
        let mut db = Database::new();
        // As an older release stored them.
        db.set_knob("email", "old@example.org".to_owned());
        db.set_knob("user", "someone".to_owned());
        assert_eq!(db.knob_or_default("mail").as_deref(), Some("old@example.org"));
        let snap = db.knob_snapshot();
        assert_eq!(snap["mail"], "old@example.org");
        assert!(!snap.contains_key("email") && !snap.contains_key("user"), "{snap:?}");
        assert_eq!(db.custom_knobs().count(), 0);
        // A stored mail outranks it, and so does a blank one (an answer of
        // "none").
        db.set_knob("mail", "new@example.org".to_owned());
        assert_eq!(db.knob_or_default("mail").as_deref(), Some("new@example.org"));
        db.set_knob("mail", String::new());
        assert_eq!(db.knob_or_default("mail").as_deref(), Some(""));
        // Neither can be set again.
        for name in ["email", "user"] {
            let err = knob_stored_form(name, "x").unwrap_err().to_string();
            assert!(err.starts_with(&format!("The {name} knob is retired.")), "{err}");
        }
    }

    #[test]
    fn removing_a_stored_email_keeps_what_mail_comes_to() {
        // A blank email (notifications off) stays off: it moves to mail
        // rather than letting mail fall back to git's address.
        let mut db = Database::new();
        db.set_knob("email", String::new());
        assert_eq!(db.remove_retired_knob("email"), Some(true));
        assert_eq!(db.knob("mail"), Some(""));
        assert_eq!(db.knob("email"), None);
        // A stored mail wins already: the email just goes.
        db.set_knob("email", "old@example.org".to_owned());
        assert_eq!(db.remove_retired_knob("email"), Some(false));
        assert_eq!(db.knob("mail"), Some(""));
        // `user` never moves anywhere; nothing stored is nothing removed.
        db.set_knob("user", "someone".to_owned());
        assert_eq!(db.remove_retired_knob("user"), Some(false));
        assert_eq!(db.remove_retired_knob("user"), None);
    }

    #[test]
    fn knob_names_are_kebab_case() {
        for ok in ["a", "queue", "mail-type", "kadath-initial-data", "x1", "a-1-b", "wisdom-frequency"] {
            validate_knob_name(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in ["", "1a", "-a", "a-", "Queue", "mail_type", "a b", "ünï", "a.b", "a/b", "delete"] {
            assert!(validate_knob_name(bad).is_err(), "{bad:?} accepted");
        }
        // Every standard knob passes its own rule.
        for spec in KNOWN_KNOBS {
            validate_knob_name(spec.name).unwrap();
        }
    }

    /// §3.4's table: what `use` with and without `--pin` does to each stored
    /// value, alone and under each `-K`.
    #[test]
    fn use_moves_the_pin_between_never_and_once_only() {
        use Repinned::{Always, NotPinned, Pinned, Unpinned};
        for (stored, overlay, pin, repinned, after) in [
            (None, None, false, NotPinned, None),
            (None, None, true, Pinned, Some("once")),
            (Some("never"), None, false, NotPinned, None),
            (Some("once"), None, false, Unpinned, None),
            (Some("once"), None, true, Pinned, Some("once")),
            (Some("always"), None, false, Always, Some("always")),
            (Some("always"), None, true, Always, Some("always")),
            // `-K` is never stored; `always` implies `--pin`.
            (None, Some("always"), false, Pinned, Some("once")),
            (Some("once"), Some("always"), false, Pinned, Some("once")),
            (None, Some("once"), false, NotPinned, None),
            (Some("once"), Some("never"), false, Unpinned, None),
            (None, Some("never"), true, Pinned, Some("once")),
            (Some("always"), Some("never"), false, Always, Some("always")),
            // What another cactup stored, and a blank: no pin.
            (Some("until-friday"), None, false, NotPinned, None),
            (Some(""), None, true, Pinned, Some("once")),
        ] {
            let mut db = Database::new();
            if let Some(stored) = stored {
                db.set_knob(PIN_INST, stored.to_owned());
            }
            let overlay = overlay.map(|value| (PIN_INST.to_owned(), value.to_owned())).into_iter().collect();
            let case = format!("{stored:?} under -K {overlay:?}, --pin {pin}");
            assert_eq!(db.repin_under(PIN_INST, pin, &overlay), repinned, "{case}");
            assert_eq!(db.knob(PIN_INST), after, "{case}");
            assert_eq!(db.knob(PIN_CONFIG), None, "{case}");
        }
    }

    #[test]
    fn a_new_one_becomes_active_unless_the_active_one_is_pinned() {
        let there = |active: &str| active == "old";
        let activate = |active: Option<&str>, pin| {
            let mut active = active.map(str::to_owned);
            (activate_new(&mut active, "new", pin, there), active)
        };
        let switched = (Activation::Switched, Some("new".to_owned()));
        assert_eq!(activate(Some("old"), Pin::Never), switched);
        for pin in [Pin::Once, Pin::Always] {
            let kept = Activation::KeptPinned { active: "old".to_owned() };
            assert_eq!(activate(Some("old"), pin), (kept, Some("old".to_owned())));
            // Nothing is active, or what is no longer exists: nothing to keep.
            assert_eq!(activate(None, pin), switched);
            assert_eq!(activate(Some("gone"), pin), switched);
        }
        let mut active = Some("new".to_owned());
        assert_eq!(activate_new(&mut active, "new", Pin::Never, |_| true), Activation::AlreadyActive);
    }

    #[test]
    fn pin_knobs() {
        for knob in [PIN_INST, PIN_CONFIG] {
            let mut db = Database::new();
            assert_eq!(db.knob_or_default(knob).as_deref(), Some("never"));
            for (value, pin) in [("never", Pin::Never), ("once", Pin::Once), (" always ", Pin::Always)] {
                db.set_knob(knob, knob_stored_form(knob, value).unwrap());
                assert_eq!(db.pin(knob), pin);
            }
            let err = knob_stored_form(knob, "yes").unwrap_err().to_string();
            assert_eq!(err, format!("Invalid {knob} value \"yes\" (valid: never, once, always)"));
            assert!(!db.knob_snapshot().contains_key(knob), "no job sees {knob}");
            // A value of a newer cactup is read as the default, not refused.
            db.set_knob(knob, "until-friday".to_owned());
            assert_eq!(db.pin(knob), Pin::Never);
        }
    }

    /// Installations registered by several processes at once: each is there,
    /// and the active one is one of them.
    #[test]
    fn installations_registered_at_once_leave_one_active() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_dir(dir.path());
        let entry = |alias: &str| CactusInstallation {
            alias: alias.to_owned(),
            ..exhaustive_sample().installations.shift_remove("et").unwrap()
        };
        let aliases = ["a", "b", "c", "d"];
        std::thread::scope(|scope| {
            for alias in aliases {
                let (db, entry) = (&db, &entry);
                scope.spawn(move || {
                    // Another one's lock is an error, not a wait.
                    while let Err(e) = db.update(|d| Ok(d.insert_new(alias, entry(alias)))) {
                        assert!(format!("{e:#}").contains("locked by"), "{e:#}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                });
            }
        });
        let db = db.read().unwrap();
        assert!(aliases.iter().all(|a| db.installations.contains_key(*a)));
        assert!(aliases.contains(&db.active_installation.as_deref().unwrap()));
    }

    #[test]
    fn stored_and_display_forms() {
        // Standard knobs go through their spec both ways.
        assert_eq!(knob_stored_form("wisdom-frequency", "chatty").unwrap(), "3");
        assert_eq!(knob_display_form("wisdom-frequency", "3"), "chatty");
        assert!(knob_stored_form("wisdom-frequency", "loud").is_err());
        // Custom knobs are verbatim, but the name must be valid.
        assert_eq!(knob_stored_form("kadath-initial-data", "/x y").unwrap(), "/x y");
        assert_eq!(knob_display_form("kadath-initial-data", "/x y"), "/x y");
        assert!(knob_stored_form("Bad", "v").is_err());
    }

    #[test]
    fn knob_snapshot_covers_standard_and_custom() {
        let mut db = Database::new();
        db.set_knob("allocation", "hpc_xxx".to_owned());
        db.set_knob("wisdom-frequency", "3".to_owned());
        db.set_knob("kadath-initial-data", "/scratch/id.info".to_owned());
        let custom: Vec<_> = db.custom_knobs().collect();
        assert_eq!(custom, [("kadath-initial-data", "/scratch/id.info")]);
        let snap = db.knob_snapshot();
        // Stored, derived-default and custom values, all in display form;
        // knobs with no value at all are absent.
        assert_eq!(snap["allocation"], "hpc_xxx");
        assert_eq!(snap["wisdom-kind"], "all");
        assert!(!snap.contains_key("mail-type"));
        assert_eq!(snap["wisdom-frequency"], "chatty");
        assert_eq!(snap["kadath-initial-data"], "/scratch/id.info");
        // `mail` unset: the git identity, if there is one.
        assert_eq!(snap.get("mail").cloned(), git_config_email());
        assert!(!snap.contains_key("queue"));
        // An empty value (`cactup knob x ""`) is no value: it leaves the
        // snapshot, so @KNOB(…)@ sees it as unset rather than as "".
        db.set_knob("kadath-initial-data", String::new());
        assert!(!db.knob_snapshot().contains_key("kadath-initial-data"));
    }
}
