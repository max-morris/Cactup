//! `sim submit` (§8.3) and `sim run` (§8.4): restart preparation, script
//! generation, universes (§4.8), auto-recovery + walltime chaining (§8.8),
//! and the compute-node path (§8.3.1).

use crate::args::{SimRunArgs, SimStartArgs, UniverseFlags};
use crate::build::ConfigMeta;
use crate::commands::build as build_cmd;
use crate::commands::import;
use crate::commands::Ctx;
use crate::database::Database;
use crate::installation::Installation;
use crate::lock::{LinkLock, HEARTBEAT_SECS};
use crate::mdb::{discover, Machine, Phase, ScriptKind, Universe, WrappedCommand, HOST_UNIVERSE};
use crate::scheduler::Scheduler;
use crate::sim::restart::{self, Restart, RestartMeta, UniverseSpec, NO_JOB_ID};
use crate::sim::{vars, Simulation};
use crate::template::{Syntax, VarSet};
use crate::Res;
use anyhow::{anyhow, bail, Context};
use chrono::Utc;
use colored::Colorize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What [`obtain_sim`] found or made.
#[derive(Debug)]
struct Obtained {
    sim: Simulation,
    /// Created by this command.
    created: bool,
    /// The command's arguments, with the run hints of a `.sim` given in
    /// place of the parfile filling in the topology that they leave out.
    args: SimStartArgs,
}

/// Locate `<sim>`, or create it when a parfile makes that meaningful — the
/// `create-submit` fusion (§8.3). An existing sim + a parfile is an error
/// unless `--overwrite`/`-f` (never silently ignore a contradicting parfile),
/// or the same command again: a simulation that never started, made from the
/// same parfile for the same build of the same config, is used as it is.
/// A simulation created here is kept whatever happens next: a submit that
/// fails leaves it, to be submitted again. A `.sim` may stand in for the
/// parfile: see [`import::sim_file_for_config`]; it is checked, its inputs
/// settled and its run hints applied before anything is made or reused.
/// `precheck` runs on the arguments and the config before an existing
/// simulation is replaced, so a start that is refused anyway leaves it.
fn obtain_sim(
    ctx: &Ctx,
    machine: &Machine,
    inst: &Installation,
    args: &SimStartArgs,
    precheck: &dyn Fn(&SimStartArgs, &str) -> Res<()>,
) -> Res<Obtained> {
    let name = match &args.sim {
        Some(name) => name.clone(),
        None => only_simulation(inst)?,
    };
    let exists = inst.simulations()?.simulations.contains_key(&name);
    let par = match (&args.parfile, exists) {
        (None, true) => {
            return Ok(Obtained { sim: Simulation::locate(inst, &name)?, created: false, args: args.clone() });
        }
        // A parfile typed where the name goes.
        (None, false) if [".par", ".py", ".sim"].iter().any(|x| name.ends_with(x)) && Path::new(&name).is_file() => bail!(
            "No simulation named \"{name}\"\nName the simulation before the parfile: `<sim> {name}`."
        ),
        // §8.3
        (None, false) => bail!("No simulation named \"{name}\"; pass a parfile to create it"),
        (Some(par), _) => par,
    };
    let config = match &args.config {
        Some(c) => c.clone(),
        None => inst.meta()?.active_config()?.to_owned(),
    };
    let (sim_file, filename, text, args) = if import::is_sim_file(par) {
        let file = import::read_sim_file(par)?;
        let args = with_run_hints(args, file.run.as_ref())?;
        let (filename, text) = (file.parfile.filename.clone(), file.parfile.text.clone().into_bytes());
        (Some(file), filename, text, args)
    } else {
        let filename = par.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = fs::read(par).with_context(|| format!("Failed to read '{}'", par.display()))?;
        (None, filename, text, args.clone())
    };
    let knobs = match &sim_file {
        Some(file) => import::sim_file_for_config(ctx, inst, par, file, Some(&config), args.no_sim_check || args.force)?,
        None => Default::default(),
    };
    if exists && !(args.overwrite || args.force) {
        // The same command again, after a start that failed: the simulation
        // that it created is used as it is.
        let mut existing = Simulation::locate(inst, &name)?;
        if let Some(why) = why_not_reusable(inst, &existing, &filename, &text, &config)? {
            let (registry, database) = (inst.simulations()?, ctx.db.read()?);
            match super::check_replaceable(&existing.dir, &name, &registry, &database, &crate::CACTUP_ROOT) {
                Ok(()) => bail!("Simulation {name} already exists\n{why}.\nPass --overwrite to replace it."),
                Err(e) => bail!("Simulation {name} already exists\n{why}.\n{e}"),
            }
        }
        println!("Using simulation {}.", existing.name.bold());
        println!("It has the same parfile and build, and it never started.");
        if !knobs.is_empty() {
            existing.set_knobs(knobs)?;
        }
        return Ok(Obtained { sim: existing, created: false, args });
    }
    if exists {
        precheck(&args, &config)?;
    }
    let req = crate::sim::CreateRequest {
        overwrite: args.overwrite || args.force,
        force: args.force,
        ignore_machine: args.start_flags.ignore_machine || args.force,
        name: &name,
        parfile: par,
        config: Some(&config),
        sim_dir: None,
    };
    let sim = match &sim_file {
        Some(file) => import::create_from_sim(ctx, machine, inst, file, knobs, &req)?,
        None => crate::sim::create(ctx, machine, inst, &req)?,
    };
    Ok(Obtained { sim, created: true, args })
}

/// The lines that end a start that failed after it created simulation
/// `sim`: that it stays, and, while it has never started, that the same
/// command takes it up again.
fn created_note(e: anyhow::Error, sim: &Simulation) -> anyhow::Error {
    let started = restart::list_ids(&sim.dir).map_or(true, |ids| !ids.is_empty());
    match started {
        true => anyhow!("{e:#}\nSimulation {} was created.", sim.name),
        false => anyhow!("{e:#}\nSimulation {} was created.\nRun the same command again once that is fixed.", sim.name),
    }
}

/// `args` with the run hints of a `.sim` filling in the topology flags that
/// it leaves out.
fn with_run_hints(args: &SimStartArgs, run: Option<&cactup_ecosystem_common::sim::RunHints>) -> Res<SimStartArgs> {
    let mut args = args.clone();
    import::fill_run_hints(&mut args.topology, run)?;
    Ok(args)
}

/// The name of the one simulation of the installation's active config, for
/// a `sim submit`/`sim run` that names none.
fn only_simulation(inst: &Installation) -> Res<String> {
    let meta = inst.meta()?;
    let config = meta.active_config()?;
    let registry = inst.simulations()?;
    let names: Vec<&String> =
        registry.simulations.iter().filter(|(_, e)| e.config == config).map(|(name, _)| name).collect();
    match names.as_slice() {
        [name] => Ok((*name).clone()),
        [] => bail!("Config {config} has no simulation\nName one, with a parfile to create it."),
        names => bail!(
            "Config {config} has {} simulations: {}\nName the one to start.",
            names.len(),
            names.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Why `sim` cannot be taken up by a start from parfile `filename`
/// holding `text`, for config `config`: `None` when it never started and
/// was created from exactly that parfile, for the build of that config that
/// is current now.
pub(crate) fn why_not_reusable(
    inst: &Installation,
    sim: &Simulation,
    filename: &str,
    text: &[u8],
    config: &str,
) -> Res<Option<String>> {
    if config != sim.meta.configuration {
        return Ok(Some(format!("It is for config {}", sim.meta.configuration)));
    }
    if !restart::list_ids(&sim.dir)?.is_empty() {
        return Ok(Some("It has started".to_owned()));
    }
    let same = filename == sim.meta.parfile
        && fs::read(sim.cactup_dir().join("par").join(&sim.meta.parfile)).is_ok_and(|kept| kept == text);
    if !same {
        return Ok(Some("It was created from another parfile".to_owned()));
    }
    let current = ConfigMeta::load(&inst.cactus_root()?, config)?.map(|c| c.build_id);
    if current.as_deref() != Some(sim.meta.build_id.as_str()) {
        return Ok(Some(format!("Config {config} was rebuilt after it was created")));
    }
    Ok(None)
}

/// Resolve the RUN universe per the §4.8 precedence:
/// CLI → coerced build universe → the runscript's own `universe` →
/// declared host → none (a machine without `[universes.host]` keeps
/// resolving to none: implicit host ≡ identity ≡ bare execution).
pub fn resolve_run_universe<'m>(
    machine: &'m Machine,
    cfg: &ConfigMeta,
    cli: &UniverseFlags,
    script_universe: Option<&str>,
    verbose: bool,
) -> Res<Option<(String, &'m Universe)>> {
    if cli.no_universe {
        return Ok(None);
    }
    if let Some(name) = &cli.universe {
        return Ok(Some((name.clone(), machine.meta.universe(name)?)));
    }
    if let Some(build_uni) = &cfg.universe && cfg.coerce_run_universe {
        // §4.8
        let u = machine.meta.universe(build_uni).with_context(|| {
            format!(
                "config \"{}\" was built in universe \"{build_uni}\", which this machine no \
                 longer defines; pass --no-universe or rebuild",
                cfg.name
            )
        })?;
        if verbose && let Some(v) = script_universe && v != build_uni {
            // §4.8
            eprintln!(
                "{} runscript names universe \"{v}\" but the config's build \
                 universe \"{build_uni}\" takes precedence",
                "note:".yellow()
            );
        }
        return Ok(Some((build_uni.clone(), u)));
    }
    match script_universe {
        Some(n) => Ok(Some((n.to_owned(), machine.meta.universe(n)?))),
        None => Ok(machine.meta.declared_host().map(|u| (HOST_UNIVERSE.to_owned(), u))),
    }
}

/// Resolve the SUBMIT universe: the submitscript's own `universe` →
/// declared host → none (the CLI flag targets the run universe — §8.3).
pub(crate) fn resolve_submit_universe<'m>(
    machine: &'m Machine,
    script_universe: Option<&str>,
) -> Res<Option<(String, &'m Universe)>> {
    match script_universe {
        Some(n) => Ok(Some((n.to_owned(), machine.meta.universe(n)?))),
        None => Ok(machine.meta.declared_host().map(|u| (HOST_UNIVERSE.to_owned(), u))),
    }
}

/// `ConfigMeta::load` found nothing for `config` — almost always because it
/// was deleted, but check for an in-flight build first (§7.9): a config
/// delete guard closes the ordinary race, but this stays the accurate thing
/// to say if metadata is ever unreadable for some other reason while a
/// build is running. Shared by `submit_impl`/`run_interactive` below.
fn config_missing_error(cactus_root: &Path, machine: &Machine, config: &str) -> anyhow::Error {
    let config_dir = cactus_root.join("configs").join(config);
    if let Some(phrase) = build_cmd::in_flight_build(&config_dir, config, Some(machine)) {
        return anyhow!("{phrase}; wait for it to finish (see `cactup build show {config}`)");
    }
    anyhow!("Config \"{config}\" no longer exists")
}

/// Insert the phase's effective env-setup into a substituted `.sh` script
/// (§6.1 auto-prepend). Runscripts: right after the shebang. Submitscripts:
/// after the leading run of `#`-or-blank lines (shebang + #SBATCH/#PBS
/// directives; blank lines count as header so a directive block with a blank
/// line in it is not split — scheduler directives must not be preceded by
/// executable lines), appending when the whole script is header.
fn prepend_env(script: &str, env: &str, kind: ScriptKind) -> String {
    if env.is_empty() {
        return script.to_owned();
    }
    match kind {
        ScriptKind::Run => match script.strip_prefix("#!") {
            Some(rest) => match rest.split_once('\n') {
                Some((shebang_rest, body)) => format!("#!{shebang_rest}\n{env}\n{body}"),
                None => format!("{script}\n{env}\n"),
            },
            None => format!("{env}\n{script}"),
        },
        ScriptKind::Submit | ScriptKind::BuildSubmit => {
            let mut idx = 0; // byte offset of the first substantive line
            for line in script.split_inclusive('\n') {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    idx += line.len();
                } else {
                    break;
                }
            }
            if idx == script.len() {
                let sep = if script.is_empty() || script.ends_with('\n') { "" } else { "\n" };
                format!("{script}{sep}{env}\n")
            } else {
                format!("{}{env}\n{}", &script[..idx], &script[idx..])
            }
        }
    }
}

/// [`generate_script_reading`] without what the script read.
#[cfg(test)]
pub(crate) fn generate_script(
    machine: &Machine,
    kind: ScriptKind,
    script_name: &str,
    vars: &VarSet,
    phase: Phase,
    universe: Option<&str>,
) -> Res<String> {
    generate_script_reading(machine, kind, script_name, vars, phase, universe).map(|(text, _)| text)
}

/// Generate one script artifact for a restart, test run or build job
/// (§6.1/§6.2): `.sh` scripts are `@NAME@`-substituted with the phase env —
/// under the phase's resolved `universe`, whose env keys override the
/// machine's (§6.1) — auto-prepended; `.py` scripts run per the calling
/// convention and own their env placement. Also returns the variables that
/// the script read: the tokens of a `.sh` template, the names spelled in a
/// `.py` script's source (`VarSet::py_reads`).
pub(crate) fn generate_script_reading(
    machine: &Machine,
    kind: ScriptKind,
    script_name: &str,
    vars: &VarSet,
    phase: Phase,
    universe: Option<&str>,
) -> Res<(String, vars::FileReads)> {
    let script = machine.script_path(kind, script_name)?;
    let file_name = script.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let file = format!("{}/{file_name}", kind.dir_name());
    let source = fs::read_to_string(&script.path)
        .with_context(|| format!("Failed to read '{}'", script.path.display()))?;
    if script.python {
        let text = vars.run_py_script(&script.path)?;
        Ok((text, vars::FileReads { file, names: vars.py_reads(&source) }))
    } else {
        let (substituted, names) = vars
            .substitute_reading(&source, Syntax::Shell)
            .with_context(|| format!("Substituting '{}'", script.path.display()))?;
        let text = prepend_env(&substituted, &machine.meta.phase_env(universe, phase), kind);
        Ok((text, vars::FileReads { file, names }))
    }
}

pub(crate) fn write_executable(path: &Path, content: &str) -> Res<()> {
    fs::write(path, content).with_context(|| format!("Failed to write '{}'", path.display()))?;
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(perms.mode() | 0o755);
    fs::set_permissions(path, perms)?;
    Ok(())
}

/// Dry-run a `.par` parfile against the variable set at submit time (§6.2):
/// a stray `@`, an unknown variable or a required `@KNOB(…)@` that is unset
/// is reported now, before the job is queued. `@ENV(…)@` is exempt — only
/// the compute node's environment can judge it — and a `.py` parfile is not
/// checked (its logic runs at run time). The real substitution happens in
/// `resolve_parfile`, on the compute node. Returns the variables that the
/// parfile reads (for a `.py` one, the names spelled in its source).
fn check_parfile(sim: &Simulation, vars: &VarSet) -> Res<vars::FileReads> {
    let master = sim.master_parfile();
    let file = master.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let template = fs::read_to_string(&master)
        .with_context(|| format!("Failed to read parfile master copy '{}'", master.display()))?;
    let names = if sim.is_python_parfile() {
        vars.py_reads(&template)
    } else {
        vars.check(&template, Syntax::Parfile)
            .with_context(|| format!("Parfile '{}' cannot be substituted", master.display()))?
    };
    Ok(vars::FileReads { file, names })
}

/// Resolve the parfile into the restart (§6.2/§8.4): `.par` is
/// `@NAME@`-substituted; `.py` is invoked per §6.1 and its stdout used as-is.
/// Returns the ready-to-run parfile path.
fn resolve_parfile(sim: &Simulation, restart_dir: &Path, vars: &VarSet) -> Res<PathBuf> {
    let master = sim.master_parfile();
    let out = restart_dir.join(format!("{}.par", sim.parfile_stem()));
    let content = if sim.is_python_parfile() {
        vars.run_py_script(&master)?
    } else {
        let template = fs::read_to_string(&master)
            .with_context(|| format!("Failed to read parfile master copy '{}'", master.display()))?;
        vars.substitute(&template, Syntax::Parfile)
            .with_context(|| format!("Substituting parfile '{}'", master.display()))?
    };
    fs::write(&out, content).with_context(|| format!("Failed to write '{}'", out.display()))?;
    Ok(out)
}

/// Identity inputs shared by every segment of one submit/run invocation
/// (also used by the test stream).
pub(crate) struct Identity {
    pub(crate) hostname: String,
    /// Whoever runs cactup: `@USER@`, as `[paths]` sees it too (§6.1).
    pub(crate) user: String,
}

impl Identity {
    pub(crate) fn resolve(hostname_override: Option<&str>) -> Identity {
        Identity { hostname: discover::resolve_hostname(hostname_override), user: crate::mdb::whoami() }
    }
}

/// `sim submit` (§8.3).
pub fn submit(ctx: &Ctx, args: SimStartArgs) -> Res<()> {
    let machine = crate::commands::machine::resolve(ctx)?;
    let inst = Installation::resolve(ctx)?;
    let db = ctx.db.read()?;
    submit_obtained(ctx, &machine, &inst, &db, &args)
}

/// `sim submit` once the machine, installation and database are resolved.
fn submit_obtained(ctx: &Ctx, machine: &Machine, inst: &Installation, db: &Database, args: &SimStartArgs) -> Res<()> {
    let placement = vars::Placement::submit(machine);
    let precheck = |args: &SimStartArgs, config: &str| precheck_start(inst, machine, db, args, config, placement, true);
    let Obtained { sim, created, args } = obtain_sim(ctx, machine, inst, args, &precheck)?;
    let done = submit_impl(inst, machine, db, &sim, &args, ctx.globals.verbose, ctx.globals.hostname.as_deref());
    // The simulation stays (§8.3): say so, and how to try again.
    done.map_err(|e| if created { created_note(e, &sim) } else { e })
}

/// What a start for config `config` checks before anything is made, run
/// before `--overwrite` replaces a simulation: the config, the queue and
/// the topology, placed as `placement` says, and for a submit the scripts
/// that serve the queue.
fn precheck_start(
    inst: &Installation,
    machine: &Machine,
    db: &Database,
    args: &SimStartArgs,
    config: &str,
    placement: vars::Placement,
    submit: bool,
) -> Res<()> {
    let cactus_root = inst.cactus_root()?;
    let cfg = ConfigMeta::load(&cactus_root, config)?.ok_or_else(|| config_missing_error(&cactus_root, machine, config))?;
    let force_queue = args.start_flags.force_queue || args.force;
    let fit = vars::BinaryFit::for_config(machine, &cfg)?;
    let topo = vars::resolve_topology(&args.topology, machine, db, Some(&fit), force_queue, placement)?;
    if submit {
        let cfg_universe = cfg.universe.as_deref().unwrap_or(HOST_UNIVERSE);
        machine.meta.scripts(ScriptKind::Submit).route(&topo.queue, cfg_universe, false)?;
        machine.meta.scripts(ScriptKind::Run).route(&topo.queue, cfg_universe, false)?;
    }
    Ok(())
}

/// The submission itself, to simulation `sim`, which exists.
fn submit_impl(
    inst: &Installation,
    machine: &Machine,
    db: &Database,
    sim: &Simulation,
    args: &SimStartArgs,
    verbose: bool,
    hostname_override: Option<&str>,
) -> Res<()> {
    let cactus_root = inst.cactus_root()?;
    let cfg = ConfigMeta::load(&cactus_root, &sim.meta.configuration)?
        .ok_or_else(|| config_missing_error(&cactus_root, machine, &sim.meta.configuration))?;
    check_sim_machine(machine, sim, &cfg, args.start_flags.ignore_machine || args.force)?;
    crate::commands::delta::warn_if_sources_diverged(inst, &cfg, args.silent)?;
    let force_queue = args.start_flags.force_queue || args.force;
    let fit = vars::BinaryFit::for_config(machine, &cfg)?;
    let placement = vars::Placement::submit(machine);
    let mut topo =
        vars::resolve_topology(&args.topology, machine, db, Some(&fit), force_queue, placement)?;
    // The effective knobs — global, then the simulation's own, then the
    // command line's (`-K`, and `-a` as `-K allocation=`) — frozen with the
    // vars so the compute node resolves @KNOB(…)@ without the DB (§5, D11).
    let knobs = sim.knob_snapshot(db);
    topo.allocation = knobs.get("allocation").filter(|a| !a.is_empty()).cloned();
    let sim_home = inst.meta()?.sim_home()?.to_owned();
    let sched = Scheduler::for_machine(machine);

    // Per-simulation mutual exclusion for everything below (§2.3 item 3).
    let _lock = sim.lock()?;

    // Reap a stale active restart (§8.3); a live one triggers chaining.
    restart::reap_stale(sim, &sched)?;
    let mut prev_job: Option<String> = None;
    let mut activate_first = true;
    if let Some(active) = restart::active_id(&sim.dir)? {
        let r = Restart::load(&sim.dir, active)?;
        // A foreground run's pid is no job a batch scheduler could chain
        // behind (§8.6): wait for it, or interrupt it.
        if r.meta.foreground && r.meta.scheduler_job(&sched).is_none() {
            match LinkLock::is_held_live(&r.running_lock_path())? {
                true => bail!(
                    "Restart {} of simulation \"{}\" runs in the foreground (pid {}).\n\
                     Wait for it to end or interrupt it with Ctrl-C, then submit.",
                    restart::dir_name(active),
                    sim.name,
                    r.meta.job_id
                ),
                false => bail!(
                    "Restart {} of simulation \"{}\" is still active, but its foreground run is gone.\n\
                     Run `cactup sim clean {}`, then submit.",
                    restart::dir_name(active),
                    sim.name,
                    sim.name
                ),
            }
        }
        if r.meta.job_id == NO_JOB_ID {
            bail!(
                "Restart {} is active but has no job; try again shortly or run `cactup sim stop {}`",
                restart::dir_name(active),
                sim.name
            );
        }
        let chain = match r.meta.terminated {
            false => {
                println!(
                    "Restart {} is still live (job {}); chaining behind it",
                    restart::dir_name(active),
                    r.meta.job_id
                );
                true
            }
            // An ended restart still active: the reaper left it, because the
            // scheduler still lists its job (§8.6), or under its throttles,
            // without asking. Asked here, so what is said is known; the safe
            // reading for new work: chained behind a job still listed;
            // refused beside one the scheduler could not be asked about
            // (chaining behind a job it has forgotten fails), unless `-f`
            // stops it first.
            true => {
                use crate::scheduler::AfterEnd;
                let dir = restart::dir_name(active);
                let job_id = &r.meta.job_id;
                let answer = crate::sim::manage::ask_ended(sim, &sched, &r)?;
                if let Some(AfterEnd::Unanswered(failed)) = &answer {
                    if !args.force {
                        return Err(crate::sim::manage::unanswered_refusal(sim, &r, failed, "submit"));
                    }
                    crate::sim::manage::stop_unanswered(sim, &sched, &r, failed)?;
                }
                match answer {
                    Some(AfterEnd::Listed(status)) => {
                        println!(
                            "Restart {dir} has ended but the scheduler still lists its job {job_id} ({}); \
                             chaining behind it",
                            crate::scheduler::listed_state_words(status)
                        );
                        true
                    }
                    // Stopped by `-f`, but its run still ending: no chaining
                    // behind a job the scheduler may have forgotten.
                    Some(AfterEnd::Unanswered(_)) if LinkLock::is_held_live(&r.running_lock_path())? => bail!(
                        "Restart {dir} of simulation \"{}\" is still shutting down; wait for it, then submit",
                        sim.name
                    ),
                    _ if LinkLock::is_held_live(&r.running_lock_path())? => {
                        println!(
                            "Restart {dir} is still shutting down; chaining behind its job {job_id}"
                        );
                        true
                    }
                    answer => {
                        // What the reaper does, but for its throttles.
                        crate::sim::manage::clean_active(sim)?;
                        match answer {
                            Some(AfterEnd::Over(crate::scheduler::JobStatus::Unknown)) => println!(
                                "Restart {dir} has ended and the scheduler no longer knows its job \
                                 {job_id}; cleaned it"
                            ),
                            Some(AfterEnd::Over(_)) => {
                                println!("Restart {dir} and its job {job_id} have ended; cleaned it")
                            }
                            _ => println!("Restart {dir} has ended; cleaned it"),
                        }
                        false
                    }
                }
            }
        };
        if chain {
            prev_job = Some(r.meta.job_id.clone());
            activate_first = false;
        }
    } else if let Some((ended, answer)) = crate::sim::manage::ended_newest(sim, &sched)? {
        // The newest ended restart (deactivated: `sim clean`, a stop): its
        // job still listed (queued again, or leaving the queue), the new
        // job is chained behind it, which waits for it either way (behind a
        // job that is just leaving, a moment). One the scheduler could not
        // be asked about refuses the submission (chaining behind a job it
        // has forgotten fails), unless `-f` stops it first.
        use crate::scheduler::AfterEnd;
        let (dir, job_id) = (restart::dir_name(ended.id), &ended.meta.job_id);
        match answer {
            Some(AfterEnd::Listed(status)) => {
                println!(
                    "Restart {dir} has ended but the scheduler still lists its job {job_id} ({}); \
                     chaining behind it",
                    crate::scheduler::listed_state_words(status)
                );
                prev_job = Some(ended.meta.job_id.clone());
                activate_first = false;
            }
            Some(AfterEnd::Unanswered(failed)) if !args.force => {
                return Err(crate::sim::manage::unanswered_refusal(sim, &ended, &failed, "submit"));
            }
            Some(AfterEnd::Unanswered(failed)) => crate::sim::manage::stop_unanswered(sim, &sched, &ended, &failed)?,
            _ => {}
        }
    }

    // Scripts for the chosen queue (§4.4) and universes (§4.8);
    // selection is driven by the config's BUILD universe (§4.4).
    let submit_scripts = machine.meta.scripts(ScriptKind::Submit);
    let run_scripts = machine.meta.scripts(ScriptKind::Run);
    let cfg_universe = cfg.universe.as_deref().unwrap_or(HOST_UNIVERSE);
    let (sub_script_name, sub_entry) = submit_scripts.route(&topo.queue, cfg_universe, false)?;
    let (run_script_name, run_entry) = run_scripts.route(&topo.queue, cfg_universe, false)?;
    // Script default tasks (§4.2): submitscript first for a submit.
    vars::apply_tasks_default(&mut topo, &args.topology, sub_entry.tasks.or(run_entry.tasks), None);
    if let Some(note) = topo.nodes_note() {
        println!("{note}");
    }
    let submit_uni = resolve_submit_universe(
        machine,
        sub_entry.universe.as_deref(),
    )?;
    let run_uni = resolve_run_universe(
        machine,
        &cfg,
        &args.universe,
        run_entry.universe.as_deref(),
        verbose,
    )?;
    let run_uni_spec = run_uni.as_ref().map(|(name, u)| UniverseSpec::from_universe(name, u));
    let run_uni_name = run_uni.as_ref().map(|(name, _)| name.as_str());
    let submit_uni_name = submit_uni.as_ref().map(|(name, _)| name.as_str());

    // Automatic walltime chaining (§8.8).
    let ceiling = machine.meta.effective_max_walltime(&topo.queue)?;
    let (segments, job_wall) = vars::chain_segments(topo.total_wall, ceiling);
    let buffer =
        args.start_flags.checkpt_buffer.unwrap_or_else(|| vars::default_checkpt_buffer(job_wall));
    if segments > 1 {
        // §8.8
        println!(
            "Total walltime {} exceeds the {} limit of queue \"{}\"; submitting {} chained jobs",
            topo.total_wall.canonical(),
            ceiling.canonical(),
            topo.queue,
            segments
        );
    }

    let identity = Identity::resolve(hostname_override);
    let scratch_home = machine.meta.path_for(db, "scratch-home")?.unwrap_or_default();
    let (sub_script_name, run_script_name) = (sub_script_name.to_owned(), run_script_name.to_owned());

    for seg in 0..segments {
        // Every restart gets a fresh id: the reaper (above) cleared the stale
        // active restart, so `next_id` advances the chain.
        let id = restart::next_id(&sim.dir)?;
        let rdir = restart::restart_dir(&sim.dir, id);

        let chained = prev_job.clone();
        let mut vset = vars::assemble(&vars::RestartVarsInput {
            sim,
            machine,
            topo: &topo,
            sim_home: &sim_home,
            restart_id: id,
            job_wall,
            checkpt_buffer: buffer,
            chained_job_id: chained.as_deref().unwrap_or(""),
            hostname: &identity.hostname,
            user: &identity.user,
            run_universe: run_uni_name,
            debug: false,
            scratch_home: &scratch_home,
        })?;
        vset.set_knobs(knobs.clone());
        // Before the restart dir exists: a parfile that cannot substitute
        // (a required knob unset, a typo'd token) or a script that refuses
        // (a required allocation unset) fails the submit here, leaving
        // nothing behind, not the queued job hours from now — nor an empty
        // restart dir that would take this id.
        let parfile_reads = check_parfile(sim, &vset)?;

        // Submit-phase artifact: same vars, submit-phase ENV_SETUP under the
        // submit universe (§6.1).
        let mut submit_vars = vset.clone();
        submit_vars.set("ENV_SETUP", machine.meta.phase_env(submit_uni_name, Phase::Submit));
        let (submit_script, submit_reads) = generate_script_reading(
            machine,
            ScriptKind::Submit,
            &sub_script_name,
            &submit_vars,
            Phase::Submit,
            submit_uni_name,
        )?;
        // Run-phase artifact, frozen now so the compute node never touches
        // the MDB (§8.3.1).
        let (run_script, run_reads) =
            generate_script_reading(machine, ScriptKind::Run, &run_script_name, &vset, Phase::Run, run_uni_name)?;
        // Every segment has the same layout: one set of warnings for the chain.
        if seg == 0 {
            vars::warn_about_layout(&topo, &[submit_reads, run_reads, parfile_reads]);
        }

        let mut r = Restart {
            id,
            dir: rdir.clone(),
            meta: RestartMeta {
                created: Utc::now(),
                started: None,
                finished: None,
                job_stopped: None,
                nodes: topo.nodes,
                tasks: topo.tasks,
                tpn: topo.tpn,
                cpus: topo.cpus,
                gpus_per_task: topo.gpus_per_task,
                queue: topo.queue.clone(),
                allocation: topo.allocation.clone(),
                walltime: job_wall,
                checkpt_buffer: buffer,
                job_id: NO_JOB_ID.to_owned(),
                job_host: None,
                job_start: None,
                foreground: false,
                chained_job_id: chained,
                status: None,
                terminated: false,
                universe: run_uni_spec.clone(),
                vars: restart::freeze_vars(&vset),
                knobs: restart::freeze_knobs(&vset),
            },
        };
        // makeActive only for the restart that runs first (§8.3/§8.3.2);
        // chained pre-submissions stay un-activated until their handoff.
        let activate = seg == 0 && activate_first;
        let queued = (|| -> Res<crate::scheduler::JobRecord> {
            fs::create_dir_all(rdir.join(".cactup"))
                .with_context(|| format!("Failed to create '{}'", rdir.display()))?;
            write_executable(&rdir.join(".cactup").join("submit-script"), &submit_script)?;
            write_executable(&rdir.join(".cactup").join("run-script"), &run_script)?;
            r.store()?;
            if activate {
                restart::make_active(&sim.dir, id)?;
            }
            sched
                .submit(&submit_vars, submit_uni.as_ref().map(|(n, u)| (n.as_str(), *u)))
                .with_context(|| format!("Submitting restart {}", restart::dir_name(id)))
        })();
        let submitted = match queued {
            Ok(submitted) => submitted,
            Err(e) => {
                // A restart with no job behind it is not left: active, it
                // would refuse every later submit, and its id would be
                // taken. The restarts queued before it stay, with their jobs.
                if let Err(undo) = withdraw_restart(sim, id, activate) {
                    eprintln!(
                        "{} cannot remove restart {} again: {undo:#}",
                        "warning:".yellow(),
                        restart::dir_name(id)
                    );
                }
                return Err(e);
            }
        };
        r.meta.set_job(&submitted);
        let job_id = submitted.id;
        r.meta.status = None;
        r.store()?;

        sim.log(
            "submit",
            &format!(
                "submitted {} as job {job_id} (queue {}, wall {}{})",
                restart::dir_name(id),
                topo.queue,
                job_wall.canonical(),
                r.meta
                    .chained_job_id
                    .as_deref()
                    .map(|c| format!(", after job {c}"))
                    .unwrap_or_default()
            ),
        );
        println!(
            "Submitted {} restart {} as job {}{}",
            sim.name.bold(),
            restart::dir_name(id),
            job_id.bold(),
            r.meta
                .chained_job_id
                .as_deref()
                .map(|c| format!(" (chained after job {c})"))
                .unwrap_or_default()
        );

        prev_job = Some(job_id);
    }
    Ok(())
}

/// Take back restart `id` of `sim`, made by a submit that failed before its
/// job was queued: its active link, if this submit made one, and its
/// directory.
fn withdraw_restart(sim: &Simulation, id: u32, activated: bool) -> Res<()> {
    if activated && restart::active_id(&sim.dir)? == Some(id) {
        restart::deactivate(&sim.dir)?;
    }
    let rdir = restart::restart_dir(&sim.dir, id);
    if rdir.exists() {
        fs::remove_dir_all(&rdir).with_context(|| format!("Failed to remove '{}'", rdir.display()))?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn refuse_beside_listed_for_tests(sim: &Simulation, sched: &Scheduler, force: bool) -> Res<bool> {
    refuse_beside_listed(sim, sched, force)
}

/// Refuse to start a foreground run beside the newest ended restart's job,
/// which the scheduler still lists after the restart ended (§8.6: leaving
/// the queue, or starting again), or could not be asked about: both might
/// run. Called once no running active restart refuses first (whose own
/// message stands), so `sim stop` acts on this job, as the advice says.
/// With `force`, a job the scheduler could not be asked about is stopped
/// instead (taken, or refused and taken as ended), and `true` returned.
fn refuse_beside_listed(sim: &Simulation, sched: &Scheduler, force: bool) -> Res<bool> {
    use crate::scheduler::AfterEnd;
    let Some((ended, answer)) = crate::sim::manage::ended_newest(sim, sched)? else { return Ok(false) };
    let (dir, job_id, name) = (restart::dir_name(ended.id), &ended.meta.job_id, &sim.name);
    match answer {
        Some(AfterEnd::Listed(status)) => bail!(
            "Restart {dir} of simulation \"{name}\" ended, but the scheduler still lists its job {job_id} {}",
            crate::scheduler::listed_after_end(status, &format!("cactup sim stop {name}"))
        ),
        Some(AfterEnd::Unanswered(failed)) if !force => {
            Err(crate::sim::manage::unanswered_refusal(sim, &ended, &failed, "run"))
        }
        Some(AfterEnd::Unanswered(failed)) => {
            crate::sim::manage::stop_unanswered(sim, sched, &ended, &failed)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// `sim run` (§8.4): dispatches to the compute-node path (`--sim-dir`,
/// §8.3.1) or the interactive foreground path.
pub fn run(ctx: &Ctx, args: SimRunArgs) -> Res<()> {
    if let Some(sim_dir) = args.sim_dir.clone() {
        // clap enforces `--sim-dir requires --restart-id`.
        let id = args.restart_id.expect("clap: --sim-dir requires --restart-id");
        return run_compute(&args, &sim_dir, id);
    }
    let machine = crate::commands::machine::resolve(ctx)?;
    let inst = Installation::resolve(ctx)?;
    let db = ctx.db.read()?;
    run_obtained(ctx, &machine, &inst, &db, args)
}

/// `sim run` in the foreground once the machine, installation and database
/// are resolved.
fn run_obtained(ctx: &Ctx, machine: &Machine, inst: &Installation, db: &Database, args: SimRunArgs) -> Res<()> {
    let placement = vars::Placement::foreground(machine);
    let precheck = |start: &SimStartArgs, config: &str| precheck_start(inst, machine, db, start, config, placement, false);
    let Obtained { sim, created, args: start } = obtain_sim(ctx, machine, inst, &args.start, &precheck)?;
    let args = SimRunArgs { start, ..args };
    let done = run_interactive(inst, machine, db, &sim, &args, ctx.globals.verbose, ctx.globals.hostname.as_deref());
    // The simulation stays (§8.3): say so, and how to try again.
    done.map_err(|e| if created { created_note(e, &sim) } else { e })
}

/// The interactive foreground path (§8.4): fresh restart, run universe
/// resolved on the spot, stdout/stderr teed to `<SimName>.{out,err}`.
/// §7.4 for a start: both the config and the simulation itself (created on
/// one machine, submitted from another) must be this machine's.
fn check_sim_machine(machine: &Machine, sim: &Simulation, cfg: &ConfigMeta, ignore: bool) -> Res<()> {
    crate::commands::delta::check_machine(machine, &cfg.machine, &format!("config \"{}\"", cfg.name), ignore)?;
    crate::commands::delta::check_machine(machine, &sim.meta.machine, &format!("simulation \"{}\"", sim.name), ignore)
}

fn run_interactive(
    inst: &Installation,
    machine: &Machine,
    db: &Database,
    sim: &Simulation,
    args: &SimRunArgs,
    verbose: bool,
    hostname_override: Option<&str>,
) -> Res<()> {
    let cactus_root = inst.cactus_root()?;
    let cfg = ConfigMeta::load(&cactus_root, &sim.meta.configuration)?
        .ok_or_else(|| config_missing_error(&cactus_root, machine, &sim.meta.configuration))?;
    check_sim_machine(machine, sim, &cfg, args.start.start_flags.ignore_machine || args.start.force)?;
    crate::commands::delta::warn_if_sources_diverged(inst, &cfg, args.start.silent)?;
    let force_queue = args.start.start_flags.force_queue || args.start.force;
    let fit = vars::BinaryFit::for_config(machine, &cfg)?;
    let placement = vars::Placement::foreground(machine);
    let mut topo =
        vars::resolve_topology(&args.start.topology, machine, db, Some(&fit), force_queue, placement)?;
    // As in submit: the effective knobs, and the allocation for the record.
    let knobs = sim.knob_snapshot(db);
    topo.allocation = knobs.get("allocation").filter(|a| !a.is_empty()).cloned();
    let sim_home = inst.meta()?.sim_home()?.to_owned();
    let sched = Scheduler::for_machine(machine);

    let lock = sim.lock()?;
    restart::reap_stale(sim, &sched)?;
    // A running active restart refuses first, with its own message (`sim
    // stop` acts on it before anything else); then a job still listed after
    // its restart's end (or unanswered), which `sim stop` then acts on.
    let mut active = restart::active_id(&sim.dir)?;
    let running = active.is_some_and(|id| Restart::load(&sim.dir, id).is_ok_and(|r| !r.meta.terminated));
    // `-f` stopped the ended restart's job: an active restart that ended is
    // finished with it (what the reaper does).
    if !running && refuse_beside_listed(sim, &sched, args.start.force)? && active.is_some() {
        crate::sim::manage::clean_active(sim)?;
        active = None;
    }
    if let Some(active) = active {
        bail!(
            "Simulation \"{}\" already has an active restart ({}); wait for it, or \
             run `cactup sim stop {}` first",
            sim.name,
            restart::dir_name(active),
            sim.name
        );
    }

    let run_scripts = machine.meta.scripts(ScriptKind::Run);
    // Selection is driven by the config's BUILD universe (§4.4).
    let cfg_universe = cfg.universe.as_deref().unwrap_or(HOST_UNIVERSE);
    let (run_script_name, run_entry) = run_scripts.route(&topo.queue, cfg_universe, false)?;
    // Script default tasks (§4.2).
    vars::apply_tasks_default(&mut topo, &args.start.topology, run_entry.tasks, None);
    if let Some(note) = topo.nodes_note() {
        println!("{note}");
    }
    let run_uni = resolve_run_universe(
        machine,
        &cfg,
        &args.start.universe,
        run_entry.universe.as_deref(),
        verbose,
    )?;
    let run_uni_spec = run_uni.as_ref().map(|(name, u)| UniverseSpec::from_universe(name, u));
    let run_uni_name = run_uni.as_ref().map(|(name, _)| name.as_str());

    let job_wall = topo.total_wall.min(machine.meta.effective_max_walltime(&topo.queue)?);
    let buffer = args
        .start
        .start_flags
        .checkpt_buffer
        .unwrap_or_else(|| vars::default_checkpt_buffer(job_wall));

    let identity = Identity::resolve(hostname_override);
    let scratch_home = machine.meta.path_for(db, "scratch-home")?.unwrap_or_default();
    // A fresh interactive run always gets a new id; reaping (above) cleared any
    // stale active restart.
    let id = restart::next_id(&sim.dir)?;
    let rdir = restart::restart_dir(&sim.dir, id);

    let mut vset = vars::assemble(&vars::RestartVarsInput {
        sim,
        machine,
        topo: &topo,
        sim_home: &sim_home,
        restart_id: id,
        job_wall,
        checkpt_buffer: buffer,
        chained_job_id: "",
        hostname: &identity.hostname,
        user: &identity.user,
        run_universe: run_uni_name,
        debug: args.debug,
        scratch_home: &scratch_home,
    })?;
    vset.set_knobs(knobs);
    // As in submit: a parfile that cannot substitute, or a run script that
    // refuses, fails before any restart directory exists.
    let parfile_reads = check_parfile(sim, &vset)?;
    let (run_script, run_reads) =
        generate_script_reading(machine, ScriptKind::Run, run_script_name, &vset, Phase::Run, run_uni_name)?;
    vars::warn_about_layout(&topo, &[run_reads, parfile_reads]);
    fs::create_dir_all(rdir.join(".cactup"))
        .with_context(|| format!("Failed to create '{}'", rdir.display()))?;
    write_executable(&rdir.join(".cactup").join("run-script"), &run_script)?;

    let mut r = Restart {
        id,
        dir: rdir.clone(),
        meta: RestartMeta {
            created: Utc::now(),
            started: None,
            finished: None,
            job_stopped: None,
            nodes: topo.nodes,
            tasks: topo.tasks,
            tpn: topo.tpn,
            cpus: topo.cpus,
            gpus_per_task: topo.gpus_per_task,
            queue: topo.queue.clone(),
            allocation: topo.allocation.clone(),
            walltime: job_wall,
            checkpt_buffer: buffer,
            // Set from `own_job` below.
            job_id: NO_JOB_ID.to_owned(),
            job_host: None,
            job_start: None,
            foreground: true,
            chained_job_id: None,
            status: None,
            terminated: false,
            universe: run_uni_spec,
            vars: restart::freeze_vars(&vset),
            knobs: restart::freeze_knobs(&vset),
        },
    };
    // The interactive run IS the job; our pid is what `ps`-style
    // get-status commands can see (matches the generic machine), recorded
    // with its host and start time where the machine's job ids are pids.
    r.meta.set_job(&sched.own_job());
    r.store()?;
    restart::make_active(&sim.dir, id)?;
    // A fresh heartbeat before the sim lock drops: between here and
    // execute_restart acquiring running.lock there is a window where a
    // concurrent submit's reaper would otherwise see an active restart with
    // no job, no lock, and no heartbeat — i.e. "never started = dead" —
    // and reap the restart that is about to run.
    r.touch_heartbeat();
    drop(lock);

    sim.log("run", &format!("running {} in the foreground", restart::dir_name(id)));
    println!("Running {} restart {}", sim.name.bold(), restart::dir_name(id));
    execute_restart(sim, &mut r, true)
}

/// The compute-node path (§8.3.1): locate the restart purely from
/// `--sim-dir`/`--restart-id` and its on-disk metadata; never touch the
/// global DB, the registry, the MDB, or knobs (D11).
fn run_compute(args: &SimRunArgs, sim_dir: &Path, id: u32) -> Res<()> {
    let name = args.start.sim.as_deref().ok_or_else(|| anyhow!("--sim-dir needs the simulation name"))?;
    let sim = Simulation::open(name, sim_dir)?;

    // Chain handoff (§8.3.2), under the per-simulation lock — waiting for the
    // submitter to let go of it if the job started that quickly. The restart
    // is read under it too: the submitter records the job id (and on a
    // `job-ids = "pids"` machine its host and start time) holding the lock,
    // and a copy read before that would be written back without them.
    let mut r = {
        let _lock = sim.lock_wait()?;
        restart::handoff_active(&sim.dir, id)?;
        Restart::load(&sim.dir, id)?
    };

    // No recovery step here: the parfile points Cactus at its recovery dir and
    // Cactus loads the newest checkpoint itself (§8.8).
    sim.log("run", &format!("compute-node run of {}", restart::dir_name(id)));
    execute_restart(&sim, &mut r, false)
}

/// Single-quote a string for `/bin/sh`.
pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Build the command that executes a stored script, optionally wrapped in a
/// universe (§4.8), with `cwd` as the working directory.
///
/// The script is run by its interpreter, as the kernel would run it, never
/// exec'd itself ([`interpreter_command`]): cactup writes a script and runs
/// it moments later, and a thread of this process that forks in between
/// hands its child an open write handle on the file, until that child execs.
/// The kernel refuses to exec a file open for writing ("Text file busy");
/// an interpreter only reads it.
pub(crate) fn script_command(
    script: &Path,
    universe: Option<&Universe>,
    vars: &VarSet,
    cwd: &Path,
) -> Res<Command> {
    // The first line is all that is read (a bounded piece of it; the
    // kernel reads less), as bytes: the rest of a script need not be text.
    let mut head = Vec::new();
    if let Ok(file) = fs::File::open(script) {
        use std::io::BufRead;
        let _ = std::io::BufReader::new(std::io::Read::take(file, 4096)).read_until(b'\n', &mut head);
    }
    let first = head.split(|b| *b == b'\n').next().unwrap_or_default();
    let inner = interpreter_command(&String::from_utf8_lossy(first), &shell_quote(&script.display().to_string()));
    let mut cmd = match universe {
        None => {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", &inner]);
            c
        }
        Some(u) => match u.wrap(vars, &inner)? {
            WrappedCommand::Argv(argv) => {
                let mut c = Command::new(&argv[0]);
                c.args(&argv[1..]);
                c
            }
            WrappedCommand::Shell(s) => {
                let mut c = Command::new("/bin/sh");
                c.args(["-c", &s]);
                c
            }
        },
    };
    cmd.current_dir(cwd);
    Ok(cmd)
}

/// The shell text that runs the script `quoted` (already quoted) whose text
/// is `text`: its `#!` line's interpreter, and the one argument the kernel
/// would give it (whatever follows the interpreter on that line, as one
/// word), before the script; `/bin/sh` for a script without one.
fn interpreter_command(text: &str, quoted: &str) -> String {
    // The kernel's reading: spaces and tabs around the line, and between the
    // interpreter and its one argument, are dropped; nothing else is (a
    // carriage return stays, and fails as it always did). A relative
    // interpreter is found from the working directory, not by `PATH`.
    let blank = [' ', '\t'];
    let line = text.strip_prefix("#!").map(|rest| rest.split('\n').next().unwrap_or_default().trim_matches(blank));
    let interpreter = |name: &str| match name.contains('/') {
        true => shell_quote(name),
        false => shell_quote(&format!("./{name}")),
    };
    match line.filter(|line| !line.is_empty()) {
        Some(line) => match line.split_once(blank) {
            Some((name, arg)) => format!("{} {} {quoted}", interpreter(name), shell_quote(arg.trim_matches(blank))),
            None => format!("{} {quoted}", interpreter(line)),
        },
        None => format!("/bin/sh {quoted}"),
    }
}

/// Execute a prepared restart: resolve the parfile, create the working dir
/// and `TERMINATE`, hold the liveness marker + heartbeat (§9.3), run the
/// stored run-script wrapped in the frozen run universe (§4.8), and record
/// completion. `tee` echoes to the terminal while writing
/// `<SimName>.{out,err}` (the §8.4 foreground behavior).
fn execute_restart(sim: &Simulation, r: &mut Restart, tee: bool) -> Res<()> {
    // The frozen variable set drives parfile resolution and universe wrapping.
    let vset = restart::thaw_vars(&r.meta.vars, &r.meta.knobs)?;

    let parfile = resolve_parfile(sim, &r.dir, &vset)?;
    let workdir = restart::workdir(sim, r.id);
    fs::create_dir_all(&workdir).with_context(|| format!("Failed to create '{}'", workdir.display()))?;
    // TERMINATE is deliberately NOT created here. It is the running Cactus
    // job's file (TerminationTrigger's create_termination_file), and `sim stop`
    // treats its existence as the evidence that this run is actually watching
    // it — a file we minted ourselves would send every stop down the graceful
    // path, writing 1 into something nobody reads while the job runs on (§8.6).

    // Build the command: run-script, wrapped in the run universe if any.
    let script = r.cactup_dir().join("run-script");
    let universe = r.meta.universe.as_ref().map(|u| u.to_universe());
    let cmd = script_command(&script, universe.as_ref(), &vset, &r.dir)?;

    // Liveness (§2.3/§9.3): running.lock with heartbeat + the heartbeat file.
    let running = LinkLock::acquire(&r.running_lock_path())?.with_heartbeat();
    r.touch_heartbeat();
    update_restart(sim, r, |meta| {
        meta.started = Some(Utc::now());
        meta.status = Some("R".to_owned());
        // Running, so not ended: a job the scheduler requeued after its run
        // recorded its end (preemption, `scontrol requeue`) runs again here,
        // and records its end again when it is over (§8.6).
        meta.terminated = false;
        meta.finished = None;
    })?;

    let tee_files = tee.then(|| {
        (r.dir.join(format!("{}.out", sim.name)), r.dir.join(format!("{}.err", sim.name)))
    });
    let status = spawn_and_wait(cmd, &r.heartbeat_path(), tee_files);
    drop(running);

    // Record completion whatever happened; the parfile decides its own
    // checkpoint/termination behavior — cactup only bookkeeps (§8.8).
    update_restart(sim, r, |meta| {
        meta.finished = Some(Utc::now());
        meta.terminated = true;
        meta.status = Some("U".to_owned());
    })?;
    let _ = parfile; // the ready-to-run parfile stays in the restart (§9.1)

    match status {
        Ok(st) if st.success() => {
            sim.log("run", &format!("{} finished", restart::dir_name(r.id)));
            println!("Simulation {} restart {} finished", sim.name.bold(), restart::dir_name(r.id));
            Ok(())
        }
        Ok(st) => {
            sim.log("run", &format!("{} failed ({st})", restart::dir_name(r.id)));
            bail!("The run-script exited unsuccessfully ({st})");
        }
        Err(e) => {
            sim.log("run", &format!("{} failed to start: {e:#}", restart::dir_name(r.id)));
            Err(e)
        }
    }
}

/// Change restart `r` on disk by `edit` and nothing else: read afresh,
/// edited, stored, and `r` left holding what was stored. A run keeps its
/// restart for days, and meanwhile login-side commands write to the same
/// file (`sim stop`, the `job-stopped` record, the reaper); storing the copy
/// read at the start would silently undo them. The per-simulation lock is
/// taken when it is free, but never waited for: `sim stop` holds it while it
/// waits for this very run to end, so waiting would stall the stop (and the
/// end of a job near its walltime). Without it the file is still read
/// afresh, so only a write landing in the same instant could be lost. A file
/// that cannot be read at all gets the run's own copy, with a warning.
fn update_restart(sim: &Simulation, r: &mut Restart, edit: impl FnOnce(&mut restart::RestartMeta)) -> Res<()> {
    let _lock = match sim.try_lock() {
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("{}", format!("Could not take the simulation's lock ({e:#}); recording without it").yellow());
            None
        }
    };
    match Restart::load(&sim.dir, r.id) {
        Ok(fresh) => r.meta = fresh.meta,
        // Unreadable now: the run's own copy is recorded rather than nothing,
        // and said so, since whatever was written meanwhile is lost.
        Err(e) => eprintln!(
            "{}",
            format!("Could not re-read restart {} ({e:#}); recording the run's own copy", restart::dir_name(r.id))
                .yellow()
        ),
    }
    edit(&mut r.meta);
    r.store()
}

/// Spawn the run and wait for it, touching the heartbeat file every
/// HEARTBEAT_SECS (§9.3). With `tee = Some((out, err))`, stdout/stderr are
/// piped and copied to both the terminal and those files (§8.4); without it
/// (the compute-node path) stdio is inherited — the submit template's
/// `@STDOUT_FILE@`/`@STDERR_FILE@` redirection owns the output.
pub(crate) fn spawn_and_wait(
    mut cmd: Command,
    heartbeat: &Path,
    tee: Option<(PathBuf, PathBuf)>,
) -> Res<std::process::ExitStatus> {
    if tee.is_some() {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    crate::shell::trace_command(&cmd);
    let mut child = cmd.spawn().with_context(|| "Failed to spawn the run-script")?;

    fn tee_thread(
        mut src: impl std::io::Read + Send + 'static,
        file_path: PathBuf,
        to_stderr: bool,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut file = fs::File::create(&file_path).ok();
            let mut buf = [0u8; 8192];
            loop {
                match src.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if to_stderr {
                            let _ = std::io::stderr().write_all(chunk);
                        } else {
                            let _ = std::io::stdout().write_all(chunk);
                        }
                        if let Some(f) = file.as_mut() {
                            let _ = f.write_all(chunk);
                        }
                    }
                }
            }
        })
    }

    let mut copiers = Vec::new();
    if let Some((out_file, err_file)) = tee {
        copiers.push(tee_thread(child.stdout.take().expect("stdout piped"), out_file, false));
        copiers.push(tee_thread(child.stderr.take().expect("stderr piped"), err_file, true));
    }

    // Wait, touching the heartbeat file each HEARTBEAT_SECS (§9.3).
    let started = std::time::Instant::now();
    let mut last_beat = 0u64;
    let mut interrupted_at: Option<std::time::Instant> = None;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        // Ctrl-C: a foreground child gets the terminal's SIGINT itself; a
        // child that has not exited a couple of seconds later (it ignores
        // SIGINT, or the signal came as a lone SIGTERM to cactup) is killed,
        // so the interrupt always resolves promptly.
        if gix::interrupt::is_triggered() {
            let since = interrupted_at.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() > std::time::Duration::from_secs(2) {
                let _ = child.kill();
            }
        }
        let elapsed = started.elapsed().as_secs();
        if elapsed / HEARTBEAT_SECS > last_beat {
            last_beat = elapsed / HEARTBEAT_SECS;
            // A plain write stamps the mtime with the *fileserver's* clock —
            // the same domain the reaper's age check reads — where
            // set_modified(now) would inject this compute node's local
            // clock, skewed on NFS.
            let _ = fs::write(heartbeat, b"");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    crate::par::join_with_deadline(
        copiers,
        std::time::Duration::from_secs(2),
        "note: no longer capturing output of a background process of the run-script",
    );
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::OptionlistSource;
    use crate::args::TopologyFlags;
    use crate::mdb::Layer;
    use crate::walltime::Walltime;

    /// A workstation-like machine with a fake echo scheduler and a 24 h queue
    /// ceiling, written to disk so script selection/loading is real.
    fn fake_machine(dir: &Path) -> Machine {
        fs::create_dir_all(dir.join("submitscripts")).unwrap();
        fs::create_dir_all(dir.join("runscripts")).unwrap();
        fs::write(
            dir.join("submitscripts/default.sh"),
            "#!/bin/sh\n#SBATCH --dependency=afterany:@CHAINED_JOB_ID@\n# chained (a comment: not substituted): @CHAINED_JOB_ID@\n\
             exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ \
             --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@\n",
        )
        .unwrap();
        fs::write(
            dir.join("runscripts/default.sh"),
            "#!/bin/sh\ncd @RUNDIR@-active\n\
             echo \"ran @SIMULATION_NAME@ tasks=@TASKS@\" > ran.txt\n\
             grep -q . @PARFILE@ || exit 3\n",
        )
        .unwrap();
        let meta: crate::mdb::Meta = toml::from_str(
            r#"
            [machine]
            name = "fake"

            [hardware]
            max-cpus-per-node = 8

            [environment]
            env-setup = "export CACTUP_TEST_ENV=1"

            [scheduler]
            submit = "echo submitted as [JOB-@RESTART_ID@]"
            submit-pattern = '\[(JOB-[^\]]*)\]'
            get-status = "true"
            status-pattern = "$^"
            queued-pattern = "$^"
            running-pattern = "$^"
            holding-pattern = "$^"
            stop = "true"

            [queues.batch]
            default = true
            max-walltime = "24:00:00"

            [submitscripts]
            "default" = { queues = ["batch"] }

            [runscripts]
            "default" = { queues = ["batch"] }

            "#,
        )
        .unwrap();
        Machine { name: "fake".to_owned(), dir: dir.to_owned(), layer: Layer::System, meta }
    }

    /// A minimal installation: installation.toml (sim-home, active config),
    /// a built config's metadata + executable.
    fn fake_installation(root: &Path) -> Installation {
        let inst = Installation::new("et", root);
        let sim_home = root.join("simhome");
        fs::create_dir_all(&sim_home).unwrap();
        {
            let locked = inst.locked().unwrap();
            let mut meta = locked.meta().unwrap();
            meta.active_config = Some("sim".to_owned());
            meta.sim_home = Some(sim_home);
            locked.set_meta(&meta).unwrap();
        }
        let cfg_dir = inst.cactus_root().unwrap().join("configs").join("sim");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("cactup-config.toml"),
            r#"
            name = "sim"
            flavor = "default"
            thornlist = "installation-default.th"
            machine = "fake"
            config-id = "config-sim-1"
            build-id = "build-sim-1"
            "#,
        )
        .unwrap();
        // The build artifacts `sim create` snapshots into a simulation for
        // provenance (§8.2): the optionlist pair and the thornlist pair.
        for (file, body) in [
            ("cactup-optionlist.cfg", "VERSION = 1\nCC = gcc\n"),
            ("cactup-optionlist.toml", "[options]\nVERSION = \"1\"\n"),
            ("cactup-thornlist.th", "A/B\n#DISABLED C/D\n"),
            ("cactup-thornlist.src.th", "A/B\nC/D\n"),
        ] {
            fs::write(cfg_dir.join(file), body).unwrap();
        }
        let exe_dir = inst.cactus_root().unwrap().join("exe");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::write(exe_dir.join("cactus_sim"), "#!/bin/sh\necho cactus\n").unwrap();
        inst
    }

    fn create_req(parfile: &Path) -> crate::sim::CreateRequest<'_> {
        crate::sim::CreateRequest {
            overwrite: false,
            force: false,
            ignore_machine: false,
            name: "bbh",
            parfile,
            config: None,
            sim_dir: None,
        }
    }

    fn fake_ctx(dir: &Path) -> Ctx {
        Ctx {
            globals: crate::args::GlobalOpts {
                verbose: false,
                trace: false,
                manifest_url: String::new(),
                mdb_path: None,
                machine: Some("fake".to_owned()),
                installation: Some("et".to_owned()),
                hostname: Some("testhost".to_owned()),
                knob: Vec::new(),
                risky_allow_untrusted_artifacts: false,
                no_validate_certs: false,
            },
            db: crate::database::Db::in_dir(dir),
        }
    }

    fn start_args(sim: &str, wall: &str) -> SimStartArgs {
        SimStartArgs {
            silent: false,
            sim: Some(sim.to_owned()),
            parfile: None,
            config: None,
            force: false,
            overwrite: false,
            no_sim_check: false,
            start_flags: crate::args::StartFlags::default(),
            universe: UniverseFlags { universe: None, no_universe: false },
            topology: TopologyFlags {
                allocation: None,
                queue: None,
                mail: None,
                mail_type: None,
                nodes: None,
                tasks: None,
                tpn: None,
                cpus: None,
                gpu: false,
                gpus_per_task: None,
                job_name: None,
                wall_time: Some(Walltime::parse(wall).unwrap()),
                out: None,
                err: None,
            },
        }
    }


    /// A run's start and finish writes change only their own fields: what a
    /// login-side command wrote meanwhile (`sim stop`'s job-stopped record)
    /// survives the finish, though the run's copy was read before it.
    #[test]
    fn a_runs_writes_keep_what_was_recorded_during_the_run() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bbh");
        let meta = crate::sim::SimulationMeta { parfile: "bbh.par".to_owned(), ..Default::default() };
        let record = dir.join(".cactup").join("simulation.toml");
        crate::format::write(&record, &meta, &crate::sim::SIMULATION).unwrap();
        let rdir = restart::restart_dir(&dir, 0);
        fs::create_dir_all(rdir.join(".cactup")).unwrap();
        fs::write(
            rdir.join(".cactup").join("restart.toml"),
            "created = \"2024-01-01T00:00:00Z\"\nnodes = 1\ntasks = 1\ntpn = 1\ncpus = 1\nqueue = \"debug\"\n\
             walltime = \"24:00:00\"\ncheckpt-buffer = \"00:10:00\"\njob-id = \"42\"\n",
        )
        .unwrap();
        let sim = Simulation::open("bbh", &dir).unwrap();
        let mut run_copy = Restart::load(&dir, 0).unwrap();
        update_restart(&sim, &mut run_copy, |m| m.status = Some("R".to_owned())).unwrap();

        // A login-side command writes during the run.
        let mut login = Restart::load(&dir, 0).unwrap();
        let stopped = Utc::now();
        login.meta.job_stopped = Some(stopped);
        login.store().unwrap();

        update_restart(&sim, &mut run_copy, |m| {
            m.terminated = true;
            m.status = Some("U".to_owned());
        })
        .unwrap();
        // `sim stop` holds the lock while it waits for the run to end: the
        // run's write must not wait for it (that stalled every graceful stop).
        let held = sim.lock().unwrap();
        let started = std::time::Instant::now();
        update_restart(&sim, &mut run_copy, |m| m.terminated = true).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "the finish did not wait for the lock");
        drop(held);
        let on_disk = Restart::load(&dir, 0).unwrap();
        assert_eq!(on_disk.meta.job_stopped, Some(stopped), "the login-side record survives the finish");
        assert!(on_disk.meta.terminated);
        assert_eq!(on_disk.meta.status.as_deref(), Some("U"));
        assert_eq!(run_copy.meta.job_stopped, Some(stopped), "the run's copy is what was stored");
    }
    #[test]
    fn submit_chains_and_compute_run_executes() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));

        // Create via the real path (registry + cache + metadata). The parfile
        // reads a custom knob (required) and a standard one (optional, with
        // a default) — §6.1/§6.2.
        let parfile = tmp.path().join("bbh.par");
        fs::write(
            &parfile,
            "ActiveThorns = \"IOUtil\"\n\
             IO::out_dir = \"sim @SIMULATION_NAME@ t=@TASKS@ lit=@@\" # @SIMULATION_NAME@ me@host\n\
             kadathimporter::filename = \"@KNOB(kadath-initial-data)@\"\n\
             IO::checkpoint_dir = \"@KNOB-OPTIONAL(build-queue, none)@\"\n",
        )
        .unwrap();
        let sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();

        // The required knob is unset: submit refuses up front, naming the
        // knob and how to set it, and leaves no restart directory behind.
        let db = ctx.db.read().unwrap();
        let args = start_args("bbh", "50:00:00");
        let err = submit_impl(&inst, &machine, &db, &sim, &args, false, Some("testhost")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("knob kadath-initial-data is unset"), "{msg}");
        assert!(msg.contains("-K kadath-initial-data=VALUE"), "{msg}");
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty(), "no restart dir left behind");
        ctx.db
            .update(|db| {
                db.set_knob("kadath-initial-data", "/scratch/id/bhns.info".to_owned());
                Ok(())
            })
            .unwrap();
        assert!(sim.exe().is_file(), "frozen executable linked");
        assert!(inst.simulations().unwrap().simulations.contains_key("bbh"));

        // Build provenance travels with the simulation (§8.2): both the
        // optionlist and the thornlist pair are copied in, and the metadata
        // names the fed-to-Cactus copy of each.
        let cfg = sim.dir.join(".cactup/cfg");
        assert_eq!(sim.meta.optionlist, "cactup-optionlist.cfg");
        assert_eq!(sim.meta.thornlist, "cactup-thornlist.th");
        assert_eq!(
            fs::read_to_string(cfg.join("cactup-thornlist.th")).unwrap(),
            "A/B\n#DISABLED C/D\n",
            "the processed thornlist records which thorns the frozen binary has"
        );
        for f in ["cactup-optionlist.cfg", "cactup-optionlist.toml", "cactup-thornlist.src.th"] {
            assert!(cfg.join(f).is_file(), "{f} should be snapshotted into the sim");
        }

        // A submit script that refuses (a machine requiring an allocation,
        // none set) also leaves no restart directory behind: no husk to
        // take id 0, which the good submit below must still get.
        let scripts = machine.dir.join("submitscripts");
        fs::rename(scripts.join("default.sh"), scripts.join("default.sh.off")).unwrap();
        fs::write(scripts.join("default.py"), "print(knob(\"allocation\"))\n").unwrap();
        let db = ctx.db.read().unwrap();
        let err = submit_impl(&inst, &machine, &db, &sim, &start_args("bbh", "50:00:00"), false, Some("testhost"))
            .unwrap_err();
        assert!(format!("{err:#}").contains("knob allocation is unset"), "{err:#}");
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty(), "no restart dir left behind");
        assert!(!restart::restart_dir(&sim.dir, 0).exists(), "not even an empty one");
        fs::remove_file(scripts.join("default.py")).unwrap();
        fs::rename(scripts.join("default.sh.off"), scripts.join("default.sh")).unwrap();

        // 50 h on a 24 h ceiling → 3 chained segments (§8.8).
        submit_impl(&inst, &machine, &db, &sim, &start_args("bbh", "50:00:00"), false, Some("testhost"))
            .unwrap();

        let ids = restart::list_ids(&sim.dir).unwrap();
        assert_eq!(ids, vec![0, 1, 2]);
        // Only the first restart of the chain is active (§8.3.2).
        assert_eq!(restart::active_id(&sim.dir).unwrap(), Some(0));

        let r0 = Restart::load(&sim.dir, 0).unwrap();
        let r1 = Restart::load(&sim.dir, 1).unwrap();
        let r2 = Restart::load(&sim.dir, 2).unwrap();
        assert_eq!(r0.meta.job_id, "JOB-0");
        // The chain is wired by scheduler dependency alone — no recovery
        // lineage is recorded, because cactup does not steer recovery (§8.8).
        assert_eq!(r0.meta.chained_job_id.as_deref(), None);
        assert_eq!(r1.meta.chained_job_id.as_deref(), Some("JOB-0"));
        assert_eq!(r2.meta.chained_job_id.as_deref(), Some("JOB-1"));
        // Each segment reserves the ceiling (§8.8).
        assert_eq!(r1.meta.walltime, Walltime::parse("24:00:00").unwrap());
        // Buffer default: 24 h / 24 = 1 h.
        assert_eq!(r0.meta.checkpt_buffer, Walltime(3600));

        // Generated submit-script: substituted, env-prepended, executable.
        let script = fs::read_to_string(r1.dir.join(".cactup/submit-script")).unwrap();
        assert!(script.contains("--restart-id=1"), "{script}");
        assert!(script.contains("--sim-dir="), "{script}");
        assert!(script.contains("#SBATCH --dependency=afterany:JOB-0"), "{script}");
        // A directive substitutes; a comment beside it stays verbatim (§6.1).
        assert!(script.contains("# chained (a comment: not substituted): @CHAINED_JOB_ID@"), "{script}");
        // Submit-script env goes after the whole '#' header block (§6.1), not
        // right after the shebang, so scheduler directives stay on top.
        assert!(
            script.starts_with("#!/bin/sh\n#SBATCH --dependency=afterany:JOB-0\n# chained (a comment: not substituted): @CHAINED_JOB_ID@\nexport CACTUP_TEST_ENV=1\nexec"),
            "env after the directive block: {script}"
        );

        // Frozen vars allow full reconstruction (D11) — the knob snapshot
        // included, so the compute node never needs the DB for @KNOB(…)@.
        let vars = restart::thaw_vars(&r2.meta.vars, &r2.meta.knobs).unwrap();
        assert_eq!(vars.get("RESTART_ID").unwrap().canonical(), "2");
        assert_eq!(vars.get("QUEUE").unwrap().canonical(), "batch");
        assert_eq!(vars.get("TASKS").unwrap().canonical(), "8", "fill-the-node default");
        assert_eq!(r2.meta.knobs["kadath-initial-data"], "/scratch/id/bhns.info");
        assert_eq!(r2.meta.knobs["wisdom-kind"], "all", "derived defaults are part of the snapshot");
        assert_eq!(r2.meta.knobs.get("mail"), Database::new().knob_or_default("mail").as_ref(), "the git identity, if any");

        // Fake a checkpoint in restart 0, then run restart 1 on the "compute
        // node": handoff + run-script execution. cactup must leave the
        // checkpoint exactly where it is (§8.8).
        let w0 = restart::workdir(&sim, 0);
        fs::create_dir_all(&w0).unwrap();
        fs::write(w0.join("bbh.chkpt.it_10.h5"), b"ckpt").unwrap();

        let run_args = SimRunArgs {
            start: start_args("bbh", "24:00:00"),
            debug: false,
            restart_id: Some(1),
            sim_dir: Some(sim.dir.clone()),
        };
        run_compute(&run_args, &sim.dir, 1).unwrap();

        // Handoff moved the active symlink 0 → 1 (§8.3.2).
        assert_eq!(restart::active_id(&sim.dir).unwrap(), Some(1));
        // Recovery is the parfile's business (§8.8): restart 0's checkpoint
        // stays put and nothing is linked into restart 1.
        assert!(w0.join("bbh.chkpt.it_10.h5").is_file());
        assert!(!restart::workdir(&sim, 1).join("bbh.chkpt.it_10.h5").exists());
        // The runscript ran in the restart dir via the -active symlink.
        let ran = fs::read_to_string(r1.dir.join("ran.txt")).unwrap();
        assert_eq!(ran.trim(), "ran bbh tasks=8");
        // Parfile resolved with substitution and the @@ escape, its comment
        // verbatim (§6.1/§6.2), knobs read from the frozen snapshot.
        let par = fs::read_to_string(r1.dir.join("bbh.par")).unwrap();
        assert!(par.contains("IO::out_dir = \"sim bbh t=8 lit=@\" # @SIMULATION_NAME@ me@host"), "{par}");
        assert!(par.contains("kadathimporter::filename = \"/scratch/id/bhns.info\""), "{par}");
        assert!(par.contains("IO::checkpoint_dir = \"none\""), "{par}");
        // Completion recorded; the heartbeat exists (§9.3). TERMINATE does
        // not: only a real Cactus run creates it (§8.6), and `sim stop` reads
        // its absence as "no graceful trigger, kill via the scheduler".
        let r1 = Restart::load(&sim.dir, 1).unwrap();
        assert!(r1.meta.terminated && r1.meta.finished.is_some());
        assert!(!r1.dir.join("TERMINATE").exists());
        assert!(r1.heartbeat_path().is_file());
        // log.txt in the preserved format (§12).
        let log = fs::read_to_string(sim.log_path()).unwrap();
        assert!(log.contains("] create::"), "{log}");
        assert!(log.contains("] submit::submitted output-0000 as job JOB-0"), "{log}");
    }

    /// §7.9's build-submit feature opens a real corruption race at `sim
    /// create`: it hard-links `exe/cactus_<config>` into the executable
    /// cache, and a live build's `make` can be replacing those very bytes
    /// right now. Unlike everywhere else `in_flight_build` is consulted,
    /// this is a hard error — only `-f` may proceed anyway.
    #[test]
    fn create_refuses_while_a_build_is_live_for_its_config() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "ActiveThorns = \"IOUtil\"\n").unwrap();

        // A rebuild of "sim" is actively running right now — running.lock is
        // held, exactly what `execute` holds for the whole life of a build.
        let cactus_root = inst.cactus_root().unwrap();
        let config_dir = cactus_root.join("configs/sim");
        let attempt = crate::build::attempt::BuildAttempt::create(
            crate::build::attempt::BuildAttempt::attempt_dir(&config_dir, 0),
            crate::build::attempt::BuildMeta {
                attempt_id: 0,
                config: "sim".to_owned(),
                optionlist_source: OptionlistSource::Flavor("default".to_owned()),
                machine: "fake".to_owned(),
                alias: "et".to_owned(),
                config_dir: config_dir.clone(),
                cactus_root: cactus_root.clone(),
                install_root: cactus_root.clone(),
                submitted: false,
                job_id: "999".to_owned(),
                job_host: None,
                job_start: None,
                status: None,
                reservation: None,
                decision: "test decision".to_owned(),
                full_rebuild: false,
                make: None,
                build_env: String::new(),
                build_provisioning: String::new(),
                virtual_executable: None,
                universe: None,
                config_meta: toml::from_str(
                    r#"
                    schema = 1
                    name = "sim"
                    flavor = "default"
                    thornlist = "sim.th"
                    machine = "fake"
                    config-id = "cfg-sim"
                    build-id = "build-sim"
                    "#,
                )
                .unwrap(),
                vars: Default::default(),
                knobs: Default::default(),
                timestamps: crate::build::attempt::Timestamps::default(),
                outcome: None,
            },
        )
        .unwrap();
        let _held = crate::lock::LinkLock::acquire(&attempt.running_lock_path()).unwrap();

        let err = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("999"), "{msg}");
        assert!(
            !inst.simulations().unwrap().simulations.contains_key("bbh"),
            "refused before anything was registered"
        );

        // --overwrite does not…
        let mut req = create_req(&parfile);
        req.overwrite = true;
        let err = format!("{:#}", crate::sim::create(&ctx, &machine, &inst, &req).unwrap_err());
        assert!(err.contains("pass -f to proceed anyway"), "{err}");
        // …but -f proceeds despite the live build.
        req.force = true;
        let sim = crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        assert!(sim.exe().is_file());
    }

    /// `-f` replaces the directory of the simulation named, never one that
    /// holds others: not through the name, not through `--sim-dir`.
    #[test]
    fn a_forced_create_never_takes_other_simulations_with_it() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        let kept = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        let forced = |name: &str, sim_dir: Option<&Path>| {
            let req = crate::sim::CreateRequest { overwrite: true, force: true, name, sim_dir, ..create_req(&parfile) };
            crate::sim::create(&ctx, &machine, &inst, &req).map(|_| ()).map_err(|e| format!("{e:#}"))
        };

        for name in [".", "..", "", "../sim", "bbh/", "bbh/output-0000", kept.dir.to_str().unwrap()] {
            let err = forced(name, None).unwrap_err();
            assert!(err.contains("cannot name a simulation"), "{name}: {err}");
        }
        let err = forced("other", kept.dir.parent()).unwrap_err();
        assert!(err.contains("it holds simulation bbh"), "{err}");
        assert!(kept.exe().is_file());
        // The tree is no simulation, and the flag is not suggested for it.
        let tree = inst.cactus_root().unwrap();
        for dir in [tree.clone(), tree.join("configs/..")] {
            let err = forced("other", Some(&dir)).unwrap_err();
            assert!(err.contains("it is not a simulation"), "{err}");
            let req = crate::sim::CreateRequest { name: "other", sim_dir: Some(&dir), ..create_req(&parfile) };
            let err = format!("{:#}", crate::sim::create(&ctx, &machine, &inst, &req).map(|_| ()).unwrap_err());
            assert!(err.contains("already exists") && !err.contains("--overwrite"), "{err}");
            assert!(err.ends_with("\nRemove it, or choose another path."), "{err}");
        }
        assert!(tree.join("configs/sim").is_dir());
        let empty = tmp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let req = crate::sim::CreateRequest { name: "other", sim_dir: Some(&empty), ..create_req(&parfile) };
        let err = format!("{:#}", crate::sim::create(&ctx, &machine, &inst, &req).map(|_| ()).unwrap_err());
        assert!(err.contains("Pass --overwrite"), "{err}");
        forced("other", Some(&empty)).unwrap();
        // A simulation without its record is replaced by its own name.
        fs::remove_file(kept.dir.join(".cactup/simulation.toml")).unwrap();
        forced("bbh", None).unwrap();
        forced("with space..+", None).unwrap();
    }

    /// `missing/../run` is `run` once `missing` is made: a `--sim-dir` that
    /// changes its meaning is refused, and a create that fails removes only
    /// what it made.
    #[test]
    fn a_create_never_takes_a_directory_reached_through_a_missing_one() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        let run = tmp.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::write(run.join("precious"), "mine\n").unwrap();
        let cache = crate::sim::cache::cache_dir(inst.meta().unwrap().sim_home().unwrap());
        // `fails`: with a file where the cache of executables goes, after the
        // simulation directory is made.
        let create = |fails: bool, sim_dir: &Path, overwrite: bool| {
            if fails {
                fs::create_dir_all(cache.parent().unwrap()).unwrap();
                fs::write(&cache, "").unwrap();
            }
            let req = crate::sim::CreateRequest { overwrite, name: "s", sim_dir: Some(sim_dir), ..create_req(&parfile) };
            let made = crate::sim::create(&ctx, &machine, &inst, &req).map(|sim| sim.dir).map_err(|e| format!("{e:#}"));
            if fails {
                fs::remove_file(&cache).unwrap();
            }
            made
        };
        for fails in [false, true] {
            for overwrite in [false, true] {
                let err = create(fails, &tmp.path().join("missing/../run"), overwrite).unwrap_err();
                assert!(err.contains("missing' does not exist"), "{err}");
                assert_eq!(fs::read_dir(&run).unwrap().count(), 1);
                assert!(!tmp.path().join("missing").exists());
            }
        }
        // Nothing is there and nothing can be made there: the link stays.
        let dangling = tmp.path().join("dangling");
        std::os::unix::fs::symlink(tmp.path().join("nowhere"), &dangling).unwrap();
        create(false, &dangling, false).unwrap_err();
        assert!(dangling.is_symlink());
        // A `..` out of a directory that exists is fine, and is not recorded.
        let new = tmp.path().join("run/../new/sim");
        let err = create(true, &new, false).unwrap_err();
        assert!(err.contains(cache.to_str().unwrap()), "{err}");
        assert!(!tmp.path().join("new/sim").exists() && tmp.path().join("new").is_dir());
        assert_eq!(create(false, &new, false).unwrap(), fs::canonicalize(tmp.path()).unwrap().join("new/sim"));
        assert!(run.join("precious").is_file());
    }

    #[test]
    fn resubmit_allocates_a_fresh_restart_and_leaves_checkpoints_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));

        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "ActiveThorns = \"IOUtil\"\n").unwrap();
        let sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        let db = ctx.db.read().unwrap();

        // Two checkpoint-bearing restarts. Under the old model these drove a
        // backward scan; now they are simply none of cactup's business (§8.8).
        for id in [0u32, 1] {
            let w = restart::workdir(&sim, id);
            fs::create_dir_all(&w).unwrap();
            fs::write(w.join(format!("bbh.chkpt.it_{id}0.h5")), b"ckpt").unwrap();
        }

        let args = start_args("bbh", "1:00:00");
        submit_impl(&inst, &machine, &db, &sim, &args, false, Some("testhost")).unwrap();

        // Resubmit allocates the next id and activates it.
        assert_eq!(restart::list_ids(&sim.dir).unwrap(), vec![0, 1, 2]);
        assert_eq!(restart::active_id(&sim.dir).unwrap(), Some(2));
        let r = Restart::load(&sim.dir, 2).unwrap();
        let thawed = restart::thaw_vars(&r.meta.vars, &r.meta.knobs).unwrap();
        assert_eq!(thawed.get("RESTART_ID").unwrap().canonical(), "2");
        // Nothing was copied or linked forward, and the originals are untouched.
        assert!(!restart::workdir(&sim, 2).join("bbh.chkpt.it_10.h5").exists());
        assert!(restart::workdir(&sim, 0).join("bbh.chkpt.it_00.h5").is_file());
        assert!(restart::workdir(&sim, 1).join("bbh.chkpt.it_10.h5").is_file());
    }

    /// §7.4: a config or simulation recorded for another machine is refused
    /// at create and at submit; `--ignore-machine` (or `-f`) lets it through.
    #[test]
    fn foreign_machine_config_or_sim_is_refused_unless_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        let sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();

        // The config now claims another machine.
        let cfg_path = inst.cactus_root().unwrap().join("configs/sim/cactup-config.toml");
        let text = fs::read_to_string(&cfg_path)
            .unwrap()
            .replace("machine = \"fake\"", "machine = \"elsewhere\"");
        fs::write(&cfg_path, text).unwrap();

        let db = ctx.db.read().unwrap();
        let args = start_args("bbh", "1:00:00");
        let err = format!(
            "{:#}",
            submit_impl(&inst, &machine, &db, &sim, &args, false, Some("testhost")).unwrap_err()
        );
        assert!(err.contains("config \"sim\" was built for machine \"elsewhere\""), "{err}");
        let mut req = create_req(&parfile);
        req.overwrite = true;
        let err = format!("{:#}", crate::sim::create(&ctx, &machine, &inst, &req).unwrap_err());
        assert!(err.contains("built for machine \"elsewhere\""), "{err}");
        req.ignore_machine = true;
        crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        let mut args = start_args("bbh", "1:00:00");
        args.start_flags.ignore_machine = true;
        submit_impl(&inst, &machine, &db, &sim, &args, false, Some("testhost")).unwrap();

        // A simulation created elsewhere is refused on its own account, and
        // -f covers it like every other nag.
        fs::write(
            &cfg_path,
            fs::read_to_string(&cfg_path).unwrap().replace("\"elsewhere\"", "\"fake\""),
        )
        .unwrap();
        let mut foreign = crate::sim::Simulation::open("bbh", &sim.dir).unwrap();
        foreign.meta.machine = "elsewhere".to_owned();
        let args = start_args("bbh", "1:00:00");
        let err = format!(
            "{:#}",
            submit_impl(&inst, &machine, &db, &foreign, &args, false, Some("testhost")).unwrap_err()
        );
        assert!(err.contains("simulation \"bbh\" was built for machine \"elsewhere\""), "{err}");
        let mut args = start_args("bbh", "1:00:00");
        args.force = true;
        submit_impl(&inst, &machine, &db, &foreign, &args, false, Some("testhost")).unwrap();
    }

    #[test]
    fn submit_conflicting_parfile_needs_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();

        // Existing sim + another parfile → error without --overwrite (§8.3)…
        fs::write(&parfile, "changed\n").unwrap();
        let mut args = start_args("bbh", "1:00:00");
        args.parfile = Some(parfile.clone());
        let err = obtain_sim(&ctx, &machine, &inst, &args, &|_, _| Ok(())).unwrap_err().to_string();
        assert!(err.contains("--overwrite"), "{err}");
        // …which is not suggested where it would be refused…
        let inside = Simulation::locate(&inst, "bbh").unwrap().dir.join("inside");
        let req = crate::sim::CreateRequest { name: "inside", sim_dir: Some(&inside), ..create_req(&parfile) };
        crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        let err = obtain_sim(&ctx, &machine, &inst, &args, &|_, _| Ok(())).unwrap_err().to_string();
        assert!(err.contains("it holds simulation inside") && !err.contains("--overwrite"), "{err}");
        let locked = inst.locked().unwrap();
        let mut registry = locked.simulations().unwrap();
        registry.simulations.shift_remove("inside");
        locked.set_simulations(&registry).unwrap();
        drop(locked);
        // …and recreates with it.
        args.overwrite = true;
        assert!(obtain_sim(&ctx, &machine, &inst, &args, &|_, _| Ok(())).unwrap().created, "a simulation made anew");
        // No sim and no parfile → guidance.
        let args2 = start_args("ghost", "1:00:00");
        let err = obtain_sim(&ctx, &machine, &inst, &args2, &|_, _| Ok(())).unwrap_err().to_string();
        assert!(err.contains("parfile"), "{err}");
    }

    /// With no name, `sim submit`/`sim run` start the one simulation of
    /// the active config; with none, or several, they say so.
    #[test]
    fn a_start_without_a_name_takes_the_only_simulation_of_the_active_config() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        let mut unnamed = start_args("bbh", "1:00:00");
        unnamed.sim = None;

        let err = obtain_sim(&ctx, &machine, &inst, &unnamed, &|_, _| Ok(())).unwrap_err().to_string();
        assert!(err.contains("Config sim has no simulation"), "{err}");

        crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        let obtained = obtain_sim(&ctx, &machine, &inst, &unnamed, &|_, _| Ok(())).unwrap();
        assert_eq!((obtained.sim.name.as_str(), obtained.created), ("bbh", false));

        // A simulation of another config does not count…
        let mut req = create_req(&parfile);
        req.name = "elsewhere";
        crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        {
            let locked = inst.locked().unwrap();
            let mut registry = locked.simulations().unwrap();
            registry.simulations.get_mut("elsewhere").unwrap().config = "other".to_owned();
            locked.set_simulations(&registry).unwrap();
        }
        assert_eq!(obtain_sim(&ctx, &machine, &inst, &unnamed, &|_, _| Ok(())).unwrap().sim.name, "bbh");

        // …a second one of the active config does.
        req.name = "second";
        crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        let err = obtain_sim(&ctx, &machine, &inst, &unnamed, &|_, _| Ok(())).unwrap_err().to_string();
        assert!(err.contains("Config sim has 2 simulations: bbh, second"), "{err}");

        // A parfile typed where the name goes is pointed out.
        let mut misplaced = start_args(&parfile.display().to_string(), "1:00:00");
        misplaced.parfile = None;
        let err = obtain_sim(&ctx, &machine, &inst, &misplaced, &|_, _| Ok(())).unwrap_err().to_string();
        assert!(err.contains("Name the simulation before the parfile"), "{err}");
    }

    /// The same import run again uses the simulation that it created while
    /// that has never started, with the inputs given now. One that started,
    /// or came from another parfile, stops it.
    #[test]
    fn an_import_run_again_uses_its_never_started_simulation() {
        use cactup_ecosystem_common::sim::{Parfile, ParfileKind, SimFile, SimMeta, ThornlistText};
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let sim_file = |par: &str| SimFile {
            format: 1,
            sim: SimMeta {
                name: "bhns".into(),
                summary: None,
                description: None,
                authors: vec![],
                license: None,
                contact: None,
                cactarium: None,
                root: "Cactus".into(),
            },
            thornlist: ThornlistText { filename: "bhns.th".into(), text: String::new(), untracked: vec![] },
            parfile: Parfile { filename: "bhns.par".into(), kind: ParfileKind::Par, vars: vec![], text: par.into() },
            inputs: vec![],
            repos: vec![],
            run: None,
            provenance: None,
        };
        let again = |par: &str, knobs: &[(&str, &str)]| {
            let knobs = knobs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            import::simulation_for(&ctx, &machine, &inst, &sim_file(par), knobs, "bhns", "sim")
        };

        use import::ImportedSim;
        let why = |got: ImportedSim| match got {
            ImportedSim::Taken(why) => why,
            _ => panic!("taken up or created"),
        };
        let ImportedSim::Created(first) = again("x\n", &[]).unwrap() else { panic!("not created") };
        let ImportedSim::TakenUp(second) = again("x\n", &[("eos-table", "/t")]).unwrap() else { panic!("not taken up") };
        assert_eq!(second.dir, first.dir);
        assert_eq!(Simulation::locate(&inst, "bhns").unwrap().meta.knobs.get("eos-table").map(String::as_str), Some("/t"));

        assert_eq!(why(again("y\n", &[]).unwrap()), "It was created from another parfile");
        // A rebuild of the config since: its executable is the old build's.
        let record = tmp.path().join("inst/Cactus/configs/sim/cactup-config.toml");
        let text = fs::read_to_string(&record).unwrap();
        fs::write(&record, text.replace("\"build-sim-1\"", "\"build-sim-2\"")).unwrap();
        assert_eq!(why(again("x\n", &[]).unwrap()), "Config sim was rebuilt after it was created");
        fs::write(&record, &text).unwrap();
        fs::create_dir_all(restart::restart_dir(&first.dir, 0)).unwrap();
        assert_eq!(why(again("x\n", &[]).unwrap()), "It has started");
    }

    /// A `.sim` in place of the parfile: used when the config was built
    /// from its thorns at its pins, refused (or, with -f, noted) when not,
    /// before anything is made. Its run hints fill in the topology, and the
    /// same command again uses the simulation that it created.
    #[test]
    fn a_sim_file_stands_in_for_the_parfile_when_the_config_matches_it() {
        use cactup_ecosystem_common::sim::{Input, SimFile};
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let db = ctx.db.read().unwrap();
        let built = "a".repeat(40);
        build_from_carpetx_at(&inst, &built);
        let sim_file = carpetx_sim_file;
        let file = tmp.path().join("bhns.sim");
        let submit_with = |file_sim: &SimFile, set: &dyn Fn(&mut SimStartArgs), queue: Option<&str>| {
            fs::write(&file, file_sim.to_toml().unwrap()).unwrap();
            let mut args = start_args("bhns", "1:00:00");
            args.topology.wall_time = None;
            args.topology.queue = queue.map(str::to_owned);
            args.parfile = Some(file.clone());
            set(&mut args);
            submit_obtained(&ctx, &machine, &inst, &db, &args)
        };
        let submit = |file_sim: &SimFile, queue: Option<&str>| submit_with(file_sim, &|_| {}, queue);

        // Built at another commit: refused, nothing made.
        let err = format!("{:#}", submit(&sim_file(&"b".repeat(40), vec![]), None).unwrap_err());
        assert!(err.contains("Config sim does not match"), "{err}");
        assert!(err.contains("carpetx was built at aaaaaaaaaaaa in config sim; the file pins bbbbbbbbbbbb"), "{err}");
        assert!(err.contains("cactup import"), "{err}");
        assert!(err.contains("Pass --no-sim-check to use config sim anyway."), "{err}");
        assert!(!inst.simulations().unwrap().simulations.contains_key("bhns"));

        // An input with no value fails before anything is made too.
        let mut input = Input {
            knob: "eos-table".into(),
            description: None,
            url: None,
            sha256: None,
            unpack: false,
            path: None,
            fixups: vec![],
            repo_file: None,
        };
        input.description = Some("the EOS".into());
        let err = format!("{:#}", submit(&sim_file(&built, vec![input]), None).unwrap_err());
        assert!(err.contains("eos-table") && err.contains("`cactup knob -c KNOB VALUE`"), "{err}");
        assert!(!err.contains("--input"), "sim submit has no --input: {err}");
        assert!(!inst.simulations().unwrap().simulations.contains_key("bhns"));

        // So does a run hint that does not parse.
        let mut bad_hint = sim_file(&built, vec![]);
        bad_hint.run.as_mut().unwrap().walltime = Some("soon".into());
        let err = format!("{:#}", submit(&bad_hint, None).unwrap_err());
        assert!(err.contains("The .sim suggests wall time \"soon\""), "{err}");
        assert!(!inst.simulations().unwrap().simulations.contains_key("bhns"));

        // At the pins: created from its parfile, the hints in its restart,
        // even though its submit was refused…
        let matching = sim_file(&built, vec![]);
        submit(&matching, Some("nosuch")).unwrap_err();
        let sim = Simulation::locate(&inst, "bhns").unwrap();
        assert_eq!(fs::read_to_string(sim.dir.join(".cactup/par/bhns.par")).unwrap(), "x\n");
        // A file with the same parfile but other pins is still checked
        // against the config before the simulation is taken up…
        let err = format!("{:#}", submit(&sim_file(&"b".repeat(40), vec![]), None).unwrap_err());
        assert!(err.contains("Config sim does not match"), "{err}");
        // …and the same command again uses it.
        submit(&matching, None).unwrap();
        let r = Restart::load(&sim.dir, 0).unwrap();
        assert_eq!(r.meta.tasks, 3);
        assert_eq!(r.meta.walltime.canonical(), "02:00:00");

        // A mismatched file with another parfile: --overwrite alone does not
        // accept the mismatch, and --no-sim-check alone does not replace
        // the simulation.
        let mut other = sim_file(&"b".repeat(40), vec![]);
        other.parfile.text = "y\n".into();
        let err = format!("{:#}", submit_with(&other, &|a| a.overwrite = true, None).unwrap_err());
        assert!(err.contains("Pass --no-sim-check"), "{err}");
        let err = format!("{:#}", submit_with(&other, &|a| a.no_sim_check = true, None).unwrap_err());
        assert!(err.contains("Simulation bhns already exists") && err.contains("Pass --overwrite"), "{err}");
        assert_eq!(fs::read_to_string(sim.dir.join(".cactup/par/bhns.par")).unwrap(), "x\n");
        // Both together: the mismatch is noted, and the simulation replaced.
        submit_with(&other, &|a| (a.overwrite, a.no_sim_check) = (true, true), None).unwrap();
        assert_eq!(fs::read_to_string(sim.dir.join(".cactup/par/bhns.par")).unwrap(), "y\n");

        // -f implies both.
        other.parfile.text = "z\n".into();
        submit_with(&other, &|a| a.force = true, None).unwrap();
        assert_eq!(fs::read_to_string(sim.dir.join(".cactup/par/bhns.par")).unwrap(), "z\n");
    }

    /// Config `sim` of `inst`, built from a thornlist of one CarpetX thorn
    /// with carpetx at commit `built`.
    fn build_from_carpetx_at(inst: &Installation, built: &str) {
        let cfg_dir = inst.cactus_root().unwrap().join("configs/sim");
        fs::write(cfg_dir.join("cactup-thornlist.src.th"), CARPETX_LIST).unwrap();
        let record = cfg_dir.join("cactup-config.toml");
        let text = fs::read_to_string(&record).unwrap();
        fs::write(&record, format!("{text}\n[sources]\ncarpetx = \"{built}\"\n")).unwrap();
    }

    const CARPETX_LIST: &str = "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n\
        !TARGET = $ROOT\n!TYPE = git\n!URL = https://example.org/carpetx.git\n!NAME = carpetx\n\
        !CHECKOUT =\nCarpetX/Driver\n";

    /// A .sim of the thornlist of [`build_from_carpetx_at`], pinning carpetx
    /// at `commit`, with parfile `bhns.par` ("x"), inputs `inputs`, and run
    /// hints of 3 tasks for two hours.
    fn carpetx_sim_file(
        commit: &str,
        inputs: Vec<cactup_ecosystem_common::sim::Input>,
    ) -> cactup_ecosystem_common::sim::SimFile {
        use cactup_ecosystem_common::sim::{Parfile, ParfileKind, RepoPin, RunHints, SimFile, SimMeta, ThornlistText};
        SimFile {
            format: 1,
            sim: SimMeta {
                name: "bhns".into(),
                summary: None,
                description: None,
                authors: vec![],
                license: None,
                contact: None,
                cactarium: None,
                root: "Cactus".into(),
            },
            thornlist: ThornlistText { filename: "bhns.th".into(), text: CARPETX_LIST.into(), untracked: vec![] },
            parfile: Parfile { filename: "bhns.par".into(), kind: ParfileKind::Par, vars: vec![], text: "x\n".into() },
            inputs,
            repos: vec![RepoPin {
                name: "carpetx".into(),
                url: "https://example.org/carpetx.git".into(),
                git_ref: None,
                commit: Some(commit.into()),
                sha256: None,
                cactarium: None,
                dirty: false,
            }],
            run: Some(RunHints { tasks: Some(3), cpus_per_task: None, gpus_per_task: None, walltime: Some("2:00:00".into()) }),
            provenance: None,
        }
    }

    /// `sim run` with a .sim, end to end: the simulation is made from the
    /// file, and the machine's run script runs it in the foreground with
    /// the file's run hints. A second run of the same file finds it started,
    /// and a file that does not match the config is refused until both
    /// --overwrite and --no-sim-check (or -f) are given.
    #[test]
    fn sim_run_runs_a_sim_file_in_the_foreground() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let db = ctx.db.read().unwrap();
        let built = "a".repeat(40);
        build_from_carpetx_at(&inst, &built);
        let file = tmp.path().join("bhns.sim");
        let run = |file_sim: &cactup_ecosystem_common::sim::SimFile, set: &dyn Fn(&mut SimStartArgs)| {
            fs::write(&file, file_sim.to_toml().unwrap()).unwrap();
            let mut start = start_args("bhns", "1:00:00");
            start.topology.wall_time = None;
            start.parfile = Some(file.clone());
            set(&mut start);
            let args = SimRunArgs { start, debug: false, restart_id: None, sim_dir: None };
            run_obtained(&ctx, &machine, &inst, &db, args)
        };

        run(&carpetx_sim_file(&built, vec![]), &|_| {}).unwrap();
        let sim = Simulation::locate(&inst, "bhns").unwrap();
        let r = Restart::load(&sim.dir, 0).unwrap();
        assert!(r.meta.foreground && r.meta.terminated && r.meta.finished.is_some());
        assert_eq!(r.meta.tasks, 3);
        assert_eq!(r.meta.walltime.canonical(), "02:00:00");
        assert_eq!(fs::read_to_string(r.dir.join("ran.txt")).unwrap().trim(), "ran bhns tasks=3");
        assert_eq!(fs::read_to_string(r.dir.join("bhns.par")).unwrap(), "x\n");

        // It has started: the same command again does not take it up.
        let err = format!("{:#}", run(&carpetx_sim_file(&built, vec![]), &|_| {}).unwrap_err());
        assert!(err.contains("Simulation bhns already exists") && err.contains("Pass --overwrite"), "{err}");
        assert_eq!(restart::list_ids(&sim.dir).unwrap(), vec![0]);

        // Built at another commit, with another parfile.
        let mut other = carpetx_sim_file(&"b".repeat(40), vec![]);
        other.parfile.text = "y\n".into();
        let err = format!("{:#}", run(&other, &|a| a.overwrite = true).unwrap_err());
        assert!(err.contains("Config sim does not match") && err.contains("Pass --no-sim-check"), "{err}");
        let err = format!("{:#}", run(&other, &|a| a.no_sim_check = true).unwrap_err());
        assert!(err.contains("Pass --overwrite"), "{err}");
        assert_eq!(restart::list_ids(&sim.dir).unwrap(), vec![0], "nothing replaced");

        run(&other, &|a| (a.overwrite, a.no_sim_check) = (true, true)).unwrap();
        let r = Restart::load(&sim.dir, 0).unwrap();
        assert_eq!(fs::read_to_string(r.dir.join("bhns.par")).unwrap(), "y\n", "a new simulation, from restart 0");
        assert!(r.meta.terminated);

        other.parfile.text = "z\n".into();
        run(&other, &|a| a.force = true).unwrap();
        let r = Restart::load(&sim.dir, 0).unwrap();
        assert_eq!(fs::read_to_string(r.dir.join("bhns.par")).unwrap(), "z\n");
    }

    /// What a sim-home holds beside its simulations: hidden entries left by
    /// a create that set something aside.
    fn set_aside_in(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains(".replaced-"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A submit refused by cactup itself, before any job (here, a queue
    /// the machine lacks), keeps the simulation that it created (§8.3) and
    /// says how to submit it again. The same command again uses it.
    #[test]
    fn a_refused_submit_keeps_the_simulation_it_created() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        let db = ctx.db.read().unwrap();

        let mut args = start_args("bbh", "1:00:00");
        args.parfile = Some(parfile.clone());
        args.topology.queue = Some("nosuch".to_owned());
        let err = format!("{:#}", submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err());
        assert!(err.ends_with("Simulation bbh was created.\nRun the same command again once that is fixed."), "{err}");
        assert!(inst.simulations().unwrap().simulations.contains_key("bbh"), "registered");
        let sim = Simulation::locate(&inst, "bbh").unwrap();
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty(), "no restart");

        // A rebuild of its config since: it is not taken up, since its
        // executable is the old build's.
        let record = tmp.path().join("inst/Cactus/configs/sim/cactup-config.toml");
        let text = fs::read_to_string(&record).unwrap();
        let built = Simulation::locate(&inst, "bbh").unwrap().meta.build_id;
        fs::write(&record, text.replace(&format!("\"{built}\""), "\"build-9999\"")).unwrap();
        args.topology.queue = None;
        let err = format!("{:#}", submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err());
        assert!(err.contains("Config sim was rebuilt after it was created"), "{err}");
        fs::write(&record, &text).unwrap();

        // The same command with the queue put right submits it, with no
        // --overwrite: it was made from this parfile and never started.
        submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap();
        assert_eq!(restart::list_ids(&sim.dir).unwrap(), vec![0]);

        // Started, it is no longer taken as it is.
        let err = submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err().to_string();
        assert!(err.contains("--overwrite"), "{err}");
        // Nor is another parfile of the same name.
        let mut other = start_args("fresh", "1:00:00");
        other.parfile = Some(parfile.clone());
        other.topology.queue = Some("nosuch".to_owned());
        submit_obtained(&ctx, &machine, &inst, &db, &other).unwrap_err();
        fs::write(&parfile, "y\n").unwrap();
        other.topology.queue = None;
        let err = submit_obtained(&ctx, &machine, &inst, &db, &other).unwrap_err().to_string();
        assert!(err.contains("--overwrite"), "{err}");
    }

    /// A job refused by the scheduler keeps the simulation made for it, but
    /// not the restart made for it: active with no job, that restart would
    /// refuse every later submit.
    #[test]
    fn a_job_refused_by_the_scheduler_keeps_the_simulation_but_no_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let mut machine = fake_machine(&tmp.path().join("mdb-fake"));
        let accepts = machine.meta.scheduler.submit.clone();
        machine.meta.scheduler.submit = Some("echo 'sbatch: error: refused' >&2; exit 1".to_owned());
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "x\n").unwrap();
        let db = ctx.db.read().unwrap();

        let mut args = start_args("bbh", "1:00:00");
        args.parfile = Some(parfile.clone());
        let err = format!("{:#}", submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err());
        assert!(err.contains("Submitting restart output-0000"), "{err}");
        assert!(err.contains("sbatch: error: refused"), "{err}");
        assert!(err.contains("Simulation bbh was created."), "{err}");
        let sim = Simulation::locate(&inst, "bbh").unwrap();
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty(), "no restart left");
        assert_eq!(restart::active_id(&sim.dir).unwrap(), None, "nothing active");

        // Refused again, by name: still no restart, and no word of a create.
        let args = start_args("bbh", "1:00:00");
        let err = format!("{:#}", submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err());
        assert!(!err.contains("was created"), "{err}");
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty(), "no restart left");

        // Once the scheduler accepts, the next submit goes through, as
        // restart output-0000.
        machine.meta.scheduler.submit = accepts;
        submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap();
        assert_eq!(restart::list_ids(&sim.dir).unwrap(), vec![0]);
        assert_eq!(restart::active_id(&sim.dir).unwrap(), Some(0));
    }

    /// `--overwrite` checks the queue and topology before it replaces the
    /// old simulation, which a refusal there leaves as it was. Past those
    /// checks the new one replaces it, whatever its submit does next, and
    /// nothing set aside stays.
    #[test]
    fn an_overwrite_replaces_the_old_simulation_only_past_the_cheap_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let db = ctx.db.read().unwrap();
        let old_par = tmp.path().join("bbh.par");
        fs::write(&old_par, "old\n").unwrap();
        let mut args = start_args("bbh", "1:00:00");
        args.parfile = Some(old_par.clone());
        submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap();
        let sim = Simulation::locate(&inst, "bbh").unwrap();
        fs::write(sim.dir.join("notes.txt"), "mine\n").unwrap();
        let sims = tmp.path().join("inst/simhome/sim");

        let new_par = tmp.path().join("new").join("bbh.par");
        fs::create_dir_all(new_par.parent().unwrap()).unwrap();
        fs::write(&new_par, "new\n").unwrap();
        let mut args = start_args("bbh", "1:00:00");
        args.parfile = Some(new_par.clone());
        args.overwrite = true;
        args.topology.queue = Some("nosuch".to_owned());
        let err = format!("{:#}", submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err());
        assert!(err.contains("nosuch") && !err.contains("was created"), "{err}");
        assert!(sim.dir.join("notes.txt").exists(), "the old simulation stays");
        assert_eq!(fs::read_to_string(sim.dir.join(".cactup/par/bbh.par")).unwrap(), "old\n");

        // A parfile that cannot be substituted is found only once the
        // simulation is made: the old one is replaced by then.
        fs::write(&new_par, "@NO_SUCH_VARIABLE@\n").unwrap();
        args.topology.queue = None;
        let err = format!("{:#}", submit_obtained(&ctx, &machine, &inst, &db, &args).unwrap_err());
        assert!(err.contains("Simulation bbh was created."), "{err}");
        assert!(!sim.dir.join("notes.txt").exists());
        assert_eq!(fs::read_to_string(sim.dir.join(".cactup/par/bbh.par")).unwrap(), "@NO_SUCH_VARIABLE@\n");
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty());
        assert!(set_aside_in(&sims).is_empty(), "{:?}", set_aside_in(&sims));

        // `sim create --overwrite` replaces at once too.
        fs::write(sim.dir.join("notes.txt"), "again\n").unwrap();
        let mut req = create_req(&old_par);
        req.overwrite = true;
        crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        assert!(!sim.dir.join("notes.txt").exists());
        assert!(set_aside_in(&sims).is_empty(), "{:?}", set_aside_in(&sims));
    }

    #[test]
    fn run_universe_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("mdb-fake");
        let mut machine = fake_machine(&dir);
        // Give the machine a universe registry.
        let extra: crate::mdb::Meta = toml::from_str(
            r#"
            [machine]
            name = "fake"
            [universes.sif]
            wrapper-argv = ["apptainer", "exec", "img.sif"]
            [universes.other]
            wrapper-argv = ["env"]
            [submitscripts]
            "default" = { queues = ["batch"] }
            [runscripts]
            "default" = { queues = ["batch"] }
            "#,
        )
        .unwrap();
        machine.meta.universes = extra.universes;

        let cfg_plain: ConfigMeta = toml::from_str(
            r#"
            name = "sim"
            flavor = "default"
            thornlist = "t"
            machine = "fake"
            config-id = "c"
            build-id = "b"
            "#,
        )
        .unwrap();
        let mut cfg_coerced = cfg_plain.clone();
        cfg_coerced.universe = Some("sif".to_owned());

        let no_flags = UniverseFlags { universe: None, no_universe: false };

        // 1. CLI wins.
        let cli = UniverseFlags { universe: Some("other".to_owned()), no_universe: false };
        let got = resolve_run_universe(&machine, &cfg_coerced, &cli, None, false).unwrap();
        assert_eq!(got.unwrap().0, "other");
        // --no-universe forces the host context.
        let no_uni = UniverseFlags { universe: None, no_universe: true };
        assert!(resolve_run_universe(&machine, &cfg_coerced, &no_uni, None, false).unwrap().is_none());
        // 2. Build-universe coercion beats the script's own universe.
        let got = resolve_run_universe(&machine, &cfg_coerced, &no_flags, Some("other"), false).unwrap();
        assert_eq!(got.unwrap().0, "sif");
        // Opt-out (§7.8) falls through to the script.
        let mut cfg_optout = cfg_coerced.clone();
        cfg_optout.coerce_run_universe = false;
        let got = resolve_run_universe(&machine, &cfg_optout, &no_flags, Some("other"), false).unwrap();
        assert_eq!(got.unwrap().0, "other");
        // 3. The runscript's own universe → 5. none (no declared host here).
        let got = resolve_run_universe(&machine, &cfg_plain, &no_flags, Some("sif"), false).unwrap();
        assert_eq!(got.unwrap().0, "sif");
        assert!(resolve_run_universe(&machine, &cfg_plain, &no_flags, None, false).unwrap().is_none());
        // Unknown names are hard errors listing the known set (§4.8).
        let bad = UniverseFlags { universe: Some("ghost".to_owned()), no_universe: false };
        let err = resolve_run_universe(&machine, &cfg_plain, &bad, None, false).unwrap_err();
        assert!(format!("{err:#}").contains("sif"), "{err:#}");

        // 5'. A DECLARED host becomes the final fallback of both chains
        // (§4.8); --no-universe still bypasses it.
        let host: Universe = toml::from_str("run-env-setup = \"module load x\"").unwrap();
        machine.meta.universes.insert("host".to_owned(), host);
        let got = resolve_run_universe(&machine, &cfg_plain, &no_flags, None, false).unwrap();
        assert_eq!(got.unwrap().0, "host");
        assert!(resolve_run_universe(&machine, &cfg_plain, &no_uni, None, false).unwrap().is_none());
        let got = resolve_submit_universe(&machine, None).unwrap();
        assert_eq!(got.unwrap().0, "host");
        // With a script universe, host stays out of the way.
        let got = resolve_submit_universe(&machine, Some("sif")).unwrap();
        assert_eq!(got.unwrap().0, "sif");
    }

    #[test]
    fn env_prepend_placement_per_script_kind() {
        // Runscripts: right after the shebang (§6.1).
        let script = "#!/bin/bash\necho hi\n";
        let out = prepend_env(script, "module load x", ScriptKind::Run);
        assert_eq!(out, "#!/bin/bash\nmodule load x\necho hi\n");
        assert_eq!(prepend_env("echo hi\n", "E", ScriptKind::Run), "E\necho hi\n");
        assert_eq!(prepend_env(script, "", ScriptKind::Run), script);
        // Submitscripts: after the whole leading '#'-or-blank block, so
        // scheduler directives are never preceded by executable lines (§6.1);
        // an interior blank line does not split the header.
        let sub = "#!/bin/bash\n#SBATCH -N 1\n\n#SBATCH -p gpu\necho go\n";
        assert_eq!(
            prepend_env(sub, "E", ScriptKind::Submit),
            "#!/bin/bash\n#SBATCH -N 1\n\n#SBATCH -p gpu\nE\necho go\n"
        );
        assert_eq!(prepend_env(sub, "", ScriptKind::Submit), sub);
        assert_eq!(prepend_env("echo go\n", "E", ScriptKind::Submit), "E\necho go\n");
        // All-header script: env appended at the end.
        assert_eq!(
            prepend_env("#!/bin/sh\n# nothing else\n", "E", ScriptKind::Submit),
            "#!/bin/sh\n# nothing else\nE\n"
        );
        assert_eq!(prepend_env("#c", "E", ScriptKind::Submit), "#c\nE\n");
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(shell_quote("/a b/c"), "'/a b/c'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn a_script_runs_by_the_interpreter_its_first_line_names() {
        let q = "'/w/run-script'";
        assert_eq!(interpreter_command("#!/bin/bash\necho\n", q), "'/bin/bash' '/w/run-script'");
        assert_eq!(interpreter_command("#! /bin/sh -e \n", q), "'/bin/sh' '-e' '/w/run-script'");
        // The rest of the line is one argument, as the kernel gives it.
        assert_eq!(interpreter_command("#!/usr/bin/env bash -x\n", q), "'/usr/bin/env' 'bash -x' '/w/run-script'");
        assert_eq!(interpreter_command("echo\n", q), "/bin/sh '/w/run-script'");
        assert_eq!(interpreter_command("#!\n", q), "/bin/sh '/w/run-script'");
        // As the kernel has it: a carriage return is part of the name, and a
        // relative interpreter is a path from here.
        assert_eq!(interpreter_command("#!/bin/sh\r\n", q), "'/bin/sh\r' '/w/run-script'");
        assert_eq!(interpreter_command("#!bash\n", q), "'./bash' '/w/run-script'");
    }

    /// A script this process still holds open for writing — as a child that
    /// another thread forked a moment ago may — runs all the same: it is
    /// read by its interpreter, not exec'd ("Text file busy").
    #[test]
    fn a_script_open_for_writing_still_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("run-script");
        write_executable(&script, "#!/bin/sh\necho ran \"$0\"\n").unwrap();
        let _held = fs::OpenOptions::new().append(true).open(&script).unwrap();
        let out = script_command(&script, None, &VarSet::default(), tmp.path()).unwrap().output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("ran {}\n", script.display()));
    }

    /// §8.2 step 6: `sim create` freezes the config record — the commit set
    /// the binary was built from, its flags and flavor — so a later rebuild
    /// of the config, which overwrites that record, cannot take it away.
    #[test]
    fn create_freezes_the_config_record_against_rebuilds() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let cfg_path = inst.cactus_root().unwrap().join("configs/sim/cactup-config.toml");
        let with_sources = |build_id: &str, head: &str| {
            format!(
                "schema = 2\nname = \"sim\"\nflavor = \"default\"\nthornlist = \"installation-default.th\"\n\
                 machine = \"fake\"\nconfig-id = \"config-sim-1\"\nbuild-id = \"{build_id}\"\n\
                 [flags]\ndebug = true\n[sources]\ncarpetx = \"{head}\"\n"
            )
        };
        fs::write(&cfg_path, with_sources("build-sim-1", "3f2c")).unwrap();
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "ActiveThorns = \"IOUtil\"\n").unwrap();
        let sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();

        // The config is rebuilt from moved sources.
        fs::write(&cfg_path, with_sources("build-sim-2", "9a9a")).unwrap();

        let frozen = sim.frozen_config().unwrap().expect("create froze the record");
        assert_eq!(frozen.build_id, sim.meta.build_id);
        assert_eq!(frozen.build_id, "build-sim-1");
        assert!(frozen.flags.debug);
        assert_eq!(frozen.sources.unwrap().get("carpetx").map(String::as_str), Some("3f2c"));

        // A simulation from before the record was frozen reads as "none".
        fs::remove_file(sim.dir.join(".cactup/cfg/cactup-config.toml")).unwrap();
        assert!(sim.frozen_config().unwrap().is_none());
    }

    fn export_args(sim: &str, file: &Path) -> crate::args::SimExportArgs {
        crate::args::SimExportArgs {
            sim: sim.to_owned(),
            file: Some(file.to_owned()),
            describe: crate::args::SimDescribeArgs {
                force: true,
                yes: true,
                authors: vec!["A. Author".to_owned()],
                license: Some("CC-BY-4.0".to_owned()),
                // The upstreams here are local paths.
                local: true,
                ..Default::default()
            },
            trim: false,
        }
    }

    /// `sim export` (§8.9) end to end: the pins come from the build the
    /// simulation froze, the parfile's required custom knob becomes an
    /// input, its leading comment the summary and description; and sources
    /// that were dirty, or whose commit no remote has, are refused unless
    /// explicitly allowed.
    #[test]
    fn export_writes_a_sim_file_from_what_the_simulation_froze() {
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));

        // A real repo behind the install, cloned from an upstream, as a fetch leaves it.
        let upstream = tmp.path().join("upstream/carpetx");
        crate::fetch::git::testrepo::init(&upstream);
        let built = crate::fetch::git::testrepo::commit_tree(&upstream, &[("Makefile", "all:\n", false)]);
        let (branch, _) = crate::fetch::git::head_of(&upstream).unwrap();
        let url = upstream.to_string_lossy().into_owned();
        let repo_dir = inst.cactus_root().unwrap().join("repos/carpetx");
        let mut progress = prodash::tree::Root::new().add_child("test clone");
        crate::fetch::git::clone(&url, Some(&branch), &repo_dir, &mut progress).unwrap();

        let cfg_dir = inst.cactus_root().unwrap().join("configs/sim");
        let list = format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n!TARGET = $ROOT/arrangements\n!TYPE = git\n\
             !URL = {url}\n!REPO_BRANCH = {branch}\n!REPO_PATH = $2\n!CHECKOUT = CarpetX/Loop\n"
        );
        fs::write(cfg_dir.join("cactup-thornlist.src.th"), &list).unwrap();
        fs::write(cfg_dir.join("cactup-thornlist.th"), format!("{list}#DISABLED Machine/Off\n")).unwrap();
        let record = |state: &str| {
            format!(
                "schema = 2\nname = \"sim\"\nflavor = \"default\"\nthornlist = \"/x/bhns.th\"\n\
                 machine = \"fake\"\nconfig-id = \"config-sim-1\"\nbuild-id = \"build-sim-1\"\n\
                 [sources]\ncarpetx = \"{state}\"\n"
            )
        };
        let cfg_path = cfg_dir.join("cactup-config.toml");
        let parfile = tmp.path().join("bhns.par");
        fs::write(
            &parfile,
            "\n# BHNS merger, GW230529-like\n# dense output\nActiveThorns = \"IOUtil\"\n\
             K::f = \"@KNOB(kadath-initial-data)@\"\nA::b = \"@KNOB-OPTIONAL(mail, none)@ @WALLTIME_HOURS@\"\n",
        )
        .unwrap();
        let out = tmp.path().join("out.sim");
        let export = |sim: &str, args: crate::args::SimExportArgs| {
            crate::sim::export::export_from(&ctx, &inst, crate::args::SimExportArgs { sim: sim.to_owned(), ..args })
        };
        let create = |name: &'static str| {
            let req = crate::sim::CreateRequest { name, ..create_req(&parfile) };
            crate::sim::create(&ctx, &machine, &inst, &req).unwrap();
        };

        // Clean, published: exported, fully specified; but from a local
        // path, which nobody else could fetch, only with --local.
        fs::write(&cfg_path, record(&built.to_string())).unwrap();
        create("bhns");
        let mut shared = export_args("bhns", &out);
        shared.describe.local = false;
        let err = format!("{:#}", export("bhns", shared).unwrap_err());
        assert!(err.contains("carpetx: ") && err.contains("is a local path") && err.contains("--local"), "{err}");
        assert!(!out.exists(), "nothing written");
        export("bhns", export_args("bhns", &out)).unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert!(file.is_fully_specified(), "{:?}", file.unspecified());
        assert_eq!(file.sim.root, "Cactus");
        assert_eq!(file.sim.summary.as_deref(), Some("BHNS merger, GW230529-like"));
        assert_eq!(file.sim.description.as_deref(), Some("BHNS merger, GW230529-like\ndense output"));
        assert_eq!(file.thornlist.filename, "bhns.th");
        assert_eq!(file.thornlist.text, list, "the thornlist goes in verbatim");
        assert_eq!(file.repos.len(), 1);
        assert_eq!(file.repos[0].commit.as_deref(), Some(built.to_string().as_str()));
        assert_eq!(file.repos[0].git_ref.as_deref(), Some(branch.as_str()));
        let inputs: Vec<&str> = file.inputs.iter().map(|i| i.knob.as_str()).collect();
        assert_eq!(inputs, ["kadath-initial-data"], "optional and standard knobs are not inputs");
        assert_eq!(file.parfile.vars, ["WALLTIME_HOURS"]);
        let provenance = file.provenance.unwrap();
        assert_eq!(provenance.machine.as_deref(), Some("fake"));
        assert_eq!(provenance.flavor.as_deref(), Some("default"));
        assert_eq!(provenance.machine_disabled, ["Machine/Off"]);

        // Built from edited sources: refused, in the same error as the
        // local path, or marked dirty with --local.
        let shared = |sim: &str| {
            let mut args = export_args(sim, &out);
            args.describe.local = false;
            format!("{:#}", export(sim, args).unwrap_err())
        };
        fs::write(&cfg_path, record(&format!("{built}+1mod@1700"))).unwrap();
        create("dirty");
        let err = shared("dirty");
        assert!(err.starts_with("These cannot go into a shared .sim:\n  carpetx: "), "{err}");
        assert!(err.contains("\n  carpetx: uncommitted changes when the binary was built; commit them and rebuild\n"), "{err}");
        assert!(err.ends_with("\nPass --local to export for use here only."), "{err}");
        export("dirty", export_args("dirty", &out)).unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert!(file.repos[0].dirty && !file.is_fully_specified());

        // Built from a commit no remote has: refused, but with --local.
        let local = crate::fetch::git::testrepo::commit(&repo_dir, "local only");
        fs::write(&cfg_path, record(&local.to_string())).unwrap();
        create("unpushed");
        let err = shared("unpushed");
        let short = &local.to_string()[..12];
        let line = format!(
            "\n  carpetx ({short}): commit on no known remote branch or tag; push it, then run `cactup inst refetch`\n"
        );
        assert!(err.contains(&line) && !err.contains("uncommitted"), "{err}");
        export("unpushed", export_args("unpushed", &out)).unwrap();

        // A build that recorded no commit for the repo: refused once, for
        // the URL already refused (a local path); and taken with --local.
        fs::write(&cfg_path, record(&built.to_string()).replace("[sources]\ncarpetx", "[sources]\nother")).unwrap();
        create("unpinned");
        let err = shared("unpinned");
        assert!(err.contains("is a local path") && !err.contains("recorded no commit"), "{err}");
        export("unpinned", export_args("unpinned", &out)).unwrap();

        // Unpack: the thornlist comes back with its pin, the parfile verbatim.
        export("bhns", export_args("bhns", &out)).unwrap();
        let unpacked = tmp.path().join("unpacked");
        crate::sim::export::unpack(&out, &unpacked, false).unwrap();
        let list = crate::thornlist::parse(&fs::read_to_string(unpacked.join("bhns.th")).unwrap()).unwrap();
        assert_eq!(list.components()[0].commit.as_deref(), Some(built.to_string().as_str()));
        assert_eq!(fs::read_to_string(unpacked.join("bhns.par")).unwrap(), fs::read_to_string(&parfile).unwrap());
        assert!(crate::sim::export::unpack(&out, &unpacked, false).is_err(), "no silent overwrite");
        assert!(file.provenance.unwrap().extra.is_empty(), "no overrides, no key");

        // The installation's claim overrides go into the provenance, for
        // information.
        {
            let locked = inst.locked().unwrap();
            let mut meta = locked.meta().unwrap();
            for (key, kind) in [("drop max/app:incompatible-with:max/solo", "drop"), ("satisfies local:carpetx et/carpetx", "satisfies")] {
                meta.claim_overrides.insert(key.into(), crate::installation::ClaimOverride { kind: kind.into(), note: None });
            }
            locked.set_meta(&meta).unwrap();
        }
        export("bhns", export_args("bhns", &out)).unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(
            file.provenance.unwrap().extra.get("claims-overrides").map(String::as_str),
            Some("drop max/app:incompatible-with:max/solo; satisfies local:carpetx et/carpetx")
        );
    }


    /// `sim pack` (§8.9) without an installation: each repo pinned to the
    /// commit its branch names on the remote now, a repo the list already
    /// pins kept at its pin, and a remote that does not have the branch
    /// failing the whole pack.
    #[test]
    fn pack_pins_a_loose_thornlist_to_todays_tips() {
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        let mut ctx = fake_ctx(&tmp.path().join("db"));
        ctx.globals.installation = None;
        let upstream = tmp.path().join("upstream/carpetx");
        crate::fetch::git::testrepo::init(&upstream);
        let old = crate::fetch::git::testrepo::commit_tree(&upstream, &[("v", "1\n", false)]);
        let tip = crate::fetch::git::testrepo::commit_tree(&upstream, &[("v", "2\n", false)]);
        let (branch, _) = crate::fetch::git::head_of(&upstream).unwrap();
        let url = upstream.to_string_lossy().into_owned();
        let other = tmp.path().join("upstream/other");
        crate::fetch::git::testrepo::init(&other);
        crate::fetch::git::testrepo::commit_tree(&other, &[("w", "1\n", false)]);
        let other_url = other.to_string_lossy().into_owned();

        let th = tmp.path().join("bhns.th");
        let par = tmp.path().join("bhns.par");
        let section = |url: &str, branch: &str, pin: &str, checkout: &str| {
            format!("!TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = {url}\n!REPO_BRANCH = {branch}\n{pin}!CHECKOUT = {checkout}\n")
        };
        fs::write(
            &th,
            format!(
                "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n{}{}",
                section(&url, &branch, "", "CarpetX/Loop"),
                section(&other_url, &branch, &format!("!REPO_COMMIT = {old}\n"), "Other/Thorn"),
            ),
        )
        .unwrap();
        fs::write(&par, "# A test run\nActiveThorns = \"Loop\"\n").unwrap();
        let out = tmp.path().join("out.sim");
        let args = |th: &Path| crate::args::SimPackArgs {
            thornlist: th.to_owned(),
            parfile: par.clone(),
            file: Some(out.clone()),
            describe: crate::args::SimDescribeArgs { force: true, yes: true, local: true, ..Default::default() },
            trim: false,
        };
        crate::sim::export::pack(&ctx, args(&th)).unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert!(file.is_fully_specified(), "{:?}", file.unspecified());
        assert_eq!(file.sim.name, "bhns");
        assert_eq!(file.sim.summary.as_deref(), Some("A test run"));
        let commit = |repo: &str| file.repos.iter().find(|r| r.name == repo).unwrap().commit.clone().unwrap();
        assert_eq!(commit("carpetx"), tip.to_string(), "pinned to the branch's tip today");
        assert_eq!(commit("other"), old.to_string(), "a pin the list sets is kept");
        assert!(file.run.is_none());

        // An !INCLUDE is spliced in: the .sim carries the whole list.
        let part = tmp.path().join("other.part");
        fs::write(&part, section(&other_url, &branch, &format!("!REPO_COMMIT = {old}\n"), "Other/Thorn")).unwrap();
        let including = tmp.path().join("including.th");
        fs::write(
            &including,
            format!("!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n{}!INCLUDE = other.part\n", section(&url, &branch, "", "CarpetX/Loop")),
        )
        .unwrap();
        crate::sim::export::pack(&ctx, args(&including)).unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert!(!file.thornlist.text.contains("!INCLUDE"), "{}", file.thornlist.text);
        assert!(file.thornlist.text.contains("Other/Thorn"));
        assert!(file.is_fully_specified(), "{:?}", file.unspecified());

        // A branch the remote does not have fails the pack.
        let bad = tmp.path().join("bad.th");
        fs::write(&bad, format!("!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n{}", section(&url, "no-such-branch", "", "CarpetX/Loop"))).unwrap();
        let err = format!("{:#}", crate::sim::export::pack(&ctx, args(&bad)).unwrap_err());
        assert!(err.contains("carpetx") && err.contains("no-such-branch"), "{err}");
    }


    /// A loose thornlist of git repos, one section per `(url, checkout)`,
    /// and a parfile with one input, packed with `describe` over the
    /// defaults. When `pinned`, no remote is asked for a tip.
    fn pack_urls(
        tmp: &Path,
        sections: &[(&str, &str)],
        pinned: bool,
        describe: crate::args::SimDescribeArgs,
    ) -> (crate::Res<()>, PathBuf, String) {
        let mut list = "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n".to_owned();
        for (url, checkout) in sections {
            list.push_str(&section(url, checkout, pinned));
        }
        pack_list(tmp, &list, describe)
    }

    /// A pinned (when `pinned`) git section of `url` checking out `checkout`.
    fn section(url: &str, checkout: &str, pinned: bool) -> String {
        format!(
            "!TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = {url}\n!REPO_BRANCH = main\n{}!CHECKOUT = {checkout}\n",
            if pinned { format!("!REPO_COMMIT = {}\n", "a".repeat(40)) } else { String::new() }
        )
    }

    /// The thornlist `list` and a parfile with one input, packed with no
    /// installation and `describe` over the defaults; and the list back.
    /// Cactarium answers that every repo is a registered package's.
    fn pack_list(tmp: &Path, list: &str, describe: crate::args::SimDescribeArgs) -> (crate::Res<()>, PathBuf, String) {
        let (cactarium, _) = crate::sim::registered::fake::Registry { all_registered: true, ..Default::default() }.serve();
        pack_list_at(tmp, list, describe, &cactarium)
    }

    /// [`pack_list`], asking the Cactarium at `cactarium`.
    fn pack_list_at(
        tmp: &Path,
        list: &str,
        describe: crate::args::SimDescribeArgs,
        cactarium: &str,
    ) -> (crate::Res<()>, PathBuf, String) {
        let mut ctx = fake_ctx(&tmp.join("db"));
        ctx.globals.installation = None;
        // No machine: an input's download goes under the inputs-home knob.
        ctx.globals.machine = None;
        let cactarium = cactarium.to_owned();
        let inputs = tmp.join("inputs").display().to_string();
        ctx.db.update(move |d| {
            d.set_knob(crate::cactarium::URL_KNOB, cactarium);
            d.set_knob("inputs-home", inputs);
            Ok(())
        })
        .unwrap();
        let list = list.to_owned();
        let th = tmp.join("list.th");
        fs::write(&th, &list).unwrap();
        let par = tmp.join("run.par");
        fs::write(&par, "# A test run\nK::f = \"@KNOB(data)@\"\n").unwrap();
        let out = tmp.join("out.sim");
        let args = crate::args::SimPackArgs {
            thornlist: th,
            parfile: par,
            file: Some(out.clone()),
            describe: crate::args::SimDescribeArgs { force: true, yes: true, ..describe },
            trim: false,
        };
        (crate::sim::export::pack(&ctx, args), out, list)
    }

    /// §8.9: a .sim for others names no URL nobody else could fetch and no
    /// credentials. A token URL, a local path, an ssh URL with no https
    /// equivalent, one whose https asks for credentials (401), one whose
    /// https moved (301), and an input URL with a password are all refused,
    /// every one named in one error, no credential shown; an ssh URL whose
    /// https answers anonymously is written as https, in the pins and the
    /// thornlist alike, and said so.
    #[test]
    fn a_sim_for_others_names_only_urls_anyone_can_fetch() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        serve("private.share.test", Mode::Private);
        let moved_to = "https://moved.share.test/new/e.git";
        serve("moved.share.test", Mode::Moved(format!("{moved_to}/info/refs?service=git-upload-pack")));
        let public = serve("public.share.test", Mode::Public);
        let sections = [
            ("https://TOKEN123@github.com/o/a.git", "A/One"),
            ("file:///srv/b.git", "B/One"),
            ("ssh://git@home.share.test/~max/c.git", "C/One"),
            ("git@private.share.test:o/d.git", "D/One"),
            ("git@moved.share.test:o/e.git", "E/One"),
            ("git@public.share.test:o/f.git", "F/One"),
        ];
        let describe = crate::args::SimDescribeArgs {
            input_urls: vec!["data=https://max:hunter2@example.org/f.h5?download=1".to_owned()],
            ..Default::default()
        };
        let (packed, out, _) = pack_urls(tmp.path(), &sections, true, describe);
        let err = format!("{:#}", packed.unwrap_err());
        for said in [
            "a: https://***@github.com/o/a.git carries a user name or token, which must never be published",
            "b: file:///srv/b.git is a local path",
            "c: ssh://git@home.share.test/~max/c.git is an ssh URL, which needs an account on the host, and has no https equivalent",
            "d: git@private.share.test:o/d.git is an ssh URL, which needs an account on the host, and https://private.share.test/o/d.git doesn't answer",
            "fetch (answered 401 Unauthorized)",
            "e: git@moved.share.test:o/e.git is an ssh URL, and its https equivalent https://moved.share.test/o/e.git redirects to https://moved.share.test/new/e.git: the repo has moved",
            "input data: https://***@example.org/f.h5?*** carries a user name and password, which must never be published",
            "\nPass --local to export for use here only.",
        ] {
            assert!(err.contains(said), "{said:?} not in: {err}");
        }
        assert!(!err.contains("\n  f: ") && !err.contains("TOKEN123") && !err.contains("hunter2"), "{err}");
        assert!(!out.exists(), "nothing written");
        assert!(public.try_recv().is_ok(), "every https equivalent asked, for one error naming them all");

        // The one that answers, beside an https URL: written as https.
        let (packed, out, list) = pack_urls(
            tmp.path(),
            &[("git@public.share.test:o/f.git", "F/One"), ("https://public.share.test/o/g.git", "G/One")],
            true,
            Default::default(),
        );
        packed.unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        let url = |repo: &str| file.repos.iter().find(|r| r.name == repo).unwrap().url.clone();
        assert_eq!(url("f"), "https://public.share.test/o/f.git");
        assert_eq!(url("g"), "https://public.share.test/o/g.git", "an https remote that answers is kept as written");
        assert_eq!(file.thornlist.text, list.replace("git@public.share.test:o/f.git", "https://public.share.test/o/f.git"));
    }

    /// Every component's URL is judged, not one per repo name: a token in
    /// the second component of a repo is refused, and two ssh URLs that
    /// share a repo name are each written as https.
    #[test]
    fn every_url_of_a_repo_is_judged_and_rewritten() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        serve("twice.share.test", Mode::Public);
        let sections = [("https://twice.share.test/a/x.git", "A/One"), ("https://TOKEN111@github.com/b/x.git", "B/One")];
        let (packed, out, _) = pack_urls(tmp.path(), &sections, true, Default::default());
        let err = format!("{:#}", packed.unwrap_err());
        // Two sections name repo x: the one refused is told by its line.
        assert_eq!(
            err,
            "These cannot go into a shared .sim:\n  x (thornlist line 11): https://***@github.com/b/x.git carries \
             a user name or token, which must never be published; remove it from the URL\nPass --local to export for \
             use here only."
        );
        assert!(!out.exists());

        let sections = [("git@twice.share.test:a/x.git", "A/One"), ("git@twice.share.test:b/x.git", "B/One")];
        let (packed, out, list) = pack_urls(tmp.path(), &sections, true, Default::default());
        packed.unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        let want = list
            .replace("git@twice.share.test:a/x.git", "https://twice.share.test/a/x.git")
            .replace("git@twice.share.test:b/x.git", "https://twice.share.test/b/x.git");
        assert_eq!(file.thornlist.text, want);
        assert_eq!(file.repos[0].url, "https://twice.share.test/a/x.git");
    }

    /// An ssh URL that answers as https but that no `!URL` line spells out
    /// (built from a `!DEFINE`) cannot be rewritten: the parse-back check
    /// refuses it, naming the checkout, rather than write a list that still
    /// fetches over ssh.
    #[test]
    fn an_ssh_url_built_from_a_define_is_refused_not_left_as_ssh() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        let tmp = tempfile::tempdir().unwrap();
        serve("defined.share.test", Mode::Public);
        let list = format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n!DEFINE GH = git@defined.share.test:o\n{}",
            section("$GH/y.git", "Y/One", true)
        );
        let (packed, out, _) = pack_list(tmp.path(), &list, Default::default());
        let err = format!("{:#}", packed.unwrap_err());
        assert!(err.starts_with("No !URL line to rewrite as https for these ssh URLs:\n"), "{err}");
        assert!(err.contains("\n  Y/One: git@defined.share.test:o/y.git (as https://defined.share.test/o/y.git)\n"), "{err}");
        assert!(!out.exists());

        // A template whose host is a variable: the same refusal, not a
        // rewrite that lowercases the variable out of existence.
        let list = format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n!DEFINE GH = defined.share.test\n{}",
            section("git@$GH:o/$1.git", "Y/One", true)
        );
        let (packed, out, _) = pack_list(tmp.path(), &list, Default::default());
        let err = format!("{:#}", packed.unwrap_err());
        assert!(err.contains("\n  Y/One: git@defined.share.test:o/Y.git (as https://defined.share.test/o/Y.git)\n"), "{err}");
        assert!(!out.exists());
    }

    /// Credentials in what the thornlist fetches are refused, each named:
    /// a `!AUTH_URL`, a quoted URL (refused for its quotes, as cactup would
    /// fetch them as part of it), its token not shown. Those nothing fetches
    /// (a comment, an unused `!DEFINE`, an overridden `!URL`) are hidden in
    /// the .sim, which is written. The anonymous logins of
    /// `!ANON_USER`/`!ANON_PASS` are neither.
    #[test]
    fn credentials_in_the_thornlist_are_refused_where_fetched_and_hidden_elsewhere() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        serve("clean.share.test", Mode::Public);
        let unused = "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n!DEFINE OLD = https://me:TOKEN2@example.org/x\n\
                      # old: !URL = https://TOKEN3@github.com/o/a.git\n# or git:TOKEN7@github.com:o/a.git\n";
        let svn = "!TARGET = $ROOT\n!TYPE = svn\n!URL = https://svn.example.org/d/trunk\n!ANON_USER = anonymous\n\
                   !ANON_PASS = anonymous\n!CHECKOUT = D/One\n";
        let fetched = format!(
            "{unused}!TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = https://clean.share.test/o/b.git\n\
             !AUTH_URL = https://me:TOKEN5@github.com/o/b.git\n!REPO_COMMIT = {c}\n!CHECKOUT = B/One\n\
             !TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = \"https://TOKEN6@github.com/o/c.git\"\n\
             !REPO_COMMIT = {c}\n!CHECKOUT = C/One\n{svn}",
            c = "a".repeat(40)
        );
        let (packed, out, _) = pack_list(tmp.path(), &fetched, Default::default());
        let err = format!("{:#}", packed.unwrap_err());
        for said in [
            "\n  b (its !AUTH_URL): https://***@github.com/o/b.git carries a user name and password",
            // Named without the quote the parser leaves on the name.
            "\n  c: https://***@github.com/o/c.git is written in quotes; remove them\n",
        ] {
            assert!(err.contains(said), "{said:?} not in: {err}");
        }
        assert!(!err.contains("TOKEN") && !err.contains("anonymous") && !err.contains("\n  d:"), "{err}");
        assert!(!err.contains("example.org/x") && !err.contains("o/a.git"), "nothing fetches those: {err}");
        assert!(!out.exists());

        let overridden = format!(
            "{unused}!TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = https://TOKEN4@github.com/o/b.git\n\
             !URL = https://clean.share.test/o/b.git\n!REPO_COMMIT = {c}\n!ANON_USER = anonymous\n\
             !ANON_PASS = anonymous\n!CHECKOUT = B/One\n",
            c = "a".repeat(40)
        );
        let (packed, out, list) = pack_list(tmp.path(), &overridden, Default::default());
        packed.unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        let want = list
            .replace("me:TOKEN2", "***")
            .replace("TOKEN3", "***")
            .replace("git:TOKEN7", "git:***")
            .replace("TOKEN4", "***");
        assert_eq!(file.thornlist.text, want);
        assert!(!fs::read_to_string(&out).unwrap().contains("TOKEN"));
    }

    /// `sim pack` without an installation asks the tips of the rewritten
    /// https URL, never of the ssh one (which would use the user's keys),
    /// and pins the tip it gets.
    #[test]
    fn pack_asks_tips_of_the_https_url_an_ssh_remote_is_written_as() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        serve("tipped.share.test", Mode::Public);
        // The tips are asked of a local repo standing in for the https URL.
        let upstream = tmp.path().join("upstream/r");
        crate::fetch::git::testrepo::init(&upstream);
        let tip = crate::fetch::git::testrepo::commit_tree(&upstream, &[("v", "1\n", false)]);
        let (branch, _) = crate::fetch::git::head_of(&upstream).unwrap();
        crate::fetch::git::ASK_ROUTES
            .lock()
            .unwrap()
            .insert("https://tipped.share.test/o/r.git".to_owned(), upstream.to_string_lossy().into_owned());
        let list = format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n!TARGET = $ROOT/arrangements\n!TYPE = git\n\
             !URL = git@tipped.share.test:o/r.git\n!REPO_BRANCH = {branch}\n!CHECKOUT = R/One\n"
        );
        let (packed, out, _) = pack_list(tmp.path(), &list, Default::default());
        packed.unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(file.repos[0].url, "https://tipped.share.test/o/r.git");
        assert_eq!(file.repos[0].commit.as_deref(), Some(tip.to_string().as_str()));
        let asked = crate::fetch::git::ASKED.lock().unwrap().clone();
        assert!(asked.iter().any(|u| u == "https://tipped.share.test/o/r.git"), "{asked:?}");
        assert!(!asked.iter().any(|u| u.contains("git@tipped.share.test")), "{asked:?}");
    }

    /// A URL refused offline fails before any remote is asked for its tip:
    /// a pack of unpinned repos, one with a token in its URL, asks nothing
    /// but the https URL of its ssh remote (named in the same error when it
    /// does not answer).
    #[test]
    fn a_url_refused_offline_fails_before_any_tip_is_asked() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        let tmp = tempfile::tempdir().unwrap();
        serve("private.offline.test", Mode::Private);
        serve("tips.offline.test", Mode::Public);
        let sections = [
            ("https://TOKEN123@tips.offline.test/o/a.git", "A/One"),
            ("https://tips.offline.test/o/b.git", "B/One"),
            ("git@private.offline.test:o/c.git", "C/One"),
        ];
        let (packed, out, _) = pack_urls(tmp.path(), &sections, false, Default::default());
        let err = format!("{:#}", packed.unwrap_err());
        assert!(err.contains("a: https://***@tips.offline.test/o/a.git carries a user name or token"), "{err}");
        assert!(err.contains("c: git@private.offline.test:o/c.git is an ssh URL") && err.contains("401"), "{err}");
        assert!(!err.contains("TOKEN123") && !out.exists(), "{err}");
        let asked = crate::fetch::git::ASKED.lock().unwrap().clone();
        assert!(!asked.iter().any(|u| u.contains(".offline.test")), "tips asked: {asked:?}");
        let probed = crate::fetch::anonymous::PROBED.lock().unwrap().clone();
        assert!(probed.iter().any(|u| u == "https://private.offline.test/o/c.git"), "{probed:?}");
    }

    /// With --local, the .sim is for use here: every URL goes in as it is,
    /// and nothing is asked over the network.
    #[test]
    fn a_local_sim_keeps_every_url_and_asks_nothing() {
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        let sections = [
            ("https://TOKEN123@github.com/o/a.git", "A/One"),
            ("file:///srv/b.git", "B/One"),
            ("git@unasked.share.test:o/c.git", "C/One"),
        ];
        let describe = crate::args::SimDescribeArgs { local: true, ..Default::default() };
        let (packed, out, list) = pack_urls(tmp.path(), &sections, true, describe);
        packed.unwrap();
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(file.thornlist.text, list);
        let urls: Vec<&str> = file.repos.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(urls, sections.map(|(url, _)| url));
        let probed = crate::fetch::anonymous::PROBED.lock().unwrap().clone();
        assert!(!probed.iter().any(|u| u.contains("unasked.share.test")), "{probed:?}");
    }

    /// A download section of `url` fetching `file`, pinned by `sha256` if given.
    fn download(url: &str, file: &str, sha256: Option<&str>) -> String {
        let pin = sha256.map(|h| format!("!CHECKSUM_SHA256 = {h}\n")).unwrap_or_default();
        format!("!TARGET = $ROOT/dl\n!TYPE = https\n!URL = {url}\n{pin}!CHECKOUT = {file}\n")
    }

    /// The thornlist the registry tests pack: git repos on a host that
    /// answers anonymously, each pinned, with `more` after them.
    fn registry_list(repos: &[&str], more: &str) -> String {
        let mut list = "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n".to_owned();
        for repo in repos {
            list.push_str(&section(&format!("https://reg.share.test/o/{repo}.git"), &format!("{}/One", repo.to_uppercase()), true));
        }
        list + more
    }

    /// §8.9: a .sim for others pins only what Cactarium vouches for. Its
    /// URLs pass, but a repo no registered package has, downloads not
    /// approved (never submitted, awaiting review, rejected), a download
    /// with no hash and an ignore component are each refused, in one error
    /// with the URL refused beside them, a line each. Cactarium is asked once,
    /// never about a refused URL.
    #[test]
    fn a_shared_sim_pins_only_registered_packages_and_reviewed_downloads() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::{paths, Registry};
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let sha = "c".repeat(64);
        let registry = Registry {
            packages: vec![
                ("https://reg.share.test/o/a.git".into(), "et/a".into(), Some("1.2.0".into())),
                ("https://reg.share.test/o/b.git".into(), "et/b".into(), None),
            ],
            downloads: vec![
                ("https://dl.share.test/d.tgz".into(), "approved".into()),
                ("https://dl.share.test/e.tgz".into(), "pending".into()),
                ("https://dl.share.test/r.tgz".into(), "rejected".into()),
                ("https://dl.share.test/v.tgz".into(), "pending".into()),
                ("https://dl.share.test/w.tgz".into(), "pending".into()),
            ],
            checks: vec![
                ("/v.tgz".into(), "failed".into(), Some("the server answered 404 Not Found".into())),
                ("/w.tgz".into(), "fetching".into(), None),
            ],
            ..Default::default()
        };
        let (cactarium, log) = registry.serve();
        let bad = [
            download("https://dl.share.test/e.tgz", "e.tgz", Some(&sha)),
            download("https://dl.share.test/f.tgz", "f.tgz", Some(&sha)),
            download("https://dl.share.test/r.tgz", "r.tgz", Some(&sha)),
            download("https://dl.share.test/v.tgz", "v.tgz", Some(&sha)),
            download("https://dl.share.test/w.tgz", "w.tgz", Some(&sha)),
            download("https://dl.share.test/g.tgz", "g.tgz", None),
            "!TARGET = $ROOT/arrangements\n!TYPE = ignore\n!CHECKOUT = Private/Thorn\n".to_owned(),
            section("https://TOKEN9@reg.share.test/o/t.git", "T/One", true),
            download("https://dl.share.test/s.tgz?token=TOKEN8", "s.tgz", Some(&sha)),
        ]
        .concat();
        let good = download("https://dl.share.test/d.tgz", "d.tgz", Some(&sha));
        let list = registry_list(&["a", "b", "c"], &format!("{good}{bad}"));
        let (packed, out, _) = pack_list_at(tmp.path(), &list, Default::default(), &cactarium);
        let err = format!("{:#}", packed.unwrap_err());
        assert_eq!(
            err,
            "These cannot go into a shared .sim:\n  \
             t: https://***@reg.share.test/o/t.git carries a user name or token, which must never be published; remove it from the URL\n  \
             s.tgz: https://dl.share.test/s.tgz?*** carries `token` in its query, which must never be published; remove it from the URL\n  \
             Private/Thorn: an ignore component, which nobody else can fetch; put it in a repo and register that with Cactarium\n  \
             g.tgz: download with no hash; add !CHECKSUM_SHA256 to the thornlist\n  \
             c: no registered package has this repo; register it with `cactup package init c --publish`\n  \
             e.tgz: download awaiting verification and review by Cactarium\n  \
             f.tgz: download not reviewed by Cactarium; submit it with `cactup download submit https://dl.share.test/f.tgz`\n  \
             r.tgz: download rejected by Cactarium\n  \
             v.tgz: Cactarium could not verify https://dl.share.test/v.tgz: the server answered 404 Not Found; resubmit it with \
             `cactup download submit https://dl.share.test/v.tgz`\n  \
             w.tgz: download being verified by Cactarium\n\
             Pass --local to export for use here only."
        );
        assert!(!out.exists(), "nothing written");
        assert_eq!(paths(&log), ["/api/v1/lookup"], "one lookup");
        let asked = log.lock().unwrap()[0].1.clone();
        assert!(!asked.contains("TOKEN") && !asked.contains("t.git") && !asked.contains("s.tgz"), "a refused URL never leaves: {asked}");
        assert!(asked.contains("o/c.git") && asked.contains("e.tgz"), "{asked}");

        // A repo whose URL its probe refuses is named for that alone.
        serve("private.reg.test", Mode::Private);
        let list = format!("{}{}", registry_list(&["a"], ""), section("git@private.reg.test:o/p.git", "P/One", true));
        let (packed, _, _) = pack_list_at(tmp.path(), &list, Default::default(), &cactarium);
        let err = format!("{:#}", packed.unwrap_err());
        assert!(err.contains("\n  p: git@private.reg.test:o/p.git is an ssh URL"), "{err}");
        assert_eq!(err.matches("\n  p: ").count(), 1, "{err}");
    }

    /// Artifacts are fully specified (Max's decision 5): an svn, cvs or hg
    /// repo, which no commit pins, and several downloads from one URL,
    /// which no hash pins, are refused in a shared .sim, each a line of the
    /// one error; with --local they go in unpinned.
    #[test]
    fn a_shared_sim_refuses_repos_nothing_pins() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::Registry;
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let (cactarium, _) = Registry { all_registered: true, ..Default::default() }.serve();
        let more = "!TARGET = $ROOT/arrangements\n!TYPE = svn\n!URL = https://svn.share.test/s/$2/trunk\n!CHECKOUT = S/One\n\
                    !TARGET = $ROOT/arrangements\n!TYPE = cvs\n!URL = :pserver:anonymous@cvs.share.test:/cvsroot\n!CHECKOUT = V/One\n\
                    !TARGET = $ROOT/arrangements\n!TYPE = hg\n!URL = https://hg.share.test/h\n!CHECKOUT = H/One\n\
                    !TARGET = $ROOT/dl\n!TYPE = https\n!URL = https://dl.share.test/many\n!CHECKOUT = a.tgz b.tgz\n";
        let list = registry_list(&["a"], more);
        let (packed, out, _) = pack_list_at(tmp.path(), &list, Default::default(), &cactarium);
        let err = format!("{:#}", packed.unwrap_err());
        for said in [
            "\n  trunk: svn repos cannot be pinned; move it to git, or to a download pinned by !CHECKSUM_SHA256\n",
            "\n  cvsroot: cvs repos cannot be pinned; move it to git, or to a download pinned by !CHECKSUM_SHA256\n",
            "\n  h: hg repos cannot be pinned; move it to git, or to a download pinned by !CHECKSUM_SHA256\n",
            "\n  many: several downloads from one URL, which no hash can pin; give each its own section with !CHECKSUM_SHA256\n",
        ] {
            assert!(err.contains(said), "{said:?} not in: {err}");
        }
        assert!(err.ends_with("\nPass --local to export for use here only."), "{err}");
        assert!(!out.exists());
        let describe = crate::args::SimDescribeArgs { local: true, ..Default::default() };
        let (packed, _, _) = pack_list_at(tmp.path(), &list, describe, &cactarium);
        packed.unwrap_or_else(|e| panic!("{e:#}"));
    }

    /// A lookup that fails is one line of the error, beside everything else
    /// refused: a Cactarium that cannot be reached, and one that answers 500.
    #[test]
    fn a_failed_lookup_keeps_the_other_refusals() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::Registry;
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let list = registry_list(&["a"], &section("https://TOKEN9@reg.share.test/o/t.git", "T/One", true));
        let (failing, _) = Registry { fail_lookup: true, ..Default::default() }.serve();
        for (cactarium, why) in [
            ("http://127.0.0.1:9".to_owned(), "Cannot ask Cactarium what each pin is: "),
            (failing, "Cannot ask Cactarium what each pin is: database is locked\n"),
        ] {
            let (packed, out, _) = pack_list_at(tmp.path(), &list, Default::default(), &cactarium);
            let err = format!("{:#}", packed.unwrap_err());
            assert!(err.contains("\n  t: https://***@reg.share.test/o/t.git carries a user name or token"), "{err}");
            assert!(err.contains(&format!("\n  {why}")), "{why:?} not in: {err}");
            assert!(err.ends_with("\nPass --local to export for use here only."), "{err}");
            assert!(!out.exists());
        }
    }

    /// A pack's `!REPO_COMMIT` that the package's repo lacks (no remote has
    /// it, as Cactarium says) is refused, with the way past.
    #[test]
    fn a_pinned_commit_the_registered_repo_lacks_is_refused() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::Registry;
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let registry = Registry {
            all_registered: true,
            commit_unknown: vec!["https://reg.share.test/o/b.git".into()],
            ..Default::default()
        };
        let (cactarium, _) = registry.serve();
        let (packed, _, _) = pack_list_at(tmp.path(), &registry_list(&["a", "b"], ""), Default::default(), &cactarium);
        let err = format!("{:#}", packed.unwrap_err());
        assert_eq!(
            err,
            format!(
                "These cannot go into a shared .sim:\n  b ({}): commit not in the repo of et/b; push it, or pin a pushed commit\n\
                 Pass --local to export for use here only.",
                "a".repeat(12)
            )
        );
    }

    /// A download, or an input's, on a private address is refused: nobody
    /// outside could fetch it.
    #[test]
    fn a_download_on_a_private_address_is_refused() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::Registry;
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let (cactarium, log) = Registry { all_registered: true, ..Default::default() }.serve();
        let list = registry_list(&["a"], &download("http://127.0.0.1:18777/data.bin", "data.bin", Some(&"c".repeat(64))));
        let describe = crate::args::SimDescribeArgs {
            input_urls: vec!["data=http://10.1.2.3/id.h5".to_owned()],
            ..Default::default()
        };
        let (packed, _, _) = pack_list_at(tmp.path(), &list, describe, &cactarium);
        let err = format!("{:#}", packed.unwrap_err());
        for line in [
            "\n  data.bin: http://127.0.0.1:18777/data.bin is on 127.0.0.1, which is not a public address, so nobody outside your network can fetch it; publish it on a public host\n",
            "\n  input data: http://10.1.2.3/id.h5 is on 10.1.2.3, which is not a public address",
        ] {
            assert!(err.contains(line), "{line:?} not in: {err}");
        }
        // Refused, so never sent to Cactarium, and said once.
        assert_eq!(err.matches("data.bin").count(), 2, "{err}");
        let asked: Vec<String> = log.lock().unwrap().iter().map(|(_, body)| body.clone()).collect();
        assert!(asked.iter().any(|b| b.contains("o/a.git")), "the rest is asked: {asked:?}");
        assert!(!asked.iter().any(|b| b.contains("18777") || b.contains("10.1.2.3")), "{asked:?}");
    }

    /// RepoPin.cactarium: a git pin of a registered package is labeled
    /// `owner/pkg@<version>` when a version froze its commit, else bare; a
    /// download and a repo with no package are not. The labels need no newer
    /// format: the .sim stays at format 1.
    #[test]
    fn a_shared_sim_labels_each_pin_with_its_package() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::Registry;
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let sha = "c".repeat(64);
        let registry = Registry {
            packages: vec![
                ("https://reg.share.test/o/a.git".into(), "et/a".into(), Some("1.2.0".into())),
                ("https://reg.share.test/o/b.git".into(), "et/b".into(), None),
                ("https://reg.share.test/o/m.git".into(), "et/m".into(), Some("mp:2.0.0".into())),
            ],
            downloads: vec![("https://dl.share.test/d.tgz".into(), "approved".into())],
            ..Default::default()
        };
        let (cactarium, _) = registry.serve();
        let list = registry_list(&["a", "b", "m"], &download("https://dl.share.test/d.tgz", "d.tgz", Some(&sha)));
        let (packed, out, _) = pack_list_at(tmp.path(), &list, Default::default(), &cactarium);
        packed.unwrap_or_else(|e| panic!("{e:#}"));
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.starts_with("format = 1\n"), "{text}");
        let file = SimFile::from_toml(&text).unwrap();
        let label = |repo: &str| file.repos.iter().find(|r| r.name == repo).unwrap().cactarium.as_ref().map(ToString::to_string);
        assert_eq!(label("a").as_deref(), Some("et/a@1.2.0"));
        assert_eq!(label("b").as_deref(), Some("et/b"));
        assert_eq!(label("m").as_deref(), Some("et/m@mp:2.0.0"));
        assert_eq!(label("d.tgz"), None);
        assert!(file.is_fully_specified(), "{:?}", file.unspecified());
    }

    /// With --local, nothing of that is refused or asked: the .sim is for
    /// use here, every pin unlabeled.
    #[test]
    fn a_local_sim_passes_every_check_and_asks_cactarium_nothing() {
        use crate::sim::registered::fake::{paths, Registry};
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        let (cactarium, log) = Registry::default().serve();
        let more = [
            download("https://dl.share.test/f.tgz", "f.tgz", Some(&"c".repeat(64))),
            download("https://dl.share.test/g.tgz", "g.tgz", None),
            "!TARGET = $ROOT/arrangements\n!TYPE = ignore\n!CHECKOUT = Private/Thorn\n".to_owned(),
            section("https://TOKEN9@unasked.share.test/o/t.git", "T/One", true),
        ]
        .concat();
        let list = registry_list(&["c"], &more);
        let describe = crate::args::SimDescribeArgs { local: true, ..Default::default() };
        let (packed, out, _) = pack_list_at(tmp.path(), &list, describe, &cactarium);
        packed.unwrap_or_else(|e| panic!("{e:#}"));
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert!(file.repos.iter().all(|r| r.cactarium.is_none()));
        assert!(paths(&log).is_empty(), "{:?}", paths(&log));
    }

    /// An input's download (given with --input-url) goes through the same
    /// review once its sha256 is known: refused when Cactarium has not
    /// approved it, written when it has.
    #[test]
    fn an_inputs_download_must_be_reviewed_too() {
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::Registry;
        use cactup_ecosystem_common::sim::SimFile;
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let list = registry_list(&["a"], "");
        let input = |review: Option<&str>| {
            let registry = Registry {
                all_registered: true,
                files: vec![("/id.h5".into(), b"initial data\n".to_vec())],
                ..Default::default()
            };
            let (cactarium, log) = registry.serve();
            let url = format!("{cactarium}/id.h5");
            // Approved downloads are matched by URL, so the review needs the port.
            let (cactarium, log) = match review {
                None => (cactarium, log),
                Some(review) => {
                    let registry = Registry {
                        all_registered: true,
                        downloads: vec![(url.clone(), review.to_owned())],
                        ..Default::default()
                    };
                    let (lookup, log) = registry.serve();
                    (lookup, log)
                }
            };
            let describe = crate::args::SimDescribeArgs { input_urls: vec![format!("data={url}")], ..Default::default() };
            let (packed, out, _) = pack_list_at(tmp.path(), &list, describe, &cactarium);
            (packed, out, url, log)
        };
        let (packed, out, url, _) = input(None);
        let err = format!("{:#}", packed.unwrap_err());
        assert_eq!(
            err,
            format!(
                "These cannot go into a shared .sim:\n  input data: download not reviewed by Cactarium; submit it with \
                 `cactup download submit {url}`\nPass --local to export for use here only."
            )
        );
        assert!(!out.exists());
        let (packed, out, url, log) = input(Some("approved"));
        packed.unwrap_or_else(|e| panic!("{e:#}"));
        let file = SimFile::from_toml(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(file.inputs[0].url.as_deref(), Some(url.as_str()));
        let asked = log.lock().unwrap().last().unwrap().1.clone();
        let copy = tmp.path().join("id.h5");
        fs::write(&copy, "initial data\n").unwrap();
        let sha = crate::update::sha256_hex(&copy).unwrap();
        assert!(asked.contains(&format!("\"sha256\":\"{sha}\"")), "{asked}");
    }

    /// Ctrl-C while Cactarium is being asked (and never answers) fails the
    /// export at once. The interrupt flag is the process's: run in a child
    /// of its own.
    #[test]
    fn an_interrupt_while_asking_cactarium_fails_the_export_at_once() {
        if std::env::var_os("CACTUP_TEST_LOOKUP_INTERRUPT").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["sim::start::tests::an_interrupt_while_asking_cactarium_fails_the_export_at_once", "--exact", "--test-threads=1"])
                .env("CACTUP_TEST_LOOKUP_INTERRUPT", "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        use crate::fetch::anonymous::testserver::{serve, Mode};
        use crate::sim::registered::fake::{paths, Registry};
        let tmp = tempfile::tempdir().unwrap();
        serve("reg.share.test", Mode::Public);
        let (cactarium, log) =
            Registry { all_registered: true, delay: std::time::Duration::from_secs(60), ..Default::default() }.serve();
        let root = tmp.path().to_owned();
        let packing = std::thread::spawn(move || {
            let (packed, out, _) = pack_list_at(&root, &registry_list(&["a"], ""), Default::default(), &cactarium);
            (packed, out, std::time::Instant::now())
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !paths(&log).iter().any(|p| p == "/api/v1/lookup") {
            assert!(std::time::Instant::now() < deadline, "Cactarium was never asked");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        gix::interrupt::IS_INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
        let interrupted = std::time::Instant::now();
        let (packed, out, returned) = packing.join().unwrap();
        let err = format!("{:#}", packed.unwrap_err());
        assert!(err.contains("Interrupted"), "{err}");
        assert!(!out.exists());
        let took = returned.duration_since(interrupted);
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    /// Ctrl-C while an ssh remote's https equivalent is being asked (and
    /// never answers) fails the export at once. The interrupt flag is the
    /// process's: run in a child of its own.
    #[test]
    fn an_interrupt_while_asking_https_fails_the_export_at_once() {
        if std::env::var_os("CACTUP_TEST_SHARE_INTERRUPT").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["sim::start::tests::an_interrupt_while_asking_https_fails_the_export_at_once", "--exact", "--test-threads=1"])
                .env("CACTUP_TEST_SHARE_INTERRUPT", "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        use crate::fetch::anonymous::testserver::{serve, Mode};
        let tmp = tempfile::tempdir().unwrap();
        let asked = serve("silent.share.test", Mode::Silent);
        let root = tmp.path().to_owned();
        let packing = std::thread::spawn(move || {
            let (packed, out, _) = pack_urls(&root, &[("git@silent.share.test:o/s.git", "S/One")], true, Default::default());
            (packed, out, std::time::Instant::now())
        });
        asked.recv_timeout(std::time::Duration::from_secs(10)).expect("the https URL was asked");
        gix::interrupt::IS_INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
        let interrupted = std::time::Instant::now();
        let (packed, out, returned) = packing.join().unwrap();
        let err = format!("{:#}", packed.unwrap_err());
        assert!(err.contains("Interrupted"), "{err}");
        assert!(!out.exists());
        let took = returned.duration_since(interrupted);
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    /// §5.1: a simulation's own knob values outrank the global ones in what
    /// its restarts freeze — the parfile's input is the simulation's, set by
    /// `cactup import` — while the global knob itself is left alone.
    #[test]
    fn a_simulations_own_knobs_outrank_the_global_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "K::f = \"@KNOB(kadath-initial-data)@\"\n").unwrap();
        let mut sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        ctx.db
            .update(|db| {
                db.set_knob("kadath-initial-data", "/global/id.info".to_owned());
                Ok(())
            })
            .unwrap();
        sim.set_knobs([("kadath-initial-data".to_owned(), "/sim/id.info".to_owned())].into_iter().collect()).unwrap();
        let sim = crate::sim::Simulation::open("bbh", &sim.dir).unwrap();
        assert_eq!(sim.meta.knobs["kadath-initial-data"], "/sim/id.info", "stored with the simulation");

        let db = ctx.db.read().unwrap();
        submit_impl(&inst, &machine, &db, &sim, &start_args("bbh", "1:00:00"), false, Some("testhost")).unwrap();
        let id = *restart::list_ids(&sim.dir).unwrap().last().unwrap();
        let r = Restart::load(&sim.dir, id).unwrap();
        assert_eq!(r.meta.knobs["kadath-initial-data"], "/sim/id.info");
        assert_eq!(ctx.db.read().unwrap().knob("kadath-initial-data"), Some("/global/id.info"), "the global knob is untouched");
    }

    /// The allocation a restart freezes, as `@KNOB(allocation)@` reads it
    /// and as the record keeps it (§5.1): the command line (`-a`, shorthand
    /// for `-K allocation=`) over the simulation's own knob over the global
    /// one. No `@ALLOCATION@` variable is frozen.
    #[test]
    fn the_allocation_is_the_command_line_then_the_sim_then_the_global_knob() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "A::b = 1\n").unwrap();
        let mut sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        ctx.db
            .update(|db| {
                db.set_knob("allocation", "global_acct".to_owned());
                Ok(())
            })
            .unwrap();
        let frozen = |argv: &[&str], sim: &crate::sim::Simulation| {
            let mut db = ctx.db.read().unwrap();
            db.apply_overlay(&<crate::args::Args as clap::Parser>::try_parse_from(argv).unwrap().knob_overlay().unwrap());
            submit_impl(&inst, &machine, &db, sim, &start_args("bbh", "1:00:00"), false, Some("testhost")).unwrap();
            let id = *restart::list_ids(&sim.dir).unwrap().last().unwrap();
            let meta = Restart::load(&sim.dir, id).unwrap().meta;
            assert!(!meta.vars.contains_key("ALLOCATION"), "{:?}", meta.vars);
            (meta.knobs.get("allocation").cloned().unwrap_or_default(), meta.allocation.unwrap_or_default())
        };
        let plain = ["cactup", "sim", "submit", "bbh"];
        let with_a = ["cactup", "sim", "submit", "bbh", "-a", "cli_acct"];
        let with_k = ["cactup", "-K", "allocation=cli_acct", "sim", "submit", "bbh"];
        let all = |a: &str| (a.to_owned(), a.to_owned());

        assert_eq!(frozen(&plain, &sim), all("global_acct"), "the global knob alone");
        assert_eq!(frozen(&with_a, &sim), all("cli_acct"), "-a over the global knob");
        sim.set_knobs([("allocation".to_owned(), "sim_acct".to_owned())].into_iter().collect()).unwrap();
        let sim = crate::sim::Simulation::open("bbh", &sim.dir).unwrap();
        assert_eq!(frozen(&plain, &sim), all("sim_acct"), "the simulation's own over the global knob");
        assert_eq!(frozen(&with_a, &sim), all("cli_acct"), "-a over the simulation's own");
        assert_eq!(frozen(&with_k, &sim), all("cli_acct"), "-K allocation= the same");
    }

    /// `cactup import x.sim --submit --allocation acct` on a machine that
    /// requires an account: import's --allocation joins the knob overlay as
    /// main installs it (`Args::knob_overlay`, through `Commands::topology`),
    /// and the `sim submit` import starts renders it into the account line.
    /// Without it the same submit refuses.
    #[test]
    fn imports_allocation_reaches_the_account_line() {
        use crate::args::{Args, Commands, SimCommand};
        use cactup_ecosystem_common::sim::{Parfile, ParfileKind, SimFile, SimMeta, ThornlistText};
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        fs::write(
            machine.dir.join("submitscripts/default.sh"),
            "#!/bin/sh\n#PBS -A @KNOB(allocation)@\nexec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ \
             --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@\n",
        )
        .unwrap();
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "A::b = 1\n").unwrap();
        let sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        let sim_file = SimFile {
            format: cactup_ecosystem_common::SIM_FORMAT,
            sim: SimMeta {
                name: "bbh".into(),
                summary: None,
                description: None,
                authors: vec![],
                license: None,
                contact: None,
                cactarium: None,
                root: "Cactus".into(),
            },
            thornlist: ThornlistText { filename: "bbh.th".into(), text: String::new(), untracked: vec![] },
            parfile: Parfile { filename: "bbh.par".into(), kind: ParfileKind::Par, vars: vec![], text: String::new() },
            inputs: vec![],
            repos: vec![],
            run: None,
            provenance: None,
        };
        // What main does with the command line, then what import does.
        let import = |argv: &[&str]| {
            let args = <Args as clap::Parser>::try_parse_from(argv).unwrap();
            let mut db = ctx.db.read().unwrap();
            db.apply_overlay(&args.knob_overlay().unwrap());
            let Commands::Import(import) = args.command else { panic!("not an import") };
            let Commands::Sim(SimCommand::Submit(start)) =
                crate::commands::import::started_command(&sim_file, &import, "bbh").unwrap()
            else {
                panic!("not a sim submit")
            };
            submit_impl(&inst, &machine, &db, &sim, &start, false, Some("testhost"))
        };

        let err = import(&["cactup", "import", "bbh.sim", "--submit"]).unwrap_err();
        assert!(format!("{err:#}").contains("pass -a VALUE or -K allocation=VALUE"), "{err:#}");
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty(), "the refusal left nothing");

        import(&["cactup", "import", "bbh.sim", "--submit", "--allocation", "acct"]).unwrap();
        let id = *restart::list_ids(&sim.dir).unwrap().last().unwrap();
        let script = fs::read_to_string(restart::restart_dir(&sim.dir, id).join(".cactup/submit-script")).unwrap();
        assert!(script.lines().any(|l| l == "#PBS -A acct"), "{script}");
    }

    /// The overlay is the one way `-a` reaches a command: a flag it never
    /// saw is refused rather than silently dropped.
    #[test]
    fn an_allocation_flag_the_overlay_never_saw_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = fake_machine(&tmp.path().join("mdb-fake"));
        let inst = fake_installation(&tmp.path().join("inst"));
        let ctx = fake_ctx(&tmp.path().join("db"));
        let parfile = tmp.path().join("bbh.par");
        fs::write(&parfile, "A::b = 1\n").unwrap();
        let sim = crate::sim::create(&ctx, &machine, &inst, &create_req(&parfile)).unwrap();
        let mut args = start_args("bbh", "1:00:00");
        args.topology.allocation = Some("acct".to_owned());
        let db = ctx.db.read().unwrap();
        let err = submit_impl(&inst, &machine, &db, &sim, &args, false, Some("testhost")).unwrap_err();
        assert!(format!("{err:#}").contains("--allocation acct did not reach the allocation knob"), "{err:#}");
        assert!(restart::list_ids(&sim.dir).unwrap().is_empty());
    }

    /// The account directive of a scheduler header line (`#SBATCH -A x`,
    /// `#SBATCH --account=x`, `#PBS -A x`), as its value — `Some("")` when
    /// the directive is there with nothing after it.
    fn account_directive(line: &str) -> Option<String> {
        let line = line.trim();
        if !line.starts_with("#SBATCH") && !line.starts_with("#PBS") {
            return None;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        tokens.iter().enumerate().find_map(|(i, t)| match *t {
            "-A" | "--account" => Some(tokens.get(i + 1).copied().unwrap_or("").to_owned()),
            _ => t.strip_prefix("--account=").map(str::to_owned),
        })
    }

    /// A variable set broad enough for every in-repo submit and build-submit
    /// script, and the runscripts that pass an allocation to `srun`, on
    /// `queue`, with `db`'s knobs: the snapshot, as the submit paths bind
    /// it.
    fn sweep_vars(machine: &Machine, queue: &str, db: &Database) -> VarSet {
        let mut v = VarSet::new();
        vars::set_machine_vars(&mut v, machine, queue, None).unwrap();
        for (var, n) in [
            ("NODES", 1u64), ("TASKS", 1), ("TASKS_PER_NODE", 1), ("CPUS_PER_TASK", 1),
            ("GPUS_PER_TASK", 1), ("CPUS", 1), ("CPUS_PER_NODE", 1), ("GPUS", 1), ("GPUS_PER_NODE", 1),
            ("RESTART_ID", 0), ("RESULTS_ID", 0), ("ATTEMPT_ID", 0), ("MAKEJOBS", 1),
        ] {
            v.set(var, n);
        }
        v.set("GPU", true);
        v.set("QUEUE", machine.meta.scheduler_queue_name(queue).unwrap());
        for var in ["CHAINED_JOB_ID", "JOB_ID"] {
            v.set(var, "");
        }
        for var in [
            "STDOUT_FILE", "STDERR_FILE", "CACTUP", "SIMULATION_NAME", "SHORT_SIMULATION_NAME", "SIMULATION_DIR",
            "SOURCEDIR", "ALIAS", "TEST_NAME", "TEST_DIR", "RUNDIR", "CONFIGURATION", "CONFIG_DIR",
            "JOB_NAME", "USER", "HOSTNAME", "SCRIPTFILE", "SCRATCH_HOME", "EXECUTABLE", "PARFILE",
            "SIMULATION_ID", "TESTSUITE_RESULTS_DIR", "TESTSUITE_SELECT",
        ] {
            v.set(var, format!("<{}>", var.to_lowercase()));
        }
        v.set("MACHINE", machine.name.as_str());
        vars::set_walltime_vars(&mut v, Walltime::parse("1:00:00").unwrap(), Walltime::parse("0:05:00").unwrap());
        v.set_knobs(db.knob_snapshot());
        v
    }

    /// The knobs of a command: none set; `-a acct_x` on the command line,
    /// through the real overlay; or the stored knob.
    fn sweep_dbs() -> [(&'static str, Database); 3] {
        let mut by_flag = Database::new();
        let argv = ["cactup", "sim", "submit", "s", "-a", "acct_x"];
        by_flag.apply_overlay(&<crate::args::Args as clap::Parser>::try_parse_from(argv).unwrap().knob_overlay().unwrap());
        let mut by_knob = Database::new();
        by_knob.set_knob("allocation", "acct_x".to_owned());
        [("no allocation", Database::new()), ("-a alone", by_flag), ("the knob alone", by_knob)]
    }

    /// The queue a script's route serves first, else the machine's default.
    fn sweep_queue(machine: &Machine, route: &crate::mdb::meta::Route) -> String {
        route
            .queues
            .first()
            .cloned()
            .or_else(|| machine.meta.default_queue(None).map(str::to_owned))
            .or_else(|| machine.meta.queues.keys().next().cloned())
            .unwrap()
    }

    fn sweep_mdb() -> crate::mdb::Mdb {
        crate::mdb::Mdb::with_roots(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mdb"),
            PathBuf::from("/nonexistent-user-mdb"),
        )
    }

    /// The bug a real QB4 test hit: with no allocation, a script wrote
    /// `#SBATCH -A ` and sbatch read the next directive as the account. Every
    /// in-repo submit and build-submit script, rendered with no allocation,
    /// must leave the directive out (a machine where it is optional) or
    /// refuse naming `-a` (one where it is required). Given one, by `-a`
    /// alone or by the knob alone — the same knob now, so the two agree
    /// trivially — every account line it writes carries it.
    #[test]
    fn no_mdb_script_writes_an_empty_account_directive() {
        let mdb = sweep_mdb();
        let mut directives = 0;
        for name in mdb.machines().unwrap().into_keys() {
            let machine = mdb.load(&name).unwrap();
            for kind in [ScriptKind::Submit, ScriptKind::BuildSubmit] {
                for (script, route) in &machine.meta.scripts(kind).routes {
                    let queue = sweep_queue(&machine, route);
                    let [(_, none), (_, by_flag), (_, by_knob)] = sweep_dbs();
                    let render = |db: &Database| {
                        generate_script(&machine, kind, script, &sweep_vars(&machine, &queue, db), Phase::Submit, None)
                    };
                    let what = format!("{name} {} script {script}", kind.dir_name());
                    match render(&none) {
                        Ok(text) => {
                            if let Some(line) = text.lines().find(|l| account_directive(l).is_some()) {
                                panic!("{what}: no allocation, yet it writes `{line}`");
                            }
                        }
                        Err(e) => {
                            // A .py script's own refusal, or @KNOB(allocation)@'s.
                            let e = format!("{e:#}");
                            assert!(
                                e.contains(&format!("{name} needs an allocation: pass -a ACCOUNT, or set it once with"))
                                    || e.contains("knob allocation is unset or empty; set it with `cactup knob \
                                                   allocation VALUE` or pass -a VALUE"),
                                "{what}: {e}"
                            );
                        }
                    }
                    let lines = |db: &Database| -> Vec<String> {
                        let text = render(db).unwrap_or_else(|e| panic!("{what}: {e:#}"));
                        text.lines().filter(|l| account_directive(l).is_some()).map(str::to_owned).collect()
                    };
                    let given = lines(&by_flag);
                    for line in &given {
                        let value = account_directive(line).unwrap();
                        assert!(value.contains("acct_x"), "{what}: account directive `{line}`");
                    }
                    // A script that reads the allocation at all (a knob
                    // token or `knob(…)`) must write it.
                    let template = fs::read_to_string(machine.script_path(kind, script).unwrap().path).unwrap();
                    if ["(allocation)", "knob(\"allocation\""].iter().any(|r| template.contains(r)) {
                        assert!(!given.is_empty(), "{what}: reads the allocation but writes no account line");
                    }
                    assert_eq!(lines(&by_knob), given, "{what}: -a alone and the knob alone");
                    directives += given.len();
                }
            }
        }
        // The sweep saw the scripts it is about.
        assert!(directives > 25, "only {directives} account directives rendered");
    }

    /// The scripts that `machine create --kind` writes, rendered on every
    /// queue of the machine, as the MDB's own are above: no empty account
    /// directive, GPUs asked for only where the queue has them, and the
    /// partition left to Slurm where none is known.
    #[test]
    fn machine_kind_scripts_render_on_every_queue() {
        use crate::commands::machine::testing::{machine_of_kinds, site};
        let mut rendered = 0;
        for (kinds, partitions) in [("slurm", site()), ("cuda,slurm", site()), ("slurm", vec![]), ("cuda", vec![])] {
            let made = machine_of_kinds(kinds, partitions, vec![80]);
            let machine = &made.machine;
            for kind in [ScriptKind::Submit, ScriptKind::Run, ScriptKind::BuildSubmit] {
                let phase = if kind == ScriptKind::Run { Phase::Run } else { Phase::Submit };
                for (script, route) in &machine.meta.scripts(kind).routes {
                    for queue in &route.queues {
                        let gpu = machine.meta.queues[queue].gpu;
                        for (label, db) in sweep_dbs() {
                            let what = format!("--kind {kinds}: {} script {script} on {queue}, {label}", kind.dir_name());
                            let mut v = sweep_vars(machine, queue, &db);
                            v.set("GPU", gpu);
                            v.set("GPUS_PER_TASK", u64::from(gpu));
                            v.set("RUNDEBUG", false); // generic's runscript, kept by `cuda`
                            let text = generate_script(machine, kind, script, &v, phase, None)
                                .unwrap_or_else(|e| panic!("{what}: {e:#}"));
                            rendered += 1;
                            if !kinds.contains("slurm") {
                                continue;
                            }
                            if kind == ScriptKind::Run {
                                assert!(text.contains("srun -n "), "{what}:\n{text}");
                                continue;
                            }
                            let accounts: Vec<_> = text.lines().filter_map(account_directive).collect();
                            let want: &[&str] = if label == "no allocation" { &[] } else { &["acct_x"] };
                            assert_eq!(accounts, want, "{what}:\n{text}");
                            let partition = machine.meta.scheduler_queue_name(queue).unwrap();
                            let directive = format!("#SBATCH --partition={partition}\n");
                            assert_eq!(text.contains(&directive), !partition.is_empty(), "{what}:\n{text}");
                            assert!(!text.contains("#SBATCH --partition=\n"), "{what}:\n{text}");
                            let asks_gpus = text.contains("#SBATCH --gpus-per-task=1\n");
                            assert_eq!(asks_gpus, gpu && kind == ScriptKind::Submit, "{what}:\n{text}");
                            let reinvoked = text.lines().last().unwrap_or("");
                            assert!(reinvoked.starts_with("exec <cactup> "), "{what}:\n{text}");
                        }
                    }
                }
            }
        }
        assert!(rendered > 100, "only {rendered} scripts rendered");
    }

    /// A runscript that hands the allocation to `srun -A` (qbc, db1) runs
    /// inside the job, which already has an account: with none set the `-A`
    /// must vanish, not leave `srun -A -p …` taking `-p` as the account. The
    /// `-A` sits mid-line, so a drop-line token cannot do it: each such
    /// runscript binds `alloc='@KNOB-OPTIONAL(allocation)@'` and passes
    /// `${alloc:+-A …}`; the shell's own expansion is checked here.
    #[test]
    fn runscripts_pass_srun_a_only_with_an_allocation() {
        let mdb = sweep_mdb();
        let mut checked = Vec::new();
        for name in mdb.machines().unwrap().into_keys() {
            let machine = mdb.load(&name).unwrap();
            for (script, route) in &machine.meta.scripts(ScriptKind::Run).routes {
                let file = machine.script_path(ScriptKind::Run, script).unwrap();
                let template = fs::read_to_string(&file.path).unwrap();
                if !template.contains("(allocation") {
                    continue;
                }
                let what = format!("{name} runscript {script}");
                let queue = sweep_queue(&machine, route);
                for (label, db) in sweep_dbs() {
                    let flag = if label == "no allocation" { "" } else { "acct_x" };
                    let v = sweep_vars(&machine, &queue, &db);
                    let text = generate_script(&machine, ScriptKind::Run, script, &v, Phase::Run, None)
                        .unwrap_or_else(|e| panic!("{what}: {e:#}"));
                    // No `-A` token followed by another flag or by nothing.
                    for line in text.lines().filter(|l| l.contains("srun")) {
                        let tokens: Vec<&str> = line.split_whitespace().collect();
                        for (i, t) in tokens.iter().enumerate() {
                            if *t == "-A" {
                                let next = tokens.get(i + 1).copied().unwrap_or("");
                                assert!(!next.is_empty() && !next.starts_with('-') && next != "\\", "{what}: `{line}`");
                            }
                        }
                    }
                    let alloc = text.lines().find(|l| l.starts_with("alloc=")).unwrap_or_else(|| panic!("{what}: no alloc= line"));
                    let out = Command::new("bash")
                        .arg("-c")
                        .arg(format!("{alloc}\nset -- ${{alloc:+-A \"$alloc\"}}; echo \"$#:$*\""))
                        .output()
                        .unwrap();
                    let expect = if flag.is_empty() { "0:\n".to_owned() } else { format!("2:-A {flag}\n") };
                    assert_eq!(String::from_utf8_lossy(&out.stdout), expect, "{what} with {label}");
                    // Each `-A` use goes through the guard, never the bare value.
                    assert!(!text.contains("-A acct_x") && !text.contains("-A  "), "{what}: an unguarded -A");
                    let code = text.lines().filter(|l| !l.trim_start().starts_with('#'));
                    for line in code.filter(|l| l.contains("srun") && l.contains("-A")) {
                        assert!(line.contains("${alloc:+-A "), "{what}: `{line}`");
                    }
                }
                checked.push(what);
            }
        }
        for want in [
            "qbc.loni.org runscript default", "qbc.loni.org runscript test",
            "db1.hpc.lsu.edu runscript sing", "db1.hpc.lsu.edu runscript sing-test",
        ] {
            assert!(checked.iter().any(|c| c == want), "{want} not swept: {checked:?}");
        }
    }
}
