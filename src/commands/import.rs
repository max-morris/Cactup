//! `cactup import <file.sim>` (spec §8.9): reproduce a `.sim` in one step —
//! install its sources at their pinned commits, build them, create the
//! simulation with its knob inputs, and (with `--submit`/`--run`) start it.
//!
//! Everything that might need the user — the inputs' values, the downloads
//! behind them — is settled first, before the long install and build, so
//! nobody is asked a question an hour into a build. Every network step runs
//! here, on the login node (D11); the simulation's restarts then read only
//! what was frozen.

use super::{use_cmd, Ctx};
use crate::args::{Args, BuildStartArgs, Commands, ImportArgs, InstallArgs, SimCommand, UniverseFlags};
use crate::bundle::Bundle;
#[cfg(test)]
use crate::args::{StartFlags, TopologyFlags};
use crate::installation::Installation;
use crate::Res;
use anyhow::{anyhow, bail, Context};
use cactup_ecosystem_common::sim::{Input, SimFile};
use cactup_ecosystem_common::version::TrackedVersion;
use clap::Parser;
use colored::Colorize;
use indexmap::IndexMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn dispatch(ctx: &Ctx, args: ImportArgs) -> Res<()> {
    let mut summary = Summary::default();
    let knobs_before = ctx.db.read().map(|db| db.knobs.clone()).unwrap_or_default();
    let result = import(ctx, &args, &mut summary);
    // Knobs answered at the install's prompts.
    if let Ok(db) = ctx.db.read() {
        let set: Vec<&str> =
            db.knobs.iter().filter(|(k, v)| knobs_before.get(*k) != Some(v)).map(|(k, _)| k.as_str()).collect();
        if !set.is_empty() {
            summary.did("knobs", format!("set {}", set.join(", ")));
        }
    }
    summary.say_active(ctx);
    summary.print(result.is_ok());
    // The way on ends the error, below the scheduler's or the build's words.
    result.map_err(|e| match summary.next_after_failure() {
        Some(next) => anyhow!("{e:#}\n{next}"),
        None => e,
    })
}

/// What an import changed, step by step, for the summary printed at its
/// end, whether it finished or not.
#[derive(Default)]
struct Summary {
    /// The step running now, as "building".
    step: &'static str,
    /// What was done: a label, and what happened to it.
    done: Vec<(&'static str, String)>,
    /// A line to end with: the command that goes on from here.
    next: Option<String>,
    /// How to run the import again so that it goes on from where it
    /// stopped, when the same command would not find the installation that
    /// it made.
    rerun: Option<String>,
    /// The installation that it made.
    new_installation: Option<String>,
    /// The config that its build made the active one, or found another one
    /// pinned for, and the installation.
    new_config: Option<(Installation, String)>,
    /// What is active now (§3.4), where one of these says something of it.
    active: Vec<String>,
}

/// The steps after which the import, run again, goes on from where it
/// stopped: up to the simulation, which it takes up while never started.
const RESUMABLE: [&str; 3] = ["fetching the sources", "building", "creating the simulation"];

impl Summary {
    fn at(&mut self, step: &'static str) {
        self.step = step;
    }

    fn did(&mut self, what: &'static str, how: String) {
        self.done.push((what, how));
    }

    /// Fill in `active`. Best-effort.
    fn say_active(&mut self, ctx: &Ctx) {
        let Ok(db) = ctx.db.read() else { return };
        if let Some(alias) = &self.new_installation {
            self.active.extend(use_cmd::active_installation_lines(&db, alias));
        }
        if let Some((inst, config)) = &self.new_config {
            self.active.extend(use_cmd::active_config_lines(&db, inst, config));
        }
    }

    /// What a failed import says to do next: the start again when the
    /// simulation exists, else the same import again once something was
    /// done and it can go on from there.
    fn next_after_failure(&self) -> Option<String> {
        if let Some(next) = &self.next {
            return Some(next.clone());
        }
        let resumable = !self.done.is_empty() && RESUMABLE.contains(&self.step) && !gix::interrupt::is_triggered();
        resumable.then(|| match &self.rerun {
            Some(rerun) => format!("{rerun} once that is fixed."),
            None => "Run the same import again once that is fixed.".to_owned(),
        })
    }

    fn print(&self, finished: bool) {
        print!("\n{}", self.render(finished));
    }

    fn render(&self, finished: bool) -> String {
        let mut out = match (finished, self.done.is_empty()) {
            (true, _) => format!("{}\n", "Imported:".bold()),
            (false, true) => format!("Import stopped while {}.\nNothing was changed.\n", self.step),
            (false, false) => format!("Import stopped while {}.\nDone before that:\n", self.step),
        };
        let width = self.done.iter().map(|(what, _)| what.len()).max().unwrap_or(0);
        for (what, how) in &self.done {
            out.push_str(&format!("  {what:<width$}  {how}\n"));
        }
        for line in &self.active {
            out.push_str(&format!("{line}\n"));
        }
        // A failed import ends its error with it instead.
        if let Some(next) = self.next.as_ref().filter(|_| finished) {
            out.push_str(&format!("{next}\n"));
        }
        out
    }
}

/// The steps of `cactup import`, each recorded in `summary` as it is done.
fn import(ctx: &Ctx, args: &ImportArgs, summary: &mut Summary) -> Res<()> {
    summary.at("reading the file");
    // A bundle's own path is what a message names: the copy of its .sim is
    // not enough to import from.
    let (path, named, bundle) = match source_of(&args.simfile)? {
        Source::File(file) if crate::bundle::is_bundle(&file) => {
            let policy = crate::inputs::SizePolicy::new(!args.yes && std::io::stdin().is_terminal(), args.yes);
            let bundle = Bundle::open(&file, &crate::inputs::inputs_dir(ctx)?, &policy)?;
            bundle.warn();
            (bundle.keep_simfile(&crate::CACTUP_ROOT.join("simfiles"))?, file, Some(Arc::new(bundle)))
        }
        Source::File(path) => (path.clone(), path, None),
        Source::Published(req) => {
            let path = download_published(ctx, &req)?;
            (path.clone(), path, None)
        }
    };
    let sim_file = read_sim_file(&path)?;
    let name = sim_file.sim.name.clone();
    let config = args.config.clone().unwrap_or_else(|| name.clone());
    let sim_name = args.sim.clone().unwrap_or_else(|| name.clone());
    summary.at("checking the installations");
    // An installation that already has exactly this code is used as it is,
    // rather than a second copy of the same tree. With --in-place, the
    // installation named by -I, else the active one, is brought to the
    // file's code unless it has it already.
    let (existing, in_place) = if args.in_place {
        let alias = match &ctx.globals.installation {
            Some(alias) => alias.clone(),
            None => ctx.db.read()?.active_installation.clone().ok_or_else(|| {
                anyhow!("No installation is active to import into\nName one with -I, or omit --in-place.")
            })?,
        };
        let inst = Installation::resolve(&Ctx {
            globals: crate::args::GlobalOpts { installation: Some(alias.clone()), ..ctx.globals.clone() },
            db: ctx.db.clone(),
        })?;
        let matches = differences(&inst, &sim_file)?.is_empty();
        (Some(alias), !matches)
    } else if args.new_installation {
        (None, false)
    } else {
        (matching_installation(ctx, &sim_file)?, false)
    };
    let alias = match &existing {
        Some(alias) => alias.clone(),
        None => args.alias.clone().unwrap_or_else(|| name.clone()),
    };
    if existing.is_none() && ctx.db.read()?.installations.contains_key(&alias) {
        bail!(
            "An installation named {alias} already exists\nPass --alias to name the new one, or `-I {} --in-place` to import into it.",
            paste_word(&alias)
        );
    }
    let interactive = !args.yes && std::io::stdin().is_terminal();

    // 1. The inputs, before anything long runs.
    summary.at("getting the inputs");
    let repo = match bundle.as_ref().and_then(|b| b.repo_source()) {
        Some(repo) => Some(repo),
        None => repo_source(ctx, &sim_file, &args.inputs, Asker::Import)?,
    };
    let source = Fetching { repo: repo.as_ref(), bundle: bundle.as_deref() };
    let knobs = settle_inputs(ctx, &sim_file.inputs, &args.inputs, interactive, args.yes, source, Asker::Import)?;

    // 2. The sources, at their pins.
    summary.at("fetching the sources");
    let inst_ctx = Ctx {
        globals: crate::args::GlobalOpts { installation: Some(alias.clone()), ..ctx.globals.clone() },
        db: ctx.db.clone(),
    };
    match &existing {
        Some(alias) if in_place => {
            let inst = Installation::resolve(&inst_ctx)?;
            // A refetch that stops may have moved some repos already.
            let remaining = refetch_to_pins(&inst_ctx, &inst, &path, &sim_file, bundle.clone()).inspect_err(|_| {
                summary.did("installation", format!("{} refetch stopped part way", alias.bold()));
            })?;
            if !remaining.is_empty() {
                summary.did("installation", format!("{} refetched, but it still differs from the file", alias.bold()));
                bail!("{}", still_differs(&inst, &remaining, &named, &sim_file));
            }
            summary.did("installation", format!("{} refetched to the commits pinned by the file", alias.bold()));
        }
        Some(alias) => {
            println!("Installation {} matches the file.", alias.bold());
            summary.did("installation", format!("{} used as it was", alias.bold()));
        }
        None => {
            let installed = super::install::dispatch(
                ctx,
                InstallArgs {
                    release: None,
                    thornlist: None,
                    simfile: Some(path.clone()),
                    alias: Some(alias.clone()),
                    silent: !interactive,
                    install_prefix: args.install_prefix.clone(),
                    no_symlink: args.no_symlink,
                    symlink_prefix: None,
                    symlink_name: None,
                    inputs_settled: true,
                    bundle: bundle.clone(),
                },
            );
            // Its tree may be there in part, not registered; the same
            // install again finishes it.
            installed.inspect_err(|_| {
                summary.did("installation", format!("{} install stopped part way", alias.bold()));
            })?;
            // `install` reports some refusals (an alias taken meanwhile, say) and
            // returns without error; nothing below may run on a tree that it did not register.
            let db = ctx.db.read()?;
            let Some(entry) = db.installations.get(&alias) else {
                bail!("The installation was not created");
            };
            summary.did("installation", format!("{} installed at '{}'", alias.bold(), entry.path));
            summary.new_installation = Some(alias.clone());
            // The same import again would not find it: it installs anew with
            // --new-installation, and finds no installation for a file
            // without commit pins.
            let pinned = sim_file.repos.iter().any(|r| r.commit.is_some());
            if args.new_installation {
                summary.rerun = Some(format!("Run the import again with `-I {}` in place of --new-installation", paste_word(&alias)));
            } else if !pinned {
                summary.rerun = Some(format!("Run the import again with `-I {}`", paste_word(&alias)));
            }
        }
    }
    let ctx = inst_ctx;
    // All of it is in place; its unpacked copy need not sit out the build.
    drop(bundle);

    // 3. The build: in the foreground, or queued and waited for.
    summary.at("building");
    let inst = Installation::resolve(&ctx)?;
    let cactus_root = inst.cactus_root()?;
    let build_id = || -> Res<Option<String>> {
        Ok(crate::build::ConfigMeta::load(&cactus_root, &config)?.map(|c| c.build_id))
    };
    let before = build_id()?;
    let mut told = None;
    let built = super::build::build_to_completion(&ctx, build_command(args, &config)?, &mut told);
    summary.new_config = told.map(|config| (inst, config));
    built?;
    match build_id()? {
        Some(after) if before.as_deref() == Some(after.as_str()) => {
            summary.did("config", format!("{} already built", config.bold()))
        }
        _ => summary.did("config", format!("{} built", config.bold())),
    }
    // A config of that name built before, from a thornlist of its own, is
    // rebuilt from that list: it must still have the file's code.
    let inst = Installation::resolve(&ctx)?;
    let Some(cfg) = crate::build::ConfigMeta::load(&inst.cactus_root()?, &config)? else {
        bail!("Config {config} was not built");
    };
    let differences = config_differences(&inst, &cfg, &sim_file)?;
    if !differences.is_empty() {
        summary.next = Some("Run the import again with `--config NAME` to build a config of its own.".to_owned());
        bail!("Config {config} does not match the file:\n  {}", differences.join("\n  "));
    }

    // 4. The simulation, from the file's parfile, with its knob inputs.
    summary.at("creating the simulation");
    let machine = super::machine::resolve(&ctx)?;
    let sim = match simulation_for(&ctx, &machine, &inst, &sim_file, knobs, &sim_name, &config)? {
        ImportedSim::Created(sim) => {
            summary.did("simulation", format!("{} created at '{}'", sim_name.bold(), sim.dir.display()));
            sim
        }
        ImportedSim::TakenUp(sim) => {
            summary.did("simulation", format!("{} used as it was, never started", sim_name.bold()));
            sim
        }
        ImportedSim::Taken(why) => {
            summary.next = Some("Run the import again with `--sim NAME` to make a new simulation.".to_owned());
            bail!("Simulation {sim_name} already exists\n{why}.");
        }
    };

    // 5. Started, or the command that starts it.
    let topology = start_args(&sim_file, args);
    let command = |verb: &str| {
        ["cactup", "-I", alias.as_str(), "sim", verb, sim_name.as_str()]
            .into_iter()
            .map(str::to_owned)
            .chain(topology.iter().cloned())
            .map(|w| paste_word(&w))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let submit = command("submit");
    if !(args.submit || args.run) {
        summary.did("start", "not started".to_owned());
        summary.next = Some(format!("Submit it with `{submit}`."));
        return Ok(());
    }
    summary.at(if args.submit { "submitting" } else { "running" });
    let before = crate::sim::restart::list_ids(&sim.dir)?;
    let started = match started_command(&sim_file, args, &sim_name)? {
        Commands::Sim(SimCommand::Submit(start)) => crate::sim::start::submit(&ctx, start),
        Commands::Sim(SimCommand::Run(run)) => crate::sim::start::run(&ctx, run),
        _ => unreachable!("parsed as sim submit/run"),
    };
    // What the start made, whether it went on to fail or not.
    for id in crate::sim::restart::list_ids(&sim.dir)?.into_iter().filter(|id| !before.contains(id)) {
        let dir = crate::sim::restart::dir_name(id);
        let how = match crate::sim::restart::Restart::load(&sim.dir, id) {
            Ok(r) if r.meta.foreground => format!("restart {dir} run in the foreground"),
            Ok(r) if r.meta.job_id != crate::sim::restart::NO_JOB_ID => format!("restart {dir} submitted as job {}", r.meta.job_id),
            _ => format!("restart {dir}"),
        };
        summary.did("start", how);
    }
    if started.is_err() {
        summary.next = Some(match args.submit {
            true => format!("Submit it again with `{submit}`."),
            false => format!("Run it again with `{}`.", command("run")),
        });
    }
    started
}

/// Bring installation `inst` to the code of `.sim` `sim_file` (read from
/// `path`) for `import --in-place`: a refetch from the file's thornlist,
/// pinned, written to `<installation>/imports/`. The packages that `cactup
/// add` put on the installation stay. A hand-edited live thornlist is
/// replaced (the refetch keeps a copy); a repo with uncommitted changes is
/// left as it is, and stops the import.
fn refetch_to_pins(
    ctx: &Ctx,
    inst: &Installation,
    path: &Path,
    sim_file: &SimFile,
    bundle: Option<Arc<Bundle>>,
) -> Res<Vec<String>> {
    let (content, _) = super::install::pinned_thornlist(sim_file, path)?;
    let imports = inst.root.join("imports");
    std::fs::create_dir_all(&imports).with_context(|| format!("Failed to create '{}'", imports.display()))?;
    let thornlist = imports.join(&sim_file.thornlist.filename);
    crate::cow::Cow::at(&inst.root)?.before_replace(&thornlist)?;
    std::fs::write(&thornlist, content).with_context(|| format!("Failed to write '{}'", thornlist.display()))?;
    super::refetch::dispatch(
        ctx,
        crate::args::RefetchArgs {
            thornlist: Some(thornlist.clone()),
            release: None,
            force: false,
            overwrite_modified: false,
            overwrite: Vec::new(),
            replace_thornlist: true,
            prune: false,
            silent: false,
            dry_run: false,
            bundle,
        },
    )?;
    differences(inst, sim_file)
}

/// What `import --in-place` says when installation `inst`, refetched from
/// `.sim` `sim_file` (read from `path`), still has `differences` from it:
/// they, and how to remove each kind. A repo with uncommitted changes is
/// refetched over them; a checkout from elsewhere is a package added with
/// `cactup add`, which the refetch put back on the file's base.
fn still_differs(inst: &Installation, differences: &[String], path: &Path, sim_file: &SimFile) -> String {
    let mut out = format!("Installation {} still differs from the file:\n  {}", inst.alias, differences.join("\n  "));
    if differences.iter().any(|d| d.ends_with("has uncommitted changes there")) {
        let thornlist = inst.root.join("imports").join(&sim_file.thornlist.filename);
        out.push_str(&format!(
            "\nRefetch over the local changes with `cactup -I {} inst refetch --overwrite-modified {}`.",
            paste_word(&inst.alias),
            paste_word(&thornlist.display().to_string())
        ));
    }
    if differences.iter().any(|d| d.contains(" comes from ")) {
        out.push_str("\nA package added with `cactup add` stands in for a repo of the file.");
        out.push_str(&format!(
            "\nTake it out with `cactup -I {} remove`, or import {} without --in-place.",
            paste_word(&inst.alias),
            paste_word(&path.display().to_string())
        ));
    }
    out
}

/// The installation to import into without installing: with `-I`, that one,
/// which must have the file's code exactly (else the import stops, saying
/// how it differs); without, the first installation that does, the active
/// one tried first. "Exactly": every thorn the file's thornlist builds is in
/// the installation's thornlist, built, from the same repository, and every
/// repo the file pins is checked out at that commit with no uncommitted
/// changes. Extra thorns are fine: they change nothing the file activates.
fn matching_installation(ctx: &Ctx, sim: &SimFile) -> Res<Option<String>> {
    let db = ctx.db.read()?;
    if let Some(alias) = &ctx.globals.installation {
        let inst = Installation::resolve(ctx)?;
        let differences = differences(&inst, sim)?;
        if !differences.is_empty() {
            bail!(
                "Installation {alias} does not match the file:\n  {}\nOmit -I to install a copy at the commits pinned by the file, or pass --in-place to refetch it to them.",
                differences.join("\n  ")
            );
        }
        return Ok(Some(alias.clone()));
    }
    let pins: Vec<(&str, &str)> =
        sim.repos.iter().filter_map(|r| Some((r.name.as_str(), r.commit.as_deref()?))).collect();
    if pins.is_empty() {
        return Ok(None);
    }
    // The cheap test first: what each installation's last fetch recorded.
    // Only one whose record agrees on every pin is probed on disk.
    let mut candidates: Vec<&crate::database::CactusInstallation> = db
        .installations
        .values()
        .filter(|entry| {
            let Ok(Some(state)) = crate::fetch::FetchState::read(std::path::Path::new(&entry.path)) else {
                return false;
            };
            pins.iter().all(|(_, commit)| state.repos.values().any(|r| r.head == *commit))
        })
        .collect();
    candidates.sort_by_key(|entry| db.active_installation.as_deref() != Some(entry.alias.as_str()));
    // A candidate that cannot be compared (an installation.toml a newer
    // cactup wrote, a live thornlist that does not parse) is no match, like
    // one whose fetch record cannot be read above: the user never named it,
    // so it must not stop the import, which installs a fresh copy instead.
    // An interrupt still stops it.
    for entry in candidates {
        let inst = Installation::new(entry.alias.clone(), &entry.path);
        match differences(&inst, sim) {
            Ok(differences) if differences.is_empty() => return Ok(Some(entry.alias.clone())),
            Ok(_) => {}
            Err(e) if gix::interrupt::is_triggered() => return Err(e),
            Err(_) => {}
        }
    }
    Ok(None)
}

/// How installation `inst`'s code differs from what `sim` records, one line
/// each (see [`matching_installation`]); empty when it has exactly that code.
fn differences(inst: &Installation, sim: &SimFile) -> Res<Vec<String>> {
    let live_path = inst.live_thornlist_to_read()?;
    let live_text = std::fs::read_to_string(&live_path)
        .with_context(|| format!("Failed to read '{}'", live_path.display()))?;
    let live = crate::thornlist::parse(&live_text)
        .with_context(|| format!("'{}' does not parse", live_path.display()))?;
    compare(inst, sim, &live, None)
}

/// How config `cfg` of installation `inst` differs from what `sim`
/// records, one line each; empty when its binary was built from exactly
/// that code: every thorn that the file builds in the thornlist that the
/// build was made from, from the same repository, and every repo pinned by
/// the file at that commit, clean, when it was built. A config built before
/// cactup recorded either is compared with the installation as it is now.
pub(crate) fn config_differences(inst: &Installation, cfg: &crate::build::ConfigMeta, sim: &SimFile) -> Res<Vec<String>> {
    let snapshot = inst.cactus_root()?.join("configs").join(&cfg.name).join(crate::build::THORNLIST_SNAPSHOT);
    // Only a config built before cactup kept the snapshot has none; one
    // that cannot be read or parsed is an error, never the live tree.
    let built = match std::fs::read_to_string(&snapshot) {
        Ok(text) => Some(
            crate::thornlist::parse(&text).with_context(|| format!("'{}' does not parse", snapshot.display()))?,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("Failed to read '{}'", snapshot.display())),
    };
    match (built, &cfg.sources) {
        (Some(list), Some(sources)) => compare(inst, sim, &list, Some((&cfg.name, sources))),
        _ => differences(inst, sim),
    }
}

/// How `sim` differs from thornlist `have`, and from the commits of its
/// repos: as `built` records them for that config (name, then repo to
/// commit), else as they are now in installation `inst`.
fn compare(
    inst: &Installation,
    sim: &SimFile,
    have: &crate::thornlist::Thornlist,
    built: Option<(&str, &std::collections::BTreeMap<String, String>)>,
) -> Res<Vec<String>> {
    use crate::fetch::git::normalize_url;
    let wanted = crate::thornlist::parse(&sim.thornlist.text).context("The file's thornlist does not parse")?;
    let (list, there) = match built {
        Some((config, _)) => (format!("the thornlist of config {config}"), format!("in config {config}")),
        None => ("its thornlist".to_owned(), "there".to_owned()),
    };
    let mut out = Vec::new();
    // The installation's name for each of the file's repos.
    let mut repo_dirs: IndexMap<String, String> = IndexMap::new();
    for c in wanted.components().iter().filter(|c| !c.fetch_only) {
        let Some(got) = have.components().iter().find(|l| l.checkout == c.checkout) else {
            out.push(format!("{} is not in {list}", c.checkout));
            continue;
        };
        let same_source = match (&c.url, &got.url) {
            (Some(want), Some(got)) => normalize_url(want) == normalize_url(got),
            (want, got) => want == got,
        };
        if !same_source {
            out.push(format!("{} comes from {} {there}", c.checkout, got.url.as_deref().unwrap_or("elsewhere")));
        } else if got.fetch_only {
            out.push(format!("{} is fetched but not built {there}", c.checkout));
        } else {
            repo_dirs.entry(c.repo.clone()).or_insert_with(|| got.repo.clone());
        }
    }
    let pins: Vec<(&str, &str, String)> = sim
        .repos
        .iter()
        .filter_map(|r| Some((r.name.as_str(), r.commit.as_deref()?, repo_dirs.get(&r.name)?.clone())))
        .collect();
    let short = |c: &str| c[..12.min(c.len())].to_owned();
    if let Some((_, sources)) = built {
        for (name, commit, dir) in &pins {
            match sources.get(dir) {
                None => out.push(format!("{name} has no recorded commit {there}")),
                Some(state) if state.contains('+') => out.push(format!("{name} was built with uncommitted changes {there}")),
                Some(state) if crate::fetch::committed(state) != *commit => {
                    out.push(format!("{name} was built at {} {there}; the file pins {}", short(state), short(commit)))
                }
                Some(_) => {}
            }
        }
        return Ok(out);
    }
    let repos_dir = inst.cactus_root()?.join("repos");
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let item = progress.add_child(format!("compare {} with the file's pins", inst.alias));
    item.init(Some(pins.len()), Some(prodash::unit::label("repos")));
    let item = std::sync::Mutex::new(item);
    let states = crate::par::parallel_map(&pins, |(_, _, dir)| {
        let current = item.lock().expect("import progress poisoned").add_child(dir.clone());
        let state = crate::fetch::git::source_state(&repos_dir.join(dir)).ok();
        drop(current);
        item.lock().expect("import progress poisoned").inc();
        state
    });
    drop(item);
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    for ((name, commit, _), state) in pins.iter().zip(states?) {
        match state {
            None => out.push(format!("{name} cannot be read there")),
            Some(state) if state.contains('+') => out.push(format!("{name} has uncommitted changes there")),
            Some(state) if crate::fetch::committed(&state) != *commit => {
                out.push(format!("{name} is at {} there; the file pins {}", short(&state), short(commit)))
            }
            Some(_) => {}
        }
    }
    Ok(out)
}

/// `.sim` file `file`, parsed.
pub(crate) fn read_sim_file(file: &Path) -> Res<SimFile> {
    crate::bundle::refuse(file)?;
    let text = std::fs::read_to_string(file).with_context(|| format!("Failed to read '{}'", file.display()))?;
    SimFile::from_toml(&text).map_err(|e| anyhow!("'{}': {e}", file.display()))
}

/// `topology` with a `.sim`'s run hints filling in tasks, CPUs and GPUs per
/// task, and wall time, where it gives none.
pub(crate) fn fill_run_hints(
    topology: &mut crate::args::TopologyFlags,
    hints: Option<&cactup_ecosystem_common::sim::RunHints>,
) -> Res<()> {
    let Some(hints) = hints else { return Ok(()) };
    topology.tasks = topology.tasks.or(hints.tasks);
    topology.cpus = topology.cpus.or(hints.cpus_per_task);
    topology.gpus_per_task = topology.gpus_per_task.or(hints.gpus_per_task);
    if topology.wall_time.is_none()
        && let Some(wall) = &hints.walltime
    {
        let parsed = crate::walltime::Walltime::parse(wall)
            .map_err(|e| anyhow!("The .sim suggests wall time \"{}\": {e}", wall.escape_debug()))?;
        topology.wall_time = Some(parsed);
    }
    Ok(())
}

/// Whether `path` names a `.sim` file rather than a parfile. A bundle of one
/// counts: [`read_sim_file`] then says what to do with it.
pub(crate) fn is_sim_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "sim") || path.to_string_lossy().ends_with(crate::bundle::EXTENSION)
}

/// The simulation of import step 4: the one named `name` when the same
/// import made it before and it never started (the same parfile, for the
/// same build of `config`), with its inputs set again, else a new one. A
/// simulation of that name that cannot be taken up stops the import.
pub(crate) enum ImportedSim {
    Created(crate::sim::Simulation),
    TakenUp(crate::sim::Simulation),
    /// Why the simulation of that name cannot be taken up.
    Taken(String),
}

pub(crate) fn simulation_for(
    ctx: &Ctx,
    machine: &crate::mdb::Machine,
    inst: &Installation,
    sim_file: &SimFile,
    knobs: IndexMap<String, String>,
    name: &str,
    config: &str,
) -> Res<ImportedSim> {
    if inst.simulations()?.simulations.contains_key(name) {
        let mut sim = crate::sim::Simulation::locate(inst, name)?;
        let par = &sim_file.parfile;
        if let Some(why) = crate::sim::start::why_not_reusable(inst, &sim, &par.filename, par.text.as_bytes(), config)? {
            return Ok(ImportedSim::Taken(why));
        }
        if !knobs.is_empty() {
            sim.set_knobs(knobs)?;
        }
        return Ok(ImportedSim::TakenUp(sim));
    }
    let req = crate::sim::CreateRequest {
        overwrite: false,
        force: false,
        ignore_machine: false,
        name,
        parfile: Path::new(""),
        config: Some(config),
        sim_dir: None,
    };
    Ok(ImportedSim::Created(create_from_sim(ctx, machine, inst, sim_file, knobs, &req)?))
}

/// Simulation `req.name`, made from `.sim` `sim_file` (`req.parfile` is
/// not read): its parfile written to `<installation>/imports/`, which the
/// simulation copies, and `knobs`, the values for its inputs, set as its own.
pub(crate) fn create_from_sim(
    ctx: &Ctx,
    machine: &crate::mdb::Machine,
    inst: &Installation,
    sim_file: &SimFile,
    knobs: IndexMap<String, String>,
    req: &crate::sim::CreateRequest,
) -> Res<crate::sim::Simulation> {
    let imports = inst.root.join("imports");
    std::fs::create_dir_all(&imports).with_context(|| format!("Failed to create '{}'", imports.display()))?;
    let parfile = imports.join(&sim_file.parfile.filename);
    crate::cow::Cow::at(&inst.root)?.before_replace(&parfile)?;
    std::fs::write(&parfile, &sim_file.parfile.text)
        .with_context(|| format!("Failed to write '{}'", parfile.display()))?;
    let mut sim = crate::sim::create(ctx, machine, inst, &crate::sim::CreateRequest { parfile: &parfile, ..*req })?;
    if !knobs.is_empty() {
        sim.set_knobs(knobs)?;
    }
    Ok(sim)
}

/// Check `.sim` `sim_file`, read from `file`, against config `config`
/// (default: the active config) of installation `inst`, and settle its
/// inputs: what a `.sim` given where a parfile goes (`sim submit`, `sim
/// run`; §8.3) needs before [`create_from_sim`]. The config's binary must
/// have been built from the file's code (see [`config_differences`]). An
/// installation made from the file passes as long as it still has that
/// code, and so does any other that happens to. `unchecked`
/// (`--no-sim-check`) turns a mismatch into a note. The inputs are settled
/// as `import` settles them, without `--input`: a download, else the user's
/// global knob, else asked for on a terminal. Returns the values for the
/// simulation's own knobs.
pub(crate) fn sim_file_for_config(
    ctx: &Ctx,
    inst: &Installation,
    file: &Path,
    sim_file: &SimFile,
    config: Option<&str>,
    unchecked: bool,
) -> Res<IndexMap<String, String>> {
    let config = match config {
        Some(c) => c.to_owned(),
        None => inst.meta()?.active_config()?.to_owned(),
    };
    let Some(cfg) = crate::build::ConfigMeta::load(&inst.cactus_root()?, &config)? else {
        bail!("{}", super::build::never_built(&config));
    };
    let differences = config_differences(inst, &cfg, sim_file)?;
    if !differences.is_empty() {
        // Said when the installation was made from this very file: it has
        // changed since.
        let canonical = |p: &Path| std::fs::canonicalize(p).ok();
        let recorded = ctx.db.read()?.installations.get(&inst.alias).and_then(|e| e.simfile.clone());
        let made_from_it = recorded.and_then(|f| canonical(Path::new(&f))).is_some_and(|f| Some(f) == canonical(file));
        let head = format!("Config {config} does not match '{}':", file.display());
        let lines = differences.join("\n  ");
        let made = match made_from_it {
            true => format!("\nInstallation {} was made from it.", inst.alias),
            false => String::new(),
        };
        if !unchecked {
            bail!(
                "{head}\n  {lines}{made}\nImport it with `cactup import {}` to build it at its pins.\nPass --no-sim-check to use config {config} anyway.",
                paste_word(&file.display().to_string())
            );
        }
        println!("{} {head}\n  {lines}{made}", "note:".yellow().bold());
    }
    let repo = repo_source(ctx, sim_file, &[], Asker::Start)?;
    let source = Fetching { repo: repo.as_ref(), bundle: None };
    settle_inputs(ctx, &sim_file.inputs, &[], std::io::stdin().is_terminal(), false, source, Asker::Start)
}

/// `word` as it can be pasted into a shell and read back as itself: bare when
/// it is plain, else single-quoted.
fn paste_word(word: &str) -> String {
    let plain = !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b));
    if plain { word.to_owned() } else { crate::sim::start::shell_quote(word) }
}

/// What `import`'s argument names: a `.sim` file (or a bundle of one), or a
/// sim published on Cactarium.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Source {
    File(PathBuf),
    Published(String),
}

/// A file when one is there. Otherwise a published sim when the argument
/// has a `/`, does not end in `.sim` or `.sim.gz` and does not start like a path (`/`,
/// `.`, `~`); a mistyped reference (`Max/bbh`) then fails with what is wrong
/// with it, not with "no such file". Anything else is a missing file. A sim
/// name may hold a `.`, so a `.sim` that is not at the end does not make it
/// a path.
pub(super) fn source_of(arg: &Path) -> Res<Source> {
    let text = arg.to_string_lossy();
    match std::fs::canonicalize(arg) {
        Ok(path) => Ok(Source::File(path)),
        Err(_)
            if text.contains('/')
                && !text.ends_with(".sim")
                && !text.ends_with(crate::bundle::EXTENSION)
                && !text.starts_with(['/', '.', '~']) =>
        {
            Ok(Source::Published(text.into_owned()))
        }
        Err(e) => Err(e).with_context(|| format!("Failed to find '{}'", arg.display())),
    }
}

/// Where the copy of a published sim downloaded from Cactarium is kept,
/// under `root` (`~/.cactup/simfiles`): `<owner>/<name>/<version>.sim` for an
/// entry that is one sim (the layout since sims were first published, so
/// copies downloaded before stay in use), `<owner>/<name>/<sim>/<version>.sim`
/// for one sim of a multi-sim entry, which serves a file per sim at each
/// version. The two never meet: a sim name starts with a letter, a version
/// with a digit. `version` is a parsed version, written in its canonical
/// form, so nothing typed or answered can lead out of the cache. Every read
/// and write of the cache goes through this.
pub(crate) fn simfile_cache_path(
    root: &Path,
    owner: &str,
    name: &str,
    sim: Option<&str>,
    version: &TrackedVersion,
    unreviewed: bool,
) -> PathBuf {
    let entry = root.join(owner).join(name);
    let dir = match sim {
        Some(sim) => entry.join(sim),
        None => entry,
    };
    // A copy that awaited review when it was downloaded has a name of its own, so no
    // read of the reviewed name (the offline fallback) can ever return it.
    dir.join(format!("{version}{}.sim", if unreviewed { ".unreviewed" } else { "" }))
}

/// Download published sim `req` from Cactarium (§8.10) into
/// `~/.cactup/simfiles` (see [`simfile_cache_path`]); see [`fetch_published`].
pub(crate) fn download_published(ctx: &Ctx, req: &str) -> Res<PathBuf> {
    let client = crate::cactarium::Client::for_command(ctx)?;
    let named = || -> Vec<PathBuf> {
        // Best effort: a database that cannot be read names nothing, and nothing is swept.
        let Ok(db) = ctx.db.read() else { return Vec::new() };
        db.installations.values().filter_map(|i| i.simfile.as_deref()).map(PathBuf::from).collect()
    };
    fetch_and_sweep(&client, &crate::CACTUP_ROOT.join("simfiles"), req, named)
}

/// [`fetch_published`], then [`sweep_unreviewed`] over the sim files returned by `named` (called
/// only after a download that worked), with the one just downloaded kept.
fn fetch_and_sweep(
    client: &crate::cactarium::Client,
    root: &Path,
    req: &str,
    named: impl FnOnce() -> Vec<PathBuf>,
) -> Res<PathBuf> {
    let path = fetch_published(client, root, req)?;
    let mut named = named();
    named.push(path.clone());
    sweep_unreviewed(root, &named);
    Ok(path)
}

/// How long an unnamed `.unreviewed.sim` is kept: an import between its download and the
/// installation that records it (prompts, a long fetch) must not lose it to a sweep by another.
const UNREVIEWED_GRACE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Delete every `<version>.unreviewed.sim` under `root` that is not among `named` (the
/// installations' provenance) and that is older than [`UNREVIEWED_GRACE`] by the fileserver's
/// clock. Nothing reads such a copy after the import that downloaded it (the offline fallback
/// and a failed download never take one), so it is kept exactly while an installation names it.
/// Best effort and silent: an error leaves a file where it is, and Ctrl-C stops the walk.
/// Returns how many it deleted.
fn sweep_unreviewed(root: &Path, named: &[PathBuf]) -> usize {
    let Ok(now) = crate::lock::fileserver_now(root) else { return 0 };
    let same = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let named: std::collections::BTreeSet<PathBuf> = named.iter().map(|p| same(p)).collect();
    let mut deleted = 0;
    // owner/name/<file> or owner/name/<sim>/<file>: the depths written by `simfile_cache_path`.
    let mut dirs = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            if gix::interrupt::is_triggered() {
                return deleted;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.is_dir() {
                if depth < 3 {
                    dirs.push((path, depth + 1));
                }
                continue;
            }
            let unreviewed = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".unreviewed.sim"));
            if !meta.is_file() || depth < 2 || !unreviewed || named.contains(&same(&path)) {
                continue;
            }
            let old = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age >= UNREVIEWED_GRACE);
            if old && std::fs::remove_file(&path).is_ok() {
                deleted += 1;
            }
        }
    }
    deleted
}

/// The one version `slug` names exactly (`@=1.0.1`, or `@1.0.1` written out
/// in full, on a track too: `@mixed:=1.0.1`, `@:1.0.1`), or `None` for a
/// range (`@^1.0.1`, `@~2026.5.1`, `@>=1.0.0` included), or no version at
/// all. Exactness is the parsed range's; the version is the text as typed
/// when it reads as one (so build metadata, `@=1.0.0+b`, which a range's
/// comparator drops, is kept), else the range's track and its one exact
/// comparator. It names the cached copy an offline import looks for; the
/// server's answer is checked against the range itself.
fn exact_version(slug: &cactup_ecosystem_common::slug::Slug) -> Option<TrackedVersion> {
    let req = slug.req().ok().filter(|r| r.is_exact())?;
    let [alt] = req.alts.as_slice() else { return None };
    let track = alt.track.as_ref().map(|t| format!("{t}:")).unwrap_or_default();
    let at = slug.at.as_deref()?;
    let typed = at.split_once(':').map_or(at, |(_, rest)| rest).trim().trim_start_matches('=').trim();
    if let Ok(version) = format!("{track}{typed}").parse() {
        return Some(version);
    }
    let [c] = alt.req.comparators.as_slice() else { return None };
    let pre = if c.pre.is_empty() { String::new() } else { format!("-{}", c.pre) };
    format!("{track}{}.{}.{}{pre}", c.major, c.minor?, c.patch?).parse().ok()
}

/// Fetch published sim `req` into the cache under `root`, checked against the
/// hash the registry sends, and return the cached file. `req` is
/// `owner/name[@range|=X.Y.Z]` for an entry that is one sim, or
/// `owner/name/sim[@range|=X.Y.Z]` for one sim of a multi-sim entry (the
/// newest version in range that has that sim; a newer one in range that
/// dropped it is warned about). A bare `owner/name` of a multi-sim entry is
/// refused by Cactarium, listing its sims, and that message is shown as
/// is.
fn fetch_published(client: &crate::cactarium::Client, root: &Path, req: &str) -> Res<PathBuf> {
    use cactup_ecosystem_common::slug::Slug;
    let slug: Slug = req
        .parse()
        .map_err(|e| anyhow!("\"{req}\" is neither a file nor a sim (owner/name[/sim][@version]): {e}"))?;
    let (owner, name) = (slug.owner.as_str(), slug.name.as_str());
    // The third segment of a sim reference is always one sim of a multi-sim entry.
    let sim = slug.as_sim().map_err(|e| anyhow!("\"{req}\" is not a sim (owner/name[/sim][@version]): {e}"))?;
    let sim = sim.as_ref().map(|s| s.as_str());
    let shown = match sim {
        Some(sim) => format!("{owner}/{name}/{sim}"),
        None => format!("{owner}/{name}"),
    };
    let cached = |version: &TrackedVersion| simfile_cache_path(root, owner, name, sim, version, false);
    let exact = exact_version(&slug);
    // Resolved even for an exact version: that is how a yanked version is
    // told. An exact version already downloaded still imports offline, its
    // yank status unknown.
    let resolved = match (client.resolve(req, "sim"), &exact) {
        (Ok(resolved), _) => resolved,
        (Err(e), Some(v)) if cached(v).is_file() => {
            println!("{}", format!("Could not ask Cactarium about {req}; using the cached copy.").dimmed());
            println!("{}", format!("{e:#}").dimmed());
            return Ok(cached(v));
        }
        // A Cactarium from before multi-sim entries reads the third segment
        // as a thorn, and refuses a sim name that is not a thorn name, in its
        // own words. A current one says "is not a thorn name" too, but only
        // of a package, and that message is shown as it is.
        (Err(e), _)
            if sim.is_some()
                && format!("{e:#}").contains("is not a Cactarium reference")
                && format!("{e:#}").contains("is not a thorn name") =>
        {
            return Err(predates_multi_sim(client, &shown, &format!("{e:#}")));
        }
        (Err(e), _) => return Err(e),
    };
    if resolved.kind != "sim" {
        bail!("{} is a {}, not a sim", resolved.slug, resolved.kind);
    }
    // The answer must be about the sim asked for. One from a Cactarium that
    // predates multi-sim entries names none: it read the sim as a thorn and
    // answered for the whole entry, which is not what was asked.
    match (sim, resolved.sim.as_deref()) {
        (Some(want), Some(got)) if want == got => {}
        (Some(_), None) => return Err(predates_multi_sim(client, &shown, "its answer names no sim")),
        (Some(want), Some(got)) => bail!("Asked Cactarium for the sim {want} of {owner}/{name}, and it answered with {got}"),
        (None, Some(got)) => bail!(
            "Cactarium answered {req} with the sim {got}; name the sim that you want, as {owner}/{name}/{got}"
        ),
        (None, None) => {}
    }
    crate::cactarium::warn_if_yanked(&resolved.slug, &resolved.version);
    // A version is all a cache path and a download URL are made of: only
    // one that reads as a version is taken, in its canonical form.
    let version: TrackedVersion = resolved
        .version
        .version
        .parse()
        .map_err(|_| anyhow!("Cactarium named sim version \"{}\"", resolved.version.version.escape_debug()))?;
    // An exact request answered with another version would import code the
    // user did not ask for; refuse rather than trust the server's matching.
    // Checked with the range itself, as the server matches: build metadata
    // (`=1.0.0` and `1.0.0+b`) does not tell versions apart.
    if exact.is_some()
        && let Ok(range) = slug.req()
        && !range.matches(&version)
    {
        bail!(
            "Asked Cactarium for {shown}@{}, and it answered with version {version}",
            slug.at.as_deref().unwrap_or_default()
        );
    }
    // Said, never refused: the version chosen is what was asked for, the
    // newest in range that has the sim.
    if let (Some(sim), Some(newer)) = (sim, resolved.newer_without_sim.as_deref()) {
        println!(
            "{}",
            format!("{owner}/{name}@{newer} no longer has the sim {sim}; importing {version}").yellow()
        );
    }
    // Its own file name (§4.8): the offline fallback above never finds it, and the failed
    // download below never falls back to a copy kept while it awaited review.
    let unreviewed = resolved.awaits_review();
    if unreviewed {
        crate::cactarium::warn_unreviewed(&resolved.slug);
    }
    let dest = simfile_cache_path(root, owner, name, sim, &version, unreviewed);
    // Downloaded whenever Cactarium answers, even when a copy of this
    // version is cached: a version's file can change under it (an admin
    // rereads a tag that was moved), and a copy kept by version alone would
    // be imported stale forever. The cached copy only stands in offline.
    // Checked (hash, and for one sim of several its stamp) before it is put
    // in the cache.
    let before = std::fs::read(&dest).ok();
    if let Err(e) = client.download_sim(owner, name, &version.to_string(), sim, &dest, unreviewed) {
        if before.is_none() || unreviewed {
            return Err(e);
        }
        println!("{}", format!("Could not download {shown}@{version}; using the cached copy.").dimmed());
        println!("{}", format!("{e:#}").dimmed());
        return Ok(dest);
    }
    match before {
        None => println!("Downloaded {shown}@{version} from {}", client.base()),
        Some(before) if std::fs::read(&dest).ok().as_deref() != Some(before.as_slice()) => println!(
            "{}",
            format!("{shown}@{version} changed on Cactarium; using the new copy")
                .yellow()
        ),
        Some(_) => {}
    }
    Ok(dest)
}

/// A Cactarium that cannot serve one sim of a multi-sim entry: it predates
/// them, and would read `owner/name/sim` as a package's thorn.
fn predates_multi_sim(client: &crate::cactarium::Client, shown: &str, detail: &str) -> anyhow::Error {
    anyhow!(
        "Cactarium at {} predates sims named as owner/name/sim and cannot serve {shown} ({detail})",
        client.base()
    )
}

/// `cactup login` (§8.10): store the API token for the Cactarium server
/// named by the `cactarium-url` knob, in `~/.cactup/credentials`
/// (owner-only), never as a knob itself.
pub fn login(ctx: &Ctx, token: Option<String>) -> Res<()> {
    let client = crate::cactarium::Client::new(&ctx.db.read()?);
    let token = match token {
        Some(token) => token,
        None => {
            println!("Create a token at {}/settings, then paste it here.", client.base());
            super::prompt_with_default("Token", "")?
        }
    };
    let token = token.trim();
    if token.is_empty() {
        bail!("No token given");
    }
    let path = crate::cactarium::credentials_path();
    crate::cactarium::store_token(&path, client.base(), token)?;
    println!("Stored the token for {} in '{}'", client.base(), path.display());
    Ok(())
}

/// `cactup sim publish <file.sim> <owner/name>` (§8.10): only a fully
/// specified file — every repo pinned, nothing dirty or untracked, every git
/// pin a registered package's and every download reviewed by Cactarium —
/// since the registry's promise is that anyone can reproduce it.
pub fn publish(ctx: &Ctx, file: &std::path::Path, target: &str, version: Option<&str>) -> Res<()> {
    use cactup_ecosystem_common::slug::Slug;
    let slug: Slug = target.parse().map_err(|e| anyhow!("\"{target}\" is not owner/name: {e}"))?;
    if slug.at.is_some() || slug.sha.is_some() || slug.thorn.is_some() {
        bail!("Publish to owner/name, with --version X.Y.Z to choose the version");
    }
    let text = std::fs::read_to_string(file).with_context(|| format!("Failed to read '{}'", file.display()))?;
    let sim = SimFile::from_toml(&text).map_err(|e| anyhow!("'{}': {e}", file.display()))?;
    let client = crate::cactarium::Client::new(&ctx.db.read()?);
    crate::sim::registered::check_publish(&client.clone().patient(), file, &sim)?;
    let published = client.publish_sim(slug.owner.as_str(), slug.name.as_str(), text.into_bytes(), version)?;
    print_published(&published);
    for warning in &published.warnings {
        println!("{}", warning.yellow());
    }
    Ok(())
}

/// `cactup stack publish` (§8.10): cut release `version` of stack
/// `owner/name` from its definition (and its own thornlist, for a flat
/// stack). The registry resolves and freezes it; a release never changes,
/// so publishing an existing version again is refused there.
pub fn publish_stack(
    ctx: &Ctx,
    definition: &std::path::Path,
    target: &str,
    version: &str,
    thornlist: Option<&std::path::Path>,
) -> Res<()> {
    use cactup_ecosystem_common::slug::Slug;
    let slug: Slug = target.parse().map_err(|e| anyhow!("\"{target}\" is not owner/name: {e}"))?;
    if slug.at.is_some() || slug.sha.is_some() || slug.thorn.is_some() {
        bail!("Name the stack as owner/name, and its version with --version");
    }
    let read = |path: &std::path::Path| {
        std::fs::read_to_string(path).with_context(|| format!("Failed to read '{}'", path.display()))
    };
    let request = cactup_ecosystem_common::api::ReleaseRequest {
        definition: read(definition)?,
        thornlist: thornlist.map(read).transpose()?,
        version: version.to_owned(),
    };
    let client = crate::cactarium::Client::new(&ctx.db.read()?);
    let published = client.publish_stack(slug.owner.as_str(), slug.name.as_str(), &request)?;
    print_published(&published);
    for warning in &published.warnings {
        println!("{}", warning.yellow());
    }
    Ok(())
}

/// `cactup refresh owner/name` (§8.10): have Cactarium look for new
/// release tags in a package's (or a repo-kept stack's) repository now, so a
/// release just tagged can be installed without waiting for the next poll.
pub fn refresh(ctx: &Ctx, target: &str) -> Res<()> {
    use cactup_ecosystem_common::slug::Slug;
    let slug: Slug = target.parse().map_err(|e| anyhow!("\"{target}\" is not owner/name: {e}"))?;
    if slug.at.is_some() || slug.sha.is_some() || slug.thorn.is_some() {
        bail!("Name the package or stack as owner/name");
    }
    let client = crate::cactarium::Client::new(&ctx.db.read()?);
    println!("Asking {} to check {} for new tags...", client.base(), slug.entry());
    let refreshed = client.refresh(slug.owner.as_str(), slug.name.as_str())?;
    print_refreshed(&refreshed);
    Ok(())
}

/// What a refresh found: new versions, and those awaiting review.
pub(crate) fn print_refreshed(refreshed: &cactup_ecosystem_common::api::Refreshed) {
    match refreshed.new_versions {
        0 => println!("{}: no new versions.", refreshed.slug),
        1 => println!("{}: {}", refreshed.slug, "1 new version.".green()),
        n => println!("{}: {}", refreshed.slug, format!("{n} new versions.").green()),
    }
    // New versions of a public entry may wait for an admin; until then
    // Cactarium neither serves nor lists them.
    match refreshed.awaiting_review {
        0 => {}
        1 => println!("{}", "1 version awaits admin review.".yellow()),
        n => println!("{}", format!("{n} versions await admin review.").yellow()),
    }
}

/// What a publish made, and whether anyone can have it yet: a release that
/// waits for review is not served, listed or resolved until it is approved.
fn print_published(published: &cactup_ecosystem_common::api::Published) {
    if published.visibility == "pending" {
        println!("Published {}: {}", published.slug.bold(), published.url);
        println!("{}", "It awaits admin review and cannot be installed until approved.".yellow());
    } else {
        println!("Published {} ({}): {}", published.slug.bold(), published.visibility, published.url);
    }
}

/// The knob values for the parfile's inputs (§5.1): from `--input`, else a
/// download of the input's URL, else asked for. An input left empty while
/// the user's global knob has a value takes the global value at submit (the
/// simulation records nothing for it); one with neither is an error now,
/// not at submit.
/// Where the `.sim`'s `repo-file` inputs come from, when it has any not
/// given with `--input`: the repository that Cactarium publishes it from, at
/// the commit of the version named by its `cactarium` stamp.
pub(crate) fn repo_source(
    ctx: &Ctx,
    sim: &SimFile,
    given: &[String],
    asker: Asker,
) -> Res<Option<crate::inputs::RepoSource>> {
    let given_knob = |knob: &str| given.iter().any(|g| g.split_once('=').is_some_and(|(k, _)| k == knob));
    let Some(first) = sim.inputs.iter().find(|i| i.repo_file.is_some() && !given_knob(&i.knob)) else { return Ok(None) };
    let Some(slug) = &sim.sim.cactarium else {
        bail!(
            "Input {} is a file in the simulation's repository, which this .sim does not name\n\
             Import it as owner/name, or {}.",
            first.knob,
            asker.give(&first.knob)
        );
    };
    repo_source_at(&crate::cactarium::Client::for_command(ctx)?, slug).map(Some)
}

/// [`repo_source`] for the version `slug` names, as `client` is told it. One awaiting review
/// is warned about (once: a published import already did).
pub(super) fn repo_source_at(client: &crate::cactarium::Client, slug: &impl std::fmt::Display) -> Res<crate::inputs::RepoSource> {
    let resolved = client.resolve(&slug.to_string(), "sim")?;
    if resolved.kind != "sim" {
        bail!("{} is a {}, not a sim", resolved.slug, resolved.kind);
    }
    if resolved.awaits_review() {
        crate::cactarium::warn_unreviewed(&resolved.slug);
    }
    let resolved = resolved.resolved;
    let url = resolved.url.ok_or_else(|| anyhow!("Cactarium names no repository for {slug}"))?;
    let commit = resolved.version.commit.ok_or_else(|| anyhow!("Cactarium names no commit for {slug}"))?;
    Ok(crate::inputs::RepoSource { url, commit })
}

/// Which command settles a `.sim`'s inputs, for the way to give a value
/// that is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asker {
    /// `import`, which takes `--input`.
    Import,
    /// `sim submit`/`run`/`create` with a `.sim`, which take the knob.
    Start,
}

impl Asker {
    /// How to give input `knob` a value, as the end of a hint.
    fn give(self, knob: &str) -> String {
        match self {
            Asker::Import => format!("pass --input {knob}=VALUE"),
            Asker::Start => format!("set it with `cactup knob -c {knob} VALUE`"),
        }
    }
}

/// Where fetched inputs come from, besides their URLs.
#[derive(Clone, Copy, Default)]
struct Fetching<'a> {
    /// The repository of the `repo-file` ones.
    repo: Option<&'a crate::inputs::RepoSource>,
    bundle: Option<&'a Bundle>,
}

fn settle_inputs(
    ctx: &Ctx,
    inputs: &[Input],
    given: &[String],
    interactive: bool,
    yes: bool,
    from: Fetching,
    asker: Asker,
) -> Res<IndexMap<String, String>> {
    let mut given_values = IndexMap::new();
    for pair in given {
        let (knob, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("--input wants KNOB=VALUE, not \"{pair}\""))?;
        if !inputs.iter().any(|i| i.knob == knob) {
            let known: Vec<&str> = inputs.iter().map(|i| i.knob.as_str()).collect();
            bail!("The parfile has no input {knob} (its inputs: {})", known.join(", "));
        }
        given_values.insert(knob.to_owned(), value.to_owned());
    }
    let db = ctx.db.read()?;
    // Resolved only when an input is fetched: finding it may read the machine.
    let mut dir = None;
    let policy = crate::inputs::SizePolicy::new(interactive, yes);
    let mut knobs = IndexMap::new();
    let mut missing = Vec::new();
    for input in inputs {
        let what = input.description.as_deref().map(|d| format!(" ({d})")).unwrap_or_default();
        let value = if let Some(value) = given_values.shift_remove(&input.knob) {
            Some(value)
        } else if input.url.is_some() || input.repo_file.is_some() {
            println!("Input {}{what}", input.knob.bold());
            if dir.is_none() {
                dir = Some(crate::inputs::inputs_dir(ctx)?);
            }
            let value = crate::inputs::fetch(dir.as_deref().expect("set above"), input, &policy, from.repo, from.bundle)
                .with_context(|| format!("Failed to fetch input {}", input.knob))?;
            println!("  {} = {}", input.knob, value.display());
            Some(value.display().to_string())
        } else if interactive {
            let global = db.knob(&input.knob).unwrap_or("");
            let answer = super::prompt_with_default(
                &format!("Value for the parfile's input {}{what}", input.knob),
                global,
            )?;
            // The global value, taken as offered, stays the global knob's.
            Some(answer).filter(|a| !a.is_empty() && a != global)
        } else {
            None
        };
        match value {
            Some(value) => {
                knobs.insert(input.knob.clone(), value);
            }
            None if db.knob(&input.knob).is_some() => {}
            None => missing.push(format!("{}{what}", input.knob)),
        }
    }
    if !missing.is_empty() {
        let hint = match asker {
            Asker::Import => "Pass each as --input KNOB=VALUE.",
            Asker::Start => "Set each with `cactup knob -c KNOB VALUE`.",
        };
        bail!("The parfile needs values for: {}\n{hint}", missing.join(", "));
    }
    Ok(knobs)
}

/// The build that the import runs: that of `cactup build <config>`, with
/// every build flag given to import.
fn build_command(args: &ImportArgs, config: &str) -> Res<BuildStartArgs> {
    let Commands::Build { start, .. } = parse(&["build".to_owned(), config.to_owned()])? else {
        unreachable!("parsed as build")
    };
    let mut start = *start;
    start.opts.flags = args.build_flags.clone();
    start.opts.ignore_machine = args.start_flags.ignore_machine;
    start.opts.universe = UniverseFlags { universe: args.build_universe.clone(), no_universe: args.no_build_universe };
    Ok(start)
}

/// The flags for `sim submit`/`run`: every start, universe and TOPOLOGY flag
/// given to import, passed through as given; the `.sim`'s run hints fill in
/// tasks, CPUs and GPUs per task and wall time where those give none. A
/// `.sim` suggests no node count (it is machine shaped), so without `-n` the
/// started command derives one from the tasks (§8.5).
fn start_args(sim: &SimFile, args: &ImportArgs) -> Vec<String> {
    let hints = sim.run.as_ref();
    let mut topology = args.topology.clone();
    topology.tasks = topology.tasks.or(hints.and_then(|h| h.tasks));
    topology.cpus = topology.cpus.or(hints.and_then(|h| h.cpus_per_task));
    topology.gpus_per_task = topology.gpus_per_task.or(hints.and_then(|h| h.gpus_per_task));
    let mut words = args.start_flags.to_args();
    words.extend(args.universe.to_args());
    words.extend(topology.to_args());
    // The hint stays text: the started command parses it like any typed one.
    if topology.wall_time.is_none()
        && let Some(wall) = hints.and_then(|h| h.walltime.clone())
    {
        words.extend(["--wall-time".to_owned(), wall]);
    }
    words
}

/// The `sim submit` (with `--submit`) or `sim run` (with `--run`) that
/// import starts for simulation `sim_name`, parsed like a typed command.
/// Its `--allocation` was laid into this command's knob overlay with the
/// rest of import's flags (`Commands::topology`, §5.1), so the started
/// command sees it as the allocation knob.
pub(crate) fn started_command(sim: &SimFile, args: &ImportArgs, sim_name: &str) -> Res<Commands> {
    let verb = if args.submit { "submit" } else { "run" };
    let mut command = vec!["sim".to_owned(), verb.to_owned(), sim_name.to_owned()];
    command.extend(start_args(sim, args));
    parse(&command)
}

/// Parse a cactup command line (without the program name), so the steps
/// import chains get every default exactly as typed commands would.
fn parse(words: &[String]) -> Res<Commands> {
    let argv = std::iter::once("cactup".to_owned()).chain(words.iter().cloned());
    Args::try_parse_from(argv).map(|a| a.command).map_err(|e| anyhow!("{e}"))
}

#[cfg(test)]
pub(crate) mod tests {
    /// The printed command pastes back as the words it was built from.
    #[test]
    fn printed_words_paste_back_as_themselves() {
        assert_eq!(super::paste_word("--job-name"), "--job-name");
        assert_eq!(super::paste_word("my job"), "'my job'");
        assert_eq!(super::paste_word("it's"), "'it'\\''s'");
        assert_eq!(super::paste_word(""), "''");
        assert_eq!(super::paste_word("01:00:00"), "01:00:00");
    }

    use super::*;
    use cactup_ecosystem_common::sim::{Parfile, ParfileKind, RunHints, SimMeta, ThornlistText};

    /// An installation has a .sim's code when every thorn the file builds
    /// is there from the same repo and every pinned repo is at its pin,
    /// clean; extra thorns do not matter. Each way it can differ is named.
    #[test]
    fn an_installation_matches_a_sim_only_at_its_exact_pins() {
        use crate::fetch::git::testrepo;
        use cactup_ecosystem_common::sim::RepoPin;
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream/carpetx");
        testrepo::init(&upstream);
        let v1 = testrepo::commit_tree(&upstream, &[("Makefile", "v1\n", false)]);
        let v2 = testrepo::commit_tree(&upstream, &[("Makefile", "v2\n", false)]);
        let (branch, _) = crate::fetch::git::head_of(&upstream).unwrap();
        let url = upstream.to_string_lossy().into_owned();
        let section = |checkout: &str| {
            format!("!TARGET = $ROOT\n!TYPE = git\n!URL = {url}\n!REPO_BRANCH = {branch}\n!NAME = carpetx\n!CHECKOUT =\n{checkout}\n")
        };
        let header = "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n";
        let sim = |checkout: &str, commit: gix::ObjectId| SimFile {
            format: cactup_ecosystem_common::SIM_FORMAT,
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
            thornlist: ThornlistText { filename: "bhns.th".into(), text: format!("{header}{}", section(checkout)), untracked: vec![] },
            parfile: Parfile { filename: "bhns.par".into(), kind: ParfileKind::Par, vars: vec![], text: "x\n".into() },
            inputs: vec![],
            repos: vec![RepoPin {
                name: "carpetx".into(),
                url: url.clone(),
                git_ref: Some(branch.clone()),
                commit: Some(commit.to_string()),
                sha256: None,
                cactarium: None,
                dirty: false,
            }],
            run: None,
            provenance: None,
        };

        // An installation of the repo at v1, with one more file than the
        // .sim builds.
        let root = tmp.path().join("install");
        let inst = Installation::new("t", &root);
        let live = format!("{header}{}", section("Makefile\nREADME.extra"))
            .replace("!NAME = carpetx\n", &format!("!NAME = carpetx\n!REPO_COMMIT = {v1}\n"));
        let list = crate::thornlist::parse(&live).unwrap();
        let mut progress = prodash::tree::Root::new().add_child("test plan");
        let plan = crate::fetch::plan(&list, &root, &mut progress).unwrap();
        let report = crate::fetch::execute(&plan, &root).unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        std::fs::create_dir_all(inst.live_thornlist().unwrap().parent().unwrap()).unwrap();
        std::fs::write(inst.live_thornlist().unwrap(), &live).unwrap();

        assert_eq!(differences(&inst, &sim("Makefile", v1)).unwrap(), Vec::<String>::new());
        let at_v2 = differences(&inst, &sim("Makefile", v2)).unwrap();
        assert!(at_v2.len() == 1 && at_v2[0].starts_with("carpetx is at "), "{at_v2:?}");
        let missing = differences(&inst, &sim("README", v1)).unwrap();
        assert_eq!(missing, ["README is not in its thornlist"]);

        // Auto-match skips an installation it cannot compare, here one whose
        // installation.toml a newer cactup wrote, even the active one with a
        // fetch record that agrees on every pin: the user never named it, so
        // it must not stop the import.
        crate::fetch::FetchState::record(&root, &report.records()).unwrap();
        let newer = tmp.path().join("newer");
        std::fs::create_dir_all(newer.join(".cactup")).unwrap();
        std::fs::copy(root.join(".cactup/fetch-state.toml"), newer.join(".cactup/fetch-state.toml")).unwrap();
        let schema = crate::installation::INSTALLATION.current + 1;
        std::fs::write(newer.join(".cactup/installation.toml"), format!("schema = {schema}\n")).unwrap();
        let entry = |alias: &str, path: &std::path::Path| crate::database::CactusInstallation {
            alias: alias.into(),
            release: None,
            path: path.display().to_string(),
            thornlist: None,
            simfile: None,
            stack: None,
            current_release: None,
            current_thornlist: None,
            stack_contact: None,
            unfetched_repos: IndexMap::new(),
            copied_from: None,
        };
        let ctx = ctx(&tmp.path().join("db"));
        ctx.db
            .update(|d| {
                d.installations.insert("newer".to_owned(), entry("newer", &newer));
                d.active_installation = Some("newer".to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(matching_installation(&ctx, &sim("Makefile", v1)).unwrap(), None);
        ctx.db
            .update(|d| {
                d.installations.insert("t".to_owned(), entry("t", &root));
                Ok(())
            })
            .unwrap();
        assert_eq!(matching_installation(&ctx, &sim("Makefile", v1)).unwrap().as_deref(), Some("t"));
        std::fs::write(root.join("Cactus/repos/carpetx/Makefile"), "edited\n").unwrap();
        assert_eq!(differences(&inst, &sim("Makefile", v1)).unwrap(), ["carpetx has uncommitted changes there"]);
    }

    /// The summary says what was done, finished or not, and where it stopped.
    #[test]
    fn the_summary_names_what_changed_and_where_it_stopped() {
        colored::control::set_override(false);
        let mut summary = Summary::default();
        summary.at("getting the inputs");
        assert_eq!(summary.render(false), "Import stopped while getting the inputs.\nNothing was changed.\n");
        summary.at("building");
        summary.did("installation", "bhns installed at '/i'".to_owned());
        assert_eq!(
            summary.render(false),
            "Import stopped while building.\nDone before that:\n  installation  bhns installed at '/i'\n"
        );
        assert_eq!(summary.next_after_failure().as_deref(), Some("Run the same import again once that is fixed."));
        // When the same command would not find the installation that it made.
        summary.rerun = Some("Run the import again with `-I bhns` in place of --new-installation".to_owned());
        assert_eq!(
            summary.next_after_failure().as_deref(),
            Some("Run the import again with `-I bhns` in place of --new-installation once that is fixed.")
        );
        // Nothing to go on from before the installation is there.
        summary.at("getting the inputs");
        let mut early = Summary::default();
        early.at("getting the inputs");
        assert_eq!(early.next_after_failure(), None);
        summary.at("building");
        summary.did("config", "bhns built".to_owned());
        summary.did("simulation", "bhns created at '/s'".to_owned());
        summary.did("start", "not started".to_owned());
        summary.next = Some("Submit it with `cactup -I bhns sim submit bhns`.".to_owned());
        assert_eq!(
            summary.render(true),
            "Imported:\n  installation  bhns installed at '/i'\n  config        bhns built\n  \
             simulation    bhns created at '/s'\n  start         not started\nSubmit it with `cactup -I bhns sim submit bhns`.\n"
        );
    }

    /// `import --in-place` refetches the installation to the file's pins,
    /// and stops, saying how it still differs, when a repo has uncommitted
    /// changes, which it leaves as they are.
    #[test]
    fn in_place_refetches_the_installation_to_the_files_pins() {
        use crate::fetch::git::testrepo;
        use cactup_ecosystem_common::sim::RepoPin;
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream/carpetx");
        testrepo::init(&upstream);
        let v1 = testrepo::commit_tree(&upstream, &[("Makefile", "v1\n", false)]);
        let v2 = testrepo::commit_tree(&upstream, &[("Makefile", "v2\n", false)]);
        let (branch, _) = crate::fetch::git::head_of(&upstream).unwrap();
        let url = upstream.to_string_lossy().into_owned();
        let list = format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n!TARGET = $ROOT\n!TYPE = git\n!URL = {url}\n\
             !REPO_BRANCH = {branch}\n!NAME = carpetx\n!CHECKOUT =\nMakefile\n"
        );
        let sim = |commit: gix::ObjectId| SimFile {
            format: cactup_ecosystem_common::SIM_FORMAT,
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
            thornlist: ThornlistText { filename: "bhns.th".into(), text: list.clone(), untracked: vec![] },
            parfile: Parfile { filename: "bhns.par".into(), kind: ParfileKind::Par, vars: vec![], text: "x\n".into() },
            inputs: vec![],
            repos: vec![RepoPin {
                name: "carpetx".into(),
                url: url.clone(),
                git_ref: Some(branch.clone()),
                commit: Some(commit.to_string()),
                sha256: None,
                cactarium: None,
                dirty: false,
            }],
            run: None,
            provenance: None,
        };

        let root = tmp.path().join("inst");
        let ctx = ctx(&tmp.path().join("db"));
        let entry = crate::database::CactusInstallation {
            alias: "t".into(),
            release: None,
            path: root.display().to_string(),
            thornlist: None,
            simfile: None,
            stack: None,
            current_release: None,
            current_thornlist: None,
            stack_contact: None,
            unfetched_repos: IndexMap::new(),
            copied_from: None,
        };
        ctx.db
            .update(move |d| {
                d.installations.insert("t".to_owned(), entry);
                d.active_installation = Some("t".to_owned());
                Ok(())
            })
            .unwrap();
        let inst = Installation::resolve(&ctx).unwrap();
        std::fs::create_dir_all(inst.live_thornlist().unwrap().parent().unwrap()).unwrap();
        std::fs::write(inst.source_thornlist(), "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n").unwrap();
        let file = tmp.path().join("bhns.sim");

        let left = refetch_to_pins(&ctx, &inst, &file, &sim(v1), None).unwrap_or_else(|e| panic!("{e:#}"));
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(std::fs::read_to_string(root.join("Cactus/Makefile")).unwrap(), "v1\n");
        let left = refetch_to_pins(&ctx, &inst, &file, &sim(v2), None).unwrap_or_else(|e| panic!("{e:#}"));
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(std::fs::read_to_string(root.join("Cactus/Makefile")).unwrap(), "v2\n");
        assert!(differences(&inst, &sim(v2)).unwrap().is_empty());

        std::fs::write(root.join("Cactus/repos/carpetx/Makefile"), "edited\n").unwrap();
        // The repo with uncommitted changes stays as it was, and is what
        // still differs; the message says how to refetch over it.
        let left = refetch_to_pins(&ctx, &inst, &file, &sim(v1), None).unwrap_or_else(|e| panic!("{e:#}"));
        assert_eq!(left, ["carpetx has uncommitted changes there"]);
        assert_eq!(std::fs::read_to_string(root.join("Cactus/repos/carpetx/Makefile")).unwrap(), "edited\n");
        let said = still_differs(&inst, &left, &file, &sim(v1));
        assert!(said.starts_with("Installation t still differs from the file:\n  carpetx has uncommitted"), "{said}");
        assert!(said.contains("inst refetch --overwrite-modified"), "{said}");
        assert!(!said.contains("cactup add"), "{said}");
        let said = still_differs(&inst, &["carpetx comes from https://example.org/fork.git there".to_owned()], &file, &sim(v1));
        assert!(said.contains("Take it out with `cactup -I t remove`"), "{said}");
        assert!(!said.contains("--overwrite-modified"), "{said}");

        // The whole import says the same, and its summary that the
        // installation was changed, though it stopped.
        colored::control::set_override(false);
        std::fs::write(&file, sim(v2).to_toml().unwrap()).unwrap();
        let argv = ["cactup", "import", &file.display().to_string(), "--in-place", "--yes"].map(str::to_owned);
        let Ok(Commands::Import(args)) = Args::try_parse_from(argv).map(|a| a.command) else { panic!("import") };
        let mut summary = Summary::default();
        let err = format!("{:#}", import(&ctx, &args, &mut summary).unwrap_err());
        assert!(err.contains("still differs from the file") && err.contains("--overwrite-modified"), "{err}");
        assert_eq!(
            summary.render(false),
            "Import stopped while fetching the sources.\nDone before that:\n  \
             installation  t refetched, but it still differs from the file\n"
        );
        assert_eq!(summary.next_after_failure().as_deref(), Some("Run the same import again once that is fixed."));
    }

    pub(crate) fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx {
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
            db: crate::database::Db::in_dir(dir),
        }
    }

    fn input(knob: &str) -> Input {
        Input {
            knob: knob.into(),
            description: Some("initial data".into()),
            url: None,
            sha256: None,
            unpack: false,
            path: None,
            fixups: vec![],
            repo_file: None,
        }
    }

    /// Inputs are settled before anything long runs: `--input` sets the
    /// simulation's own value; one left unset falls back to a global knob the
    /// user already has (recording nothing); one with neither fails now.
    #[test]
    fn inputs_come_from_flags_else_the_global_knob_else_fail_early() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = ctx(tmp.path());
        let inputs = [input("kadath-initial-data"), input("eos-table")];

        let err = format!("{:#}", settle_inputs(&ctx, &inputs, &[], false, false, Fetching::default(), Asker::Import).unwrap_err());
        assert!(
            err.contains("kadath-initial-data") && err.contains("eos-table") && err.contains("--input"),
            "{err}"
        );

        ctx.db
            .update(|db| {
                db.set_knob("eos-table", "/global/eos.h5".to_owned());
                Ok(())
            })
            .unwrap();
        let knobs =
            settle_inputs(&ctx, &inputs, &["kadath-initial-data=/id/bhns.info".to_owned()], false, false, Fetching::default(), Asker::Import)
                .unwrap();
        assert_eq!(knobs.len(), 1, "the global eos-table is used as is, not copied: {knobs:?}");
        assert_eq!(knobs["kadath-initial-data"], "/id/bhns.info");

        let err =
            format!("{:#}", settle_inputs(&ctx, &inputs, &["nope=1".to_owned()], false, false, Fetching::default(), Asker::Import).unwrap_err());
        assert!(err.contains("no input nope"), "{err}");
    }

    #[test]
    fn topology_takes_flags_over_the_files_suggestion() {
        let sim = SimFile {
            format: cactup_ecosystem_common::SIM_FORMAT,
            sim: SimMeta {
                name: "s".into(),
                summary: None,
                description: None,
                authors: vec![],
                license: None,
                contact: None,
                cactarium: None,
                root: "Cactus".into(),
            },
            thornlist: ThornlistText { filename: "s.th".into(), text: String::new(), untracked: vec![] },
            parfile: Parfile {
                filename: "s.par".into(),
                kind: ParfileKind::Par,
                vars: vec![],
                text: String::new(),
            },
            inputs: vec![],
            repos: vec![],
            run: Some(RunHints {
                tasks: Some(256),
                cpus_per_task: Some(8),
                gpus_per_task: None,
                walltime: Some("48:00:00".into()),
            }),
            provenance: None,
        };
        let args = ImportArgs::try_parse_from_args(&["s.sim", "-T", "64", "-q", "checkpt"]);
        assert_eq!(
            start_args(&sim, &args),
            ["--queue", "checkpt", "--tasks", "64", "--cpus", "8", "--wall-time", "48:00:00"]
        );
        // No node count of its own: `sim submit` derives it from the tasks.
        // An explicit one is passed through, as is a wall time given here.
        let args = ImportArgs::try_parse_from_args(&["s.sim", "-n", "2", "-w", "1:00:00"]);
        assert_eq!(
            start_args(&sim, &args),
            ["--nodes", "2", "--tasks", "256", "--cpus", "8", "--wall-time", "01:00:00"]
        );
    }

    fn sim_without_hints() -> SimFile {
        SimFile {
            format: cactup_ecosystem_common::SIM_FORMAT,
            sim: SimMeta {
                name: "s".into(),
                summary: None,
                description: None,
                authors: vec![],
                license: None,
                contact: None,
                cactarium: None,
                root: "Cactus".into(),
            },
            thornlist: ThornlistText { filename: "s.th".into(), text: String::new(), untracked: vec![] },
            parfile: Parfile {
                filename: "s.par".into(),
                kind: ParfileKind::Par,
                vars: vec![],
                text: String::new(),
            },
            inputs: vec![],
            repos: vec![],
            run: None,
            provenance: None,
        }
    }

    /// The start, universe and TOPOLOGY flags as one comparable string.
    fn shared(start: &StartFlags, universe: &UniverseFlags, topology: &TopologyFlags) -> String {
        format!("{start:?} {universe:?} {topology:?}")
    }

    /// Every flag of the groups `import` shares with `sim submit`/`sim run`
    /// parses under `import` (long form, and short form but for `-a`) and
    /// reaches the started command exactly as given. The flags are read off
    /// the groups' own clap definitions, so one added to a group later is
    /// covered without touching this test, and fails here if `to_args` does
    /// not pass it on.
    #[test]
    fn import_passes_every_shared_flag_through() {
        use clap::Args as _;
        let sim = sim_without_hints();
        let parse_import = |words: &[String]| {
            let mut argv: Vec<String> =
                ["cactup", "import", "s.sim", "--submit"].iter().map(|w| w.to_string()).collect();
            argv.extend(words.iter().cloned());
            match Args::try_parse_from(argv).map(|a| a.command) {
                Ok(Commands::Import(args)) => Some(args),
                _ => None,
            }
        };
        let defaults = parse_import(&[]).unwrap();
        let defaults = shared(&defaults.start_flags, &defaults.universe, &defaults.topology);
        let groups = [
            TopologyFlags::augment_args(clap::Command::new("g")),
            UniverseFlags::augment_args(clap::Command::new("g")),
            StartFlags::augment_args(clap::Command::new("g")),
        ];
        let mut checked = 0;
        for arg in groups.iter().flat_map(|g| g.get_arguments()) {
            let long = arg.get_long().unwrap_or_else(|| panic!("{} has no long form", arg.get_id()));
            // A value each kind of flag accepts: a count, a wall time, a name.
            let with = |flag: String| -> Option<(Vec<String>, ImportArgs)> {
                if !arg.get_action().takes_values() {
                    return parse_import(std::slice::from_ref(&flag)).map(|a| (vec![flag.clone()], a));
                }
                ["3", "1:00:00", "x"].iter().find_map(|v| {
                    let words = vec![flag.clone(), v.to_string()];
                    parse_import(&words).map(|a| (words, a))
                })
            };
            let (words, args) =
                with(format!("--{long}")).unwrap_or_else(|| panic!("--{long} does not parse under import"));
            let given = shared(&args.start_flags, &args.universe, &args.topology);
            assert_ne!(given, defaults, "--{long} changed nothing");
            assert_eq!(args.alias, None, "--{long}");
            if let Some(short) = arg.get_short().filter(|_| long != "allocation") {
                let (_, by_short) =
                    with(format!("-{short}")).unwrap_or_else(|| panic!("-{short} does not parse under import"));
                let by_short = shared(&by_short.start_flags, &by_short.universe, &by_short.topology);
                assert_eq!(by_short, given, "-{short}");
            }
            for verb in ["submit", "run"] {
                let mut command = vec!["sim".to_owned(), verb.to_owned(), "s".to_owned()];
                command.extend(start_args(&sim, &args));
                let started = match parse(&command).unwrap() {
                    Commands::Sim(SimCommand::Submit(start)) => start,
                    Commands::Sim(SimCommand::Run(run)) => run.start,
                    _ => unreachable!(),
                };
                let reached = shared(&started.start_flags, &started.universe, &started.topology);
                assert_eq!(reached, given, "{words:?} under `sim {verb}`");
            }
            checked += 1;
        }
        assert!(checked >= 19, "only {checked} shared flags found");

        // `-a` is the alias here; the account is `--allocation`.
        let args = parse_import(&["-a".to_owned(), "mine".to_owned()]).unwrap();
        assert_eq!((args.alias.as_deref(), args.topology.allocation.as_deref()), (Some("mine"), None));
        let args = parse_import(&["--allocation".to_owned(), "acct".to_owned()]).unwrap();
        assert_eq!((args.alias.as_deref(), args.topology.allocation.as_deref()), (None, Some("acct")));
        // Passed through like the rest, --allocation is also, as `-a` is
        // elsewhere, this command's allocation knob (`Commands::topology`):
        // the started command's resolve_topology reads it from there.
        let argv = ["cactup", "import", "s.sim", "--submit", "--allocation", "acct"];
        let overlay = Args::try_parse_from(argv).unwrap().knob_overlay().unwrap();
        assert_eq!(overlay.get("allocation").map(String::as_str), Some("acct"));
    }

    /// `import` takes everything `sim submit` and `sim run` take, but for
    /// what only names or creates a simulation there (`sim` and `config` are
    /// import's own `--sim`/`--config`, naming what it creates). Its
    /// `--force` and `--debug` are the build's, not theirs. A flag added to
    /// `sim submit`/`sim run` outside the shared groups fails here.
    #[test]
    fn import_accepts_what_sim_submit_and_run_accept() {
        use clap::CommandFactory;
        let mut cmd = Args::command();
        cmd.build();
        let import = cmd.find_subcommand("import").unwrap();
        let has: std::collections::HashSet<&str> =
            import.get_arguments().map(|a| a.get_id().as_str()).collect();
        let sim = cmd.find_subcommand("sim").unwrap();
        let missing = |verb: &str| -> Vec<String> {
            let sub = sim.find_subcommand(verb).unwrap();
            let ids = sub.get_arguments().map(|a| a.get_id().to_string());
            ids.filter(|id| !has.contains(id.as_str())).collect()
        };
        let own = ["parfile", "overwrite", "no_sim_check", "silent"];
        assert_eq!(missing("submit"), own);
        let mut run_own = own.to_vec();
        run_own.extend(["restart_id", "sim_dir"]);
        assert_eq!(missing("run"), run_own);
        // Only the allocation's short form is dropped, and only here.
        let short = |c: &clap::Command| {
            c.get_arguments().find(|a| a.get_id() == "allocation").unwrap().get_short()
        };
        assert_eq!(short(import), None);
        assert_eq!(short(sim.find_subcommand("submit").unwrap()), Some('a'));
    }

    /// `-j` reaches import's build, with or without --submit/--run, and is
    /// not the TOPOLOGY's `-J` (job name).
    #[test]
    fn import_make_jobs_reaches_the_build() {
        use crate::args::MakeJobs;
        let jobs_of = |words: &[&str]| {
            let args = ImportArgs::try_parse_from_args(words);
            (build_command(&args, "c").unwrap().opts.flags.make_jobs, args.topology.job_name)
        };
        assert_eq!(jobs_of(&["s.sim", "--submit", "-j", "8"]), (Some(MakeJobs::Count(8)), None));
        assert_eq!(jobs_of(&["s.sim", "--run", "--make-jobs", "max"]), (Some(MakeJobs::Max), None));
        assert_eq!(jobs_of(&["s.sim", "-j", "2"]), (Some(MakeJobs::Count(2)), None));
        assert_eq!(jobs_of(&["s.sim", "--submit", "-J", "x"]), (None, Some("x".to_owned())));
        assert_eq!(jobs_of(&["s.sim"]), (None, None));
    }

    /// Every flag of `cactup build` that says what to build, or how, is one
    /// of import's and reaches its build.
    #[test]
    fn every_build_flag_reaches_the_build_of_an_import() {
        use clap::CommandFactory;
        let start = |words: &[&str]| build_command(&ImportArgs::try_parse_from_args(words), "c").unwrap();
        let all = start(&[
            "s.sim", "-f", "--flavor", "cpu", "--debug", "--optimize", "--unsafe", "--profile", "--reconfig", "--clean",
            "-j", "4", "--virtual-executable", "exe", "--ignore-machine", "--build-universe", "u", "--universe", "v",
        ]);
        assert_eq!(all.name.as_deref(), Some("c"));
        assert_eq!(all.opts.flags.flavor.as_deref(), Some("cpu"));
        let f = &all.opts.flags;
        assert!(f.force && f.debug && f.optimize && f.unsafe_build && f.profile && f.reconfig && f.clean);
        assert!(f.make_jobs.is_some() && f.virtual_executable.is_some() && all.opts.ignore_machine);
        assert_eq!(all.opts.universe.universe.as_deref(), Some("u"));
        assert!(start(&["s.sim", "--optionlist", "o.cfg"]).opts.flags.optionlist.is_some());
        assert!(start(&["s.sim", "--no-build-universe"]).opts.universe.no_universe);

        let command = Args::command();
        let flags = |name: &str| -> std::collections::BTreeSet<String> {
            let command = command.find_subcommand(name).unwrap();
            command.get_arguments().filter_map(|a| a.get_long().map(str::to_owned)).collect()
        };
        let missing: Vec<String> = flags("build").difference(&flags("import")).cloned().collect();
        // The thornlist is the file's; the rest is of one build attempt.
        assert_eq!(missing, ["attempt-id", "block", "config-dir", "thornlist"]);
    }

    impl ImportArgs {
        fn try_parse_from_args(words: &[&str]) -> ImportArgs {
            let mut argv = vec!["cactup".to_owned(), "import".to_owned()];
            argv.extend(words.iter().map(|w| w.to_string()));
            match Args::try_parse_from(argv).unwrap().command {
                Commands::Import(args) => args,
                _ => unreachable!(),
            }
        }
    }

    /// A `.sim` as Cactarium stores it, stamped with `stamp`.
    pub(crate) fn stamped(stamp: &str) -> String {
        let mut sim = sim_without_hints();
        sim.sim.cactarium = Some(stamp.parse().unwrap());
        sim.to_toml().unwrap()
    }

    /// A `.sim` that names no Cactarium version.
    pub(crate) fn unstamped() -> String {
        sim_without_hints().to_toml().unwrap()
    }

    /// A `/resolve` answer for a sim entry.
    fn resolved(slug: &str, version: &str, sim: Option<&str>, newer_without_sim: Option<&str>) -> String {
        let mut answer = serde_json::json!({
            "slug": slug, "kind": "sim", "url": "https://github.com/et/sims", "contact": null,
            "version": version, "track": null, "tag": format!("sim-v{version}"), "commit": "c", "tree": null,
            "yanked": false, "yank-reason": null, "state": "ok", "curated": false, "published": 0
        });
        if let Some(sim) = sim {
            answer["sim"] = sim.into();
        }
        if let Some(newer) = newer_without_sim {
            answer["newer-without-sim"] = newer.into();
        }
        answer.to_string()
    }

    /// A fake Cactarium: `/resolve` answers with `answer(req)`, a download
    /// serves `file(path)` with its own sha256.
    fn cactarium(
        requests: usize,
        answer: impl Fn(&str) -> (&'static str, String) + Send + 'static,
        file: impl Fn(&str) -> String + Send + 'static,
    ) -> (crate::cactarium::Client, std::thread::JoinHandle<Vec<String>>) {
        let (base, heads) = crate::fetch::download::test_server::serve_with(requests, move |path| {
            if path.contains("/resolve?") {
                let (status, body) = answer(path);
                (status, "api-generation: 1\r\n".into(), body.into_bytes())
            } else {
                let body = file(path).into_bytes();
                let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &body);
                let sha: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
                ("200 OK", format!("x-sha256: {sha}\r\n"), body)
            }
        });
        (crate::cactarium::Client::at(&base), heads)
    }

    /// The cache keeps an entry that is one sim where it always did, and each
    /// sim of a multi-sim entry apart from the others of its version.
    #[test]
    fn the_sim_cache_keys_on_the_sim_name() {
        let root = Path::new("/c/simfiles");
        let v = |v: &str| v.parse::<TrackedVersion>().unwrap();
        assert_eq!(simfile_cache_path(root, "max", "bbh", None, &v("1.0.0"), false), root.join("max/bbh/1.0.0.sim"));
        assert_eq!(
            simfile_cache_path(root, "et", "cottonmouth-sims", Some("qc0-z4c"), &v("2026.5.1"), false),
            root.join("et/cottonmouth-sims/qc0-z4c/2026.5.1.sim")
        );
        assert_eq!(simfile_cache_path(root, "max", "bbh", None, &v("1.0.0"), true), root.join("max/bbh/1.0.0.unreviewed.sim"));
        assert_ne!(
            simfile_cache_path(root, "et", "s", Some("a"), &v("1.0.0"), false),
            simfile_cache_path(root, "et", "s", Some("b"), &v("1.0.0"), false)
        );
    }

    /// Only one version, written out in full, is exact: a range is not,
    /// whatever its digits, and neither is anything that is no version.
    #[test]
    fn only_one_version_is_exact() {
        use cactup_ecosystem_common::slug::Slug;
        let exact = |s: &str| exact_version(&s.parse::<Slug>().unwrap()).map(|v| v.to_string());
        assert_eq!(exact("et/s/a@=1.0.1").as_deref(), Some("1.0.1"));
        assert_eq!(exact("et/s/a@1.0.1").as_deref(), Some("1.0.1"));
        assert_eq!(exact("max/bbh@=2026.5.1").as_deref(), Some("2026.5.1"));
        // On a track, and on the default track named as one.
        assert_eq!(exact("o/n@mixed:=1.0.0").as_deref(), Some("mixed:1.0.0"));
        assert_eq!(exact("o/n@mixed:1.0.0").as_deref(), Some("mixed:1.0.0"));
        assert_eq!(exact("o/n@:1.0.0").as_deref(), Some("1.0.0"));
        assert_eq!(exact("o/n@:=1.0.0-rc.1").as_deref(), Some("1.0.0-rc.1"));
        assert_eq!(exact("o/n@mixed:^1.0.0"), None);
        // Build metadata, which a range's comparator drops, is kept as typed.
        assert_eq!(exact("o/n@=1.0.0+b").as_deref(), Some("1.0.0+b"));
        assert_eq!(exact("o/n@1.0.0+b.2").as_deref(), Some("1.0.0+b.2"));
        assert_eq!(exact("o/n@mixed:=1.0.0+b").as_deref(), Some("mixed:1.0.0+b"));
        for range in ["et/s/a@^1.0.0", "et/s/a@~2026.5.1", "et/s/a@>=1.0.0", "et/s/a@1", "et/s/a@1.0", "et/s/a"] {
            assert_eq!(exact(range), None, "{range}");
        }
        // Nothing typed can name a cache path that is not a version.
        assert!("o/n@=/abs/a.b.c".parse::<Slug>().map(|s| exact_version(&s)).ok().flatten().is_none());
    }

    /// `import` takes a file when one is there; otherwise a reference-like
    /// argument is a published sim (a sim name may carry a dot, and a typo
    /// like `Max/bbh` gets the reference's error), and a path-like one is a
    /// missing file.
    #[test]
    fn import_tells_a_file_from_a_published_sim() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("et/s");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "").unwrap();
        assert_eq!(source_of(&file).unwrap(), Source::File(file.canonicalize().unwrap()));
        let missing = tmp.path().join("bbh.sim");
        let err = format!("{:#}", source_of(&missing).unwrap_err());
        assert!(err.starts_with("Failed to find"), "{err}");
        for published in ["max/bbh", "max/bbh@1", "et/cottonmouth-sims/qc0-z4c@~2026.5", "et/x/bhns.gw230529", "max/a.sims", "Max/bbh"] {
            assert_eq!(source_of(Path::new(published)).unwrap(), Source::Published(published.to_owned()), "{published}");
        }
        for path in ["runs/qc0.sim", "runs/qc0-1.0.0.sim.gz", "bbh.sim", "./x/y", "/no/such/path", "~/x/y", "bbh"] {
            assert!(source_of(Path::new(path)).is_err(), "{path}");
        }
        // A mistyped reference says what is wrong with it.
        let nobody = crate::cactarium::Client::at("http://127.0.0.1:9");
        let err = format!("{:#}", fetch_published(&nobody, tmp.path(), "Max/bbh").unwrap_err());
        assert!(err.contains("neither a file nor a sim"), "{err}");
    }

    /// One sim of a multi-sim entry: the 3-part request goes to /resolve,
    /// the sim to the download as `?sim=`, the file is cached under the sim's
    /// name, and a newer version that dropped the sim is warned about, not
    /// refused. Two sims of one version are two files.
    #[test]
    fn one_sim_of_a_multi_sim_entry_is_fetched_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, heads) = cactarium(
            4,
            |path| {
                let sim = if path.contains("qc0-z4c") { "qc0-z4c" } else { "mag-tov" };
                let newer = (sim == "qc0-z4c").then_some("2026.6.0");
                ("200 OK", resolved(&format!("et/cottonmouth-sims/{sim}@2026.5.1"), "2026.5.1", Some(sim), newer))
            },
            |path| stamped(&format!("et/cottonmouth-sims/{}@2026.5.1", path.rsplit('=').next().unwrap())),
        );
        let qc0 = fetch_published(&client, tmp.path(), "et/cottonmouth-sims/qc0-z4c@~2026.5").unwrap();
        assert_eq!(qc0, tmp.path().join("et/cottonmouth-sims/qc0-z4c/2026.5.1.sim"));
        let text = std::fs::read_to_string(&qc0).unwrap();
        assert!(text.starts_with("format = 4\n"), "a 3-part stamp is format 4: {text}");
        let read = SimFile::from_toml(&text).unwrap();
        assert_eq!(read.sim.cactarium.unwrap().as_sim().unwrap().unwrap().as_str(), "qc0-z4c");

        let mag = fetch_published(&client, tmp.path(), "et/cottonmouth-sims/mag-tov").unwrap();
        assert_eq!(mag, tmp.path().join("et/cottonmouth-sims/mag-tov/2026.5.1.sim"));
        assert_ne!(std::fs::read_to_string(&mag).unwrap(), text);

        let heads = heads.join().unwrap();
        assert!(heads[0].starts_with("GET /api/v1/resolve?req=et/cottonmouth-sims/qc0-z4c%40~2026.5&kind=sim "), "{}", heads[0]);
        assert!(heads[1].starts_with("GET /api/v1/sims/et/cottonmouth-sims/2026.5.1/download?sim=qc0-z4c "), "{}", heads[1]);
        assert!(heads[2].starts_with("GET /api/v1/resolve?req=et/cottonmouth-sims/mag-tov&kind=sim "), "{}", heads[2]);
        assert!(heads[3].starts_with("GET /api/v1/sims/et/cottonmouth-sims/2026.5.1/download?sim=mag-tov "), "{}", heads[3]);
    }

    /// A version whose file changed on Cactarium (a moved tag that an admin
    /// reread) is downloaded again, not taken from the cache by its version.
    #[test]
    fn a_changed_version_replaces_the_cached_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = served.clone();
        let (client, heads) = cactarium(
            4,
            |_| ("200 OK", resolved("et/cottonmouth-sims/qc0-z4c@2026.5.1", "2026.5.1", Some("qc0-z4c"), None)),
            move |_| {
                let stamp = "et/cottonmouth-sims/qc0-z4c@2026.5.1";
                match count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => stamped(stamp),
                    _ => format!("{}# fixed\n", stamped(stamp)),
                }
            },
        );
        let path = fetch_published(&client, tmp.path(), "et/cottonmouth-sims/qc0-z4c@=2026.5.1").unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("# fixed"));
        assert_eq!(fetch_published(&client, tmp.path(), "et/cottonmouth-sims/qc0-z4c@=2026.5.1").unwrap(), path);
        assert!(std::fs::read_to_string(&path).unwrap().ends_with("# fixed\n"));
        assert_eq!(heads.join().unwrap().len(), 4);
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// A Cactarium nobody answers for. Not a stopped test server's address: a test running
    /// alongside may bind that port again. Port 1 is privileged, so no test server ever has it.
    fn nothing_listens() -> crate::cactarium::Client {
        crate::cactarium::Client::at("http://127.0.0.1:1")
    }

    /// An entry that is one sim is addressed and cached as before: no
    /// `?sim=`, and a copy downloaded before (an exact version) is used as it
    /// is, offline too.
    #[test]
    fn a_one_sim_entry_is_fetched_and_cached_as_before() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, heads) = cactarium(
            2,
            |_| ("200 OK", resolved("max/bbh@1.2.0", "1.2.0", None, None)),
            |_| stamped("max/bbh@1.2.0"),
        );
        let path = fetch_published(&client, tmp.path(), "max/bbh@1").unwrap();
        assert_eq!(path, tmp.path().join("max/bbh/1.2.0.sim"));
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("format = 1\n"));
        let heads = heads.join().unwrap();
        assert!(heads[1].starts_with("GET /api/v1/sims/max/bbh/1.2.0/download "), "{}", heads[1]);

        // Offline.
        let gone = nothing_listens();
        assert_eq!(fetch_published(&gone, tmp.path(), "max/bbh@=1.2.0").unwrap(), path);
    }

    /// A fake Cactarium for sims that await review: `/resolve` says `x-cactarium-unreviewed`
    /// as `header` says (or, with `pending`, marks the version `review = "pending"`), and
    /// a download fails while `fail_download` is set.
    fn unreviewed_cactarium(
        name: &'static str,
        requests: usize,
        header: bool,
        pending: bool,
        fail_download: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> (crate::cactarium::Client, std::thread::JoinHandle<Vec<String>>) {
        let (base, heads) = crate::fetch::download::test_server::serve_with(requests, move |path| {
            if path.contains("/resolve?") {
                let mut answer: serde_json::Value = serde_json::from_str(&resolved(&format!("max/{name}@1.2.0"), "1.2.0", None, None)).unwrap();
                if pending {
                    answer["review"] = "pending".into();
                }
                let extra = if header { "x-cactarium-unreviewed: true\r\n" } else { "" };
                ("200 OK", format!("api-generation: 1\r\n{extra}"), answer.to_string().into_bytes())
            } else if fail_download.load(std::sync::atomic::Ordering::SeqCst) {
                ("503 Service Unavailable", "api-generation: 1\r\n".into(), b"{}".to_vec())
            } else {
                let body = stamped(&format!("max/{name}@1.2.0")).into_bytes();
                let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &body);
                let sha: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
                ("200 OK", format!("x-sha256: {sha}\r\n"), body)
            }
        });
        crate::cactarium::TEST_TOKENS.lock().unwrap().insert(base.clone(), "cactarium_admin".into());
        (crate::cactarium::Client::at(&base).including_unreviewed(true), heads)
    }

    /// A sim awaiting review (said by the header, or by the version's own state) is cached as
    /// `<version>.unreviewed.sim`; no offline fallback, and none after a failed download, ever
    /// uses it. The request carried the header and the token.
    #[test]
    fn an_unreviewed_sim_is_cached_apart_and_never_used_offline() {
        use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
        for (header, pending) in [(true, false), (false, true)] {
            let tmp = tempfile::tempdir().unwrap();
            let fail = Arc::new(AtomicBool::new(false));
            let (client, heads) = unreviewed_cactarium("bbh", 4, header, pending, fail.clone());
            let path = fetch_published(&client, tmp.path(), "max/bbh@1").unwrap();
            assert_eq!(path, tmp.path().join("max/bbh/1.2.0.unreviewed.sim"), "header {header}, pending {pending}");
            assert!(path.is_file());
            assert!(!tmp.path().join("max/bbh/1.2.0.sim").exists());
            assert!(crate::cactarium::WARNED.lock().unwrap().iter().any(|w| w == "max/bbh@1.2.0"));

            // The download fails: the copy kept while it awaited review is not taken.
            fail.store(true, Ordering::SeqCst);
            let err = format!("{:#}", fetch_published(&client, tmp.path(), "max/bbh@1").unwrap_err());
            assert!(err.contains("503"), "{err}");

            let heads = heads.join().unwrap();
            assert_eq!(heads.len(), 4);
            for head in &heads {
                let head = head.to_ascii_lowercase();
                assert!(head.contains("x-cactarium-include-unreviewed: true"), "{head}");
                assert!(head.contains("authorization: bearer cactarium_admin"), "{head}");
            }

            // Offline: an exact version finds no cached copy, since the one there is unreviewed.
            let gone = nothing_listens();
            let err = format!("{:#}", fetch_published(&gone, tmp.path(), "max/bbh@=1.2.0").unwrap_err());
            assert!(err.contains("isn't reachable"), "{err}");

            // An approved copy of the same version is what the fallback does find.
            std::fs::write(tmp.path().join("max/bbh/1.2.0.sim"), stamped("max/bbh@1.2.0")).unwrap();
            assert_eq!(fetch_published(&gone, tmp.path(), "max/bbh@=1.2.0").unwrap(), tmp.path().join("max/bbh/1.2.0.sim"));
        }
    }

    /// The sweep after a download deletes an unreviewed copy named by no installation once it is
    /// past the grace period, whether or not its version was reviewed since. It keeps a copy named
    /// by an installation, one still within the grace, the one just downloaded, reviewed copies,
    /// and files at depths never written by the cache.
    #[test]
    fn the_sweep_keeps_unreviewed_copies_only_while_named() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = std::time::SystemTime::now() - UNREVIEWED_GRACE - std::time::Duration::from_secs(3600);
        let file = |rel: &str, aged: bool| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x").unwrap();
            if aged {
                std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
            }
            path
        };
        let reviewed_since = file("max/bbh/1.2.0.unreviewed.sim", true);
        file("max/bbh/1.2.0.sim", true);
        let rejected = file("max/bbh/1.3.0.unreviewed.sim", true);
        let one_of_several = file("et/sims/qc0/2026.5.1.unreviewed.sim", true);
        let named = file("max/bbh/1.4.0.unreviewed.sim", true);
        let fresh = file("max/bbh/1.5.0.unreviewed.sim", false);
        let shallow = file("max/1.0.0.unreviewed.sim", true);
        let deep = file("et/sims/qc0/x/1.0.0.unreviewed.sim", true);

        assert_eq!(sweep_unreviewed(root, &[named.clone(), root.join("elsewhere.sim")]), 3);
        for gone in [&reviewed_since, &rejected, &one_of_several] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        for kept in [&named, &fresh, &shallow, &deep, &root.join("max/bbh/1.2.0.sim")] {
            assert!(kept.exists(), "{}", kept.display());
        }
        // An installation's record names it by another spelling of the same path.
        let named2 = file("max/bbh/1.6.0.unreviewed.sim", true);
        assert_eq!(sweep_unreviewed(root, &[root.join("max/./bbh/1.6.0.unreviewed.sim")]), 1);
        assert!(named2.exists());
        assert!(!named.exists(), "no longer named");
    }

    /// A download sweeps after it worked: an old unnamed copy goes, and the copy just written,
    /// named by no installation yet, stays.
    #[test]
    fn a_download_sweeps_and_keeps_its_own_copy() {
        use std::sync::{atomic::AtomicBool, Arc};
        let tmp = tempfile::tempdir().unwrap();
        let old = std::time::SystemTime::now() - UNREVIEWED_GRACE - std::time::Duration::from_secs(3600);
        let stale = tmp.path().join("max/bbh/1.1.0.unreviewed.sim");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, "x").unwrap();
        std::fs::File::options().write(true).open(&stale).unwrap().set_modified(old).unwrap();
        let (client, _heads) = unreviewed_cactarium("bbh", 4, true, false, Arc::new(AtomicBool::new(false)));
        let mut asked = false;
        let path = fetch_and_sweep(&client, tmp.path(), "max/bbh@1", || {
            asked = true;
            Vec::new()
        })
        .unwrap();
        assert!(asked);
        assert_eq!(path, tmp.path().join("max/bbh/1.2.0.unreviewed.sim"));
        assert!(path.is_file());
        assert!(!stale.exists());
    }

    /// The inputs' repository is read from a version awaiting review with a warning, and a
    /// published import that already warned about the same sim does not warn twice.
    #[test]
    fn the_repository_of_an_unreviewed_sim_is_warned_about_once() {
        use std::sync::{atomic::AtomicBool, Arc};
        let tmp = tempfile::tempdir().unwrap();
        let (client, _) = unreviewed_cactarium("bbo", 4, true, false, Arc::new(AtomicBool::new(false)));
        let warned = || crate::cactarium::WARNED.lock().unwrap().iter().filter(|w| *w == "max/bbo@1.2.0").count();
        let slug: cactup_ecosystem_common::slug::Slug = "max/bbo@1.2.0".parse().unwrap();
        let before = warned();
        let source = repo_source_at(&client, &slug).unwrap();
        assert_eq!(source.url, "https://github.com/et/sims");
        assert_eq!(warned(), before + 1);
        fetch_published(&client, tmp.path(), "max/bbo@1").unwrap();
        repo_source_at(&client, &slug).unwrap();
        assert_eq!(warned(), before + 1, "said once");
    }

    /// A sim that does not await review keeps its plain name, and a download failure still
    /// falls back to the copy kept for it.
    #[test]
    fn a_reviewed_sim_keeps_its_name_and_its_fallback() {
        use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
        let tmp = tempfile::tempdir().unwrap();
        let fail = Arc::new(AtomicBool::new(false));
        let (client, _) = unreviewed_cactarium("bbh", 4, false, false, fail.clone());
        let path = fetch_published(&client, tmp.path(), "max/bbh@1").unwrap();
        assert_eq!(path, tmp.path().join("max/bbh/1.2.0.sim"));
        fail.store(true, Ordering::SeqCst);
        assert_eq!(fetch_published(&client, tmp.path(), "max/bbh@1").unwrap(), path);
    }

    /// A Cactarium from before multi-sim entries reads the third segment as
    /// a thorn: it refuses a sim name that is no thorn name, or answers for
    /// the whole entry without naming the sim. Both fail, saying why, and
    /// nothing is downloaded.
    #[test]
    fn a_cactarium_without_multi_sim_entries_fails_clearly() {
        let tmp = tempfile::tempdir().unwrap();
        let refused = r#"{"error":{"code":"bad-request","message":"invalid: 'et/s/qc0-z4c' is not a Cactarium reference: 'qc0-z4c' is not a thorn name"}}"#;
        let (client, _) = cactarium(1, move |_| ("400 Bad Request", refused.to_owned()), |_| unreachable!());
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/qc0-z4c").unwrap_err());
        assert!(err.contains("predates sims named as owner/name/sim") && err.contains("et/s/qc0-z4c"), "{err}");

        let (client, _) = cactarium(1, |_| ("200 OK", resolved("et/s@1.0.0", "1.0.0", None, None)), |_| unreachable!());
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/qc0@1").unwrap_err());
        assert!(err.contains("predates sims named as owner/name/sim") && err.contains("names no sim"), "{err}");
        assert!(!tmp.path().join("et").exists(), "nothing downloaded");
    }

    /// A bare `owner/name` of a multi-sim entry: Cactarium's refusal,
    /// which lists its sims, is what the user reads.
    #[test]
    fn a_bare_multi_sim_entry_relays_its_sims() {
        let tmp = tempfile::tempdir().unwrap();
        let refused = r#"{"error":{"code":"bad-request","message":"et/s holds several sims, each named: et/s/a, et/s/b; name one, as owner/name/sim[@range]"}}"#;
        let (client, _) = cactarium(1, move |_| ("400 Bad Request", refused.to_owned()), |_| unreachable!());
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s@1").unwrap_err());
        assert_eq!(err, "et/s holds several sims, each named: et/s/a, et/s/b; name one, as owner/name/sim[@range]");
    }

    /// The file downloaded must be stamped as the sim asked for; another is
    /// refused and not kept. A third segment that is no sim name is refused
    /// before anything is asked.
    #[test]
    fn the_file_must_be_the_sim_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, _) = cactarium(
            2,
            |_| ("200 OK", resolved("et/s/a@1.0.0", "1.0.0", Some("a"), None)),
            |_| stamped("et/s/b@1.0.0"),
        );
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/a").unwrap_err());
        assert!(err.contains("et/s/a@1.0.0") && err.contains("et/s/b@1.0.0"), "{err}");
        assert!(!tmp.path().join("et/s/a/1.0.0.sim").exists());

        let nobody = crate::cactarium::Client::at("http://127.0.0.1:9");
        let err = format!("{:#}", fetch_published(&nobody, tmp.path(), "et/s/Qc0").unwrap_err());
        assert!(err.contains("is not a sim"), "{err}");
    }

    /// A range written with a full version (`^2026.5.1`, `~2026.5.1`,
    /// `>=1.0.0`) is a range: the newest match is taken, not refused for
    /// differing from the digits typed.
    #[test]
    fn a_range_with_a_full_version_is_a_range() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, _) = cactarium(
            7,
            |_| ("200 OK", resolved("et/cottonmouth-sims/qc0-z4c@2026.5.3", "2026.5.3", Some("qc0-z4c"), None)),
            |_| stamped("et/cottonmouth-sims/qc0-z4c@2026.5.3"),
        );
        let want = tmp.path().join("et/cottonmouth-sims/qc0-z4c/2026.5.3.sim");
        for req in ["^2026.5.1", "~2026.5.1", ">=2026.0.0"] {
            let got = fetch_published(&client, tmp.path(), &format!("et/cottonmouth-sims/qc0-z4c@{req}"));
            assert_eq!(got.unwrap_or_else(|e| panic!("{req}: {e:#}")), want);
        }
        // Exact is still exact.
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/cottonmouth-sims/qc0-z4c@=2026.5.1").unwrap_err());
        assert!(err.contains("answered with version 2026.5.3"), "{err}");
    }

    /// A current Cactarium refuses a third segment that is no thorn name for
    /// a package, in words close to an old one's: that is relayed as is,
    /// not taken for a registry that predates multi-sim entries.
    #[test]
    fn a_current_cactariums_refusal_is_relayed() {
        let tmp = tempfile::tempdir().unwrap();
        let refused = r#"{"error":{"code":"bad-request","message":"invalid: 'qc0-z4c' in 'et/carpetx/qc0-z4c' is not a thorn name"}}"#;
        let (client, _) = cactarium(1, move |_| ("400 Bad Request", refused.to_owned()), |_| unreachable!());
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/carpetx/qc0-z4c").unwrap_err());
        assert_eq!(err, "invalid: 'qc0-z4c' in 'et/carpetx/qc0-z4c' is not a thorn name");
    }

    /// One sim of several, downloaded before: downloaded again while
    /// Cactarium answers (the copy is checked against it), and used as it
    /// is when the download fails, or, for an exact version, when
    /// Cactarium cannot be reached.
    #[test]
    fn one_sim_of_several_is_cached_and_used_offline() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, heads) = cactarium(
            5,
            |_| ("200 OK", resolved("et/s/a@1.0.0", "1.0.0", Some("a"), None)),
            |_| stamped("et/s/a@1.0.0"),
        );
        let path = fetch_published(&client, tmp.path(), "et/s/a@1").unwrap();
        assert_eq!(path, tmp.path().join("et/s/a/1.0.0.sim"));
        let first = std::fs::read(&path).unwrap();
        assert_eq!(fetch_published(&client, tmp.path(), "et/s/a@=1.0.0").unwrap(), path);
        assert_eq!(std::fs::read(&path).unwrap(), first);
        // The server stops after this /resolve: the download fails, and the
        // copy downloaded before stands in.
        assert_eq!(fetch_published(&client, tmp.path(), "et/s/a@=1.0.0").unwrap(), path);
        let heads = heads.join().unwrap();
        assert!(heads[3].contains("/download?sim=a "), "the second import downloaded again: {}", heads[3]);
        let gone = nothing_listens();
        assert_eq!(fetch_published(&gone, tmp.path(), "et/s/a@=1.0.0").unwrap(), path);
        // Offline, another sim of that version is not that copy.
        assert!(fetch_published(&gone, tmp.path(), "et/s/b@=1.0.0").is_err());
    }

    /// An answer about another sim than the one asked for, or naming a sim
    /// when none was asked for, is refused before anything is downloaded.
    #[test]
    fn an_answer_about_another_sim_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, _) =
            cactarium(2, |_| ("200 OK", resolved("et/s/b@1.0.0", "1.0.0", Some("b"), None)), |_| unreachable!());
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/a").unwrap_err());
        assert!(err.contains("the sim a of et/s, and it answered with b"), "{err}");
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s@1").unwrap_err());
        assert!(err.contains("with the sim b; name the sim that you want, as et/s/b"), "{err}");
        assert!(!tmp.path().join("et").exists(), "nothing downloaded");
    }

    /// A file with no stamp is not the sim asked for: refused, and not
    /// left in the cache.
    #[test]
    fn a_sim_without_a_stamp_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, _) =
            cactarium(2, |_| ("200 OK", resolved("et/s/a@1.0.0", "1.0.0", Some("a"), None)), |_| unstamped());
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/a").unwrap_err());
        assert!(err.contains("does not say which sim it is"), "{err}");
        assert!(!tmp.path().join("et/s/a/1.0.0.sim").exists());
    }

    /// A version on a track: cached as `track:X.Y.Z.sim` beside the others,
    /// downloaded by that version with `?sim=`, and an exact request on a
    /// track is held to it and imports offline from that copy.
    #[test]
    fn a_tracked_version_is_downloaded_and_cached_as_such() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, heads) = cactarium(
            4,
            |_| ("200 OK", resolved("et/s/a@mixed:1.0.0", "mixed:1.0.0", Some("a"), None)),
            |_| stamped("et/s/a@mixed:1.0.0"),
        );
        let path = fetch_published(&client, tmp.path(), "et/s/a@mixed:=1.0.0").unwrap();
        assert_eq!(path, tmp.path().join("et/s/a/mixed:1.0.0.sim"));
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/a@mixed:=1.0.1").unwrap_err());
        assert!(err.contains("answered with version mixed:1.0.0"), "{err}");
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/a@:1.0.0").unwrap_err());
        assert!(err.contains("answered with version mixed:1.0.0"), "the default track is another track: {err}");
        let heads = heads.join().unwrap();
        assert!(heads[0].starts_with("GET /api/v1/resolve?req=et/s/a%40mixed%3A%3D1.0.0&kind=sim "), "{}", heads[0]);
        assert!(heads[1].starts_with("GET /api/v1/sims/et/s/mixed:1.0.0/download?sim=a "), "{}", heads[1]);
        let gone = nothing_listens();
        assert_eq!(fetch_published(&gone, tmp.path(), "et/s/a@mixed:1.0.0").unwrap(), path);
    }

    /// Build metadata: the server matches without it, so `@=1.0.0` answered
    /// with `1.0.0+b` (and `@=1.0.0+b` with `1.0.0+b`) is what was asked
    /// for; the copy is cached under the version answered, and an offline
    /// `@=1.0.0+b` finds it. Another version is still refused.
    #[test]
    fn build_metadata_does_not_tell_versions_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, _) = cactarium(
            5,
            |_| ("200 OK", resolved("et/s/a@1.0.0+b", "1.0.0+b", Some("a"), None)),
            |_| stamped("et/s/a@1.0.0+b"),
        );
        let path = fetch_published(&client, tmp.path(), "et/s/a@=1.0.0+b").unwrap_or_else(|e| panic!("{e:#}"));
        assert_eq!(path, tmp.path().join("et/s/a/1.0.0+b.sim"));
        assert_eq!(fetch_published(&client, tmp.path(), "et/s/a@=1.0.0").unwrap_or_else(|e| panic!("{e:#}")), path);
        let err = format!("{:#}", fetch_published(&client, tmp.path(), "et/s/a@=1.0.1+b").unwrap_err());
        assert!(err.contains("et/s/a@=1.0.1+b, and it answered with version 1.0.0+b"), "{err}");
        let gone = nothing_listens();
        assert_eq!(fetch_published(&gone, tmp.path(), "et/s/a@=1.0.0+b").unwrap(), path);
    }
}
