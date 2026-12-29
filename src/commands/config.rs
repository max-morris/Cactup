//! `cactup config` — the config subsystem (spec §7).

use super::build as build_cmd;
use super::use_cmd::active_mark;
use super::Ctx;
use crate::args::ConfigCommand;
use crate::build::attempt::BuildAttempt;
use crate::build::{self, ConfigMeta, OptionlistSource};
use crate::database::{Db, PIN_CONFIG};
use crate::installation::Installation;
use crate::sim::cache;
use crate::Res;
use anyhow::bail;
use colored::Colorize;
use std::fs;
use std::path::Path;

pub fn dispatch(ctx: &Ctx, cmd: ConfigCommand) -> Res<()> {
    let installation = Installation::resolve(ctx)?;
    match cmd {
        ConfigCommand::List => list(ctx, &installation),
        ConfigCommand::Show { name } => show(ctx, &installation, name.as_deref()),
        ConfigCommand::Use { name, pin } => super::use_cmd::config(ctx, &installation, name.as_deref(), pin),
        ConfigCommand::Delete { name, force } => delete(&ctx.db, &installation, &name, force),
        ConfigCommand::Delta { name } => {
            super::delta::config_delta(&installation, name, ctx.globals.verbose)
        }
    }
}

/// The config names in this installation, oldest-built first, with metadata
/// when present (half-built configs have none).
pub fn list_configs(cactus_root: &Path) -> Res<Vec<(String, Option<ConfigMeta>)>> {
    let configs_dir = cactus_root.join("configs");
    let mut out = Vec::new();
    let entries = match fs::read_dir(&configs_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = ConfigMeta::load(cactus_root, &name)?;
        out.push((name, meta));
    }
    out.sort_by(|(an, a), (bn, b)| {
        let key = |m: &Option<ConfigMeta>| m.as_ref().and_then(|m| m.built);
        key(a).cmp(&key(b)).then_with(|| an.cmp(bn))
    });
    Ok(out)
}

/// The bracketed suffix `list` prints after a config's name — `[built …]`,
/// `[built]`, `[incomplete]`, or, when a build is actually in flight for a
/// config that has not completed one yet, the in-flight phrase instead of
/// the bare "[incomplete]" that would otherwise wrongly suggest a rebuild.
/// Takes no `Machine`: `list` renders every config in one pass and must
/// never round-trip the scheduler per row (§7.9) — omitting the parameter
/// makes that a compile-time guarantee rather than a convention to remember.
fn list_suffix(cactus_root: &Path, name: &str, meta: Option<&ConfigMeta>) -> String {
    if build::is_complete(cactus_root, name) {
        return match meta.and_then(|m| m.built) {
            Some(built) => format!(" [built {}]", built.format("%Y-%m-%d %H:%M")),
            None => " [built]".to_owned(),
        };
    }
    let config_dir = cactus_root.join("configs").join(name);
    match build_cmd::in_flight_build(&config_dir, name, None) {
        Some(phrase) => format!(" [{phrase}]"),
        None => " [incomplete]".to_owned(),
    }
}

/// `cactup config list`: every config in the active installation (port of
/// list-configurations, §7.1).
fn list(ctx: &Ctx, installation: &Installation) -> Res<()> {
    let cactus_root = installation.cactus_root()?;
    let configs = list_configs(&cactus_root)?;
    if configs.is_empty() {
        println!("{}", "No configs in this installation.".bright_red());
        return Ok(());
    }
    let active = installation.meta()?.active_config;
    let mark = active_mark(&ctx.db.read()?, PIN_CONFIG);
    for (name, meta) in configs {
        print!("- {}{}", name.bold(), list_suffix(&cactus_root, &name, meta.as_ref()));
        if active.as_deref() == Some(&name) {
            print!("{mark}");
        }
        println!();
    }
    Ok(())
}

/// What the installation's live thornlist currently holds, from the DB
/// entry's provenance fields: an explicit-source refetch (which records
/// `current_*`) outranks install-time provenance, which is never rewritten.
/// When `unfetched_repos` (§2.1) is non-empty, the tree only partially
/// conforms to that provenance — some repos were skipped or failed the last
/// refetch — so that is appended too rather than silently claimed away.
fn live_thornlist_source(entry: &crate::database::CactusInstallation) -> String {
    let (release, from_list) = if entry.current_release.is_some() || entry.current_thornlist.is_some()
    {
        (entry.current_release.as_deref(), entry.current_thornlist.as_deref())
    } else {
        (entry.release.as_deref(), entry.thornlist.as_deref())
    };
    let simfile = entry.simfile.as_deref().filter(|_| entry.current_release.is_none() && entry.current_thornlist.is_none());
    let mut source = match (release, from_list) {
        (Some(release), _) => format!("release {release}"),
        (None, _) if let Some(simfile) = simfile => format!("from the .sim file {simfile}"),
        (None, _) if let Some(stack) = entry.stack.as_deref().filter(|_| simfile.is_none() && entry.current_thornlist.is_none()) => {
            format!("stack {stack}")
        }
        (None, Some(list)) => format!("custom, from {list}"),
        (None, None) => "custom installation".to_owned(),
    };
    if !entry.unfetched_repos.is_empty() {
        let failed = entry.failed_repo_count();
        let skipped = entry.skipped_repo_count();
        if failed > 0 {
            source.push_str(&format!(
                " (partial: {failed} repo(s) failed to fetch, {skipped} skipped)"
            ));
        } else {
            source.push_str(&format!(" (partial: {skipped} repo(s) not fetched)"));
        }
    }
    source
}

/// `cactup config show [name]`: the active config, or a named one, in detail.
pub(crate) fn show(ctx: &Ctx, installation: &Installation, name: Option<&str>) -> Res<()> {
    let cactus_root = installation.cactus_root()?;

    // No name → the contextually-relevant config: the active one.
    let active = installation.meta()?.active_config;
    let name = match name {
        Some(name) => name.to_owned(),
        None => active.clone().ok_or_else(|| anyhow::anyhow!("No active config; see `cactup config list`"))?,
    };
    let name = name.as_str();

    // A config whose first build has not succeeded has no record of its
    // own yet: what its latest attempt is to record says what it is.
    let meta = match ConfigMeta::load(&cactus_root, name)? {
        Some(meta) => meta,
        None => {
            let config_dir = cactus_root.join("configs").join(name);
            let Some(id) = BuildAttempt::latest_id(&config_dir)? else {
                bail!("No config named \"{name}\" in this installation (see `cactup config list`)");
            };
            BuildAttempt::open(&config_dir, id)?.meta.config_meta
        }
    };
    print!("{}", meta.name.bold());
    if active.as_deref() == Some(name) {
        print!("{}", active_mark(&ctx.db.read()?, PIN_CONFIG));
    }
    println!();
    // Labeled for what it actually is: "flavor" would misdescribe a config
    // built from a --optionlist file, and — now that the choice is sticky —
    // that path is what the next bare rebuild will use, so it is worth naming.
    match &meta.optionlist_source {
        OptionlistSource::Optionlist(path) => println!("  optionlist: {path}"),
        OptionlistSource::Flavor(v) => println!("  flavor: {v}"),
    }
    // The bare path misleads on a custom installation: the live list's fixed
    // filename is `installation-default.th` whatever content it holds, so
    // the path alone can't say whether it's stock or custom. Say which
    // resolution rule produced the path and, for the live list, what it
    // actually holds.
    let provenance = if installation.is_live_thornlist(&meta.thornlist)? {
        let source = ctx
            .db
            .read()
            .ok()
            .and_then(|db| db.installations.get(&installation.alias).map(live_thornlist_source));
        match source {
            Some(source) => format!("the installation's live list: {source}"),
            None => "the installation's live list".to_owned(),
        }
    } else if Path::new(&meta.thornlist).is_file() {
        "recorded from --thornlist".to_owned()
    } else {
        // resolve_thornlist rule 3: the recorded file is gone, so a rebuild
        // silently uses the config's snapshot — worth surfacing here.
        format!(
            "recorded from --thornlist; {}",
            "unreadable; builds use the snapshot".yellow()
        )
    };
    println!("  thornlist: {} ({provenance})", meta.thornlist);
    println!("  machine: {}", meta.machine);
    let queues = if meta.runs_on.queues.is_empty() { "any".to_owned() } else { meta.runs_on.queues.join(", ") };
    println!("  runs on: {queues}  gpu: {}", meta.runs_on.gpu);
    if let Some(queue) = &meta.runs_on.default_queue {
        println!("  default queue: {queue}");
    }
    if let Some(universe) = &meta.universe {
        println!("  universe: {universe} (coerce-run-universe: {})", meta.coerce_run_universe);
    }
    println!(
        "  flags: debug={} optimize={} unsafe={} profile={}",
        meta.flags.debug, meta.flags.optimize, meta.flags.unsafe_build, meta.flags.profile
    );
    println!("  config-id: {}", meta.config_id);
    println!("  build-id: {}", meta.build_id);
    if let Some(built) = meta.built {
        println!("  built: {built}");
    }
    if build::is_complete(&cactus_root, name) {
        println!("  status: complete");
    } else {
        // No machine resolved for `config show` — the attempt's own
        // recorded metadata is what answers §7.9's "in flight?" here.
        let config_dir = cactus_root.join("configs").join(name);
        match build_cmd::in_flight_build(&config_dir, name, None) {
            Some(phrase) => println!("  status: incomplete; {phrase}"),
            None => println!("  status: incomplete"),
        }
    }
    Ok(())
}

/// [`crate::database::Database::clear_once`] for the config pin; no database
/// lock is taken when there is nothing to clear.
fn clear_pin(db: &Db) -> Res<bool> {
    if db.read()?.knob(PIN_CONFIG).is_none() {
        return Ok(false);
    }
    db.update(|database| Ok(database.clear_once(PIN_CONFIG)))
}

fn delete(db: &Db, installation: &Installation, name: &str, force: bool) -> Res<()> {
    let cactus_root = installation.cactus_root()?;
    let config_dir = cactus_root.join("configs").join(name);
    if !config_dir.is_dir() {
        bail!("No config named \"{name}\" in this installation");
    }
    // §7.1: warn+refuse when simulations were built from this config.
    let registry = installation.simulations()?;
    let dependents: Vec<&str> = registry
        .simulations
        .iter()
        .filter(|(_, e)| e.config == name)
        .map(|(n, _)| n.as_str())
        .collect();
    if !dependents.is_empty() && !force {
        bail!(
            "{} simulation(s) were built from config \"{name}\": {}\nPass -f to delete anyway; \
             they keep working, without config metadata.",
            dependents.len(),
            dependents.join(", ")
        );
    }

    // §11: same for test runs — and unlike sims they hold no frozen exe, so
    // re-running their testsuite needs the config rebuilt.
    let tests = installation.tests()?;
    let test_dependents: Vec<&str> = tests
        .tests
        .iter()
        .filter(|(_, e)| e.config == name)
        .map(|(n, _)| n.as_str())
        .collect();
    if !test_dependents.is_empty() && !force {
        bail!(
            "{} test run(s) use config \"{name}\": {}\nPass -f to delete anyway; rerunning them \
             needs the config rebuilt.",
            test_dependents.len(),
            test_dependents.join(", ")
        );
    }

    // §7.9: a build attempt lives (and, while queued, may still be written
    // by a compute node this process can't see) inside `config_dir` for the
    // attempt's whole life — pulling it out from under a live build fails
    // that build in a confusing way rather than a clear one. No machine is
    // resolved for `config delete`, so this reads the attempt's own
    // recorded metadata only, same as the guards above.
    if let Some(phrase) = build_cmd::in_flight_build(&config_dir, name, None)
        && !force
    {
        bail!(
            "{phrase}; run `cactup build stop {name}` first, or pass -f to delete anyway"
        );
    }

    fs::remove_dir_all(&config_dir)?;
    let exe = build::executable_path(&cactus_root, name);
    if exe.exists() {
        fs::remove_file(&exe)?;
    }

    // §7.1: deleting the active config repoints to the most-recently-built
    // remaining config; only zero configs left ⇒ null-config.
    let locked = installation.locked()?;
    let mut meta = locked.meta()?;
    if meta.active_config.as_deref() == Some(name) {
        let remaining = list_configs(&cactus_root)?;
        meta.active_config = remaining
            .iter()
            .rev() // most-recently-built last in the sorted list
            .find(|(_, m)| m.is_some())
            .or(remaining.last())
            .map(|(n, _)| n.clone());
        locked.set_meta(&meta)?;
        // Nobody chose the next one, so a pin set for this one goes (§3.4).
        // The config is gone already: a failure must not say otherwise.
        let cleared = match clear_pin(db) {
            Ok(true) => "; the pin is cleared",
            Ok(false) => "",
            Err(e) => {
                eprintln!("{}", format!("Warning: could not clear the pin: {e:#}").yellow());
                ""
            }
        };
        match &meta.active_config {
            Some(next) => println!("Active config switched to {}{cleared}.", next.bold()),
            None => println!("No configs left{cleared}."),
        }
    }
    drop(locked);

    // GC the executable caches: dropping the config's exe may have orphaned
    // its CACHE/exe/<build-id> entry under sim-home (§8.1) or test-home
    // (§11.4). Best-effort — sims built from it keep their own frozen
    // (hard-linked) exe either way.
    if let Ok(inst_meta) = installation.meta() {
        if let Ok(sim_home) = inst_meta.sim_home() {
            let _ = cache::gc(sim_home, None);
        }
        if let Ok(test_home) = inst_meta.test_home() {
            let _ = cache::gc(test_home, None);
        }
    }
    println!("{}", format!("Deleted config {}.", name.bold()).bright_green());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn live_thornlist_source_prefers_refetch_provenance() {
        let entry = |release: Option<&str>,
                     thornlist: Option<&str>,
                     current_release: Option<&str>,
                     current_thornlist: Option<&str>| {
            crate::database::CactusInstallation {
                alias: "et".into(),
                release: release.map(str::to_owned),
                path: "/inst".into(),
                thornlist: thornlist.map(str::to_owned),
                simfile: None,
                stack: None,
                stack_contact: None,
                current_release: current_release.map(str::to_owned),
                current_thornlist: current_thornlist.map(str::to_owned),
                unfetched_repos: Default::default(),
                copied_from: None,
            }
        };
        // Install-time provenance, never refetched.
        assert_eq!(live_thornlist_source(&entry(Some("ET_2026_05"), None, None, None)), "release ET_2026_05");
        assert_eq!(
            live_thornlist_source(&entry(None, Some("/p/forks.th"), None, None)),
            "custom, from /p/forks.th"
        );
        assert_eq!(live_thornlist_source(&entry(None, None, None, None)), "custom installation");
        // An explicit-source refetch outranks install-time provenance — in
        // both directions (release install refetched to a custom list, and
        // custom install refetched to a release).
        assert_eq!(
            live_thornlist_source(&entry(Some("ET_2026_05"), None, None, Some("/p/forks.th"))),
            "custom, from /p/forks.th"
        );
        assert_eq!(
            live_thornlist_source(&entry(None, Some("/p/forks.th"), Some("ET_2026_11"), None)),
            "release ET_2026_11"
        );
    }

    /// §2.1's `unfetched_repos`: a partial adoption is surfaced as a suffix
    /// on whichever provenance string would otherwise be returned, and is
    /// silent when the tree fully conforms. A failed repo (an error) is
    /// worded differently from a merely-skipped one (a choice).
    #[test]
    fn live_thornlist_source_flags_partial_conformance() {
        use crate::database::{UnfetchedReason, UnfetchedRepo};

        let mut partial = crate::database::CactusInstallation {
            alias: "et".into(),
            release: Some("ET_2026_05".into()),
            path: "/inst".into(),
            thornlist: None,
            simfile: None,
            stack: None,
            current_release: None,
            current_thornlist: None,
            stack_contact: None,
            unfetched_repos: Default::default(),
            copied_from: None,
        };
        assert_eq!(live_thornlist_source(&partial), "release ET_2026_05");

        let mut unfetched = indexmap::IndexMap::new();
        unfetched.insert(
            "cactusbase".to_owned(),
            UnfetchedRepo {
                reason: UnfetchedReason::Skipped,
                thorns: vec!["CactusBase/Boundary".to_owned()],
                detail: Some("worktree modified".to_owned()),
            },
        );
        partial.unfetched_repos = unfetched;
        assert_eq!(
            live_thornlist_source(&partial),
            "release ET_2026_05 (partial: 1 repo(s) not fetched)"
        );

        let mut with_failure = indexmap::IndexMap::new();
        with_failure.insert(
            "openpmd-api".to_owned(),
            UnfetchedRepo {
                reason: UnfetchedReason::Failed,
                thorns: vec!["ExternalLibraries/openPMD".to_owned()],
                detail: Some("connection reset by peer".to_owned()),
            },
        );
        partial.unfetched_repos = with_failure;
        assert_eq!(
            live_thornlist_source(&partial),
            "release ET_2026_05 (partial: 1 repo(s) failed to fetch, 0 skipped)"
        );
    }

    #[test]
    fn delete_gcs_orphaned_cache_entry_only() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = Installation::new("et", tmp.path().join("et"));
        let sim_home = tmp.path().join("simhome");
        fs::create_dir_all(&sim_home).unwrap();
        {
            let locked = inst.locked().unwrap();
            let mut meta = locked.meta().unwrap();
            meta.sim_home = Some(sim_home.clone());
            locked.set_meta(&meta).unwrap();
        }

        let root = inst.cactus_root().unwrap();
        let cfg_dir = root.join("configs").join("bbh");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("cactup-config.toml"),
            r#"
            name = "bbh"
            flavor = "default"
            thornlist = "installation-default.th"
            machine = "fake"
            config-id = "config-bbh-1"
            build-id = "build-bbh-1"
            "#,
        )
        .unwrap();

        // The config's "built" exe, hard-linked into the sim-home cache (§8.1).
        let exe = build::executable_path(&root, "bbh");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"bbh binary").unwrap();
        let orphan = cache::ensure_cached(&sim_home, "build-bbh-1", &exe).unwrap();

        // A cache entry from an older build that a simulation still links.
        let old_src = tmp.path().join("old-binary");
        fs::write(&old_src, b"old binary").unwrap();
        let kept = cache::ensure_cached(&sim_home, "build-bbh-0", &old_src).unwrap();
        cache::link_into(&kept, &sim_home.join("sim-frozen-exe")).unwrap();
        fs::remove_file(&old_src).unwrap();

        delete(&Db::in_dir(&inst.root.join("db")), &inst, "bbh", false).unwrap();

        assert!(!root.join("configs/bbh").exists());
        assert!(!exe.exists());
        assert!(!orphan.exists(), "the deleted config's cache entry is reaped");
        assert!(kept.exists(), "a sim-referenced cache entry survives");
    }

    /// A minimal in-flight (submitted, no outcome) build attempt for
    /// `config`, reproduced here rather than shared from
    /// `commands::build::tests` — that module's own fixtures are private to
    /// it, same convention as `testsuite::run::tests::fake_machine` being
    /// reproduced in `commands::build::tests` instead of exported.
    fn make_in_flight_attempt(config_dir: &Path, cactus_root: &Path, config: &str, job_id: &str) {
        let meta = crate::build::attempt::BuildMeta {
            attempt_id: 0,
            config: config.to_owned(),
            optionlist_source: OptionlistSource::Flavor("default".to_owned()),
            machine: "fake".to_owned(),
            alias: "et".to_owned(),
            config_dir: config_dir.to_owned(),
            cactus_root: cactus_root.to_owned(),
            install_root: cactus_root.to_owned(),
            submitted: true,
            job_id: job_id.to_owned(),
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
            config_meta: toml::from_str(&format!(
                r#"
                schema = 1
                name = "{config}"
                flavor = "default"
                thornlist = "{config}.th"
                machine = "fake"
                config-id = "cfg-{config}"
                build-id = "build-{config}"
                "#
            ))
            .unwrap(),
            vars: Default::default(),
            knobs: Default::default(),
            timestamps: crate::build::attempt::Timestamps::default(),
            outcome: None,
        };
        crate::build::attempt::BuildAttempt::create(
            crate::build::attempt::BuildAttempt::attempt_dir(config_dir, 0),
            meta,
        )
        .unwrap();
    }

    /// §7.9's second race: `execute` writes into `config_dir` for a build
    /// attempt's whole life, including one still queued on a compute node
    /// this process can't see — `delete` must refuse while that is true, and
    /// `-f` still gets the job done.
    #[test]
    fn delete_refuses_while_a_build_is_live_and_succeeds_with_force() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = Installation::new("et", tmp.path().join("et"));
        let root = inst.cactus_root().unwrap();
        let config_dir = root.join("configs").join("mp");
        fs::create_dir_all(&config_dir).unwrap();
        make_in_flight_attempt(&config_dir, &root, "mp", "JOB-1");

        let err = delete(&Db::in_dir(&inst.root.join("db")), &inst, "mp", false).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("JOB-1"), "{msg}");
        assert!(config_dir.is_dir(), "a refused delete must leave the config directory alone");

        delete(&Db::in_dir(&inst.root.join("db")), &inst, "mp", true).unwrap();
        assert!(!config_dir.is_dir(), "-f proceeds with the delete");
    }

    /// `list_suffix` takes no `Machine` at all — `config list` renders every
    /// config in one pass and must never round-trip the scheduler per row
    /// (§7.9) — yet an in-flight attempt still replaces the bare
    /// "[incomplete]" with something legible, from recorded metadata alone.
    #[test]
    fn list_suffix_reports_in_flight_without_a_machine() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Cactus");
        let config_dir = root.join("configs").join("mp");
        fs::create_dir_all(&config_dir).unwrap();
        // No cactup-config.toml — never finished a build — but an in-flight
        // attempt sits queued.
        make_in_flight_attempt(&config_dir, &root, "mp", "JOB-1");

        let suffix = list_suffix(&root, "mp", None);
        assert!(suffix.contains("JOB-1"), "{suffix}");
        assert!(!suffix.contains("[incomplete]"), "{suffix}");
    }
}
