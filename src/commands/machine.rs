//! `cactup machine` — machine resolution & user-MDB management (spec §4.3,
//! §4.7), plus the `resolve()` helper every machine-aware command goes
//! through.

use super::{prompt_with_default, Ctx};
use crate::args::MachineCommand;
use crate::database::{Db, DetectedMachine};
use crate::mdb::{discover, meta::ScriptKind, optionlist, Layer, Machine, Mdb, OverlayGenerationError};
use crate::scheduler::Scheduler;
use crate::Res;
use anyhow::{bail, Context};
use colored::Colorize;
use std::fs;
use std::io::IsTerminal;
use std::path::Path;

mod kind;

pub fn dispatch(ctx: &Ctx, cmd: MachineCommand) -> Res<()> {
    // Opened per subcommand: `forget` only edits the DB and must not sync
    // the system MDB.
    let mdb = || Mdb::open(ctx.globals.mdb_path.as_deref(), &ctx.db);
    match cmd {
        MachineCommand::List => list(ctx, &mdb()?),
        MachineCommand::Show { name, flavors } => show(ctx, &mdb()?, name, flavors),
        MachineCommand::Create { name, from_existing, kind: kinds, silent, no_discover } => {
            // Before the MDB opens: a bare --kind only lists the kinds.
            let kinds = kind::parse(&kinds)?;
            create_machine_of(
                &ctx.db,
                &mdb()?,
                name,
                from_existing,
                &kinds,
                &kind::probe,
                silent,
                no_discover,
                ctx.globals.hostname.as_deref(),
            )
            .map(|_| ())
        }
        MachineCommand::Delete { name } => delete_machine(&ctx.db, &mdb()?, &name),
        MachineCommand::Forget => {
            let forgotten = ctx.db.update(|db| Ok(db.detected.take()))?;
            match forgotten {
                Some(cached) => println!("Forgot the cached detected machine ({}).", cached.name.bold()),
                None => println!("No detected machine was cached."),
            }
            Ok(())
        }
    }
}

/// Resolve the machine this command runs on (§4.3): `--machine` override →
/// the cached machine, trusted outright when its stamp names this host and
/// login session and re-verified against its own matcher otherwise →
/// discovery (prompting to disambiguate; `generic` on zero matches). Real
/// matches are cached; the zero-match fallback is not, so a later `machine
/// create` is picked up.
pub fn resolve(ctx: &Ctx) -> Res<Machine> {
    let _span = crate::timing::span("machine resolve");
    let mdb = Mdb::open(ctx.globals.mdb_path.as_deref(), &ctx.db)?;
    resolve_with(
        &ctx.db,
        &mdb,
        ctx.globals.machine.as_deref(),
        ctx.globals.hostname.as_deref(),
        ctx.globals.verbose,
    )
}

pub fn resolve_with(
    db: &Db,
    mdb: &Mdb,
    machine_flag: Option<&str>,
    hostname_override: Option<&str>,
    verbose: bool,
) -> Res<Machine> {
    match resolve_inner(db, mdb, machine_flag, hostname_override, verbose)? {
        Resolution::Known(machine) => Ok(machine),
        Resolution::Unrecognized(hostname) => {
            println!("Unrecognized host {}; using the built-in {} machine.", hostname.bold(), "generic".bold());
            println!("Run `{}` to create one for this host.", "cactup machine create".bold());
            load_checked(mdb, "generic")
        }
    }
}

/// This host's machine as the `log` commands look it up, to ask its
/// scheduler about a run: only when first needed, and once, however often
/// they ask. stdout is the log's (`build log -o | grep`), so nothing is
/// printed there, nothing is prompted for, and the detection cache is read
/// but never written: a host claimed by several machines is an error.
pub struct LogMachine<'c> {
    ctx: &'c Ctx,
    found: std::cell::OnceCell<Result<Machine, String>>,
}

impl<'c> LogMachine<'c> {
    pub fn new(ctx: &'c Ctx) -> LogMachine<'c> {
        LogMachine { ctx, found: std::cell::OnceCell::new() }
    }

    pub fn scheduler(&self) -> Res<Scheduler<'_>> {
        match self.found.get_or_init(|| recognize(self.ctx).map_err(|e| format!("{e:#}"))) {
            Ok(machine) => Ok(Scheduler::for_machine(machine)),
            Err(e) => bail!("{e}"),
        }
    }
}

/// The machine that [`resolve`] would settle on without asking anything
/// (§4.3), for [`LogMachine`].
fn recognize(ctx: &Ctx) -> Res<Machine> {
    let globals = &ctx.globals;
    let mdb = Mdb::open(globals.mdb_path.as_deref(), &ctx.db)?;
    if let Some(name) = &globals.machine {
        return load_checked(&mdb, name);
    }
    let hostname = discover::resolve_hostname(globals.hostname.as_deref());
    let cached = ctx.db.read()?.detected;
    if let Some(cached) = &cached
        && (cached.is_current(&hostname, session_key().as_deref())
            || mdb.verify(&cached.name, &hostname, globals.verbose)?)
    {
        return load_checked(&mdb, &cached.name);
    }
    match (mdb.discover(&hostname, globals.verbose)?.as_slice(), &cached) {
        ([only], _) => load_checked(&mdb, only),
        ([], Some(cached)) => load_checked(&mdb, &cached.name),
        ([], None) => load_checked(&mdb, "generic"),
        (several, _) => bail!("host {hostname} is claimed by several machines ({})", several.join(", ")),
    }
}

/// [`resolve`] without its notice for an unrecognized host: `None` there,
/// for a caller that only wants a machine's settings and has its own
/// defaults for the built-in `generic` machine's (which sets none).
pub fn resolve_quietly(ctx: &Ctx) -> Res<Option<Machine>> {
    let mdb = Mdb::open(ctx.globals.mdb_path.as_deref(), &ctx.db)?;
    let resolution = resolve_inner(
        &ctx.db,
        &mdb,
        ctx.globals.machine.as_deref(),
        ctx.globals.hostname.as_deref(),
        ctx.globals.verbose,
    )?;
    Ok(match resolution {
        Resolution::Known(machine) => Some(machine),
        Resolution::Unrecognized(_) => None,
    })
}

/// §4.7 install integration — the `setup-silent` successor. Resolves the
/// local machine like `resolve`, but an unrecognized host gets a user-MDB
/// machine created silently (and cached) instead of the in-place `generic`
/// fallback.
pub fn ensure_local_machine(ctx: &Ctx) -> Res<Machine> {
    let mdb = Mdb::open(ctx.globals.mdb_path.as_deref(), &ctx.db)?;
    ensure_local_machine_with(
        &ctx.db,
        &mdb,
        ctx.globals.machine.as_deref(),
        ctx.globals.hostname.as_deref(),
        ctx.globals.verbose,
    )
}

pub fn ensure_local_machine_with(
    db: &Db,
    mdb: &Mdb,
    machine_flag: Option<&str>,
    hostname_override: Option<&str>,
    verbose: bool,
) -> Res<Machine> {
    match resolve_inner(db, mdb, machine_flag, hostname_override, verbose)? {
        Resolution::Known(machine) => Ok(machine),
        Resolution::Unrecognized(hostname) => {
            println!(
                "Unrecognized host {}; creating a machine for it in the user MDB.",
                hostname.bold()
            );
            let name = create_machine(db, mdb, None, None, true, false, hostname_override)?;
            load_checked(mdb, &name)
        }
    }
}

// Exactly one of these ever exists: `resolve_inner` returns it and `resolve`
// consumes it immediately. Boxing `Machine` to even the variants out would buy
// an allocation and a copy per call and save nothing.
#[allow(clippy::large_enum_variant)]
enum Resolution {
    Known(Machine),
    /// Zero discovery matches; carries the probed hostname.
    Unrecognized(String),
}

fn resolve_inner(
    db: &Db,
    mdb: &Mdb,
    machine_flag: Option<&str>,
    hostname_override: Option<&str>,
    verbose: bool,
) -> Res<Resolution> {
    if let Some(name) = machine_flag {
        return load_checked(mdb, name).map(Resolution::Known);
    }

    let hostname = discover::resolve_hostname(hostname_override);
    let session = session_key();
    let cached_failed = |name: &str, e: anyhow::Error| {
        e.context(format!(
            "the cached machine \"{name}\" failed to load; run `cactup machine forget` or pass --machine"
        ))
    };

    // The cache: trusted as-is within the session that stamped it, re-checked
    // against the machine's own matcher the first time a new host or login
    // shell sees it (§4.3). Only a failed re-check reaches discovery.
    let mut previous = None;
    if let Some(cached) = db.read()?.detected {
        if cached.is_current(&hostname, session.as_deref()) {
            return load_checked(mdb, &cached.name)
                .map_err(|e| cached_failed(&cached.name, e))
                .map(Resolution::Known);
        }
        if mdb.verify(&cached.name, &hostname, verbose)? {
            if verbose {
                eprintln!("Machine {} still claims host {hostname}; keeping it.", cached.name.bold());
            }
            remember(db, &cached.name, &hostname, session.clone())?;
            return load_checked(mdb, &cached.name)
                .map_err(|e| cached_failed(&cached.name, e))
                .map(Resolution::Known);
        }
        println!(
            "{} the cached machine {} does not claim host {}; re-running discovery.",
            "note:".yellow().bold(),
            cached.name.bold(),
            hostname.bold()
        );
        previous = Some(cached.name);
    }

    let matches = mdb.discover(&hostname, verbose)?;
    let name = match matches.as_slice() {
        [] => match previous {
            // An interactive allocation puts the user on a compute-node
            // hostname that a login-only pattern never claims. That is not
            // a different machine, so the last positive answer stands —
            // silently from now on in this session — rather than dropping
            // to `generic` (§4.3).
            Some(previous) => {
                println!(
                    "{} no machine claims host {}; keeping {} (`cactup machine forget` re-detects).",
                    "note:".yellow().bold(),
                    hostname.bold(),
                    previous.bold()
                );
                remember(db, &previous, &hostname, session)?;
                return load_checked(mdb, &previous).map_err(|e| cached_failed(&previous, e)).map(Resolution::Known);
            }
            None => return Ok(Resolution::Unrecognized(hostname)),
        },
        [only] => only.clone(),
        several => {
            if !std::io::stdin().is_terminal() {
                bail!(
                    "Host {hostname} is claimed by several machines ({}); \
                     pass --machine <name> to pick one",
                    several.join(", ")
                );
            }
            println!("Host {} is claimed by several machines:", hostname.bold());
            for name in several {
                println!("  - {name}");
            }
            loop {
                let choice = prompt_with_default("Which machine is this?", &several[0])?;
                if several.contains(&choice) {
                    break choice;
                }
                println!("{}", format!("{choice} is not one of the matches.").bright_red());
            }
        }
    };
    if let Some(previous) = &previous
        && *previous != name
    {
        println!("Detected machine changed from {} to {}.", previous.bold(), name.bold());
    }

    remember(db, &name, &hostname, session)?;
    load_checked(mdb, &name).map(Resolution::Known)
}

/// Cache `name` as the detected machine, stamped for `hostname` and the
/// current login session (§4.3).
fn remember(db: &Db, name: &str, hostname: &str, session: Option<String>) -> Res<()> {
    let record = DetectedMachine { name: name.to_owned(), hostname: hostname.to_owned(), session };
    db.update(|db| {
        db.detected = Some(record);
        Ok(())
    })
}

/// This login session's identity for the verification stamp: the session
/// leader's pid and start time, from /proc (never libc — D13). `None` when
/// /proc cannot say, which the stamp comparison treats as "never current".
fn session_key() -> Option<String> {
    let sid = crate::lock::proc_session(std::process::id())?;
    let start = crate::lock::proc_starttime(sid)?;
    Some(format!("{sid}:{start}"))
}

/// Load a machine and apply the §4.7 origin-staleness warning: an override
/// created with `--from-existing` warns when its system-MDB source has since
/// changed (or vanished) — the override does not pick up upstream changes.
fn load_checked(mdb: &Mdb, name: &str) -> Res<Machine> {
    let machine = mdb.load(name)?;
    if let Some(origin) = &machine.meta.cactup.origin {
        let source = mdb.system_root.join(&origin.from);
        if !source.join("meta.toml").is_file() {
            eprintln!(
                "{}",
                format!(
                    "Warning: {name} was created from \"{}\", which no longer exists in the system MDB.",
                    origin.from
                )
                .yellow()
            );
        } else if hash_machine_dir(&source)? != origin.hash {
            eprintln!(
                "{}",
                format!(
                    "Warning: system-MDB machine \"{}\" has changed since {name} was created from it.\n\
                     Re-create {name} to pick up the change.",
                    origin.from
                )
                .yellow()
            );
        }
    }
    Ok(machine)
}

/// `cactup machine list`: every machine in the MDB.
fn list(ctx: &Ctx, mdb: &Mdb) -> Res<()> {
    let machines = mdb.machines()?;
    if machines.is_empty() {
        println!("{}", "No machines in the MDB.".bright_red());
        return Ok(());
    }
    let detected = ctx.db.read()?.detected.map(|d| d.name);
    for (name, layer) in machines {
        // One overlay of another MDB generation must not hide the rest of
        // the list: it is shown, annotated, instead of failing the command.
        // An older one is brought forward right here, and the notice that
        // says so lands on stderr just above its line; one that could not be
        // (a step refused, a lock timed out, a write failed) is annotated.
        let machine = match mdb.load(&name) {
            Ok(machine) => machine,
            Err(e) => match e.downcast_ref::<OverlayGenerationError>() {
                Some(stale) => {
                    println!(
                        "- {}{} {}",
                        name.bold(),
                        " (user MDB)".cyan(),
                        format!("[unusable: {}]", stale.brief()).yellow()
                    );
                    continue;
                }
                None => return Err(e),
            },
        };
        print!("- {}", name.bold());
        if let Some(nickname) = &machine.meta.machine.name {
            print!(" ({nickname})");
        }
        if let Some(status) = &machine.meta.machine.status {
            print!(" [{status}]");
        }
        if layer == Layer::User {
            print!("{}", " (user MDB)".cyan());
        }
        if detected.as_deref() == Some(&name) {
            print!("{}", " (detected)".bold().bright_green());
        }
        println!();
    }
    for dir in hidden_machine_dirs(&mdb.user_root) {
        eprintln!(
            "{}",
            format!(
                "Note: ignoring '{}': a machine name may not start with '.'.\nRename the directory to use it.",
                dir.display()
            )
            .yellow()
        );
    }
    Ok(())
}

/// Hidden directories in the user layer that hold a machine (`.foo`, made
/// before such names were refused), which `machine list` would otherwise
/// leave out without a word. The copies "start over" parks
/// (`.<name>.old`, `.<name>.old.2`, …) are meant to be out of the way and are
/// not mentioned.
fn hidden_machine_dirs(user_root: &Path) -> Vec<std::path::PathBuf> {
    let parked = regex::Regex::new(r"^\..+\.old(\.[0-9]+)?$").expect("valid pattern");
    let Ok(entries) = fs::read_dir(user_root) else { return Vec::new() };
    let mut dirs: Vec<_> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with('.') && !parked.is_match(&name) && e.path().join("meta.toml").is_file()
        })
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
}

/// `cactup machine show [name]`: the machine this host resolves to (§4.3), or
/// a named one, in detail.
fn show(ctx: &Ctx, mdb: &Mdb, name: Option<String>, flavors: bool) -> Res<()> {
    let machine = match name {
        Some(name) => load_checked(mdb, &name)?,
        None => resolve(ctx)?,
    };
    if flavors {
        return show_flavors(&machine);
    }
    print_summary(&machine, mdb)
}

/// Read-only machine section for the aggregate `cactup show` (§3): honors the
/// `--machine` override, otherwise uses only the **cached** `detected-machine`
/// — never discovery — so it cannot prompt, block on stdin, or write the DB.
pub(crate) fn show_cached_summary(ctx: &Ctx) -> Res<()> {
    let (name, verified_for) = match ctx.globals.machine.clone() {
        Some(name) => (Some(name), None),
        None => match ctx.db.read()?.detected {
            Some(cached) => (Some(cached.name), Some(cached.hostname)),
            None => (None, None),
        },
    };
    let Some(name) = name else {
        println!("{}", "(machine not yet detected; run `cactup machine show`)".yellow());
        return Ok(());
    };
    let mdb = Mdb::open(ctx.globals.mdb_path.as_deref(), &ctx.db)?;
    // Loading may bring an older user-MDB overlay forward on disk. That
    // writes the user's machine directory, but never prompts and never
    // touches the DB, so this stays fit for a read-only overview.
    let machine = load_checked(&mdb, &name)?;
    print_summary(&machine, &mdb)?;
    if let Some(hostname) = verified_for {
        println!("  detected for host: {hostname}");
    }
    Ok(())
}

/// The `machine show` summary block for an already-loaded machine.
fn print_summary(machine: &Machine, mdb: &Mdb) -> Res<()> {
    let meta = &machine.meta;
    println!("{} ({:?} MDB, '{}')", machine.name.bold(), machine.layer, machine.dir.display());
    for (label, value) in [
        ("name", &meta.machine.name),
        ("nickname", &meta.machine.nickname),
        ("hostname", &meta.machine.hostname),
        ("status", &meta.machine.status),
        ("location", &meta.machine.location),
        ("description", &meta.machine.description),
        ("webpage", &meta.machine.webpage),
    ] {
        if let Some(value) = value {
            println!("  {label}: {value}");
        }
    }
    if let Some(origin) = &meta.cactup.origin {
        println!("  created from: {} (hash {})", origin.from, origin.hash);
    }
    if let Some(generation) = meta.cactup.mdb_generation {
        println!("  mdb generation: {generation}");
    }
    let backups = mdb.backup_root().join(&machine.name);
    if machine.layer == Layer::User && backups.is_dir() {
        println!("  earlier generations kept in: {}", backups.display());
    }
    println!(
        "  hardware: max-cpus-per-node={} default-cpus-per-task={} max-gpus-per-node={} \
         default-gpus-per-task={} threads-per-cpu={} memory={} MB",
        meta.hardware.max_cpus_per_node.map_or("?".into(), |v| v.to_string()),
        meta.hardware.default_cpus_per_task.map_or("?".into(), |v| v.to_string()),
        meta.hardware.max_gpus_per_node.map_or("?".into(), |v| v.to_string()),
        meta.hardware.default_gpus_per_task.map_or("?".into(), |v| v.to_string()),
        meta.hardware.threads_per_cpu(),
        meta.hardware.memory.map_or("?".into(), |v| v.to_string()),
    );
    // Display resolved paths when this host can resolve them (@USER@/@ENV()@
    // — §4.2); fall back to the raw meta.toml templates otherwise.
    let paths = meta.resolved_paths().unwrap_or_else(|_| meta.paths.clone());
    for (label, value) in [
        ("install-home", &paths.install_home),
        ("simulation-home", &paths.simulation_home),
        ("test-home", &paths.test_home),
        ("scratch-home", &paths.scratch_home),
        ("build-cache-home", &paths.build_cache_home),
        ("inputs-home", &paths.inputs_home),
    ] {
        if let Some(value) = value {
            println!("  {label}: {value}");
        }
    }
    println!("  queues:");
    for (name, queue) in &meta.queues {
        // Per-queue hardware overrides (§4.2) shown only where they differ
        // from the top-level [hardware] values.
        let mut overrides = String::new();
        for (label, value) in [
            ("max-cpus-per-node", queue.max_cpus_per_node.map(|v| v.to_string())),
            ("default-cpus-per-task", queue.default_cpus_per_task.map(|v| v.to_string())),
            ("max-gpus-per-node", queue.max_gpus_per_node.map(|v| v.to_string())),
            ("default-gpus-per-task", queue.default_gpus_per_task.map(|v| v.to_string())),
            ("threads-per-cpu", queue.threads_per_cpu.map(|v| v.to_string())),
            ("memory", queue.memory.map(|v| format!("{v} MB"))),
        ] {
            if let Some(value) = value {
                overrides.push_str(&format!("  {label} {value}"));
            }
        }
        println!(
            "    {name}{}{}{}{}{overrides}",
            if queue.default { " (default)" } else { "" },
            if queue.gpu { " [gpu]" } else { "" },
            queue.max_walltime.map_or(String::new(), |w| format!("  max-walltime {}", w.canonical())),
            // Build-universe compatibility list (§4.4), shown when present.
            queue
                .build_universes
                .as_ref()
                .map(|u| format!(" [build-universes: {}]", u.join(", ")))
                .unwrap_or_default(),
        );
    }
    for (label, kind) in [
        ("submitscripts", ScriptKind::Submit),
        ("runscripts", ScriptKind::Run),
        ("buildsubmitscripts", ScriptKind::BuildSubmit),
    ] {
        let sv = meta.scripts(kind);
        // buildsubmitscripts is opt-in — an empty section would just be noise.
        if sv.routes.is_empty() {
            continue;
        }
        let names: Vec<String> = sv
            .routes
            .iter()
            .map(|(n, e)| {
                format!(
                    "{n} ({}){}{}",
                    e.queues.join(", "),
                    if e.test { " [test]" } else { "" },
                    // Build-universe compatibility list (§4.4), shown when present.
                    e.build_universes
                        .as_ref()
                        .map(|u| format!(" [build-universes: {}]", u.join(", ")))
                        .unwrap_or_default()
                )
            })
            .collect();
        println!("  {label}: {}", names.join(", "));
    }
    // Mark the implicit pick, when there is one, as `build` would make it.
    let implicit = machine.select_optionlist(None).ok();
    let flavors: Vec<String> = machine
        .flavors()?
        .into_iter()
        .map(|f| if implicit.as_deref() == Some(f.as_str()) { format!("{f} (default)") } else { f })
        .collect();
    println!("  flavors: {}", flavors.join(", "));
    if !meta.universes.is_empty() {
        println!("  universes: {}", meta.universes.keys().cloned().collect::<Vec<_>>().join(", "));
    }
    Ok(())
}

/// `cactup machine show [name] --flavors`: the machine's flavors
/// with their `[cactup]` header details (description, the queues the binary
/// runs on, gpu/default markers, universe, per-flavor thorn toggles).
fn show_flavors(machine: &Machine) -> Res<()> {
    let listed = machine.flavors()?;
    println!("{} ({:?} MDB) flavors:", machine.name.bold(), machine.layer);
    if listed.is_empty() {
        println!("  {}", "(none)".bright_red());
        return Ok(());
    }
    for flavor in &listed {
        let path = machine.optionlist_path(flavor);
        let header = optionlist::load_header(&path)
            .with_context(|| format!("Failed to read optionlist header for flavor \"{flavor}\""))?;
        let runs_on = header.runs_on.clone();
        print!("- {}", flavor.bold());
        if header.default {
            print!(" (default)");
        }
        if runs_on.gpu {
            print!("{}", " [gpu]".cyan());
        }
        println!();
        if let Some(description) = &header.description {
            println!("    {description}");
        }
        let queues = if runs_on.queues.is_empty() { "(any)".to_owned() } else { runs_on.queues.join(", ") };
        println!("    runs on queues: {queues}");
        if let Some(queue) = &runs_on.default_queue {
            println!("    default queue: {queue}");
        }
        if let Some(universe) = &header.universe {
            println!("    build universe: {universe}");
        }
        if !header.enabled_thorns.is_empty() {
            println!("    enabled thorns: {}", header.enabled_thorns.join(", "));
        }
        if !header.disabled_thorns.is_empty() {
            println!("    disabled thorns: {}", header.disabled_thorns.join(", "));
        }
    }
    Ok(())
}

fn create_machine(
    db: &Db,
    mdb: &Mdb,
    name: Option<String>,
    from_existing: Option<Option<String>>,
    silent: bool,
    no_discover: bool,
    hostname_override: Option<&str>,
) -> Res<String> {
    create_machine_of(db, mdb, name, from_existing, &[], &PROBE, silent, no_discover, hostname_override)
        .map(|(name, _)| name)
}

/// What a machine created for an unrecognized host asks the site. Unit
/// tests never ask the real one: their machines must not depend on the host
/// that runs them.
#[cfg(not(test))]
const PROBE: fn(&[&'static kind::Kind]) -> Res<kind::Facts> = kind::probe;
#[cfg(test)]
const PROBE: fn(&[&'static kind::Kind]) -> Res<kind::Facts> = |_| Ok(kind::Facts::default());

/// `machine create` (§4.7). Without a base, the copy of `generic` becomes
/// the kinds given (`--kind`) and those inferred for the other slots, from
/// what `probe` learns about the site before anything is written; tests
/// hand in a probe of their own. Returns the machine's name and the notes
/// printed after it.
#[allow(clippy::too_many_arguments)]
fn create_machine_of(
    db: &Db,
    mdb: &Mdb,
    name: Option<String>,
    from_existing: Option<Option<String>>,
    kinds: &[&'static kind::Kind],
    probe: &dyn Fn(&[&'static kind::Kind]) -> Res<kind::Facts>,
    silent: bool,
    no_discover: bool,
    hostname_override: Option<&str>,
) -> Res<(String, Vec<String>)> {
    // clap keeps --kind and --from-existing apart: a kind describes generic.
    if !kinds.is_empty() && from_existing.is_some() {
        bail!("--kind cannot be combined with --from-existing");
    }
    let hostname = discover::resolve_hostname(hostname_override);
    let short = hostname.split('.').next().unwrap_or(&hostname).to_owned();
    let name = name.unwrap_or_else(|| short.clone());
    // Hidden directories are not machines: one by that name would never be
    // listed, discovered or loaded.
    if name.starts_with('.') {
        bail!("A machine name may not start with '.': \"{name}\"");
    }

    // The base to clone: generic, a named machine, or the detected one (§4.7).
    let base = match &from_existing {
        None => "generic".to_owned(),
        Some(Some(base)) => base.clone(),
        Some(None) => {
            let detected = db.read()?.detected.map(|d| d.name);
            match detected {
                Some(machine) => machine,
                None => {
                    let hits = mdb.discover(&hostname, false)?;
                    match hits.as_slice() {
                        [only] => only.clone(),
                        _ => bail!("No detected machine to clone; pass --from-existing <machine>"),
                    }
                }
            }
        }
    };

    let (base_dir, base_layer) = mdb
        .machine_dir(&base)
        .ok_or_else(|| anyhow::anyhow!("Base machine \"{base}\" does not exist in the MDB"))?;
    // A user-MDB base of another generation would be copied forward under a
    // generation stamp it does not deserve: an older one is brought forward
    // first, and one that cannot be (or is newer) is refused.
    if base_layer == Layer::User {
        mdb.check_overlay(&base, &base_dir)?;
    }
    let target = mdb.user_root.join(&name);
    if target.exists() {
        bail!("Machine \"{name}\" already exists at '{}'; delete it first", target.display());
    }

    // Everything the kinds ask the site, before the first file is written.
    // A base is copied as it is: nothing is inferred for it.
    let (kinds, mut facts) = if from_existing.is_none() {
        let mut facts = probe(kinds)?;
        (kind::resolve(kinds, &mut facts), facts)
    } else {
        (Vec::new(), kind::Facts::default())
    };

    copy_dir(&base_dir, &target)?;
    // The base's matchers must not come along: a clone of `mike` is not
    // claimed by `^mike\d+`. The new machine gets its own below (or none).
    for matcher in ["discover.py", "hostname.regexp"] {
        match fs::remove_file(target.join(matcher)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Failed to remove '{}'", target.join(matcher).display()));
            }
        }
    }

    // Patch the copied meta.toml: identity, concrete autodetected hardware
    // where the base has none (§4.6 done once, at create time), homes, and
    // origin provenance (D2).
    // Round-tripping through toml::Table drops the base's comments — accepted.
    let meta_path = target.join("meta.toml");
    let mut table: toml::Table = fs::read_to_string(&meta_path)?
        .parse()
        .with_context(|| format!("Failed to parse '{}'", meta_path.display()))?;

    let machine_tbl = subtable(&mut table, "machine");
    machine_tbl.insert("name".into(), name.clone().into());
    machine_tbl.insert("nickname".into(), short.clone().into());
    machine_tbl.insert("hostname".into(), hostname.clone().into());
    machine_tbl.insert("status".into(), "personal".into());

    kind::apply(&kinds, &mut facts, &target, &mut table)?;

    // A machine whose jobs run on this host (`job-ids = "pids"`: generic, a
    // workstation) gets this host's hardware, whatever the base says — this
    // host is the node. A batch machine keeps what its base declares: that
    // describes the base's nodes, which this host (a login node) need not be
    // one of. Only what it lacks is filled from here, and never
    // `max-cpus-per-node`, which is left to load-time detection (§4.6). An
    // overlay's top-level value counts as detected either way (§8.5).
    let jobs_here = table
        .get("scheduler")
        .and_then(|s| s.get("job-ids"))
        .and_then(|v| v.as_str())
        .is_some_and(|v| v == "pids");
    let hw = crate::mdb::autodetect::detect();
    let hardware_tbl = subtable(&mut table, "hardware");
    hardware_tbl.remove("autodetect");
    if jobs_here {
        hardware_tbl.insert("max-cpus-per-node".into(), (hw.cores as i64).into());
    }
    if let Some(memory) = hw.memory_mb
        && (jobs_here || !hardware_tbl.contains_key("memory"))
    {
        hardware_tbl.insert("memory".into(), (memory as i64).into());
    }
    // Only written when GPUs were actually found: the key's absence is a valid
    // state (§4.2), so a GPU-less host must not record a hard `0`.
    if let Some(gpus) = hw.gpus
        && (jobs_here || !hardware_tbl.contains_key("max-gpus-per-node"))
    {
        hardware_tbl.insert("max-gpus-per-node".into(), (gpus as i64).into());
    }

    let default_sim_home = crate::CACTUP_ROOT.join("simulations");
    let default_install_home = crate::CACTUP_ROOT.join("cacti");
    let (sim_home, install_home) = if silent {
        (default_sim_home.display().to_string(), default_install_home.display().to_string())
    } else {
        (
            prompt_with_default("Where should simulation output live?", &default_sim_home.display().to_string())?,
            prompt_with_default("Where should installations live?", &default_install_home.display().to_string())?,
        )
    };
    let paths_tbl = subtable(&mut table, "paths");
    paths_tbl.insert("simulation-home".into(), sim_home.into());
    paths_tbl.insert("install-home".into(), install_home.into());

    // The generation this overlay is written for, checked at every load.
    subtable(&mut table, "cactup")
        .insert("mdb-generation".into(), i64::from(crate::build_info::MDB_GENERATION).into());

    if from_existing.is_some() {
        let hash = hash_machine_dir(&base_dir)?;
        let cactup_tbl = subtable(&mut table, "cactup");
        let mut origin = toml::Table::new();
        origin.insert("from".into(), base.clone().into());
        origin.insert("hash".into(), hash.into());
        cactup_tbl.insert("origin".into(), origin.into());
    }

    fs::write(&meta_path, toml::to_string_pretty(&table)?)
        .with_context(|| format!("Failed to write '{}'", meta_path.display()))?;

    // Selectable only via --machine when --no-discover: no matcher file at
    // all. Otherwise a hostname.regexp claiming this host's FQDN or short
    // name (the regexp is tested against both forms — §4.3), and the new
    // machine becomes the detected one for this host and session.
    if !no_discover {
        let regexp_path = target.join("hostname.regexp");
        fs::write(&regexp_path, format!("^(?:{}|{})$\n", regex::escape(&hostname), regex::escape(&short)))
            .with_context(|| format!("Failed to write '{}'", regexp_path.display()))?;
        remember(db, &name, &hostname, session_key())?;
    }

    // The mail/allocation knobs (§4.7, §5) — global, since this
    // `~/.cactup` lives on the machine being created. Only knobs never set
    // before are prompted for (silent takes the derived defaults). A blank
    // answer is stored blank, so the question is not asked again; a silent
    // run stores nothing for an empty default, since nobody answered it.
    let snapshot = db.read()?;
    let mut answers = Vec::new();
    for (knob, question) in [
        ("mail", "Your email (for job notifications)?"),
        ("allocation", "Your default allocation/account (empty for none)?"),
    ] {
        if !snapshot.knob_answered(knob) {
            let default = snapshot.knob_or_default(knob).unwrap_or_default();
            if silent && default.is_empty() {
                continue;
            }
            let answer = if silent { default } else { prompt_with_default(question, &default)? };
            answers.push((knob, answer));
        }
    }
    if !answers.is_empty() {
        db.update(|db| {
            for (knob, value) in answers {
                // A silent run's derived default is re-checked under the
                // lock, so it never overwrites a value set since the
                // snapshot; an answer the user just typed always wins.
                if !silent || !db.knob_answered(knob) {
                    db.set_knob(knob, value);
                }
            }
            Ok(())
        })?;
    }

    // Prove the new machine loads before declaring success.
    mdb.load(&name)?;
    println!(
        "{}",
        format!("Created machine {} at '{}'.", name.bold(), target.display()).bright_green()
    );
    for note in &facts.notes {
        println!("{note}");
    }
    Ok((name, facts.notes))
}

fn delete_machine(db: &Db, mdb: &Mdb, name: &str) -> Res<()> {
    match mdb.machine_dir(name) {
        None => bail!("No machine named \"{name}\" in the MDB"),
        Some((_, Layer::System)) => bail!(
            "\"{name}\" is a system-MDB machine and cannot be deleted.\n\
             Override it with `cactup machine create {name} --from-existing {name}`."
        ),
        Some((dir, Layer::User)) => {
            fs::remove_dir_all(&dir)
                .with_context(|| format!("Failed to remove '{}'", dir.display()))?;
            db.update(|db| {
                if db.detected.as_ref().is_some_and(|d| d.name == name) {
                    db.detected = None;
                }
                Ok(())
            })?;
            println!("{}", format!("Deleted user-MDB machine {}.", name.bold()).bright_green());
            Ok(())
        }
    }
}

fn subtable<'t>(table: &'t mut toml::Table, key: &str) -> &'t mut toml::Table {
    table
        .entry(key)
        .or_insert_with(|| toml::Table::new().into())
        .as_table_mut()
        .expect("meta.toml top-level entries are tables")
}

fn copy_dir(from: &Path, to: &Path) -> Res<()> {
    fs::create_dir_all(to).with_context(|| format!("Failed to create '{}'", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("Failed to list '{}'", from.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy() == "__pycache__" {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)
                .with_context(|| format!("Failed to copy '{}'", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Deterministic content hash of a machine directory (relative path + bytes
/// of every file, FNV-1a 64) — the §4.7 origin-staleness fingerprint.
pub fn hash_machine_dir(dir: &Path) -> Res<String> {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort();

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x1000_0000_01b3);
        }
    };
    for rel in files {
        feed(rel.as_bytes());
        feed(&[0]);
        feed(&fs::read(dir.join(&rel)).with_context(|| format!("Failed to read '{rel}' under '{}'", dir.display()))?);
        feed(&[0]);
    }
    Ok(format!("{hash:016x}"))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Res<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("Failed to list '{}'", dir.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let lossy = name.to_string_lossy();
        if lossy == "__pycache__" || lossy.ends_with(".pyc") {
            continue; // caches must not perturb the fingerprint
        }
        if entry.file_type()?.is_dir() {
            collect_files(root, &entry.path(), out)?;
        } else {
            out.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .expect("child of root")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    Ok(())
}

/// `machine create --kind` in a sandbox, for tests anywhere in the crate.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    pub(crate) use super::kind::Partition;
    use crate::walltime::Walltime;

    /// A machine made in scratch directories, which live as long as it.
    pub(crate) struct Made {
        pub machine: Machine,
        pub mdb: Mdb,
        /// The lines printed after "Created machine".
        pub notes: Vec<String>,
        _dirs: (tempfile::TempDir, tempfile::TempDir),
    }

    /// A site of three partitions: `workq` (the default, CPU), `gpu4`
    /// (four A100s a node) and `debug` (CPU, 30 minutes).
    pub(crate) fn site() -> Vec<Partition> {
        vec![
            Partition {
                name: "workq".into(),
                default: true,
                max_walltime: Some(Walltime(3 * 86400)),
                cpus: Some(48),
                memory: Some(192000),
                ..Default::default()
            },
            Partition {
                name: "gpu4".into(),
                max_walltime: Some(Walltime(2 * 86400)),
                cpus: Some(64),
                memory: Some(512000),
                gpus: 4,
                gpu_types: vec!["a100".into()],
                ..Default::default()
            },
            Partition {
                name: "debug".into(),
                max_walltime: Some(Walltime(1800)),
                cpus: Some(48),
                memory: Some(192000),
                ..Default::default()
            },
        ]
    }

    /// `machine create mine --kind <kinds> --silent --no-discover` (no
    /// --kind when `kinds` is empty), on a site of `partitions` (Slurm
    /// answers when there are some) and a host whose GPUs are of
    /// `cuda_archs`.
    pub(crate) fn machine_of_kinds(kinds: &str, partitions: Vec<Partition>, cuda_archs: Vec<u32>) -> Made {
        let slurm = if partitions.is_empty() { kind::Slurm::Absent } else { kind::Slurm::Answered };
        machine_of(kinds, kind::Facts { slurm, partitions, host_cuda_archs: cuda_archs, ..Default::default() })
    }

    /// `machine create mine --kind <kinds> --silent --no-discover`, on a site
    /// that `facts` describe.
    pub(crate) fn machine_of(kinds: &str, facts: kind::Facts) -> Made {
        let user = tempfile::tempdir().unwrap();
        let dbdir = tempfile::tempdir().unwrap();
        let mdb = Mdb::with_roots(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mdb"),
            user.path().join("machines"),
        );
        let db = Db::in_dir(dbdir.path());
        let kinds = if kinds.is_empty() { Vec::new() } else { kind::parse(&[kinds.to_owned()]).unwrap() };
        let probe = |_: &[&'static kind::Kind]| {
            Ok(kind::Facts {
                slurm: facts.slurm.clone(),
                partitions: facts.partitions.clone(),
                host_cuda_archs: facts.host_cuda_archs.clone(),
                host_x86_level: facts.host_x86_level,
                notes: Vec::new(),
            })
        };
        let (name, notes) = create_machine_of(&db, &mdb, Some("mine".into()), None, &kinds, &probe, true, true, Some("mine.example.org"))
            .unwrap();
        let machine = mdb.load(&name).unwrap();
        Made { machine, mdb, notes, _dirs: (user, dbdir) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dev_system_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mdb")
    }

    struct Sandbox {
        _user: tempfile::TempDir,
        _dbdir: tempfile::TempDir,
        mdb: Mdb,
        db: Db,
    }

    fn sandbox() -> Sandbox {
        let user = tempfile::tempdir().unwrap();
        let dbdir = tempfile::tempdir().unwrap();
        // `<tmp>/machines`, so migration backups stay inside the scratch dir.
        let mdb = Mdb::with_roots(dev_system_root(), user.path().join("machines"));
        let db = Db::in_dir(dbdir.path());
        Sandbox { mdb, db, _user: user, _dbdir: dbdir }
    }

    #[test]
    fn hash_is_deterministic_and_content_sensitive() {
        let a = hash_machine_dir(&dev_system_root().join("mel5")).unwrap();
        let b = hash_machine_dir(&dev_system_root().join("mel5")).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, hash_machine_dir(&dev_system_root().join("generic")).unwrap());
    }

    fn cached(sb: &Sandbox) -> Option<DetectedMachine> {
        sb.db.read().unwrap().detected
    }

    fn cached_name(sb: &Sandbox) -> Option<String> {
        cached(sb).map(|d| d.name)
    }

    #[test]
    fn resolve_uses_flag_then_cache_then_discovery() {
        let sb = sandbox();

        // --machine wins outright and does not touch the cache.
        let m = resolve_with(&sb.db, &sb.mdb, Some("mel5"), None, false).unwrap();
        assert_eq!(m.name, "mel5");
        assert_eq!(cached(&sb), None);

        // Discovery match is cached, stamped for this host and session (§4.3).
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("melete05.cct.lsu.edu"), false).unwrap();
        assert_eq!(m.name, "mel5");
        let stamp = cached(&sb).unwrap();
        assert_eq!(stamp.name, "mel5");
        assert_eq!(stamp.hostname, "melete05.cct.lsu.edu");
        assert_eq!(stamp.session, session_key());

        // A new hostname re-verifies the cached machine against its own
        // matcher: the short name still claims mel5, so only the stamp moves.
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("melete05"), false).unwrap();
        assert_eq!(m.name, "mel5");
        assert_eq!(cached(&sb).unwrap().hostname, "melete05");

        // A host nobody claims keeps the last positive answer (an interactive
        // allocation is not a different machine), restamped so it stays quiet.
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("c123.compute.internal"), false).unwrap();
        assert_eq!(m.name, "mel5");
        assert_eq!(cached(&sb).unwrap().hostname, "c123.compute.internal");

        // A host another machine claims replaces it.
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("mike2.hpc.lsu.edu"), false).unwrap();
        assert_eq!(m.name, "mike");
        assert_eq!(cached_name(&sb).as_deref(), Some("mike"));
    }

    #[test]
    fn cache_hit_needs_same_hostname_and_session() {
        let sb = sandbox();
        // A user machine whose matcher is then removed: only a genuine
        // stamp hit can resolve it without discovery.
        create_machine(
            &sb.db,
            &sb.mdb,
            Some("mybox".into()),
            None,
            true,
            false,
            Some("mybox.example.org"),
        )
        .unwrap();
        let dir = sb.mdb.machine_dir("mybox").unwrap().0;
        fs::remove_file(dir.join("hostname.regexp")).unwrap();

        if session_key().is_some() {
            // Same host, same session: trusted as-is.
            let m = resolve_with(&sb.db, &sb.mdb, None, Some("mybox.example.org"), false).unwrap();
            assert_eq!(m.name, "mybox");
            // A stamp from another session is never current.
            remember(&sb.db, "mybox", "mybox.example.org", Some("1:1".into())).unwrap();
        }
        // Verification fails (no matcher), discovery finds nobody: kept.
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("mybox.example.org"), false).unwrap();
        assert_eq!(m.name, "mybox");
        assert_eq!(cached(&sb).unwrap().session, session_key());
        // A stale stamp for an unknown session is re-verified, not trusted.
        remember(&sb.db, "mybox", "mybox.example.org", None).unwrap();
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("melete05.cct.lsu.edu"), false).unwrap();
        assert_eq!(m.name, "mel5");
    }

    #[test]
    fn zero_match_falls_back_to_generic_uncached() {
        let sb = sandbox();
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("nobodys.laptop"), false).unwrap();
        assert_eq!(m.name, "generic");
        // NOT cached, so a later `machine create` gets discovered.
        assert_eq!(cached(&sb), None);
    }

    #[test]
    fn create_silent_and_delete() {
        let sb = sandbox();

        create_machine(
            &sb.db,
            &sb.mdb,
            Some("mybox".into()),
            Some(Some("mel5".into())), // --from-existing mel5
            true,                      // --silent
            false,
            Some("mybox.example.org"),
        )
        .unwrap();

        let machine = sb.mdb.load("mybox").unwrap();
        assert_eq!(machine.layer, Layer::User);
        // This host's hardware persisted (mel5's jobs run on the host they
        // are submitted from, so this host is the node); autodetect flag gone.
        assert!(!machine.meta.hardware.autodetect);
        let host = crate::mdb::autodetect::detect();
        assert_eq!(machine.meta.hardware.max_cpus_per_node, Some(host.cores));
        // An overlay's top-level node size counts as detected (§8.5).
        assert!(machine.meta.hardware.max_cpus_per_node_detected);
        // Origin provenance recorded with the base's current hash.
        let origin = machine.meta.cactup.origin.as_ref().unwrap();
        assert_eq!(origin.from, "mel5");
        assert_eq!(origin.hash, hash_machine_dir(&dev_system_root().join("mel5")).unwrap());
        // Homes written explicitly (silent defaults).
        assert!(machine.meta.paths.simulation_home.as_deref().unwrap().ends_with("simulations"));
        // Stamped with the MDB generation it was written for.
        assert_eq!(machine.meta.cactup.mdb_generation, Some(crate::build_info::MDB_GENERATION));
        // The cache now points at the new machine, stamped for its host.
        let stamp = cached(&sb).unwrap();
        assert_eq!((stamp.name.as_str(), stamp.hostname.as_str()), ("mybox", "mybox.example.org"));

        // The generated hostname.regexp claims the FQDN and the short name —
        // and the base's matcher did not come along, so mel5's host is not
        // claimed by the clone.
        assert!(sb.mdb.verify("mybox", "mybox.example.org", false).unwrap());
        assert!(sb.mdb.verify("mybox", "mybox", false).unwrap());
        assert!(!sb.mdb.verify("mybox", "elsewhere.org", false).unwrap());
        assert!(!sb.mdb.verify("mybox", "melete05.cct.lsu.edu", false).unwrap());
        assert_eq!(sb.mdb.discover("melete05.cct.lsu.edu", false).unwrap(), ["mel5"]);

        // Deleting a system machine is refused; a user machine works and
        // clears the cache.
        assert!(delete_machine(&sb.db, &sb.mdb, "mel5").is_err());
        delete_machine(&sb.db, &sb.mdb, "mybox").unwrap();
        assert!(sb.mdb.machine_dir("mybox").is_none());
        assert_eq!(cached(&sb), None);
    }

    /// A clone of a batch machine keeps the hardware its base declares: a
    /// login node's cores are no compute node's. One whose jobs run here
    /// (generic) gets this host's.
    #[test]
    fn create_keeps_the_bases_declared_hardware() {
        let sb = sandbox();
        let base = Some(Some("qbd".into()));
        create_machine(&sb.db, &sb.mdb, Some("myqbd".into()), base, true, true, Some("qbd1")).unwrap();
        let clone = sb.mdb.load("myqbd").unwrap();
        assert_eq!(clone.meta.hardware.max_cpus_per_node, Some(64));
        assert_eq!(clone.meta.hardware.memory, Some(514913));
        // Kept, but as an overlay's top-level value it counts as detected.
        assert!(clone.meta.hardware.max_cpus_per_node_detected);

        create_machine(&sb.db, &sb.mdb, Some("mine".into()), None, true, true, Some("mine.example.org"))
            .unwrap();
        let mine = sb.mdb.load("mine").unwrap();
        assert_eq!(mine.meta.hardware.max_cpus_per_node, Some(crate::mdb::autodetect::detect().cores));
    }

    /// A machine created from `generic` (the default base, and what an
    /// unknown host gets) has a script of every kind, a build-submit script
    /// included, and still builds in the foreground by default.
    #[test]
    fn create_from_generic_has_every_kind_of_script() {
        let sb = sandbox();
        create_machine(&sb.db, &sb.mdb, Some("mine".into()), None, true, true, Some("mine.example.org")).unwrap();
        let mine = sb.mdb.load("mine").unwrap();
        for kind in [ScriptKind::Submit, ScriptKind::Run, ScriptKind::BuildSubmit] {
            let (script, _) = mine.meta.scripts(kind).route("local", crate::mdb::HOST_UNIVERSE, false).unwrap();
            assert_eq!(script, "default");
            assert!(mine.script_path(kind, script).is_ok(), "{kind:?} script file copied");
        }
        assert!(mine.meta.can_submit_builds());
        assert_eq!(mine.meta.build.default_action, Some(crate::mdb::BuildAction::Run));
    }

    #[test]
    fn ensure_local_machine_creates_on_unknown_host_only() {
        // Unknown host: a user-MDB machine is persisted silently and cached
        // (the setup-silent successor, §4.7).
        let sb = sandbox();
        let m = ensure_local_machine_with(&sb.db, &sb.mdb, None, Some("newlaptop.example.org"), false)
            .unwrap();
        assert_eq!(m.name, "newlaptop");
        assert_eq!(m.layer, Layer::User);
        assert_eq!(cached_name(&sb).as_deref(), Some("newlaptop"));
        // The generated hostname.regexp claims it, so a resolve from another
        // session (a stale stamp) re-verifies and finds it too.
        remember(&sb.db, "newlaptop", "newlaptop.example.org", None).unwrap();
        let m = resolve_with(&sb.db, &sb.mdb, None, Some("newlaptop.example.org"), false).unwrap();
        assert_eq!(m.name, "newlaptop");

        // Known host: resolves the existing machine, creates nothing.
        let sb = sandbox();
        let m = ensure_local_machine_with(&sb.db, &sb.mdb, None, Some("melete05.cct.lsu.edu"), false)
            .unwrap();
        assert_eq!(m.name, "mel5");
        assert!(sb.mdb.machine_dir("mel5").is_some_and(|(_, layer)| layer == Layer::System));
    }

    #[test]
    fn create_no_discover_never_matches_and_does_not_cache() {
        let sb = sandbox();
        create_machine(&sb.db, &sb.mdb, Some("ghost".into()), None, true, true, Some("ghost.example"))
            .unwrap();
        assert_eq!(cached(&sb), None);
        let machine = sb.mdb.load("ghost").unwrap();
        assert!(machine.meta.cactup.origin.is_none(), "plain create records no origin");
        assert!(!machine.dir.join("hostname.regexp").exists());
        assert!(!machine.dir.join("discover.py").exists());
        assert!(!sb.mdb.verify("ghost", "ghost.example", false).unwrap());
        assert!(sb.mdb.discover("ghost.example", false).unwrap().is_empty());
    }

    #[test]
    fn overlays_of_another_generation_are_refused_as_bases_and_annotated_in_lists() {
        let sb = sandbox();
        create_machine(&sb.db, &sb.mdb, Some("old".into()), None, true, true, Some("old.example"))
            .unwrap();
        let meta_path = sb.mdb.user_root.join("old/meta.toml");
        let text = fs::read_to_string(&meta_path).unwrap();
        let stamp = format!("mdb-generation = {}", crate::build_info::MDB_GENERATION);
        assert!(text.contains(&stamp), "create writes the generation:\n{text}");
        fs::write(&meta_path, text.replace(&stamp, "mdb-generation = 0")).unwrap();

        // A user-MDB base of an older generation cannot be cloned forward.
        let e = create_machine(
            &sb.db,
            &sb.mdb,
            Some("copy".into()),
            Some(Some("old".into())),
            true,
            true,
            Some("copy.example"),
        )
        .unwrap_err();
        assert!(e.downcast_ref::<OverlayGenerationError>().is_some(), "{e:#}");
        assert!(sb.mdb.machine_dir("copy").is_none());

        // The list shows it, annotated, rather than failing as a whole.
        let ctx = Ctx {
            globals: crate::args::GlobalOpts {
                verbose: false,
                trace: false,
                manifest_url: String::new(),
                mdb_path: None,
                machine: None,
                installation: None,
                hostname: None,
                knob: Vec::new(),
                risky_allow_untrusted_artifacts: false,
                no_validate_certs: false,
            },
            db: Db::in_dir(sb._dbdir.path()),
        };
        list(&ctx, &sb.mdb).unwrap();
        assert!(sb.mdb.load("old").is_err());
    }

    #[test]
    fn list_mentions_a_hidden_machine_but_not_a_parked_copy() {
        let root = tempfile::tempdir().unwrap();
        for name in [".foo", ".box.old", ".box.old.2", ".empty", "box"] {
            fs::create_dir_all(root.path().join(name)).unwrap();
            if name != ".empty" {
                fs::write(root.path().join(name).join("meta.toml"), "").unwrap();
            }
        }
        assert_eq!(hidden_machine_dirs(root.path()), [root.path().join(".foo")]);
    }

    #[test]
    fn a_machine_name_may_not_be_hidden() {
        let sb = sandbox();
        let e = create_machine(&sb.db, &sb.mdb, Some(".hid".into()), None, true, true, Some("h.example")).unwrap_err();
        assert!(e.to_string().contains("may not start with '.'"), "{e:#}");
        assert!(!sb.mdb.user_root.join(".hid").exists());
    }

    #[test]
    fn an_older_base_is_brought_forward_before_it_is_copied() {
        let sb = sandbox();
        create_machine(&sb.db, &sb.mdb, Some("base".into()), None, true, true, Some("base.example"))
            .unwrap();
        let want = crate::build_info::MDB_GENERATION;
        let meta_path = sb.mdb.user_root.join("base/meta.toml");
        let text = fs::read_to_string(&meta_path).unwrap();
        let stamp = format!("mdb-generation = {want}");
        fs::write(&meta_path, text.replace(&stamp, &format!("mdb-generation = {}", want - 1))).unwrap();

        create_machine(
            &sb.db,
            &sb.mdb,
            Some("copy".into()),
            Some(Some("base".into())),
            true,
            true,
            Some("copy.example"),
        )
        .unwrap();
        assert!(fs::read_to_string(&meta_path).unwrap().contains(&stamp));
        assert_eq!(sb.mdb.load("copy").unwrap().meta.cactup.mdb_generation, Some(want));
        let backup = sb.mdb.backup_root().join("base").join(format!("generation-{}", want - 1));
        assert!(backup.join(".complete").is_file());
    }

    #[test]
    fn forget_clears_the_record() {
        let sb = sandbox();
        remember(&sb.db, "mel5", "melete05", session_key()).unwrap();
        let forgotten = sb.db.update(|db| Ok(db.detected.take())).unwrap();
        assert_eq!(forgotten.unwrap().name, "mel5");
        assert_eq!(cached(&sb), None);
    }

    /// The flavors of a machine with the `runs-on` of each:
    /// `(flavor, queues, gpu, default-queue)`.
    fn runs_on(machine: &Machine) -> Vec<(String, Vec<String>, bool, Option<String>)> {
        let mut flavors = machine.flavors().unwrap();
        flavors.sort();
        flavors
            .into_iter()
            .map(|f| {
                let h = optionlist::load_header(&machine.optionlist_path(&f)).unwrap().runs_on;
                (f, h.queues, h.gpu, h.default_queue)
            })
            .collect()
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Every script of each kind serves every queue, the test scripts too.
    fn every_queue_has_its_scripts(machine: &Machine) {
        let meta = &machine.meta;
        for queue in meta.queues.keys() {
            for (kind, test) in [
                (ScriptKind::Submit, false),
                (ScriptKind::Submit, true),
                (ScriptKind::Run, false),
                (ScriptKind::Run, true),
                (ScriptKind::BuildSubmit, false),
            ] {
                let (script, _) = meta.scripts(kind).route(queue, crate::mdb::HOST_UNIVERSE, test).unwrap();
                assert!(machine.script_path(kind, script).is_ok(), "{kind:?} {script} on {queue}");
            }
        }
    }

    /// The flavor marked default, and the description of each flavor.
    fn headers(machine: &Machine) -> Vec<(String, bool, Option<String>)> {
        let mut flavors = machine.flavors().unwrap();
        flavors.sort();
        flavors
            .into_iter()
            .map(|f| {
                let h = optionlist::load_header(&machine.optionlist_path(&f)).unwrap();
                (f, h.default, h.description)
            })
            .collect()
    }

    #[test]
    fn a_slurm_machine_has_a_queue_for_each_partition() {
        use crate::walltime::Walltime;
        let made = super::testing::machine_of_kinds("slurm,cpu", super::testing::site(), vec![]);
        let machine = &made.machine;
        let meta = &machine.meta;
        assert_eq!(meta.queues.keys().collect::<Vec<_>>(), ["workq", "gpu4", "debug"]);
        assert_eq!(meta.default_queue(None), Some("workq"), "Slurm's default partition");
        assert!(!meta.queues["workq"].gpu && !meta.queues["debug"].gpu);
        // [hardware] is the default partition; another says where it differs.
        let hw = &meta.hardware;
        assert_eq!((hw.max_cpus_per_node, hw.memory, hw.max_gpus_per_node), (Some(48), Some(192000), None));
        let gpu4 = &meta.queues["gpu4"];
        assert!(gpu4.gpu);
        assert_eq!((gpu4.max_cpus_per_node, gpu4.memory, gpu4.max_gpus_per_node), (Some(64), Some(512000), Some(4)));
        assert_eq!(gpu4.default_cpus_per_task, Some(16), "a rank per GPU fills the node");
        assert_eq!(meta.queues["workq"].max_cpus_per_node, None);
        assert_eq!(meta.queues["debug"].max_walltime, Some(Walltime(1800)));
        assert_eq!(gpu4.max_walltime, Some(Walltime(2 * 86400)));
        // Slurm runs the jobs, on other nodes.
        assert_eq!(meta.scheduler.submit.as_deref(), Some("sbatch @SCRIPTFILE@"));
        assert_eq!(meta.scheduler.job_ids, crate::mdb::meta::JobIds::Scheduler);
        assert_eq!(meta.scheduler.allocation_env, ["SLURM_JOB_ID"]);
        every_queue_has_its_scripts(machine);
        assert!(machine.script_path(ScriptKind::Submit, "default").unwrap().path.ends_with("submitscripts/default.sh"));
        let dir = made.mdb.machine_dir("mine").unwrap().0;
        let submit = fs::read_to_string(dir.join("submitscripts/default.sh")).unwrap();
        assert!(submit.contains("#SBATCH --partition=") && !submit.contains("ps \"${CHAINED_JOB_ID}\""), "generic's local script is replaced");
        // A bare build stays on this host; `build submit` sends it to the
        // default CPU partition, a whole node for two hours.
        let build = &meta.build;
        assert_eq!(build.default_action, Some(crate::mdb::meta::BuildAction::Run));
        assert_eq!(build.queue.as_deref(), Some("workq"));
        assert_eq!(build.walltime, Some(Walltime(2 * 3600)));
        assert_eq!((build.nodes, build.tasks, build.cpus_per_task, build.make_jobs), (Some(1), Some(1), Some(48), Some(48)));
        // generic's CPU flavor, on every partition, the GPU one too.
        assert_eq!(runs_on(machine), [("default".into(), Vec::new(), false, None)]);
        assert_eq!(meta.machine.description.as_deref(), Some("Slurm cluster"));
        // The last line printed says how to make the queue the default.
        let hint = format!(
            "To build in the queue by default, set [build] default-action = \"submit\" in '{}'.",
            dir.join("meta.toml").display()
        );
        // No partition names its CPU, so generic's -march=native goes.
        let want = [
            "Slurm partitions: workq [default], gpu4 (4 GPUs), debug.".to_owned(),
            "No CPU model in the node features of workq, gpu4, debug.".to_owned(),
            "The flavors build for any x86-64 CPU.".to_owned(),
            hint,
        ];
        assert_eq!(made.notes, want);
        let flavor = fs::read_to_string(dir.join("optionlists/default.toml")).unwrap();
        assert!(!flavor.lines().any(|l| !l.trim_start().starts_with('#') && l.contains("-march=native")), "{flavor}");
    }

    /// The Slurm submit and build-submit scripts render through the real
    /// substitution: with nothing optional set, the partition, account, GPU,
    /// chain and mail directives are left out; with each set, each is there.
    #[test]
    fn the_slurm_scripts_drop_the_directives_without_a_value() {
        use crate::mdb::Phase;
        use crate::sim::{start::generate_script, vars};
        use crate::template::VarSet;
        use crate::walltime::Walltime;
        let made = super::testing::machine_of_kinds("slurm,cpu", super::testing::site(), vec![]);
        let machine = &made.machine;
        let render = |kind: ScriptKind, script: &str, full: bool| {
            let mut v = VarSet::new();
            vars::set_machine_vars(&mut v, machine, "gpu4", None).unwrap();
            for (var, n) in [("NODES", 2u64), ("TASKS", 8), ("TASKS_PER_NODE", 4), ("CPUS_PER_TASK", 12), ("RESTART_ID", 1), ("RESULTS_ID", 0), ("ATTEMPT_ID", 0)] {
                v.set(var, n);
            }
            v.set("GPUS_PER_TASK", if full { 1u64 } else { 0 });
            v.set("QUEUE", if full { "gpu4" } else { "" });
            v.set("CHAINED_JOB_ID", if full { "4711" } else { "" });
            for var in [
                "STDOUT_FILE", "STDERR_FILE", "CACTUP", "SIMULATION_NAME", "SIMULATION_DIR", "SOURCEDIR", "ALIAS",
                "TEST_NAME", "TEST_DIR", "CONFIGURATION", "CONFIG_DIR", "JOB_NAME",
            ] {
                v.set(var, format!("<{}>", var.to_lowercase()));
            }
            v.set("MACHINE", "mine");
            vars::set_walltime_vars(&mut v, Walltime::parse("1:00:00").unwrap(), Walltime::parse("0:05:00").unwrap());
            let knobs: &[(&str, &str)] = if full { &[("allocation", "acct"), ("mail", "me@example.org")] } else { &[] };
            v.set_knobs(knobs.iter().map(|(k, x)| ((*k).to_owned(), (*x).to_owned())).collect());
            generate_script(machine, kind, script, &v, Phase::Submit, None).unwrap()
        };
        let directives = |text: &str| -> Vec<String> {
            text.lines().filter(|l| l.starts_with("#SBATCH")).map(str::to_owned).collect()
        };
        let optional = ["--partition=", "--account=", "--gpus-per-task=", "--dependency=", "--mail-user="];
        for (kind, script) in [(ScriptKind::Submit, "default"), (ScriptKind::Submit, "test"), (ScriptKind::BuildSubmit, "default")] {
            let bare = directives(&render(kind, script, false));
            assert!(bare.iter().all(|l| !optional.iter().any(|o| l.contains(o))), "{kind:?} {script}: {bare:#?}");
            assert!(bare.iter().all(|l| !l.ends_with('=')), "{kind:?} {script}: {bare:#?}");
            let full = render(kind, script, true);
            let set = directives(&full);
            assert!(set.contains(&"#SBATCH --partition=gpu4".to_owned()), "{set:#?}");
            assert!(set.contains(&"#SBATCH --account=acct".to_owned()), "{set:#?}");
            assert!(set.contains(&"#SBATCH --mail-type=ALL --mail-user=me@example.org".to_owned()), "{set:#?}");
            // The directives stay first: nothing but comments comes before
            // the last one.
            let lines: Vec<&str> = full.lines().collect();
            let last = lines.iter().rposition(|l| l.starts_with("#SBATCH")).unwrap();
            assert!(lines[..last].iter().all(|l| l.starts_with('#')), "{full}");
            if kind == ScriptKind::Submit {
                assert!(set.contains(&"#SBATCH --gpus-per-task=1".to_owned()), "{set:#?}");
            }
            if script == "default" && kind == ScriptKind::Submit {
                assert!(set.contains(&"#SBATCH --dependency=afterany:4711".to_owned()), "{set:#?}");
            }
        }
    }

    /// The CPU flavor serves every queue and is the default; the CUDA
    /// flavor serves the GPU partitions alone.
    #[test]
    fn a_cuda_slurm_machine_has_a_cpu_and_a_gpu_flavor() {
        let made = super::testing::machine_of_kinds("cuda slurm", super::testing::site(), vec![90]);
        let machine = &made.machine;
        every_queue_has_its_scripts(machine);
        assert_eq!(
            runs_on(machine),
            [
                ("cpu".into(), Vec::new(), false, None),
                // Its jobs go to the GPUs without -q, though the machine's
                // default partition has none.
                ("cuda".into(), strings(&["gpu4"]), true, Some("gpu4".into())),
            ]
        );
        assert_eq!(
            headers(machine),
            [("cpu".into(), false, Some("CPU build".into())), ("cuda".into(), false, Some("CUDA build with nvcc".into()))]
        );
        assert!(made.mdb.machine_dir("mine").unwrap().0.join("optionlists/cpu.toml").is_file());
        assert!(!made.mdb.machine_dir("mine").unwrap().0.join("optionlists/default.toml").exists());
        // The partitions' A100s, not this host's H100.
        let cuda = fs::read_to_string(machine.optionlist_path("cuda")).unwrap();
        assert!(cuda.contains("--gpu-architecture sm_80"), "{cuda}");
        let options = optionlist::Optionlist::load(&machine.optionlist_path("cuda")).unwrap();
        let rendered = options.render();
        for line in ["CUCC = nvcc", "AMREX_ENABLE_CUDA = yes", "DISABLE_REAL16 = yes", "AMREX_CMAKE_CUDA_ARCHITECTURES = 80"] {
            assert!(rendered.contains(line), "{line}:\n{rendered}");
        }
        optionlist::Optionlist::load(&machine.optionlist_path("cpu")).unwrap();
        assert_eq!(machine.meta.machine.description.as_deref(), Some("Slurm cluster, CUDA build"));
        assert!(made.notes.contains(&"CUDA architecture: sm_80.".to_owned()), "{:?}", made.notes);
        assert!(made.notes.contains(&"Build with --flavor cpu or --flavor cuda.".to_owned()), "{:?}", made.notes);
        // Neither flavor is the default: a build must name one.
        let err = format!("{:#}", machine.select_optionlist(None).unwrap_err());
        assert!(err.contains("  cpu   CPU build\n  cuda  CUDA build with nvcc\nPick one with --flavor."), "{err}");
    }

    /// Without --kind, a cluster whose partitions have NVIDIA GPUs is made
    /// a Slurm machine with a CUDA flavor, and says so.
    #[test]
    fn a_bare_create_infers_slurm_and_cuda() {
        let made = super::testing::machine_of_kinds("", super::testing::site(), vec![]);
        let machine = &made.machine;
        assert_eq!(machine.meta.scheduler.submit.as_deref(), Some("sbatch @SCRIPTFILE@"));
        assert_eq!(
            runs_on(machine),
            [("cpu".into(), Vec::new(), false, None), ("cuda".into(), strings(&["gpu4"]), true, Some("gpu4".into()))]
        );
        assert_eq!(made.notes[..3], ["Found Slurm: kind slurm.", "Found NVIDIA GPUs on gpu4: kind cuda.", "Slurm partitions: workq [default], gpu4 (4 GPUs), debug."]);
        // No CPU named in the node features: no -march at all.
        assert!(made.notes.contains(&"No CPU model in the node features of workq, gpu4, debug.".to_owned()), "{:?}", made.notes);
        assert!(made.notes.contains(&"The flavors build for any x86-64 CPU.".to_owned()), "{:?}", made.notes);
        let cuda = fs::read_to_string(machine.optionlist_path("cuda")).unwrap();
        assert!(cuda.contains("CXX_OPTIMISE_FLAGS = \"-O2 -fvect-cost-model=dynamic\"\n"), "{cuda}");

        // Nothing found: generic as it is.
        let made = super::testing::machine_of_kinds("", vec![], vec![]);
        let generic = Mdb::with_roots(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mdb"), "/nonexistent".into())
            .load("generic")
            .unwrap();
        assert_eq!(made.machine.meta.machine.description, generic.meta.machine.description);
        assert_eq!(runs_on(&made.machine), [("default".into(), strings(&["local"]), false, None)]);
        assert!(made.notes.is_empty(), "{:?}", made.notes);
    }

    /// A cluster like rostam: GPU partitions of two NVIDIA architectures,
    /// one of AMD GPUs, and one whose GPUs are not named. Its default
    /// partition has GPUs.
    #[test]
    fn a_cluster_of_mixed_gpus() {
        use super::testing::Partition;
        // AMD Rome under every GPU partition, Cascade Lake in the CPU one.
        let gpu = |name: &str, types: &[&str], default: bool| Partition {
            name: name.into(),
            default,
            cpus: Some(64),
            memory: Some(256000),
            gpus: 2,
            gpu_types: types.iter().map(|s| s.to_string()).collect(),
            isa: kind::Isa::X86(3),
            ..Default::default()
        };
        let site = vec![
            gpu("cuda-A100", &["a100"], true),
            gpu("cuda-V100", &["v100"], false),
            gpu("mi100", &["mi100"], false),
            gpu("bare", &[], false),
            Partition {
                name: "medusa".into(),
                cpus: Some(40),
                memory: Some(96000),
                isa: kind::Isa::X86(4),
                ..Default::default()
            },
        ];
        let made = super::testing::machine_of_kinds("", site, vec![]);
        let machine = &made.machine;
        assert_eq!(machine.meta.default_queue(None), Some("cuda-A100"));
        assert!(machine.meta.queues["mi100"].gpu, "its GPUs are GPUs, if not NVIDIA's");
        assert_eq!(
            runs_on(machine),
            [
                // Without -q, a CPU build goes to the CPU partition.
                ("cpu".into(), Vec::new(), false, Some("medusa".into())),
                ("cuda".into(), strings(&["cuda-A100", "cuda-V100", "bare"]), true, None),
            ]
        );
        let cuda = fs::read_to_string(machine.optionlist_path("cuda")).unwrap();
        assert!(cuda.contains("-gencode=arch=compute_70,code=sm_70 -gencode=arch=compute_80,code=sm_80"), "{cuda}");
        assert!(cuda.contains("CXX_OPTIMISE_FLAGS = \"-O2 -fvect-cost-model=dynamic -march=haswell -mtune=generic\""), "{cuda}");
        // Builds go to the CPU partition.
        assert_eq!(machine.meta.build.queue.as_deref(), Some("medusa"));
        // A CPU partition, and one of AMD GPUs: no default flavor.
        assert!(machine.select_optionlist(None).is_err());
        for note in [
            "Found NVIDIA GPUs on cuda-A100, cuda-V100, bare: kind cuda.",
            "Took the unnamed GPUs on bare for NVIDIA's.",
            "Only flavor cpu runs on mi100, whose GPUs are not NVIDIA's.",
            "CUDA architecture: sm_70, sm_80.",
            // The oldest CPU, not the build node's.
            "The flavors build for the oldest CPU found: -march=haswell.",
        ] {
            assert!(made.notes.contains(&note.to_owned()), "{note}: {:?}", made.notes);
        }
    }

    #[test]
    fn a_cuda_workstation_runs_its_gpu_build_here() {
        let made = super::testing::machine_of_kinds("cuda", vec![], vec![]);
        let machine = &made.machine;
        let meta = &machine.meta;
        assert_eq!(meta.queues.keys().collect::<Vec<_>>(), ["local"]);
        assert!(meta.queues["local"].gpu);
        assert_eq!(meta.scheduler.job_ids, crate::mdb::meta::JobIds::Pids, "generic's scheduler stays");
        assert_eq!(
            runs_on(machine),
            [("cpu".into(), Vec::new(), false, None), ("cuda".into(), strings(&["local"]), true, None)]
        );
        // No GPU found: the A100's architecture, said in a note.
        let cuda = fs::read_to_string(machine.optionlist_path("cuda")).unwrap();
        assert!(cuda.contains("--gpu-architecture sm_80") && cuda.contains("ARCHITECTURES = \"80\""), "{cuda}");
        let cpu = fs::read_to_string(machine.optionlist_path("cpu")).unwrap();
        assert!(cpu.starts_with("# generic optionlist (flavor \"cpu\")"), "{cpu}");
        // Nothing to say about queued builds on a machine without a queue.
        assert!(made.notes.iter().all(|n| !n.contains("default-action")), "{:?}", made.notes);
        // The build runs where the binary does.
        assert!(cuda.contains("-march=native"), "{cuda}");
        // Its one queue has the GPU: cuda is the default.
        assert_eq!(machine.select_optionlist(None).unwrap(), "cuda");
        assert!(made.notes.contains(&"Build for the CPUs with --flavor cpu.".to_owned()), "{:?}", made.notes);

        // Inferred from this host's GPU, whose architecture it takes.
        let made = super::testing::machine_of_kinds("", vec![], vec![89]);
        assert_eq!(made.notes[0], "Found NVIDIA GPUs on this host: kind cuda.");
        assert!(fs::read_to_string(made.machine.optionlist_path("cuda")).unwrap().contains("sm_89"));
    }

    /// With no partitions known, jobs go to Slurm's default partition, and
    /// with CUDA that one queue is where the GPUs are.
    #[test]
    fn a_slurm_machine_without_partitions_leaves_the_partition_to_slurm() {
        let made = super::testing::machine_of_kinds("slurm,cuda", vec![], vec![90]);
        let machine = &made.machine;
        let meta = &machine.meta;
        assert_eq!(meta.queues.keys().collect::<Vec<_>>(), ["default"]);
        assert_eq!(meta.scheduler_queue_name("default").unwrap(), "", "no --partition");
        assert!(meta.queues["default"].gpu);
        every_queue_has_its_scripts(machine);
        assert_eq!(
            runs_on(machine),
            [("cpu".into(), Vec::new(), false, None), ("cuda".into(), strings(&["default"]), true, None)]
        );
        assert!(fs::read_to_string(machine.optionlist_path("cuda")).unwrap().contains("sm_90"));
        // The placeholder queue says nothing of the partitions: no default.
        assert!(machine.select_optionlist(None).is_err());
        // generic's hardware detection still applies to the empty slots.
        assert!(!meta.hardware.autodetect);
        assert_eq!(made.notes[0], "sinfo is not installed here.");
    }

    /// A machine whose partitions all have GPUs, built for the CPUs alone,
    /// and then with CUDA too.
    #[test]
    fn a_slurm_machine_of_gpu_partitions_only() {
        let site: Vec<_> = super::testing::site().into_iter().filter(|p| p.gpus > 0).collect();
        let made = super::testing::machine_of_kinds("slurm,cpu", site, vec![]);
        assert_eq!(made.machine.meta.default_queue(None), Some("gpu4"), "the first, with no default marked");
        assert_eq!(made.machine.meta.hardware.max_gpus_per_node, Some(4));
        assert_eq!(runs_on(&made.machine), [("default".into(), Vec::new(), false, None)]);

        // With CUDA, every queue runs the cuda flavor: it is the default.
        let site: Vec<_> = super::testing::site().into_iter().filter(|p| p.gpus > 0).collect();
        let made = super::testing::machine_of_kinds("", site, vec![]);
        assert_eq!(made.machine.select_optionlist(None).unwrap(), "cuda");
        assert!(
            made.notes.contains(&"Every queue has NVIDIA GPUs: flavor cuda is the default.".to_owned()),
            "{:?}",
            made.notes
        );
    }

    #[test]
    fn a_kind_does_not_combine_with_a_base() {
        let sb = sandbox();
        let kinds = kind::parse(&["slurm".into()]).unwrap();
        let err = create_machine_of(
            &sb.db,
            &sb.mdb,
            Some("x".into()),
            Some(Some("mike".into())),
            &kinds,
            &|_| unreachable!("refused before probing"),
            true,
            true,
            Some("x.example.org"),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "--kind cannot be combined with --from-existing");
    }

    /// The probe runs after the checks that refuse a name, and before the
    /// first file is written: a failed probe leaves nothing behind.
    #[test]
    fn a_failed_probe_writes_nothing() {
        let sb = sandbox();
        let kinds = kind::parse(&["slurm".into()]).unwrap();
        let err = create_machine_of(
            &sb.db,
            &sb.mdb,
            Some("x".into()),
            None,
            &kinds,
            &|_| bail!("Interrupted"),
            true,
            true,
            Some("x.example.org"),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Interrupted");
        assert!(sb.mdb.machine_dir("x").is_none());
        let err = create_machine_of(&sb.db, &sb.mdb, Some(".x".into()), None, &kinds, &|_| unreachable!(), true, true, None)
            .unwrap_err();
        assert!(err.to_string().starts_with("A machine name may not start with '.'"), "{err}");
    }
}
