mod args;
mod build;
mod build_info;
mod bundle;
mod cactarium;
mod cli;
mod closure;
mod commands;
mod cow;
mod database;
mod deps;
mod fetch;
mod format;
mod freeze;
mod inputs;
mod installation;
mod lock;
mod manifest;
mod mdb;
mod neterr;
mod objcache;
mod par;
mod progress;
mod scheduler;
mod shell;
mod sim;
mod tail;
mod template;
mod testsuite;
mod thornlist;
mod timing;
mod tls;
mod treecopy;
mod update;
mod walltime;
// The corpus parser: used by build.rs (via include!) at build time, and by
// the crate only in tests — hence cfg(test).
#[cfg(test)]
mod wisdom_parse;

use crate::args::{BuildCommand, Commands, SimCommand, TestCommand};
use crate::commands::Ctx;
use crate::database::Db;
use std::path::PathBuf;
use std::sync::LazyLock;

type Res<T> = anyhow::Result<T>;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// cactup's home: `$CACTUP_HOME` when it is set to an absolute path (the
/// installer honors the same variable), else `~/.cactup`.
pub static CACTUP_ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
    match std::env::var_os("CACTUP_HOME").filter(|v| !v.is_empty()).map(PathBuf::from) {
        Some(home) if home.is_absolute() => return home,
        Some(home) => {
            use colored::Colorize;
            eprintln!(
                "{}",
                format!("Warning: ignoring CACTUP_HOME='{}': not an absolute path", home.display())
                    .yellow()
            );
        }
        None => {}
    }
    let home_dir = std::env::home_dir().expect("Failed to get home directory");
    home_dir.join(".cactup")
});

/// Is this the compute-node side of a job (D11)? Such a run must stay
/// hermetic: no wisdom, no update check, no machine-database notice — it
/// only reads what was frozen into its own metadata at submit time.
fn compute_node_path(command: &Commands) -> bool {
    match command {
        Commands::Sim(SimCommand::Run(run)) => run.sim_dir.is_some(),
        Commands::Test(TestCommand::Run(run)) => run.test_dir.is_some(),
        // The build compute-node path, reachable either bare (`cactup build
        // --config-dir …`) or through the explicit `build run` subcommand a
        // generated submit script uses.
        Commands::Build { start, command: None } => start.config_dir.is_some(),
        Commands::Build { command: Some(BuildCommand::Run(run)), .. } => run.config_dir.is_some(),
        _ => false,
    }
}

fn main() -> Res<()> {
    let result = run();
    remove_leftover_tempfiles();
    if let Err(e) = &result
        && let Some(hint) = neterr::take_hint()
    {
        // As Rust prints it, so that the hint comes last.
        eprintln!("Error: {e:?}\n{hint}");
        std::process::exit(1);
    }
    result
}

/// A command that came back `Ok` with the interrupt flag set fails as
/// interrupted all the same (exit status 1, like any interrupted error): the
/// first Ctrl-C promised "stopping", and a run that was cut into must not
/// read as a clean success. An error stays the error it is.
fn interrupted_unless_failed(result: Res<()>, interrupted: bool) -> Res<()> {
    match result {
        Ok(()) if interrupted => Err(anyhow::anyhow!("Interrupted")),
        result => result,
    }
}

/// On the way out, Ok or Err, interrupted or not: remove every gix lock and
/// temp file this process still has registered. A fetch given up on (Ctrl-C,
/// a remote gone quiet: `fetch::watch`) is abandoned on a thread still stuck
/// in its read, holding what it took — a repo's `shallow.lock` above all,
/// which would make every later fetch of that repo fail — and that thread
/// never drops it. (The second Ctrl-C's abort cleans them up the same way.)
pub(crate) fn remove_leftover_tempfiles() {
    gix::tempfile::registry::cleanup_tempfiles();
}

fn run() -> Res<()> {
    // Before anything else: as the build cache's compiler wrapper (or its
    // probe) this process is not a cactup command at all. It runs once per
    // compile with `make` waiting on it, and must stay clear of everything
    // below — the interrupt handler, the DB, the update check.
    objcache::wrapper::run_if_invoked();

    // First, while the process is still single-threaded: it removes an
    // environment variable.
    update::take_updated_marker();
    timing::start();

    // Grace count 1: the FIRST Ctrl-C sets the interrupt flag — which every
    // long-running path polls, so cactup winds down within moments (locks
    // released, tempfiles cleaned) — and the SECOND aborts on the spot. Both
    // facts are announced immediately, because a grace period the user
    // cannot see just reads as a hung process.
    //
    // SAFETY: the handler runs in signal context, so it may not lock,
    // allocate, or block. A raw write(2) to fd 2 through a File that never
    // owns the fd (mem::forget skips the close) is async-signal-safe; std's
    // Stderr handle is not (it locks and may allocate).
    let announce = || {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        let mut stderr = unsafe { std::fs::File::from_raw_fd(2) };
        let _ =
            stderr.write_all(b"\ncactup: interrupted, stopping (Ctrl-C again aborts instantly)\n");
        std::mem::forget(stderr);
    };
    unsafe {
        gix::interrupt::init_handler(1, announce)?;
    }

    // `-K NAME VALUE` is folded into `-K NAME=VALUE` before clap parses.
    let argv = args::normalize_knob_args(std::env::args_os());
    // A retired flag stops the command before anything else happens — before
    // clap could object to something unrelated, and before any update check,
    // MDB sync, or machine detection.
    if let Some(notice) = args::retired_flag_notice(&argv) {
        anyhow::bail!(notice);
    }
    let args = cli::parse(argv);
    shell::set_trace(args.globals.trace);
    tls::set_validate_certs(!args.globals.no_validate_certs);
    // The `-K` overlay (§5.1), `-a`/`--mail`/`-M` included: every DB
    // snapshot this command reads carries these values, nothing persists
    // them. A disagreement with `-K` stops the command here, before anything
    // runs.
    database::set_knob_overrides(args.knob_overlay()?);

    let ctx = Ctx {
        globals: args.globals,
        db: Db::open()?,
    };
    let compute_node = compute_node_path(&args.command);
    // D11 backstop: a job's run never rewrites a user-MDB overlay.
    mdb::migrate::COMPUTE_NODE.store(compute_node, std::sync::atomic::Ordering::Relaxed);
    let updating = matches!(args.command, Commands::Update { .. });
    // Any `cactup knob …`: the user is configuring cactup — possibly turning
    // `autoupdate` off right now — so updating underneath them is wrong.
    let configuring = matches!(args.command, Commands::Knob { .. });

    // §17: before dispatch, never after — an update re-runs this same
    // command in the new build, so checking after it would run it twice.
    // Never on a compute node (D11), never for `cactup knob` (above), and
    // `cactup update` does it itself.
    if !compute_node && !updating && !configuring {
        // An update re-execs into the new build, which prints its own timing;
        // this process's part of it is not reported.
        let span = timing::span("auto-update check");
        update::maybe_auto_update(&ctx);
        // A check that fails says nothing, so neither does its hint.
        neterr::take_hint();
        drop(span);
        if gix::interrupt::is_triggered() {
            timing::report();
            anyhow::bail!("Interrupted");
        }
    }
    // §17: a binary pinned to an older MDB generation keeps working on the
    // last revision of that generation; say so loudly until it is updated.
    // `cactup update` reports it after its own sync instead.
    let notice = (build_info::is_dist() && !compute_node && !updating
        && ctx.globals.mdb_path.is_none())
    .then(|| {
        let _span = timing::span("mdb generation notice");
        update::mdb_generation_notice()
    })
    .flatten();
    if let Some(notice) = notice {
        use colored::Colorize;
        eprintln!("\n{}\n", notice.yellow().bold());
    }
    // §3: to somebody who types it, never in a script's output or a job's.
    if let Some(new) = args.command.silent_means().filter(|_| !compute_node)
        && std::io::IsTerminal::is_terminal(&std::io::stderr())
    {
        use colored::Colorize;
        eprintln!("{}", format!("Warning: --silent is deprecated. Use {new}.").yellow());
    }
    if args.command.asks_nothing() {
        commands::never_ask();
    }

    // The log-follow views end via Ctrl-C: for them it is how the command
    // finishes, not an interrupt of it.
    let ends_on_ctrl_c = match &args.command {
        Commands::Sim(SimCommand::Log { follow, follow_out, follow_err, .. })
        | Commands::Test(TestCommand::Log { follow, follow_out, follow_err, .. }) => {
            *follow || *follow_out || *follow_err
        }
        Commands::Build { command: Some(BuildCommand::Log { follow, follow_out, follow_err, .. }), .. } => {
            *follow || *follow_out || *follow_err
        }
        _ => false,
    };
    // Skip the random post-command wisdom where it would be noise: the
    // compute-node path must stay hermetic (D11), and after a follow view's
    // Ctrl-C a trailing aphorism reads as clutter.
    let suppress_wisdom = compute_node || ends_on_ctrl_c || matches!(args.command, Commands::Wisdom); // no double dose

    let command_span = timing::span("command");
    let result = match args.command {
        Commands::Releases { all } => commands::releases::dispatch(&ctx, all),
        Commands::List => commands::list::dispatch(&ctx),
        Commands::Show => commands::show::dispatch(&ctx),
        Commands::Use { alias } => commands::use_cmd::dispatch(&ctx, alias),
        Commands::Install(install) => commands::install::dispatch(&ctx, install),
        Commands::Import(import) => commands::import::dispatch(&ctx, import),
        Commands::Bundle(args::BundleCommand::Import(args)) => commands::bundle::import(&ctx, &args),
        Commands::Bundle(args::BundleCommand::Install(args)) => commands::bundle::install(&ctx, args),
        Commands::Refresh { target } => commands::import::refresh(&ctx, &target),
        Commands::Login { token } => commands::import::login(&ctx, token),
        Commands::Download(args::DownloadCommand::Submit { url, note }) => commands::download::submit(&ctx, &url, note),
        Commands::Add { packages, replace, force, upgrade, upgrade_all, no_deps, ignore_claim, yes, dry_run } => {
            let flags =
                commands::add::AddFlags { replace, force, upgrade, upgrade_all, no_deps, ignore_claim, yes, dry_run };
            commands::add::dispatch(&ctx, &packages, &flags)
        }
        Commands::Remove { packages, force, no_deps, yes, dry_run } => {
            commands::add::remove(&ctx, &packages, &commands::add::RemoveFlags { force, no_deps, yes, dry_run })
        }
        Commands::Claims(cmd) => commands::claims::dispatch(&ctx, cmd),
        Commands::Package(crate::args::PackageCommand::Init(args)) => commands::package::init(&ctx, &args),
        Commands::Stack(crate::args::StackCommand::Init(args)) => commands::stack::init(&ctx, &args),
        Commands::Stack(crate::args::StackCommand::Publish { definition, target, version, thornlist }) => {
            commands::import::publish_stack(&ctx, &definition, &target, &version, thornlist.as_deref())
        }
        Commands::Inst(cmd) => commands::installation::dispatch(&ctx, cmd),
        Commands::Config(cmd) => commands::config::dispatch(&ctx, cmd),
        Commands::Build { start, command } => commands::build::dispatch(&ctx, *start, command),
        Commands::Sim(cmd) => commands::sim::dispatch(&ctx, cmd),
        Commands::Test(cmd) => commands::test::dispatch(&ctx, cmd),
        Commands::Knob { command: Some(cmd), .. } => commands::knob::dispatch_sub(&ctx, cmd),
        Commands::Knob { name, value, custom, command: None } => {
            commands::knob::dispatch(&ctx, name, value, custom)
        }
        Commands::Machine(cmd) => commands::machine::dispatch(&ctx, cmd),
        Commands::Wisdom => commands::wisdom::dispatch(&ctx),
        Commands::Update { mdb_from: Some(source), .. } => commands::update::mdb_from(&source),
        Commands::Update { check, prune, mdb_from: None } => commands::update::dispatch(&ctx, check, prune),
        Commands::Cache(cmd) => commands::cache::dispatch(&ctx, cmd),
    };
    drop(command_span);
    // A job's run ends as its run-script did, whatever signal the batch
    // system sent it (D11); a follow view's Ctrl-C is its way out.
    // The warnings after a stack install end on a Ctrl-C of their own, the
    // install already done (`claims::warn_problems`).
    let interrupted = gix::interrupt::is_triggered() && !commands::claims::interrupt_taken_by_warnings();
    let result = interrupted_unless_failed(result, interrupted && !compute_node && !ends_on_ctrl_c);

    // Wisdom after failure would be flippant — and gating on Ok also keeps
    // anyhow's after-main `Error:` print from landing below decoration.
    if result.is_ok() && !suppress_wisdom {
        let _span = timing::span("wisdom");
        commands::wisdom::maybe_print(&ctx);
    }
    timing::report();
    result
}

#[cfg(test)]
mod tests {
    /// A command that came back `Ok` after the first Ctrl-C fails as
    /// interrupted (the exit status of any error); without one it is left
    /// alone, and an error stays its own.
    #[test]
    fn an_interrupted_success_fails() {
        let e = super::interrupted_unless_failed(Ok(()), true).unwrap_err();
        assert_eq!(format!("{e:#}"), "Interrupted");
        assert!(super::interrupted_unless_failed(Ok(()), false).is_ok());
        let e = super::interrupted_unless_failed(Err(anyhow::anyhow!("Lock held")), true).unwrap_err();
        assert_eq!(format!("{e:#}"), "Lock held");
    }
}
