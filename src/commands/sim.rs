//! `cactup sim` — dispatch into the simulation subsystem (spec §8, §9).

use super::Ctx;
use crate::args::SimCommand;
use crate::installation::Installation;
use crate::sim;
use crate::Res;

pub fn dispatch(ctx: &Ctx, cmd: SimCommand) -> Res<()> {
    match cmd {
        SimCommand::Create { force, overwrite, no_sim_check, ignore_machine, sim, parfile, config, sim_dir } => {
            let machine = super::machine::resolve(ctx)?;
            let inst = Installation::resolve(ctx)?;
            let req = sim::CreateRequest {
                overwrite: overwrite || force,
                force,
                ignore_machine: ignore_machine || force,
                name: &sim,
                parfile: &parfile,
                config: config.as_deref(),
                sim_dir: sim_dir.as_deref(),
            };
            // A .sim in place of the parfile (§8.3).
            if super::import::is_sim_file(&parfile) {
                let sim_file = super::import::read_sim_file(&parfile)?;
                let knobs = super::import::sim_file_for_config(
                    ctx,
                    &inst,
                    &parfile,
                    &sim_file,
                    config.as_deref(),
                    no_sim_check || force,
                )?;
                super::import::create_from_sim(ctx, &machine, &inst, &sim_file, knobs, &req)?;
            } else {
                sim::create(ctx, &machine, &inst, &req)?;
            }
            Ok(())
        }
        SimCommand::Submit(args) => sim::start::submit(ctx, args),
        SimCommand::Run(args) => sim::start::run(ctx, args),
        SimCommand::Stop { sim, force } => sim::manage::stop(ctx, &sim, force),
        SimCommand::Clean { sim } => sim::manage::clean(ctx, &sim),
        SimCommand::Export(args) => sim::export::export(ctx, args),
        SimCommand::Pack(args) => sim::export::pack(ctx, args),
        SimCommand::Publish { file, target, version } => super::import::publish(ctx, &file, &target, version.as_deref()),
        SimCommand::Unpack { file, dir, force } => {
            sim::export::unpack(&file, dir.as_deref().unwrap_or(std::path::Path::new(".")), force)
        }
        SimCommand::Delete { sim, force } => sim::manage::delete(ctx, &sim, force),
        SimCommand::List { long, all } => sim::manage::list(ctx, long, all),
        SimCommand::Show { sim, long, output_dir, restart } => {
            sim::manage::show(ctx, &sim, long, output_dir, restart)
        }
        SimCommand::Log { sim, restart, follow, follow_out, follow_err } => {
            let mode = crate::tail::FollowMode::from_flags(follow, follow_out, follow_err);
            sim::manage::log_cmd(ctx, &sim, restart, mode)
        }
    }
}
