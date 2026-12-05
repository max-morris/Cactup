//! The machine database (MDB) — spec §4 (layout, meta.toml model, two-layer
//! system/user resolution with name-shadowing, `hostname.regexp` /
//! `discover.py` discovery,
//! scripts/queues/universes and their validation), §7.8 (optionlist TOML +
//! render), §11.2 (test-partition marking & resolution).

pub mod autodetect;
pub mod discover;
pub mod meta;
pub mod migrate;
pub mod optionlist;
pub mod sync;

// Convenience re-exports for the consuming subsystems.
pub use meta::{BuildAction, Hardware, Meta, Phase, Queue, ScriptKind, Universe, WrappedCommand, HOST_UNIVERSE};
pub use optionlist::Optionlist;
pub use migrate::OverlayGenerationError;

use crate::Res;
use anyhow::{anyhow, bail, Context};
use colored::Colorize;
use include_dir::{include_dir, Dir};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The built-in `generic` machine, embedded in the binary so it is always
/// available — even in a distribution build before the system MDB
/// (`~/.cactup/mdb`) has been deployed. It is the zero-match fallback for
/// unrecognized hosts and the base template for `cactup machine create`
/// (§4.3/§4.6/§4.7), so it must never be able to go missing. Dev builds read
/// the on-disk copy from the repo `mdb/` and never touch this.
static GENERIC_DIR: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/mdb/generic");

/// Materialize the embedded `generic` to `~/.cactup/mdb-builtin/<hash>/generic`
/// (once per process) and return its path, or `None` if extraction fails. It is
/// written to disk rather than served from memory because the rest of the MDB
/// machinery — matcher files, `copy_dir` in `machine create` — expects a
/// real directory. The path is keyed by a content hash of the embedded tree,
/// so a binary whose `generic` differs re-extracts, and builds that embed the
/// same one share a copy.
fn builtin_generic_dir() -> Option<PathBuf> {
    static CACHED: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHED
        .get_or_init(|| match extract_builtin_generic() {
            Ok(dir) => Some(dir),
            Err(e) => {
                eprintln!(
                    "{}",
                    format!("Warning: failed to materialize the built-in generic machine: {e:#}")
                        .yellow()
                );
                None
            }
        })
        .clone()
}

fn extract_builtin_generic() -> Res<PathBuf> {
    let dir = crate::CACTUP_ROOT
        .join("mdb-builtin")
        .join(crate::build_info::GENERIC_HASH)
        .join("generic");
    // Extract only when absent: identical embedded contents, so a leftover copy
    // under the same hash is already correct.
    if !dir.join("meta.toml").is_file() {
        extract_embedded_dir(&GENERIC_DIR, &dir)?;
    }
    Ok(dir)
}

/// Recursively write an embedded `include_dir` tree to `dest`. Uses only the
/// stable `files`/`dirs`/`contents` API, reconstructing the tree from each
/// entry's file name (paths are relative to the embed root).
fn extract_embedded_dir(dir: &Dir, dest: &Path) -> Res<()> {
    std::fs::create_dir_all(dest)
        .with_context(|| format!("Failed to create '{}'", dest.display()))?;
    for file in dir.files() {
        let name = file.path().file_name().expect("embedded file has a name");
        let path = dest.join(name);
        std::fs::write(&path, file.contents())
            .with_context(|| format!("Failed to write '{}'", path.display()))?;
    }
    for sub in dir.dirs() {
        let name = sub.path().file_name().expect("embedded dir has a name");
        extract_embedded_dir(sub, &dest.join(name))?;
    }
    Ok(())
}

/// Which MDB layer a machine resolved from (§4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// `~/.cactup/mdb` (prod, git-cloned) or the in-repo dev `mdb/`. Read-only.
    System,
    /// `~/.cactup/machines/` — user-created/customized; wins on name clashes.
    User,
}

/// The two-layer machine database (§4.1). No top-level index (D1): machines
/// are enumerated by scanning per-machine directories for a `meta.toml`.
pub struct Mdb {
    pub system_root: PathBuf,
    pub user_root: PathBuf,
}

impl Mdb {
    /// Resolve the MDB roots: `--mdb-path` override → the build-selected
    /// system root (§2.2: a dev build reads `<project root>/mdb`, a
    /// distribution build the synced copy under `~/.cactup/mdb`, fetching it
    /// first when the throttle says so — see [`sync`]); the user overlay is
    /// always `~/.cactup/machines`. An override that carries a `GENERATION`
    /// file must be of this binary's generation; one without it (a test
    /// fixture) is taken as is. `db` supplies the `mdb-url` knob.
    //
    // D11: compute-node runs never get here, so a job never syncs (or reads
    // the global DB for the knob). `sim run --sim-dir` (sim/start.rs `run`),
    // the build `--config-dir` form (commands/build.rs `auto`/`run`) and
    // `test run --test-dir` (testsuite/run.rs `start`) all return into their
    // compute paths before anything calls `Mdb::open`.
    pub fn open(mdb_path_override: Option<&Path>, db: &crate::database::Db) -> Res<Mdb> {
        let _span = crate::timing::span("Mdb::open");
        let system_root = match mdb_path_override {
            Some(path) => {
                check_root_generation(path)?;
                path.to_owned()
            }
            None if !crate::build_info::is_dist() => {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mdb")
            }
            None => sync::system_root(&crate::CACTUP_ROOT.join("mdb"), db, sync::Mode::Throttled)?,
        };
        Ok(Mdb { system_root, user_root: crate::CACTUP_ROOT.join("machines") })
    }

    /// Explicit roots, for tests and tools.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_roots(system_root: PathBuf, user_root: PathBuf) -> Mdb {
        Mdb { system_root, user_root }
    }

    /// All machine names with their winning layer, sorted by name.
    /// Name-shadowing is applied here: a user-MDB machine hides the
    /// system-MDB machine of the same name entirely (§4.1).
    pub fn machines(&self) -> Res<BTreeMap<String, Layer>> {
        let mut out = BTreeMap::new();
        for (root, layer) in [(&self.system_root, Layer::System), (&self.user_root, Layer::User)] {
            let entries = match std::fs::read_dir(root) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                other => other.with_context(|| format!("Failed to list MDB root '{}'", root.display()))?,
            };
            for entry in entries {
                let entry = entry?;
                // A machine directory is one holding a meta.toml; anything
                // else (e.g. __pycache__) is not a machine, and neither is a
                // hidden one: that is where a refused overlay's "start over"
                // keeps the old files (`.<name>.old`).
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || !entry.path().join("meta.toml").is_file() {
                    continue;
                }
                out.insert(name, layer); // User is scanned second and wins
            }
        }
        // The embedded built-in `generic` is always enumerable, even when the
        // system MDB is not on disk. Guarded by `machine_dir` so a failed
        // extraction never lists a machine that cannot then be loaded.
        if !out.contains_key("generic") && self.machine_dir("generic").is_some() {
            out.insert("generic".to_owned(), Layer::System);
        }
        Ok(out)
    }

    /// The winning directory for `name`, if the machine exists in either layer.
    pub fn machine_dir(&self, name: &str) -> Option<(PathBuf, Layer)> {
        // A hidden directory is no machine (see `machines`), so a parked
        // `.<name>.old` is never loaded, let alone migrated.
        if name.starts_with('.') {
            return None;
        }
        for (root, layer) in [(&self.user_root, Layer::User), (&self.system_root, Layer::System)] {
            let dir = root.join(name);
            if dir.join("meta.toml").is_file() {
                return Some((dir, layer));
            }
        }
        // Fall back to the embedded built-in `generic` when it is absent from
        // both real layers (a release build before the system MDB is deployed).
        // Debug builds find it in `system_root` (the repo `mdb/`) above.
        if name == "generic" {
            return builtin_generic_dir().map(|dir| (dir, Layer::System));
        }
        None
    }

    /// Load, validate, autodetect-fill, and path-substitute machine `name`.
    pub fn load(&self, name: &str) -> Res<Machine> {
        let (dir, layer) = self
            .machine_dir(name)
            .ok_or_else(|| anyhow!("No machine named \"{name}\" in the MDB (try `cactup machine list`)"))?;
        // An overlay of another generation may not even parse under this
        // binary's closed schema, so its generation is settled first, on the
        // raw table: brought forward when older, refused when newer.
        if layer == Layer::User {
            self.check_overlay(name, &dir)?;
        }
        Machine::load(name, dir, layer)
    }

    /// Where a user reads what changed between MDB generations: the
    /// `GENERATIONS.md` shipped in the system MDB when it has one, else its
    /// published copy.
    pub fn generations_guide(&self) -> String {
        let local = self.system_root.join("GENERATIONS.md");
        if local.is_file() {
            local.display().to_string()
        } else {
            migrate::GENERATIONS_URL.to_owned()
        }
    }

    /// Where migrated overlays keep their old files:
    /// `<CACTUP_HOME>/machine-backups`, beside the user layer.
    pub fn backup_root(&self) -> PathBuf {
        self.user_root.with_file_name("machine-backups")
    }

    /// Settle a user-MDB overlay's generation without loading the machine
    /// (loading a user-layer machine does this first, and so does the
    /// `--from-existing` base check in `machine create`): one older than this
    /// binary is brought forward on disk, one newer is refused, and one that
    /// records none is assumed current, with a warning once per machine per
    /// process. Text that does not parse, or a value that is not a
    /// generation, passes: the typed parse that follows reports it properly.
    pub fn check_overlay(&self, name: &str, dir: &Path) -> Res<()> {
        let want = crate::build_info::MDB_GENERATION;
        let meta_path = dir.join("meta.toml");
        let text = std::fs::read_to_string(&meta_path)
            .with_context(|| format!("Failed to read '{}'", meta_path.display()))?;
        let (guide, backups) = (self.generations_guide(), self.backup_root());
        let place = migrate::Place { name, dir, backups: &backups, system_root: &self.system_root, guide: &guide };
        match migrate::recorded(&text) {
            migrate::Recorded::Unreadable => Ok(()),
            migrate::Recorded::Missing => {
                warn_unmarked(name, &meta_path, &text, &guide);
                Ok(())
            }
            migrate::Recorded::At(found) if found == want => Ok(()),
            migrate::Recorded::At(found) if found > want => Err(place.newer(found, None).into()),
            migrate::Recorded::At(found) => migrate::bring_forward(&place, found),
        }
    }

    /// Every machine that claims `hostname`, sorted by name (§4.3).
    /// Shadowing is applied first, so an overridden machine never
    /// double-matches against its system original. Per machine,
    /// `hostname.regexp` is consulted first (in Rust); `discover.py` only
    /// when there is no regexp or it did not match — and all of those run
    /// in one `python3`. A machine with neither file is simply not
    /// discoverable (`--machine` still selects it); one whose discover.py
    /// raises is treated as "did not match", with a warning under `verbose`.
    pub fn discover(&self, hostname: &str, verbose: bool) -> Res<Vec<String>> {
        let mut matches = Vec::new();
        let mut pending: Vec<(String, PathBuf)> = Vec::new();
        for (name, _layer) in self.machines()? {
            let (dir, _) = self.machine_dir(&name).expect("machine enumerated but no dir");
            match discover::regexp_verdict(&name, &dir, hostname) {
                Some(true) => matches.push(name),
                Some(false) | None => {
                    let discover_py = dir.join("discover.py");
                    if discover_py.is_file() {
                        pending.push((name, discover_py));
                    }
                }
            }
        }
        let scripts: Vec<PathBuf> = pending.iter().map(|(_, path)| path.clone()).collect();
        for ((name, _), verdict) in pending.into_iter().zip(discover::probe_all(&scripts, hostname)?) {
            match verdict {
                Ok(true) => matches.push(name),
                Ok(false) => {}
                Err(e) => {
                    if verbose {
                        eprintln!(
                            "{}",
                            format!("Warning: treating machine {name} as non-matching: {e:#}").yellow()
                        );
                    }
                }
            }
        }
        matches.sort();
        Ok(matches)
    }

    /// Does machine `name` (alone) claim `hostname`? The same regexp-first,
    /// discover.py-second test `discover` applies, for re-verifying a cached
    /// machine (§4.3). A machine that no longer exists does not claim
    /// anything.
    pub fn verify(&self, name: &str, hostname: &str, verbose: bool) -> Res<bool> {
        let Some((dir, _)) = self.machine_dir(name) else { return Ok(false) };
        if discover::regexp_verdict(name, &dir, hostname) == Some(true) {
            return Ok(true);
        }
        let discover_py = dir.join("discover.py");
        if !discover_py.is_file() {
            return Ok(false);
        }
        match discover::is_machine(&discover_py, hostname) {
            Ok(claims) => Ok(claims),
            Err(e) => {
                if verbose {
                    eprintln!(
                        "{}",
                        format!("Warning: treating machine {name} as non-matching: {e:#}").yellow()
                    );
                }
                Ok(false)
            }
        }
    }
}

/// Parse the contents of an MDB `GENERATION` file: one positive integer.
pub fn parse_generation(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|&n| n >= 1)
}

/// The generation recorded in `<root>/GENERATION`, or `None` when the file
/// does not exist. A file that exists but does not hold a generation is an
/// error.
pub fn read_generation(root: &Path) -> Res<Option<u32>> {
    let path = root.join("GENERATION");
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.with_context(|| format!("Failed to read '{}'", path.display()))?,
    };
    match parse_generation(&text) {
        Some(generation) => Ok(Some(generation)),
        None => {
            bail!("Invalid MDB generation in '{}' (expected a positive integer): {text:?}", path.display())
        }
    }
}

/// `--mdb-path` points at a system MDB: when it says which generation it is,
/// that must be this binary's. A tree without `GENERATION` (a test fixture)
/// is accepted silently.
fn check_root_generation(root: &Path) -> Res<()> {
    let want = crate::build_info::MDB_GENERATION;
    match read_generation(root)? {
        Some(found) if found != want => bail!(
            "The MDB at '{}' is generation {found}; this cactup reads generation {want}.\n\
             Point --mdb-path at a generation-{want} MDB{}.",
            root.display(),
            if found > want { " or run `cactup update`" } else { "" }
        ),
        _ => Ok(()),
    }
}

/// Warn, once per machine per process, that an overlay records no
/// generation. It is assumed current and never rewritten: guessing where it
/// starts would be exactly the silent change migration must not make. When
/// its keys give an older generation away, the warning says which.
fn warn_unmarked(name: &str, meta_path: &Path, text: &str, guide: &str) {
    static WARNED: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let first = WARNED.lock().map(|mut warned| warned.insert(name.to_owned())).unwrap_or(false);
    if first {
        eprintln!("{}", unmarked_warning(name, meta_path, text, guide).yellow());
    }
}

fn unmarked_warning(name: &str, meta_path: &Path, text: &str, guide: &str) -> String {
    let want = crate::build_info::MDB_GENERATION;
    match migrate::looks_like(text) {
        // Generation 1 is never brought forward automatically: the hand
        // recipe, then the stamp it leads to.
        Some(1) => format!(
            "Warning: user-MDB machine \"{name}\" in '{}' records no MDB generation and looks like \
             generation 1.\nUpdate it by hand following {}, then add `mdb-generation = 2` under [cactup].",
            meta_path.display(),
            migrate::guide_section(guide, 2)
        ),
        Some(older) => format!(
            "Warning: user-MDB machine \"{name}\" in '{}' records no MDB generation and looks like \
             generation {older}.\nAdd `mdb-generation = {older}` under [cactup] to bring it forward.",
            meta_path.display()
        ),
        None => format!(
            "Warning: user-MDB machine \"{name}\" in '{}' records no MDB generation; assuming \
             generation {want}.\nAdd `mdb-generation = {want}` under [cactup] to silence this.",
            meta_path.display()
        ),
    }
}

/// A loaded, validated machine.
#[derive(Debug)]
pub struct Machine {
    pub name: String,
    pub dir: PathBuf,
    pub layer: Layer,
    pub meta: Meta,
}

impl Machine {
    /// Load a machine whose generation, for a user-layer one, is already
    /// settled (`Mdb::check_overlay`).
    fn load(name: &str, dir: PathBuf, layer: Layer) -> Res<Machine> {
        let meta_path = dir.join("meta.toml");
        let text = std::fs::read_to_string(&meta_path)
            .with_context(|| format!("Failed to read '{}'", meta_path.display()))?;
        let mut meta: Meta = toml::from_str(&text)
            .with_context(|| format!("Failed to parse '{}'", meta_path.display()))?;
        meta.validate(name)?;

        // §4.6: fill missing hardware from the OS when asked to (or when some
        // queue would otherwise resolve no value — hardware may live at the
        // top level, per-queue, or both, per-queue winning; §4.2). Explicit
        // values always win, and a machine whose queues fully cover a key is
        // left alone even when the top-level key is absent.
        //
        // `max-gpus-per-node` and `threads-per-cpu` are filled opportunistically
        // but deliberately do NOT join the `incomplete` test: most machines have
        // no GPUs and no SMT worth declaring, so a missing value there is the
        // normal case, not a gap to repair — and §8.5 already falls back to one
        // GPU per task and one thread per CPU without them.
        let incomplete = meta.queues.values().any(|q| {
            q.max_cpus_per_node.or(meta.hardware.max_cpus_per_node).is_none() || q.memory.or(meta.hardware.memory).is_none()
        });
        if meta.hardware.autodetect || incomplete {
            let detected = autodetect::detect();
            let hw = &mut meta.hardware;
            if hw.max_cpus_per_node.is_none() {
                hw.max_cpus_per_node = Some(detected.cores);
                hw.max_cpus_per_node_detected = true;
            }
            hw.memory = hw.memory.or(detected.memory_mb);
            hw.max_gpus_per_node = hw.max_gpus_per_node.or(detected.gpus);
            hw.threads_per_cpu = hw.threads_per_cpu.or(detected.threads_per_cpu);
        }
        // An overlay's top-level `max-cpus-per-node` counts as detected too
        // (§8.5): `machine create` has long written this host's cores there —
        // on a cluster, a login node's — so no node count is derived, and no
        // layout refused, on it. A queue's own value, in either layer, and a
        // system machine's top-level one are declared.
        if layer == Layer::User && meta.hardware.max_cpus_per_node.is_some() {
            meta.hardware.max_cpus_per_node_detected = true;
        }

        // [paths] values keep their @USER@/@ENV(NAME)@ tokens at load; they
        // are resolved by Meta::resolved_paths at use time, on the machine
        // itself, so entries for machines whose environment this host lacks
        // (e.g. TACC's $SCRATCH) still load and validate everywhere (§4.2).

        let machine = Machine { name: name.to_owned(), dir, layer, meta };
        machine.validate_files()?;
        Ok(machine)
    }

    /// §4.2's layout obligations: every routed script must have its file, and
    /// there must be at least one flavor to build.
    fn validate_files(&self) -> Res<()> {
        for kind in [ScriptKind::Submit, ScriptKind::Run, ScriptKind::BuildSubmit] {
            for script in self.meta.scripts(kind).routes.keys() {
                self.script_path(kind, script)?;
            }
        }
        if self.flavors()?.is_empty() {
            bail!(
                "Machine \"{}\" has no flavors: no .toml optionlist in '{}'",
                self.name,
                self.dir.join("optionlists").display()
            );
        }
        Ok(())
    }

    pub fn optionlist_path(&self, flavor: &str) -> PathBuf {
        self.dir.join("optionlists").join(format!("{flavor}.toml"))
    }

    /// The script file for a route: `<kind>/<name>.sh` or `.py` (§4.4).
    /// Exactly one of the two must exist.
    pub fn script_path(&self, kind: ScriptKind, script: &str) -> Res<ScriptFile> {
        let dir = self.dir.join(kind.dir_name());
        let sh = dir.join(format!("{script}.sh"));
        let py = dir.join(format!("{script}.py"));
        match (sh.is_file(), py.is_file()) {
            (true, false) => Ok(ScriptFile { path: sh, python: false }),
            (false, true) => Ok(ScriptFile { path: py, python: true }),
            (true, true) => bail!(
                "Machine \"{}\" has both '{}' and '{}'; a script may be .sh or .py, not both",
                self.name,
                sh.display(),
                py.display()
            ),
            (false, false) => bail!(
                "Machine \"{}\" routes {} script \"{script}\" but neither '{}' nor '{}' exists",
                self.name,
                kind.dir_name(),
                sh.display(),
                py.display()
            ),
        }
    }

    /// The machine's flavors (§4.4): the stems of the `.toml`
    /// files in its `optionlists/` directory, sorted. There is no list of
    /// them to keep in sync — the directory is the list.
    pub fn flavors(&self) -> Res<Vec<String>> {
        let dir = self.dir.join("optionlists");
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other.with_context(|| format!("Failed to read '{}'", dir.display()))?,
        };
        let mut flavors = Vec::new();
        for entry in entries {
            let path = entry.with_context(|| format!("Failed to read '{}'", dir.display()))?.path();
            if path.extension().is_some_and(|e| e == "toml")
                && path.is_file()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && !stem.starts_with('.')
            {
                flavors.push(stem.to_owned());
            }
        }
        flavors.sort();
        Ok(flavors)
    }

    /// The flavor that a config recorded as `recorded` is now: `recorded`
    /// itself while this machine has it, else the flavor that it was renamed
    /// to ([`FLAVOR_RENAMES`]). `None` when the machine has neither.
    pub fn recorded_flavor(&self, recorded: &str) -> Res<Option<String>> {
        let listed = self.flavors()?;
        if listed.iter().any(|f| f == recorded) {
            return Ok(Some(recorded.to_owned()));
        }
        // Tests rename a flavor of their own machine, `fake`.
        let test: &[(&str, &str, &str)] = if cfg!(test) { &[("fake", "renamed", "cuda")] } else { &[] };
        Ok(FLAVOR_RENAMES
            .iter()
            .chain(test)
            .find(|(machine, old, _)| *machine == self.name && *old == recorded)
            .map(|(_, _, new)| (*new).to_owned())
            .filter(|new| listed.contains(new)))
    }

    /// Select the flavor for a build (§4.4): explicit `--flavor`
    /// if given; else the sole flavor; else the sole `default = true` one.
    pub fn select_optionlist(&self, explicit: Option<&str>) -> Res<String> {
        let listed = self.flavors()?;

        if let Some(name) = explicit {
            return listed
                .iter()
                .find(|n| *n == name)
                .cloned()
                .ok_or_else(|| anyhow!("No flavor named \"{name}\" (known: {})", listed.join(", ")));
        }

        if let [single] = listed.as_slice() {
            return Ok(single.clone());
        }
        let mut defaults = Vec::new();
        let mut descriptions = Vec::new();
        for flavor in &listed {
            let header = optionlist::load_header(&self.optionlist_path(flavor))?;
            if header.default {
                defaults.push(flavor);
            }
            descriptions.push(header.description);
        }
        match defaults.as_slice() {
            [single] => Ok((*single).clone()),
            [] if listed.is_empty() => bail!("Machine \"{}\" has no flavor", self.name),
            // No default: every build names its flavor (§4.4). The list says
            // what each one is, so the choice is made knowingly.
            [] => {
                let width = listed.iter().map(String::len).max().unwrap_or(0);
                let lines: Vec<String> = listed
                    .iter()
                    .zip(&descriptions)
                    .map(|(flavor, description)| match description {
                        Some(d) => format!("  {flavor:width$}  {d}"),
                        None => format!("  {flavor}"),
                    })
                    .collect();
                bail!(
                    "Machine \"{}\" has several flavors and no default.\n{}\nPick one with --flavor.",
                    self.name,
                    lines.join("\n")
                )
            }
            several => bail!(
                "Machine \"{}\" marks several flavors default = true ({}); \
                 pick one with --flavor", // §4.4
                self.name,
                several.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            ),
        }
    }
}

/// Flavors renamed in the MDB, as `(machine, old name, new name)`. A config
/// records the name of its flavor, so one built before a rename follows it
/// ([`Machine::recorded_flavor`]), and its next build records the new name.
/// No migration step is needed: a binary that predates an entry refuses to
/// rebuild such a config and names the flavors to pass to `--flavor`
/// instead. Entries stay forever: a config may sit unbuilt for years.
const FLAVOR_RENAMES: &[(&str, &str, &str)] = &[
    // December 2026: a CUDA flavor named "default" read as the default,
    // which it stopped being beside the `cpu` flavor (§4.4).
    ("qbd", "default", "cuda"),
    ("athena", "default", "cuda"),
    ("saturn", "default", "cuda"),
];

/// A resolved script file.
#[derive(Debug, Clone)]
pub struct ScriptFile {
    pub path: PathBuf,
    /// `.py` scripts emit the script on stdout per the §6.1 convention.
    pub python: bool,
}

/// The invoking user, for `@USER@` substitution (§4.2, §10).
pub fn whoami() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn dev_mdb() -> Mdb {
        let system = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mdb");
        Mdb::with_roots(system, PathBuf::from("/nonexistent-user-mdb"))
    }

    #[test]
    fn enumerates_dev_machines_skipping_pycache() {
        let machines = dev_mdb().machines().unwrap();
        for name in ["generic", "mel5", "mike"] {
            assert!(machines.contains_key(name), "dev mdb should list {name}");
        }
        assert!(!machines.keys().any(|n| n.contains("pycache")));
        assert!(machines.values().all(|l| *l == Layer::System));
    }

    /// A GPU flavor is the default only on a machine whose every queue has
    /// GPUs. Where CPU queues sit beside the GPU ones, every build names
    /// its flavor, so nobody builds for the GPUs while meaning the CPUs.
    #[test]
    fn a_gpu_flavor_is_the_default_only_where_every_queue_has_gpus() {
        let mdb = dev_mdb();
        for (name, _layer) in mdb.machines().unwrap() {
            let machine = mdb.load(&name).unwrap();
            if machine.flavors().unwrap().len() < 2 {
                continue;
            }
            let Ok(flavor) = machine.select_optionlist(None) else { continue };
            let header = optionlist::load_header(&machine.optionlist_path(&flavor)).unwrap();
            if header.runs_on.gpu {
                let cpu: Vec<&String> = machine.meta.queues.iter().filter(|(_, q)| !q.gpu).map(|(n, _)| n).collect();
                assert!(cpu.is_empty(), "machine {name}: default flavor {flavor} is a GPU build, beside CPU queues {cpu:?}");
            }
        }
    }

    /// Sweep the whole dev MDB (the simfactory2 port): every machine must
    /// load+validate (meta.toml schema, queue coverage, per-script files),
    /// every flavor must parse under the §7.8 rules, and every
    /// declared script must resolve to exactly one .sh/.py file.
    #[test]
    fn loads_and_validates_every_dev_machine() {
        let mdb = dev_mdb();
        for (name, _layer) in mdb.machines().unwrap() {
            let machine = mdb
                .load(&name)
                .unwrap_or_else(|e| panic!("machine {name} failed to load: {e:#}"));
            for flavor in machine.flavors().unwrap() {
                let ol = optionlist::Optionlist::load(&machine.optionlist_path(&flavor))
                    .unwrap_or_else(|e| panic!("machine {name} optionlist {flavor} failed: {e:#}"));
                // Checked at build time in production; every shipped flavor
                // must already pass it.
                if let Some(queue) = &ol.header.runs_on.default_queue {
                    assert!(
                        machine.meta.queues.contains_key(queue),
                        "machine {name} flavor {flavor}: default-queue {queue} is not a queue"
                    );
                }
                // A test never borrows a normal script, so the queue a
                // flavor's tests land on by default must have test scripts
                // of both kinds — or `cactup test run` of that flavor would
                // fail on a clean machine.
                let universe = ol.header.universe.as_deref().unwrap_or(HOST_UNIVERSE);
                let queue = ol
                    .header
                    .runs_on
                    .default_queue
                    .clone()
                    .or_else(|| machine.meta.default_queue(Some(universe)).map(str::to_owned));
                if let Some(queue) = queue {
                    // A flavor whose default queue it may not run on would
                    // refuse every submit that omits -q.
                    let allowed = &ol.header.runs_on.queues;
                    assert!(
                        allowed.is_empty() || allowed.contains(&queue),
                        "machine {name} flavor {flavor}: its default queue {queue} is not one of its \
                         runs-on queues ({}); set [cactup.runs-on] default-queue",
                        allowed.join(", ")
                    );
                    for kind in [ScriptKind::Submit, ScriptKind::Run] {
                        machine.meta.scripts(kind).route(&queue, universe, true).unwrap_or_else(|e| {
                            panic!("machine {name} flavor {flavor}: default queue {queue} has no test script: {e:#}")
                        });
                    }
                }
            }
        }
    }

    #[test]
    fn loads_and_validates_the_real_machines() {
        let mdb = dev_mdb();

        let mel5 = mdb.load("mel5").unwrap();
        assert_eq!(mel5.meta.default_queue(Some(HOST_UNIVERSE)), Some("local"));
        // [paths] keep their tokens at load (resolution is a use-time
        // concern — §4.2)…
        assert_eq!(mel5.meta.paths.simulation_home.as_deref(), Some("/home/@USER@/simulations"));
        // …and resolve on demand.
        let user = whoami();
        let paths = mel5.meta.resolved_paths().unwrap();
        assert_eq!(paths.simulation_home.as_deref(), Some(format!("/home/{user}/simulations").as_str()));
        assert_eq!(paths.test_home.as_deref(), Some(format!("/home/{user}/tests").as_str()));
        // Scheduler templates also keep their tokens for use time.
        assert!(mel5.meta.scheduler.submit.as_deref().unwrap().contains("@SCRIPTFILE@"));
        // env-setup lives in [environment] and spans all three phases.
        assert!(mel5.meta.environment.effective(Phase::Build).contains("MPI_DIR"));
        // Optionlist selection (§4.4): with two flavors, the default-marked
        // one wins implicitly and the other stays reachable via --flavor.
        assert_eq!(mel5.select_optionlist(None).unwrap(), "default");
        assert_eq!(mel5.select_optionlist(Some("debug")).unwrap(), "debug");
        // Script selection honors the test partition.
        let rs = mel5.meta.scripts(ScriptKind::Run);
        assert_eq!(rs.route("local", "host", false).unwrap().0, "default");
        assert_eq!(rs.route("local", "host", true).unwrap().0, "test");
        assert!(!mel5.script_path(ScriptKind::Submit, "test").unwrap().python);

        // db1.hpc.lsu.edu is ONE machine for the whole Deep Bayou cluster: the
        // upstream fragmentation into db1 (native) + db-sing-nv + db-sing-cpu +
        // etworkshop-db is unified here via ONE real queue plus per-script
        // `build-universes` compatibility lists routing each build flavor's
        // configs to its scripts (§4.4; self-named "db").
        let db1 = mdb.load("db1.hpc.lsu.edu").unwrap();
        assert_eq!(db1.meta.machine.name.as_deref(), Some("db"));
        assert_eq!(db1.meta.default_queue(Some(HOST_UNIVERSE)), Some("gpu"));
        // The cluster's single real partition, GPU-flagged.
        assert_eq!(db1.meta.queues.len(), 1);
        assert!(db1.meta.queues["gpu"].gpu);
        assert_eq!(db1.meta.scheduler_queue_name("gpu").unwrap(), "gpu");
        // Availability vs. request (§8.5): a Deep Bayou node HAS 48 CPUs/cores,
        // and a no-`-c` job REQUESTS 24 CPUs/task — so the fill-the-node default
        // lands on floor(48/24) = 2 tasks/node, one per GPU.
        let hw = db1.meta.effective_hardware("gpu").unwrap();
        assert_eq!(hw.max_cpus_per_node, Some(48));
        assert_eq!(hw.default_cpus_per_task, Some(24));
        // Three optionlists, none default-marked: a build must pick one with
        // --flavor (§4.4).
        assert!(db1.select_optionlist(None).is_err());
        for v in ["native", "sing-nv", "sing-cpu"] {
            assert_eq!(db1.select_optionlist(Some(v)).unwrap(), v);
        }
        // The native flavor builds in the DECLARED host universe — an identity
        // universe (§4.8) carrying only a module-loading build-env-setup
        // override (§6.1) — reached via the declared-host fallback, so
        // [build].universe is unset; the Singularity flavors name their own
        // build universe in the optionlist header, --nv vs not.
        assert!(db1.meta.build.universe.is_none());
        let host = db1.meta.universe("host").unwrap();
        assert!(host.wrapper.is_none() && host.wrapper_argv.is_none());
        assert!(host.environment.build_env_setup.as_deref().unwrap().contains("module load gcc/9.3.0"));
        assert_eq!(optionlist::load_header(&db1.optionlist_path("sing-nv")).unwrap().universe.as_deref(), Some("et-sing"));
        assert_eq!(optionlist::load_header(&db1.optionlist_path("sing-cpu")).unwrap().universe.as_deref(), Some("et-sing-cpu"));
        for v in ["sing-nv", "sing-cpu"] {
            assert_eq!(optionlist::load_header(&db1.optionlist_path(v)).unwrap().runs_on.queues, ["gpu"]);
        }
        let argv = |u: &str| db1.meta.universe(u).unwrap().wrapper_argv.clone().unwrap();
        assert!(argv("et-sing").iter().any(|a| a == "--nv"));
        assert!(!argv("et-sing-cpu").iter().any(|a| a == "--nv"));
        // Native builds run with the "default" scripts; the Singularity
        // flavors share the "sing" scripts — same queue, routed by the
        // config's build universe (§4.4).
        let rs = db1.meta.scripts(ScriptKind::Run);
        assert_eq!(rs.route("gpu", "host", false).unwrap().0, "default");
        assert_eq!(rs.route("gpu", "et-sing", false).unwrap().0, "sing");
        assert_eq!(rs.route("gpu", "et-sing-cpu", true).unwrap().0, "sing-test");
        // Every flavor's build is queued through the one build-submit script.
        let bs = db1.meta.scripts(ScriptKind::BuildSubmit);
        for u in ["host", "et-sing", "et-sing-cpu"] {
            assert_eq!(bs.route("gpu", u, false).unwrap().0, "default");
        }

        // qbd (LSU/LONI Queen Bee 4) runs SLURM, though upstream's 2026-07-07
        // regeneration flipped it to PBS with a blank queue: the port keeps
        // #SBATCH/sbatch, matching its sibling LONI machine qbc, and replaces the
        // placeholder queue with QB4's two real GPU partitions.
        let qbd = mdb.load("qbd").unwrap();
        assert!(qbd.meta.scheduler.submit.as_deref().unwrap().starts_with("sbatch"));
        assert_eq!(qbd.meta.default_queue(Some(HOST_UNIVERSE)), Some("gpu2"));
        assert!(qbd.meta.queues["gpu2"].gpu && qbd.meta.queues["gpu4"].gpu);
        // No per-queue `name` override any more: @QUEUE@ is the key itself, so
        // the submitscripts' `-p` directive and their `QUEUE == "gpu4"` gres
        // branch both see the real partition names.
        for q in ["gpu2", "gpu4"] {
            assert_eq!(qbd.meta.scheduler_queue_name(q).unwrap(), q);
        }
        // The hardware behind the §8.5 fill-the-node layout: a 64-CPU node and a
        // 32-CPU default request = 2 tasks/node, gpu2's 32-CPUs-per-GPU cap.
        let hw = qbd.meta.effective_hardware("gpu2").unwrap();
        assert_eq!((hw.max_cpus_per_node, hw.default_cpus_per_task), (Some(64), Some(32)));
        assert_eq!(hw.max_gpus_per_node, Some(2));
        // gpu4 is the same node with twice the GPUs, so it overrides BOTH the
        // GPU count and the CPU request that sets the rank count — 64/4 = 16,
        // i.e. 4 ranks, one per GPU. Inheriting 32 would leave 2 GPUs idle;
        // `qbd_defaults_fill_each_partition` (sim::vars) pins the consequence.
        let hw = qbd.meta.effective_hardware("gpu4").unwrap();
        assert_eq!(
            (hw.max_cpus_per_node, hw.default_cpus_per_task, hw.max_gpus_per_node),
            (Some(64), Some(16), Some(4))
        );
        // QB4 makes you compile on the compute nodes: pin that the migration
        // actually wired up `build submit` (a [buildsubmitscripts]
        // route, a [scheduler].submit command) and defaults to it, rather
        // than merely parsing.
        assert!(qbd.meta.can_submit_builds());
        assert_eq!(qbd.meta.build.default_action, Some(BuildAction::Submit));

        // rostam (LSU CCT) mixes x86, Arm and RISC-V partitions, so its
        // flavors are named <ISA>-<accelerator>-<how built>, and each queue's
        // build-universes keeps a binary off the nodes it cannot run on.
        let rostam = mdb.load("rostam").unwrap();
        // CPU partitions beside the GPU ones: every build names its flavor.
        assert!(rostam.select_optionlist(None).is_err());
        assert_eq!(
            rostam.flavors().unwrap(),
            ["arm-cuda-native", "x86-cpu-image", "x86-cuda-image", "x86-cuda-native"]
        );
        let header = |flavor: &str| optionlist::load_header(&rostam.optionlist_path(flavor)).unwrap();
        for (flavor, universe) in [
            ("x86-cuda-image", "cactus-cuda"),
            ("x86-cuda-native", "x86-modules"),
            ("arm-cuda-native", "arm-conda"),
            ("x86-cpu-image", "cactus-cpu"),
        ] {
            assert_eq!(header(flavor).universe.as_deref(), Some(universe), "{flavor}");
        }
        // The default queue is the default flavor's; the spark universe has
        // one queue, which is therefore its default; the CPU flavor names
        // its own, Rostam's default partition.
        assert_eq!(rostam.meta.default_queue(Some("cactus-cuda")), Some("cuda-A100"));
        assert_eq!(rostam.meta.default_queue(Some("arm-conda")), Some("spark"));
        assert_eq!(header("x86-cpu-image").runs_on.default_queue.as_deref(), Some("medusa"));
        assert!(!header("x86-cpu-image").runs_on.gpu);
        // The x86 CUDA flavors compile for sm_70 and sm_80, so they serve
        // every NVIDIA x86 partition, V100 and A100 alike, and nothing else.
        let x86_gpu = ["cuda-A100", "cuda-A100-amd", "cuda-A100-intel", "cuda", "cuda-V100", "DGX-A100", "sc15"];
        for flavor in ["x86-cuda-image", "x86-cuda-native"] {
            assert_eq!(header(flavor).runs_on.queues, x86_gpu, "{flavor}");
        }
        for queue in x86_gpu {
            let q = &rostam.meta.queues[queue];
            assert!(q.gpu && q.compatible_with("cactus-cuda") && q.compatible_with("x86-modules"), "{queue}");
            assert!(!q.compatible_with("arm-conda") && !q.compatible_with("cactus-cpu"), "{queue}");
        }
        assert!(!rostam.meta.queues["spark"].compatible_with("cactus-cuda"));
        for queue in ["medusa", "buran"] {
            let q = &rostam.meta.queues[queue];
            assert!(!q.gpu && q.compatible_with("cactus-cpu") && !q.compatible_with("cactus-cuda"), "{queue}");
        }
        // Partitions deliberately left out (meta.toml says why).
        for queue in ["marvin", "mi100", "risc5", "jenkins-compute", "jenkins-cuda", "jenkins-A100", "jenkins-amdgpu"] {
            assert!(!rostam.meta.queues.contains_key(queue), "{queue}");
        }
        // Per-queue hardware: a mixed partition carries the intersection of
        // its nodes (cuda: bahram's), and the fill-the-node default gives one
        // rank per GPU.
        let hw = rostam.meta.effective_hardware("cuda").unwrap();
        assert_eq!((hw.max_cpus_per_node, hw.max_gpus_per_node, hw.memory), (Some(20), Some(2), Some(124200)));
        let hw = rostam.meta.effective_hardware("DGX-A100").unwrap();
        assert_eq!(
            (hw.max_cpus_per_node, hw.default_cpus_per_task, hw.max_gpus_per_node, hw.threads_per_cpu()),
            (Some(256), Some(32), Some(8), 2)
        );
        assert_eq!(rostam.meta.effective_max_walltime("cuda").unwrap().total_seconds(), 86400);
        // One submit script serves every queue; the run script follows the
        // config's build universe, each flavor launching its own way.
        let rs = rostam.meta.scripts(ScriptKind::Run);
        assert_eq!(rs.route("cuda-V100", "cactus-cuda", false).unwrap().0, "x86-cuda-image");
        assert_eq!(rs.route("cuda-V100", "x86-modules", false).unwrap().0, "x86-cuda-native");
        assert_eq!(rs.route("spark", "arm-conda", true).unwrap().0, "test-arm-cuda-native");
        assert_eq!(rs.route("buran", "cactus-cpu", false).unwrap().0, "x86-cpu-image");
        assert!(rs.route("medusa", "cactus-cuda", false).is_err());
        let ss = rostam.meta.scripts(ScriptKind::Submit);
        assert_eq!(ss.route("medusa", "cactus-cpu", false).unwrap().0, "default");
        assert!(rostam.script_path(ScriptKind::Submit, "default").unwrap().python);
        // The spark build's conda environment is each user's own.
        let arm = optionlist::Optionlist::load(&rostam.optionlist_path("arm-cuda-native")).unwrap();
        assert!(arm.render().contains("MPI_DIR = /work/@USER@/spark-deps/env"));
        assert!(!arm.source.contains("mmorris"));

        // graham unifies one Compute Canada cluster's CPU (g++) and CUDA (nvcc)
        // build flavors into two flavors. The CUDA flavor carries
        // per-flavor disabled-thorns (§7.8) — thorns nvcc can't compile — that
        // the CPU flavor keeps; this is what lets the two flavors coexist on
        // one machine.
        let graham = mdb.load("graham").unwrap();
        assert!(!graham.meta.queues["cpu"].gpu && graham.meta.queues["gpu"].gpu);
        // Compute Canada schedules by account, not partition, so both queues keep
        // the historical `-p NO_QUEUE` value — the remaining real-machine user of
        // the per-queue `name` override (§4.2).
        for q in ["cpu", "gpu"] {
            assert_eq!(graham.meta.scheduler_queue_name(q).unwrap(), "NO_QUEUE");
        }
        let gpu_ol = optionlist::load_header(&graham.optionlist_path("gpu")).unwrap();
        assert!(gpu_ol.disabled_thorns.iter().any(|t| t == "ExternalLibraries/LORENE"));
        assert!(optionlist::load_header(&graham.optionlist_path("default")).unwrap().disabled_thorns.is_empty());

        // frontera's [paths] read TACC's hashed storage roots via @ENV()@
        // (§4.2): the entry loads anywhere; resolution needs the machine's
        // own environment and hard-errors without it.
        let frontera = mdb.load("frontera").unwrap();
        assert_eq!(
            frontera.meta.paths.simulation_home.as_deref(),
            Some("@ENV(SCRATCH)@/simulations")
        );
        if std::env::var("SCRATCH").is_err() {
            let err = format!("{:#}", frontera.meta.resolved_paths().unwrap_err());
            assert!(err.contains("SCRATCH"), "error names the env var: {err}");
        }

        let generic = mdb.load("generic").unwrap();
        // §4.6: autodetect filled the missing hardware.
        assert!(generic.meta.hardware.max_cpus_per_node.unwrap() >= 1);
        assert!(generic.meta.hardware.memory.unwrap() > 0);
        // …and says so, so no node count is derived from this host's cores
        // (§8.5); a queue inherits that, while a declared value never is.
        assert!(generic.meta.effective_hardware("local").unwrap().max_cpus_per_node_detected);
        assert!(!db1.meta.effective_hardware("gpu").unwrap().max_cpus_per_node_detected);
        // generic has no paths: consumers use the ~/.cactup fallbacks.
        assert!(generic.meta.paths.simulation_home.is_none());
        assert_eq!(generic.select_optionlist(None).unwrap(), "default"); // sole flavor
        // A build can be queued (backgrounded) on its one queue, but a bare
        // `cactup build` stays in the foreground.
        assert!(generic.meta.can_submit_builds());
        assert_eq!(generic.meta.scripts(ScriptKind::BuildSubmit).route("local", HOST_UNIVERSE, false).unwrap().0, "default");
        assert_eq!(generic.meta.build.default_action, Some(BuildAction::Run));
    }

    /// An overlay's top-level `max-cpus-per-node` counts as detected (§8.5):
    /// `machine create` wrote a login node's cores there. A queue's own value
    /// is declared in either layer, and a system machine's top-level one too.
    #[test]
    fn an_overlays_top_level_node_size_counts_as_detected() {
        let system = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let meta = r#"
            [machine]
            nickname = "m"
            [hardware]
            max-cpus-per-node = 16
            memory = 1000
            [queues.small]
            default = true
            [queues.big]
            max-cpus-per-node = 128
            [submitscripts]
            "default" = ["small", "big"]
            [runscripts]
            "default" = ["small", "big"]
        "#;
        for root in [system.path(), user.path()] {
            let dir = root.join(if root == system.path() { "sys" } else { "mine" });
            fs::create_dir_all(dir.join("optionlists")).unwrap();
            fs::create_dir_all(dir.join("runscripts")).unwrap();
            fs::create_dir_all(dir.join("submitscripts")).unwrap();
            fs::write(dir.join("meta.toml"), meta).unwrap();
            fs::write(dir.join("optionlists/default.toml"), "[options]\nVERSION = \"1\"\n").unwrap();
            fs::write(dir.join("runscripts/default.sh"), "#!/bin/sh\n").unwrap();
            fs::write(dir.join("submitscripts/default.sh"), "#!/bin/sh\n").unwrap();
        }
        let mdb = Mdb::with_roots(system.path().to_owned(), user.path().to_owned());
        let detected = |name: &str, queue: &str| {
            let m = mdb.load(name).unwrap();
            m.meta.effective_hardware(queue).unwrap().max_cpus_per_node_detected
        };
        assert!(!detected("sys", "small") && !detected("sys", "big"));
        assert!(detected("mine", "small"), "an overlay's top level");
        assert!(!detected("mine", "big"), "a queue's own value");
    }

    #[test]
    fn user_layer_shadows_system_layer() {
        let system = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let minimal = r#"
            [machine]
            nickname = "m"
            [queues.local]
            default = true
            [submitscripts]
            "default" = ["local"]
            [runscripts]
            "default" = ["local"]
        "#;
        for (root, tag) in [(system.path(), "system"), (user.path(), "user")] {
            let dir = root.join("box");
            fs::create_dir_all(dir.join("optionlists")).unwrap();
            fs::create_dir_all(dir.join("runscripts")).unwrap();
            fs::create_dir_all(dir.join("submitscripts")).unwrap();
            fs::write(dir.join("meta.toml"), minimal.replace("\"m\"", &format!("\"{tag}\""))).unwrap();
            fs::write(dir.join("optionlists/default.toml"), "[options]\nVERSION = \"1\"\n").unwrap();
            fs::write(dir.join("runscripts/default.sh"), "#!/bin/sh\n").unwrap();
            fs::write(dir.join("submitscripts/default.sh"), "#!/bin/sh\n").unwrap();
        }
        // Only-system machine to prove both layers are scanned.
        let solo = system.path().join("solo");
        fs::create_dir_all(&solo).unwrap();
        fs::write(solo.join("meta.toml"), minimal).unwrap();

        let mdb = Mdb::with_roots(system.path().to_owned(), user.path().to_owned());
        let machines = mdb.machines().unwrap();
        // `generic` is always present via the embedded built-in fallback, even
        // though neither temp root defines it.
        assert_eq!(machines.keys().cloned().collect::<Vec<_>>(), ["box", "generic", "solo"]);
        // A hidden directory is set aside, not a machine: never listed, and
        // never loaded by name either.
        fs::create_dir_all(user.path().join(".box.old")).unwrap();
        fs::copy(user.path().join("box/meta.toml"), user.path().join(".box.old/meta.toml")).unwrap();
        assert_eq!(mdb.machines().unwrap().len(), 3);
        assert!(mdb.machine_dir(".box.old").is_none());
        assert!(mdb.load(".box.old").is_err());
        assert_eq!(machines["box"], Layer::User);
        assert_eq!(machines["generic"], Layer::System);
        assert_eq!(machines["solo"], Layer::System);

        let loaded = mdb.load("box").unwrap();
        assert_eq!(loaded.layer, Layer::User);
        assert_eq!(loaded.meta.machine.nickname.as_deref(), Some("user"));
    }

    #[test]
    fn load_reports_missing_script_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("broken");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("meta.toml"),
            r#"
                [machine]
                nickname = "broken"
                [queues.local]
                default = true
                [submitscripts]
                "default" = ["local"]
                [runscripts]
                "default" = ["local"]
            "#,
        )
        .unwrap();
        let mdb = Mdb::with_roots(root.path().to_owned(), PathBuf::from("/nonexistent"));
        let err = format!("{:#}", mdb.load("broken").unwrap_err());
        assert!(err.contains("default"), "unexpected error: {err}");
    }

    #[test]
    fn discovery_sweep_matches_mel5_only() {
        let mdb = dev_mdb();
        assert_eq!(mdb.discover("melete05.cct.lsu.edu", false).unwrap(), ["mel5"]);
        assert_eq!(mdb.discover("melete05", false).unwrap(), ["mel5"]);
        assert_eq!(mdb.discover("mike3", false).unwrap(), ["mike"]);
        assert!(mdb.discover("someone-elses-laptop", false).unwrap().is_empty());
        assert!(mdb.verify("mel5", "melete05.cct.lsu.edu", false).unwrap());
        assert!(!mdb.verify("mel5", "mike3.hpc.lsu.edu", false).unwrap());
        assert!(!mdb.verify("no-such-machine", "melete05", false).unwrap());
    }

    /// Every shipped matcher is a regexp (no python on the discovery path),
    /// every regexp compiles, and the two undiscoverable machines ship no
    /// matcher at all (§4.3, §4.6).
    #[test]
    fn every_dev_machine_regexp_compiles() {
        let mdb = dev_mdb();
        for (name, _) in mdb.machines().unwrap() {
            let (dir, _) = mdb.machine_dir(&name).unwrap();
            assert!(!dir.join("discover.py").exists(), "{name} still ships a discover.py");
            let regexp = dir.join("hostname.regexp");
            if matches!(name.as_str(), "generic" | "et-juphub") {
                assert!(!regexp.exists(), "{name} must not be discoverable");
                continue;
            }
            discover::load_regexp(&regexp).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        }
    }

    /// The regexp is the fast path: a matching regexp means the machine's
    /// discover.py is never run; a non-matching one hands over to it.
    #[test]
    fn regexp_short_circuits_discover_py() {
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            eprintln!("skipping: python3 not on PATH");
            return;
        }
        let system = tempfile::tempdir().unwrap();
        let sentinel = system.path().join("ran");
        let dir = system.path().join("box");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(dev_mdb().system_root.join("generic/meta.toml"), dir.join("meta.toml")).unwrap();
        std::fs::write(dir.join("hostname.regexp"), "^fast\\.example$\n").unwrap();
        std::fs::write(
            dir.join("discover.py"),
            format!(
                "import pathlib\npathlib.Path({:?}).write_text('x')\ndef is_machine(h):\n    return h == 'slow.example'\n",
                sentinel.display().to_string()
            ),
        )
        .unwrap();
        let mdb = Mdb::with_roots(system.path().to_owned(), tempfile::tempdir().unwrap().path().to_owned());
        assert_eq!(mdb.discover("fast.example", false).unwrap(), ["box"]);
        assert!(!sentinel.exists(), "regexp matched, python must not run");
        assert_eq!(mdb.discover("slow.example", false).unwrap(), ["box"]);
        assert!(sentinel.exists(), "regexp missed, discover.py decides");
        assert!(mdb.discover("neither.example", false).unwrap().is_empty());
    }

    /// A loadable machine `name` under `root` whose meta.toml ends with `extra`.
    fn write_minimal_machine(root: &Path, name: &str, extra: &str) {
        let dir = root.join(name);
        for sub in ["optionlists", "runscripts", "submitscripts"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let meta = format!(
            "[machine]\nnickname = \"{name}\"\n[queues.local]\ndefault = true\n\
             [submitscripts]\n\"default\" = [\"local\"]\n\
             [runscripts]\n\"default\" = [\"local\"]\n\
             {extra}"
        );
        fs::write(dir.join("meta.toml"), meta).unwrap();
        fs::write(dir.join("optionlists/default.toml"), "[options]\nVERSION = \"1\"\n").unwrap();
        fs::write(dir.join("runscripts/default.sh"), "#!/bin/sh\n").unwrap();
        fs::write(dir.join("submitscripts/default.sh"), "#!/bin/sh\n").unwrap();
    }

    /// A config built from a flavor renamed since follows the rename; a
    /// flavor that the machine still has is itself, and one that it lost is
    /// nothing.
    #[test]
    fn a_recorded_flavor_follows_its_rename() {
        let mdb = dev_mdb();
        for name in ["qbd", "athena", "saturn"] {
            let machine = mdb.load(name).unwrap();
            assert_eq!(machine.flavors().unwrap(), ["cpu", "cuda"], "{name}");
            assert_eq!(machine.recorded_flavor("default").unwrap().as_deref(), Some("cuda"), "{name}");
            assert_eq!(machine.recorded_flavor("cpu").unwrap().as_deref(), Some("cpu"), "{name}");
            assert_eq!(machine.recorded_flavor("gone").unwrap(), None, "{name}");
        }
        // Only on the machines that renamed it.
        let mel5 = mdb.load("mel5").unwrap();
        assert_eq!(mel5.recorded_flavor("default").unwrap().as_deref(), Some("default"));
        let rostam = mdb.load("rostam").unwrap();
        assert_eq!(rostam.recorded_flavor("default").unwrap(), None);
    }

    /// A machine's flavors are its `optionlists/*.toml` files, sorted — no
    /// list in meta.toml to keep in sync. Anything else in the directory
    /// (another extension, a hidden file, a subdirectory) is not a flavor.
    #[test]
    fn flavors_are_the_optionlist_files() {
        let root = tempfile::tempdir().unwrap();
        write_minimal_machine(root.path(), "box", "");
        let ol = root.path().join("box/optionlists");
        fs::write(ol.join("cuda.toml"), "[cactup]\ndescription = \"GPU build\"\n[options]\nVERSION = \"1\"\n").unwrap();
        fs::write(ol.join("notes.md"), "not a flavor").unwrap();
        fs::write(ol.join(".scratch.toml"), "[options]\n").unwrap();
        fs::create_dir_all(ol.join("old.toml")).unwrap();
        let mdb = Mdb::with_roots(root.path().to_owned(), root.path().join("no-user-layer"));
        let machine = mdb.load("box").unwrap();
        assert_eq!(machine.flavors().unwrap(), ["cuda", "default"]);
        let err = format!("{:#}", machine.select_optionlist(None).unwrap_err());
        // No default: the refusal lists each flavor, with its description.
        assert_eq!(
            err,
            "Machine \"box\" has several flavors and no default.\n  \
             cuda     GPU build\n  default\nPick one with --flavor."
        );
        assert_eq!(machine.select_optionlist(Some("cuda")).unwrap(), "cuda");
    }

    /// With no optionlist at all there is nothing to build: refused at load.
    #[test]
    fn a_machine_without_flavors_is_refused() {
        let root = tempfile::tempdir().unwrap();
        write_minimal_machine(root.path(), "box", "");
        fs::remove_file(root.path().join("box/optionlists/default.toml")).unwrap();
        let mdb = Mdb::with_roots(root.path().to_owned(), root.path().join("no-user-layer"));
        let err = format!("{:#}", mdb.load("box").unwrap_err());
        assert!(err.contains("has no flavors"), "{err}");
    }

    #[test]
    fn user_overlays_are_gated_on_their_generation() {
        use migrate::tests::{overlay_error, Home};
        let want = crate::build_info::MDB_GENERATION;
        let system = tempfile::tempdir().unwrap();
        let home = Home::new();
        let user = home.mdb.user_root.clone();
        let generation = |n: u32| format!("[cactup]\nmdb-generation = {n}\n");
        write_minimal_machine(&user, "current", &generation(want));
        write_minimal_machine(&user, "unmarked", "");
        // Older, and with a key this generation's closed schema rejects: the
        // generation is what gets reported, not the parse error.
        write_minimal_machine(&user, "older", "[cactup]\nmdb-generation = 0\nretired-key = 1\n");
        write_minimal_machine(&user, "newer", &generation(want + 1));
        // The system layer carries no per-machine generation and is not gated.
        write_minimal_machine(system.path(), "sys", &generation(0));
        let mdb = Mdb::with_roots(system.path().to_owned(), user.clone());

        assert_eq!(mdb.load("current").unwrap().meta.cactup.mdb_generation, Some(want));
        assert_eq!(mdb.load("unmarked").unwrap().meta.cactup.mdb_generation, None);
        mdb.load("sys").unwrap();

        let e = mdb.load("older").unwrap_err();
        let stale = overlay_error(&e);
        assert_eq!((stale.found, stale.want), (0, want));
        assert_eq!(stale.path, user.join("older/meta.toml"));
        // No GENERATIONS.md in this system root: its published copy is
        // named, at the anchor of the one generation to follow.
        let text = e.to_string();
        assert!(text.contains(&format!("{}#generation-2", migrate::GENERATIONS_URL)), "{text}");
        assert!(text.contains("mdb-generation = 2"), "{text}");

        let e = mdb.load("newer").unwrap_err();
        assert_eq!(overlay_error(&e).found, want + 1);
        assert!(e.to_string().contains("cactup update"), "{e}");

        // A system MDB that ships GENERATIONS.md is pointed at locally, and
        // the machine-create base check applies the same gate.
        let dev = Mdb::with_roots(dev_mdb().system_root, user.clone());
        let e = dev.check_overlay("older", &user.join("older")).unwrap_err();
        assert_eq!(
            overlay_error(&e).guide,
            dev.system_root.join("GENERATIONS.md").display().to_string()
        );
        dev.check_overlay("unmarked", &user.join("unmarked")).unwrap();
    }

    #[test]
    fn an_unmarked_overlay_that_looks_older_says_so() {
        let path = Path::new("/u/machines/m/meta.toml");
        let plain = unmarked_warning("m", path, "[machine]\n", "/g.md");
        assert!(plain.contains(&format!("assuming generation {}", crate::build_info::MDB_GENERATION)), "{plain}");
        let older = unmarked_warning("m", path, "[environment]\nenv-build-setup = \"x\"\n", "/g.md");
        assert!(older.contains("looks like generation 2") && older.contains("mdb-generation = 2"), "{older}");
        // Generation 1 is never brought forward: the hint leads to the hand
        // recipe, not to a promise.
        let first = unmarked_warning("m", path, "[variants.submitscript]\n", "/g.md");
        assert!(first.contains("by hand"), "{first}");
        assert!(first.contains("\"Generation 2\" in '/g.md'") && first.contains("mdb-generation = 2"), "{first}");
    }

    #[test]
    fn a_generation_file_is_one_positive_integer() {
        assert_eq!(parse_generation("1\n"), Some(1));
        assert_eq!(parse_generation(" 12 "), Some(12));
        for bad in ["", "0", "-1", "one", "1 2"] {
            assert_eq!(parse_generation(bad), None, "{bad:?}");
        }
        assert_eq!(
            read_generation(&dev_mdb().system_root).unwrap(),
            Some(crate::build_info::MDB_GENERATION)
        );
    }

    #[test]
    fn an_mdb_path_override_must_match_the_generation() {
        let want = crate::build_info::MDB_GENERATION;
        let root = tempfile::tempdir().unwrap();
        let db = crate::database::Db::in_dir(root.path());
        // No GENERATION file (a fixture): accepted silently.
        assert_eq!(Mdb::open(Some(root.path()), &db).unwrap().system_root, root.path());
        fs::write(root.path().join("GENERATION"), format!("{want}\n")).unwrap();
        Mdb::open(Some(root.path()), &db).unwrap();
        // Generation 0 is not a generation, so "older" exists only past 1.
        let others = [Some((want + 1, true)), (want > 1).then(|| (want - 1, false))];
        for (other, hint) in others.into_iter().flatten() {
            fs::write(root.path().join("GENERATION"), format!("{other}\n")).unwrap();
            let err = Mdb::open(Some(root.path()), &db).err().unwrap().to_string();
            assert!(err.contains(&format!("generation {other}")), "{err}");
            assert_eq!(err.contains("cactup update"), hint, "{err}");
        }
        fs::write(root.path().join("GENERATION"), "garbage").unwrap();
        assert!(Mdb::open(Some(root.path()), &db).is_err());
    }
}
