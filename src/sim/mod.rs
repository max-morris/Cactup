//! Simulation subsystem (spec §8 + §9): the per-simulation directory tree,
//! `.cactup/simulation.toml` metadata, registry lookup, and `sim create`.
//!
//! On-disk contract (§9): cactup never renames/removes anything simfactory
//! placed at or below `<SimName>`; its own bookkeeping is purely additive
//! `.cactup/` directories. A directory is a cactup simulation iff it contains
//! `.cactup/simulation.toml` (D10).

pub mod cache;
pub mod export;
pub mod registered;
pub mod shareable;
pub mod trim;
pub mod manage;
pub mod restart;
pub mod start;
pub mod vars;

use crate::build::{self, ConfigMeta};
use crate::commands::build as build_cmd;
use crate::commands::Ctx;
use crate::format::{self, Format, Toml};
use crate::installation::{Installation, SimEntry};
use crate::lock::LinkLock;
use crate::mdb::Machine;
use crate::Res;
use anyhow::{anyhow, bail, Context};
use chrono::Utc;
use colored::Colorize;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// `simulation.toml`'s format: version 1, no migrations. Read by the
/// compute-node binary of every queued restart for months, so it is
/// `frozen_read`: a breaking change ships its down-step. `knobs` is an open
/// string map that `set_knobs` replaces whole; everything else is edited in
/// place, so a key a newer binary added anywhere else is put back.
pub static SIMULATION: Format<Toml> = Format {
    name: "simulation record",
    key: "schema",
    current: 1,
    upgrades: &[],
    downgrades: &[],
    down_floor: 1,
    frozen_read: true,
    legacy: None,
    replace_whole: &["knobs"],
};

/// Parfile basenames that would collide with the `.cactup/` metadata dir or
/// its entries (§8.2 step 2) — the only naming restriction.
const RESERVED_NAMES: &[&str] = &[".cactup", "exe", "cfg", "par"];

/// `<SimName>/.cactup/simulation.toml` (§9.3): the keys simfactory wrote at
/// create, plus cactup's `alias`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(Default))]
#[serde(rename_all = "kebab-case")]
pub struct SimulationMeta {
    pub machine: String,
    /// `simulation-<name>-<machine>-<hostname>-<user>-<timestamp>-<pid>` (§9.1).
    pub simulation_id: String,
    /// Cactus root at create time.
    pub sourcedir: PathBuf,
    /// The config this simulation was created from.
    pub configuration: String,
    pub config_id: String,
    pub build_id: String,
    /// The frozen binary: `.cactup/exe` (absolute; §8.1).
    pub executable: PathBuf,
    /// Master-copy file name under `.cactup/cfg/`.
    pub optionlist: String,
    /// Master-copy file name under `.cactup/cfg/`: the thorn set this
    /// simulation's frozen binary was built with. Empty for simulations created
    /// before this was recorded, and for configs built by an older cactup.
    #[serde(default)]
    pub thornlist: String,
    /// Master-copy file name under `.cactup/par/` (`<basename>.par` or `.py`).
    pub parfile: String,
    /// Installation alias (needed by the compute-node re-invocation, §8.3).
    pub alias: String,
    /// The simulation's own knob values (§5.1): what `cactup import` set for
    /// the inputs a `.sim`'s parfile needs (§8.9). They outrank the global
    /// knobs and are outranked by `-K`.
    #[serde(default, skip_serializing_if = "indexmap::IndexMap::is_empty")]
    pub knobs: indexmap::IndexMap<String, String>,
}

/// A located simulation: name, directory, and its simulation-level metadata.
#[derive(Debug)]
pub struct Simulation {
    pub name: String,
    pub dir: PathBuf,
    pub meta: SimulationMeta,
}

impl Simulation {
    pub fn cactup_dir(&self) -> PathBuf {
        self.dir.join(".cactup")
    }

    /// The frozen executable (`@EXECUTABLE@`): `.cactup/exe`, never the live
    /// `<Cactus root>/exe/...` (§8.1).
    pub fn exe(&self) -> PathBuf {
        self.cactup_dir().join("exe")
    }

    /// The parfile master copy (§9.3).
    pub fn master_parfile(&self) -> PathBuf {
        self.cactup_dir().join("par").join(&self.meta.parfile)
    }

    /// The parfile basename with its one `.par`/`.py` extension stripped —
    /// the Cactus working-directory name and ready-to-run parfile stem (§8.2).
    pub fn parfile_stem(&self) -> &str {
        parfile_stem(&self.meta.parfile)
    }

    pub fn is_python_parfile(&self) -> bool {
        self.meta.parfile.ends_with(".py")
    }

    /// `log.txt` at the simulation root, preserved format (§12).
    pub fn log_path(&self) -> PathBuf {
        self.dir.join("log.txt")
    }

    /// Append a `[LOG:<ts>] <a>::<b>` line (§12). Best-effort: logging never
    /// fails a command.
    pub fn log(&self, command: &str, message: &str) {
        let ts = Utc::now().format("%Y-%m-%d %H:%M:%S");
        let line = format!("[LOG:{ts}] {command}::{message}\n");
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    }

    /// Open the simulation at `dir` by reading its metadata (schema-guarded).
    /// This is the D10 detection test: no `.cactup/simulation.toml`, no sim.
    pub fn open(name: &str, dir: &Path) -> Res<Simulation> {
        let path = dir.join(".cactup").join("simulation.toml");
        if !path.is_file() {
            bail!("'{}' is not a cactup simulation", dir.display());
        }
        let Some(meta) = format::read(&path, &SIMULATION)? else {
            bail!("'{}' is not a cactup simulation", dir.display());
        };
        Ok(Simulation { name: name.to_owned(), dir: dir.to_owned(), meta })
    }

    /// Locate a simulation by name through the per-installation registry
    /// (§8.1) — the reason no path flag exists after create.
    pub fn locate(inst: &Installation, name: &str) -> Res<Simulation> {
        let registry = inst.simulations()?;
        let entry = registry.simulations.get(name).ok_or_else(|| {
            anyhow!(
                "No simulation named \"{name}\" in installation \"{}\" (see `cactup sim list`)",
                inst.alias
            )
        })?;
        if !entry.dir.is_dir() {
            // §8.1
            bail!(
                "Directory '{}' of simulation \"{name}\" is missing; \
                 run `cactup sim delete {name}` to unregister it",
                entry.dir.display()
            );
        }
        Simulation::open(name, &entry.dir)
    }

    /// The per-simulation lock (§2.3 item 3): serializes two `submit`s (or a
    /// submit and a compute-node handoff) racing the same simulation.
    pub fn lock(&self) -> Res<LinkLock> {
        LinkLock::acquire(&self.cactup_dir().join("sim.lock"))
    }

    /// The same lock if it is free now: `None` while another holds it.
    pub fn try_lock(&self) -> Res<Option<LinkLock>> {
        LinkLock::try_acquire(&self.cactup_dir().join("sim.lock"))
    }

    /// The same lock, but waiting for a live holder: the compute-node handoff
    /// can start while the login-side `submit` still holds it for its
    /// post-submission bookkeeping.
    // §8.3.1
    pub fn lock_wait(&self) -> Res<LinkLock> {
        LinkLock::acquire_wait(
            &self.cactup_dir().join("sim.lock"),
            std::time::Duration::from_secs(crate::lock::HANDOFF_WAIT_SECS),
        )
    }

    /// The knob values a restart of this simulation freezes (§5.1): the
    /// global knobs, then the simulation's own over them, then `-K` over
    /// both (`db`'s snapshot already carries `-K`, so a knob it names keeps
    /// that value). A stored global value the simulation's own contradicts
    /// is warned about, since the simulation's silently wins.
    pub fn knob_snapshot(&self, db: &crate::database::Database) -> indexmap::IndexMap<String, String> {
        let mut snapshot = db.knob_snapshot();
        for (name, value) in &self.meta.knobs {
            // The command line (`-K`, `-a`) outranks the simulation (§5.1).
            // A retired knob is no knob, whoever stored it.
            if db.is_overlaid(name) || crate::database::retired_knob(name).is_some() {
                continue;
            }
            if let Some(global) = db.knob(name).filter(|g| *g != value) {
                eprintln!("{}", knob_conflict_notice(&self.name, name, global, value).yellow());
            }
            let rendered = match crate::database::knob_spec(name) {
                Some(spec) => (spec.render)(value),
                None => value.clone(),
            };
            snapshot.insert(name.clone(), rendered);
        }
        snapshot
    }

    /// Set the simulation's own knob values (see [`Self::knob_snapshot`]).
    pub fn set_knobs(&mut self, knobs: indexmap::IndexMap<String, String>) -> Res<()> {
        self.meta.knobs = knobs;
        self.store_meta()
    }

    fn store_meta(&self) -> Res<()> {
        format::write(&self.cactup_dir().join("simulation.toml"), &self.meta, &SIMULATION)
    }

    /// The config record frozen at create (§8.2 step 6): what the
    /// simulation's binary was built from — per-repo source states, flags,
    /// flavor — even after the config has been rebuilt or deleted.
    /// `Ok(None)` for a simulation created before cactup froze it.
    // `sim export` (the Cactarium work) is its first caller outside the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn frozen_config(&self) -> Res<Option<ConfigMeta>> {
        ConfigMeta::load_path(&self.cactup_dir().join("cfg").join(build::CONFIG_RECORD))
    }
}

/// Strip the single trailing `.par`/`.py` extension (§8.2: intra-name dots
/// survive — `q1.5.par` → `q1.5`).
pub fn parfile_stem(basename: &str) -> &str {
    basename
        .strip_suffix(".par")
        .or_else(|| basename.strip_suffix(".py"))
        .unwrap_or(basename)
}

/// §8.2 step 2: the parfile must end in `.par` or `.py`, and its stripped
/// basename must not be a reserved name. Returns (basename, stem).
fn validate_parfile(parfile: &Path) -> Res<(String, String)> {
    let basename = parfile
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("Parfile path '{}' has no valid file name", parfile.display()))?
        .to_owned();
    if !basename.ends_with(".par") && !basename.ends_with(".py") {
        // §6.2
        bail!("Parfile '{}' must end in .par or .py", parfile.display());
    }
    let stem = parfile_stem(&basename).to_owned();
    if stem.is_empty() {
        bail!("Parfile '{}' has an empty basename", parfile.display());
    }
    if RESERVED_NAMES.contains(&stem.as_str()) {
        // §8.2
        bail!("Parfile basename \"{stem}\" is reserved (one of: {})", RESERVED_NAMES.join(", "));
    }
    if !parfile.is_file() {
        bail!("Parfile '{}' does not exist", parfile.display());
    }
    Ok((basename, stem))
}

/// `simulation-<name>-<machine>-<hostname>-<user>-<timestamp>-<pid>` (§9.1).
fn simulation_id(name: &str, machine: &str, hostname: &str) -> String {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".to_owned());
    let ts = Utc::now().format("%Y.%m.%d-%H.%M.%S");
    let pid = std::process::id();
    format!("simulation-{name}-{machine}-{hostname}-{user}-{ts}-{pid}")
}

/// What a caller asked [`create`] for, apart from the already-resolved
/// context (ctx / machine / installation). §8.2
pub struct CreateRequest<'a> {
    /// Replace an existing simulation of the same name, and a directory
    /// that stands where the new one goes.
    pub overwrite: bool,
    /// Proceed while a build of the config is running (`-f`).
    pub force: bool,
    /// Attach a config built for another machine anyway (§7.4).
    pub ignore_machine: bool,
    pub name: &'a str,
    pub parfile: &'a Path,
    /// Config to attach; `None` means the installation's active config.
    pub config: Option<&'a str>,
    /// Simulation directory; `None` means under sim-home. §8.1
    pub sim_dir: Option<&'a Path>,
}

/// `sim create` (§8.2). `machine` must already be resolved; `req.config`
/// defaults to the installation's active config.
pub fn create(
    ctx: &Ctx,
    machine: &Machine,
    inst: &Installation,
    req: &CreateRequest,
) -> Res<Simulation> {
    let (sim, made) = create_provisional(ctx, machine, inst, req)?;
    made.keep(&sim);
    Ok(sim)
}

/// A simulation made by [`create_provisional`] and not kept yet: [`create`]
/// keeps it at once. What it replaced (`-f`/`--overwrite`) is set aside, not
/// removed, until then, so a create that fails part way puts it back.
#[derive(Debug)]
#[must_use = "keep the simulation"]
struct Provisional {
    replaced: Replaced,
}

/// What a create moved out of its way: directories set aside beside where
/// they were (removed once the new simulation is kept), and the registry
/// entry of the simulation of that name, with its place in the registry.
#[derive(Debug, Default)]
struct Replaced {
    aside: Vec<(PathBuf, PathBuf)>,
    entry: Option<(usize, SimEntry)>,
}

impl Replaced {
    /// Move `dir` to a hidden sibling, so that it can come back.
    fn set_aside(&mut self, dir: &Path) -> Res<()> {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let aside = dir.with_file_name(format!(".{name}.replaced-{}-{nanos}", std::process::id()));
        fs::rename(dir, &aside).with_context(|| format!("Failed to move '{}' aside", dir.display()))?;
        self.aside.push((dir.to_owned(), aside));
        Ok(())
    }
}

/// Fails unless what is at `dir` may be replaced by simulation `name`: nothing,
/// an empty directory, or a simulation (one registered as `name` even when its
/// record is missing, so that a broken one can be replaced). `--sim-dir` can
/// name any directory. A simulation that holds cactup's home, an installation,
/// or another simulation stays too.
fn check_replaceable(
    dir: &Path,
    name: &str,
    registry: &crate::installation::SimRegistry,
    db: &crate::database::Database,
    cactup_home: &Path,
) -> Res<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut held = vec![("cactup's home".to_owned(), cactup_home.to_owned())];
    for (alias, entry) in &db.installations {
        held.push((format!("installation {alias}"), PathBuf::from(&entry.path)));
        // A record that cannot be read names no tree.
        if let Ok(tree) = Installation::new(alias, &entry.path).cactus_root() {
            held.push((format!("the source tree of installation {alias}"), tree));
        }
    }
    let others = registry.simulations.iter().filter(|(other, _)| *other != name);
    held.extend(others.map(|(other, e)| (format!("simulation {other}"), e.dir.clone())));
    for (what, path) in held {
        if path.exists() && crate::commands::removal_takes(dir, &path) {
            bail!("Cannot replace '{}': it holds {what}", dir.display());
        }
    }
    let same = |other: &Path| fs::canonicalize(other).is_ok_and(|other| fs::canonicalize(dir).is_ok_and(|dir| dir == other));
    let replaceable = dir.join(".cactup/simulation.toml").is_file()
        || fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
        || registry.simulations.get(name).is_some_and(|entry| same(&entry.dir));
    if !replaceable {
        bail!("Cannot replace '{}': it is not a simulation\nRemove it, or choose another path.", dir.display());
    }
    Ok(())
}

/// `path`, made absolute, as the one name of the directory that it leads to
/// now and once it is made. A `..` that follows a missing directory is
/// refused: `missing/../run` leads nowhere until `missing` is created, and to
/// an existing `run` after that. A path without `..` keeps its symlinks.
fn settled_path(path: &Path) -> Res<PathBuf> {
    use std::path::Component;
    let failed = || format!("Failed to resolve '{}'", path.display());
    let absolute = std::path::absolute(path).with_context(failed)?;
    let climbs = |p: &Path| p.components().any(|c| c == Component::ParentDir);
    if !climbs(&absolute) {
        return Ok(absolute);
    }
    for existing in absolute.ancestors() {
        let Ok(real) = fs::canonicalize(existing) else { continue };
        let rest = absolute.strip_prefix(existing).with_context(failed)?;
        if climbs(rest) {
            let missing = existing.join(rest.components().next().expect("it has a `..`"));
            bail!("Cannot use '{}': '{}' does not exist", path.display(), missing.display());
        }
        // Joining an empty rest would add a slash.
        return Ok(if rest.as_os_str().is_empty() { real } else { real.join(rest) });
    }
    bail!("{}", failed())
}

/// Take back a create, under the installation lock held by the caller:
/// remove what it made at `made` (`None` when it made nothing) and its
/// registry entry, then put back what it moved out of the way. The caller
/// writes the registry.
fn put_back(
    registry: &mut indexmap::IndexMap<String, SimEntry>,
    name: &str,
    made: Option<&Path>,
    replaced: &Replaced,
) -> Res<()> {
    if let Some(dir) = made {
        if registry.get(name).is_some_and(|e| e.dir == dir) {
            registry.shift_remove(name);
        }
        if dir.exists() {
            fs::remove_dir_all(dir).with_context(|| format!("Failed to remove '{}'", dir.display()))?;
        }
    }
    for (original, aside) in replaced.aside.iter().rev() {
        fs::rename(aside, original)
            .with_context(|| format!("Failed to move '{}' back to '{}'", aside.display(), original.display()))?;
    }
    if let Some((index, entry)) = &replaced.entry {
        registry.shift_insert((*index).min(registry.len()), name.to_owned(), entry.clone());
    }
    Ok(())
}

impl Provisional {
    /// Keep the simulation: remove what it replaced, and say that it exists.
    fn keep(self, sim: &Simulation) {
        for (_, aside) in &self.replaced.aside {
            if let Err(e) = fs::remove_dir_all(aside) {
                eprintln!("{} cannot remove the replaced '{}': {e}", "warning:".yellow(), aside.display());
            }
        }
        println!(
            "Created simulation {} at '{}' (config {})",
            sim.name.bold(),
            sim.dir.display(),
            sim.meta.configuration.bold()
        );
    }
}

/// [`create`], up to keeping the simulation: see [`Provisional`]. A create
/// that fails part way through is undone here.
fn create_provisional(
    ctx: &Ctx,
    machine: &Machine,
    inst: &Installation,
    req: &CreateRequest,
) -> Res<(Simulation, Provisional)> {
    let CreateRequest { overwrite, force, ignore_machine, name, parfile, config, sim_dir } = *req;
    // Its directory is named so: `../sim` would be all simulations of a config.
    if !crate::commands::is_plain_name(name) {
        bail!("\"{name}\" cannot name a simulation");
    }
    let inst_meta = inst.meta()?;
    let sim_home = inst_meta.sim_home()?.to_owned();
    let cactus_root = inst.cactus_root()?;

    // 1. Resolve the config and locate its built executable (fatal if missing).
    let config = match config {
        Some(c) => c.to_owned(),
        None => inst_meta.active_config()?.to_owned(),
    };
    let config_dir = cactus_root.join("configs").join(&config);
    let cfg = match ConfigMeta::load(&cactus_root, &config)? {
        Some(cfg) => cfg,
        None => {
            if let Some(phrase) = build_cmd::in_flight_build(&config_dir, &config, Some(machine)) {
                bail!("{phrase}; wait for it to finish (see `cactup build show {config}`)");
            }
            bail!("Config \"{config}\" has never been built (see `cactup config list`)");
        }
    };
    // §7.4: a build is not portable across machines.
    crate::commands::delta::check_machine(machine, &cfg.machine, &format!("config \"{config}\""), ignore_machine)?;
    let exe_src = build::executable_path(&cactus_root, &config);
    if !exe_src.is_file() {
        if let Some(phrase) = build_cmd::in_flight_build(&config_dir, &config, Some(machine)) {
            bail!("{phrase}; wait for it to finish (see `cactup build show {config}`)");
        }
        bail!(
            "Config \"{config}\" has no executable at '{}'; run `cactup build {config}`",
            exe_src.display()
        );
    }
    // §7.9's build-submit feature makes this a real race, not a theoretical
    // one: `ensure_cached` below hard-links `exe_src` into the executable
    // cache, and a rebuild's `make` can be replacing those very bytes right
    // now. Unlike everywhere else `in_flight_build` is consulted, this one
    // is a hard error even though a machine is available to disambiguate —
    // freezing a half-written binary into a simulation is real corruption,
    // not just confusing advice, so only an explicit `-f` may proceed.
    if !force && let Some(phrase) = build_cmd::in_flight_build(&config_dir, &config, Some(machine)) {
        bail!("{phrase}; wait for it to finish, or pass -f to proceed anyway");
    }

    // 2. Parfile name validation (collision guard, §8.2).
    let (par_basename, _stem) = validate_parfile(parfile)?;

    // 3. The simulation directory — fixed now, forever (§8.1).
    let dir = settled_path(&match sim_dir {
        Some(p) => p.to_owned(),
        None => sim_home.join(&config).join(name),
    })?;

    // Steps 4–6 under the per-installation lock (§2.3 item 5): the registry
    // check/insert and the skeleton creation must not race another create.
    let locked = inst.locked()?;
    let mut registry = locked.simulations()?;

    // What stands in the way: the simulation of this name, and what is at `dir`.
    let old = registry.simulations.get(name).map(|old| old.dir.clone());
    if old.is_some() || dir.exists() {
        let database = ctx.db.read()?;
        let checked = [Some(&dir), old.as_ref()]
            .into_iter()
            .flatten()
            .try_for_each(|path| check_replaceable(path, name, &registry, &database, &crate::CACTUP_ROOT));
        if overwrite {
            checked?;
        } else {
            let exists = match &old {
                Some(old) => format!("Simulation \"{name}\" already exists at '{}'", old.display()),
                None => format!("Directory '{}' already exists", dir.display()),
            };
            match checked {
                Ok(()) => bail!("{exists}\nPass --overwrite to replace it."),
                Err(e) => bail!("{exists}\n{e}"),
            }
        }
    }

    // What stands in the way is moved aside, not removed: a create that
    // fails part way puts it back, and keeping the new simulation removes it.
    let mut replaced = Replaced::default();
    let preexisting = registry.simulations.get_full(name).map(|(i, _, e)| (i, e.clone()));
    if let Some((index, old)) = preexisting {
        if old.dir.is_dir() {
            replaced.set_aside(&old.dir)?;
        }
        registry.simulations.shift_remove(name);
        replaced.entry = Some((index, old));
    }
    if dir.exists() && let Err(e) = replaced.set_aside(&dir) {
        // Nothing was made: `dir` is still what stood there.
        put_back(&mut registry.simulations, name, None, &replaced)?;
        return Err(e);
    }
    if replaced.entry.is_some() {
        // Recorded now, under the same lock: the new entry of this name is
        // then written over a registry without the old one, so none of the
        // old entry's keys are put back onto it.
        if let Err(e) = locked.set_simulations(&registry) {
            put_back(&mut registry.simulations, name, None, &replaced)?;
            return Err(e);
        }
    }

    // Set once `dir` is this create's own: only then may a failure remove it.
    let mut begun = false;
    let made = (|| -> Res<Simulation> {
        // 4. Skeleton (§9.3): .cactup/{cfg,par}.
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent).with_context(|| format!("Failed to create '{}'", parent.display()))?;
        }
        fs::create_dir(&dir).with_context(|| format!("Failed to create '{}'", dir.display()))?;
        begun = true;
        let cactup_dir = dir.join(".cactup");
        fs::create_dir_all(cactup_dir.join("cfg"))
            .and_then(|()| fs::create_dir_all(cactup_dir.join("par")))
            .with_context(|| format!("Failed to create '{}'", cactup_dir.display()))?;

        // 6. Master copies: the parfile, and the config's optionlist and thornlist
        //    snapshots. Each pair is ordered fed-to-Cactus copy first, source
        //    second; the name recorded in the metadata is the first that exists.
        fs::copy(parfile, cactup_dir.join("par").join(&par_basename))
            .with_context(|| format!("Failed to copy '{}' into the simulation", parfile.display()))?;
        let copy_cfg = |files: &[&str]| -> Res<String> {
            let mut primary = String::new();
            for cfg_file in files {
                let src = cactus_root.join("configs").join(&config).join(cfg_file);
                if src.is_file() {
                    fs::copy(&src, cactup_dir.join("cfg").join(cfg_file))
                        .with_context(|| format!("Failed to copy '{}'", src.display()))?;
                    if primary.is_empty() {
                        primary = (*cfg_file).to_owned();
                    }
                }
            }
            Ok(primary)
        };
        let optionlist = copy_cfg(&["cactup-optionlist.cfg", "cactup-optionlist.toml"])?;
        // Which thorns the frozen binary actually contains. The processed list is
        // the authoritative answer — it is what Cactus was handed — and the source
        // snapshot rides along to record what it was derived from. Both may be
        // absent for a config built by an older cactup, hence no hard requirement.
        let thornlist = copy_cfg(&[build::THORNLIST_PROCESSED, build::THORNLIST_SNAPSHOT])?;
        // The config record as of the build this simulation freezes: its
        // `sources` map is the commit set the binary was compiled from, next to
        // the flags and flavor — all of which the config's next build overwrites,
        // so without this copy a simulation loses its exact provenance the moment
        // its config is rebuilt (what `sim export` reads, §8.2 step 6).
        // Serialized from the record loaded above rather than copied from disk:
        // that is the record whose build-id this simulation names, and a
        // concurrent `cactup build` rewriting the file cannot hand us a torn copy.
        // Written once, as a record made anew (keys of a file already there are
        // not kept) at the config record's version.
        format::replace(&cactup_dir.join("cfg").join(build::CONFIG_RECORD), &cfg, &build::CONFIG)?;

        // 5. Freeze the binary: populate CACHE/exe/<build-id> and hard-link it in
        //    (port of CopyFileWithCaching, §8.1), GC-ing orphans opportunistically.
        cache::gc(&sim_home, Some(&cfg.build_id))?;
        let cached = cache::ensure_cached(&sim_home, &cfg.build_id, &exe_src)?;
        cache::link_into(&cached, &cactup_dir.join("exe"))?;

        let hostname = crate::mdb::discover::resolve_hostname(ctx.globals.hostname.as_deref());
        let meta = SimulationMeta {
            machine: machine.name.clone(),
            simulation_id: simulation_id(name, &machine.name, &hostname),
            sourcedir: cactus_root.clone(),
            configuration: config.clone(),
            config_id: cfg.config_id.clone(),
            build_id: cfg.build_id.clone(),
            executable: cactup_dir.join("exe"),
            optionlist,
            thornlist,
            parfile: par_basename,
            alias: inst.alias.clone(),
            knobs: Default::default(),
        };
        let sim = Simulation { name: name.to_owned(), dir: dir.clone(), meta };
        sim.store_meta()?;

        // Register it (§8.1).
        registry.simulations.insert(
            name.to_owned(),
            SimEntry { dir: dir.clone(), config: config.clone(), created: Utc::now() },
        );
        locked.set_simulations(&registry)?;
        Ok(sim)
    })();
    let sim = match made {
        Ok(sim) => sim,
        Err(e) => {
            // Take back the half-made simulation; the registry was written
            // only if what it replaced had an entry, or if it was the last
            // step, so write it back whenever there is one to restore.
            let registered = registry.simulations.contains_key(name);
            put_back(&mut registry.simulations, name, begun.then_some(dir.as_path()), &replaced)?;
            if registered || replaced.entry.is_some() {
                locked.set_simulations(&registry)?;
            }
            return Err(e);
        }
    };
    drop(locked);

    sim.log("create", &format!("created simulation (config {config}, build-id {})", sim.meta.build_id));
    let made = Provisional { replaced };
    Ok((sim, made))
}

/// The warning for a stored global knob value simulation `sim`'s own
/// contradicts: how to choose the other one for this command, which for the
/// allocation is `-a` as well as `-K`.
fn knob_conflict_notice(sim: &str, name: &str, global: &str, value: &str) -> String {
    let choose = match name {
        "allocation" => "pass -a ACCOUNT or -K allocation=… to choose".to_owned(),
        _ => format!("pass -K {name}=… to choose"),
    };
    format!("Knob {name} is \"{global}\" globally but \"{value}\" for simulation {sim}; using the simulation's ({choose})")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field set, every collection non-empty, and no `..`: a new field
    /// fails to compile here, and the shape pin then says what to do.
    fn exhaustive_sample() -> SimulationMeta {
        SimulationMeta {
            machine: "workstation".to_owned(),
            simulation_id: "simulation-bbh-workstation-host-user-20260501-120000-4242".to_owned(),
            sourcedir: "/scratch/cacti/et/Cactus".into(),
            configuration: "sim".to_owned(),
            config_id: "cfg-0123".to_owned(),
            build_id: "build-0001".to_owned(),
            executable: "/scratch/sims/et/bbh/.cactup/exe".into(),
            optionlist: "cactup-optionlist.cfg".to_owned(),
            thornlist: "thornlist.th".to_owned(),
            parfile: "bbh.par".to_owned(),
            alias: "et".to_owned(),
            knobs: [("queue".to_owned(), "workq".to_owned())].into_iter().collect(),
        }
    }

    #[test]
    fn simulation_format_generic_tests() {
        use crate::format::testing::*;
        let fixtures = fixture_dir("simulation");
        descriptor_is_consistent(&SIMULATION);
        assert!(SIMULATION.frozen_read);
        shape_is_pinned(&SIMULATION, &fixtures, &exhaustive_sample());
        every_fixture_loads::<SimulationMeta, _>(&SIMULATION, &fixtures);
        newer_is_refused::<SimulationMeta, _>(&SIMULATION, "simulation.toml", "machine = 7\n", &exhaustive_sample());
        unknown_keys_survive(
            &SIMULATION,
            "simulation.toml",
            &exhaustive_sample(),
            &[],
            |m: &mut SimulationMeta| m.knobs.clear(),
            &["knobs"],
        );
    }

    /// A simulation made before the `schema` key existed still opens.
    #[test]
    fn a_simulation_without_a_schema_key_opens() {
        let dir = tempfile::tempdir().unwrap();
        let cactup = dir.path().join(".cactup");
        fs::create_dir_all(&cactup).unwrap();
        fs::copy(crate::format::testing::fixture_dir("simulation").join("v1-noschema.toml"), cactup.join("simulation.toml"))
            .unwrap();
        let sim = Simulation::open("bbh", dir.path()).unwrap();
        assert_eq!(sim.meta.alias, "et");
        assert!(sim.meta.thornlist.is_empty() && sim.meta.knobs.is_empty());
        let empty = tempfile::tempdir().unwrap();
        let err = format!("{:#}", Simulation::open("x", empty.path()).unwrap_err());
        assert!(err.contains("is not a cactup simulation"), "{err}");
    }

    #[test]
    fn parfile_stem_strips_one_extension() {
        assert_eq!(parfile_stem("bbh.par"), "bbh");
        assert_eq!(parfile_stem("q1.5.par"), "q1.5");
        assert_eq!(parfile_stem("q1.5.py"), "q1.5");
        assert_eq!(parfile_stem("noext"), "noext");
    }

    #[test]
    fn parfile_validation() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("q1.5.par");
        fs::write(&good, "x").unwrap();
        let (base, stem) = validate_parfile(&good).unwrap();
        assert_eq!((base.as_str(), stem.as_str()), ("q1.5.par", "q1.5"));

        // Wrong extension.
        let txt = dir.path().join("a.txt");
        fs::write(&txt, "x").unwrap();
        assert!(validate_parfile(&txt).is_err());

        // Reserved names (§8.2).
        for reserved in ["exe.par", "cfg.py", "par.par", ".cactup.par"] {
            let p = dir.path().join(reserved);
            fs::write(&p, "x").unwrap();
            let err = validate_parfile(&p).unwrap_err().to_string();
            assert!(err.contains("reserved"), "{reserved}: {err}");
        }

        // Missing file.
        assert!(validate_parfile(&dir.path().join("ghost.par")).is_err());
    }

    #[test]
    fn a_simulation_replaces_only_a_simulation_or_an_empty_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let record = |dir: &Path| {
            fs::create_dir_all(dir.join(".cactup")).unwrap();
            fs::write(dir.join(".cactup/simulation.toml"), "").unwrap();
        };
        let (home, src) = (tmp.path().join("home"), tmp.path().join("src"));
        let (cactup, et) = (home.join(".cactup"), src.join("et"));
        let sim = cactup.join("simulations/et/sim/bbh");
        let tree = et.join("Cactus");
        record(&sim);
        fs::create_dir_all(tree.join("configs/sim")).unwrap();
        fs::create_dir_all(cactup.join("mdb/gen-2")).unwrap();
        let mut db = crate::database::Database::new();
        let entry = serde_json::json!({ "alias": "et", "path": et });
        db.installations.insert("et".to_owned(), serde_json::from_value(entry).unwrap());
        let registered = |dir: &Path| {
            let mut registry = crate::installation::SimRegistry::default();
            let entry = SimEntry { dir: dir.to_owned(), config: "sim".to_owned(), created: Utc::now() };
            registry.simulations.insert("bbh".to_owned(), entry);
            registry
        };
        let check = |dir: &Path| check_replaceable(dir, "bbh", &Default::default(), &db, &cactup);
        // Nor by another path, nor where a simulation is recorded there too.
        for dir in [&home, &cactup, &src, &et, &tree] {
            for (dir, registry) in [(dir.clone(), Default::default()), (dir.join("x/.."), registered(dir))] {
                fs::create_dir_all(dir.parent().unwrap()).unwrap();
                if !registry.simulations.is_empty() {
                    record(&dir);
                }
                let err = format!("{:#}", check_replaceable(&dir, "bbh", &registry, &db, &cactup).unwrap_err());
                assert!(err.contains("it holds cactup's home") || err.contains("installation et"), "{err}");
            }
        }
        for dir in [cactup.join("mdb"), tree.join("configs"), sim.parent().unwrap().to_owned(), cactup.join("simulations")] {
            let err = format!("{:#}", check(&dir).unwrap_err());
            assert!(err.contains("it is not a simulation"), "{err}");
        }
        check(&sim).unwrap();
        check(&cactup.join("mdb/gen-2")).unwrap();
        check(&cactup.join("missing")).unwrap();
        // Its record is gone, the registration is not.
        fs::remove_file(sim.join(".cactup/simulation.toml")).unwrap();
        assert!(check(&sim).is_err());
        check_replaceable(&sim, "bbh", &registered(&sim), &db, &cactup).unwrap();
    }

    #[test]
    fn simulation_id_format() {
        let id = simulation_id("bbh", "mel5", "mel5.cct.lsu.edu");
        assert!(id.starts_with("simulation-bbh-mel5-mel5.cct.lsu.edu-"), "{id}");
        assert!(id.split('-').count() >= 7, "{id}");
    }

    #[test]
    fn the_allocation_conflict_notice_names_a() {
        let notice = knob_conflict_notice("bbh", "allocation", "g", "s");
        assert!(notice.contains("pass -a ACCOUNT or -K allocation=… to choose"), "{notice}");
        let notice = knob_conflict_notice("bbh", "kadath-initial-data", "g", "s");
        assert!(notice.contains("(pass -K kadath-initial-data=… to choose)"), "{notice}");
    }
}
