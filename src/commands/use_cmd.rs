//! `cactup use [<alias>] [--pin]`, the same as `installation use`: set the
//! active installation, and pin or unpin it (spec §3.4). Also the lines said
//! by every command that switches the active installation or config, or finds
//! it pinned.

use super::{machine, Ctx};
use crate::database::{Activation, Repinned, PIN_CONFIG, PIN_INST};
use crate::installation::Installation;
use crate::Res;
use anyhow::{anyhow, bail};
use colored::Colorize;

pub fn dispatch(ctx: &Ctx, alias: Option<String>, pin: bool) -> Res<()> {
    let named = alias.is_some();
    // One update: the active installation and its pin change together.
    let (alias, path, repinned) = ctx.db.update(|database| {
        let alias = alias
            .or_else(|| database.active_installation.clone())
            .ok_or_else(|| anyhow!("No active installation\nName one: `cactup use NAME`."))?;
        let Some(entry) = database.installations.get(&alias) else {
            bail!("No installation named \"{alias}\" (see `cactup list`)");
        };
        let path = entry.path.clone();
        database.active_installation = Some(alias.clone());
        Ok((alias, path, database.repin(PIN_INST, pin)))
    })?;
    if named {
        println!("{}", format!("Switched to installation {}.", alias.bold()).bright_green());
    }
    print_repinned("installation", &alias, PIN_INST, repinned, named);
    if !named {
        return Ok(());
    }

    // Backfill (§8.1, §11.5): an installation whose installation.toml predates
    // the sim-home/test-home keys gets them fixed now, from the machine's
    // [paths] — the hook the sim_home()/test_home() error messages point at.
    let inst = Installation::new(&alias, path);
    // The same idea for the §3.2 thornlist names: `use` is the other place an
    // installation from an older cactup gets picked up, and it may be picked up
    // here before any command that goes through `Installation::resolve`.
    inst.upgrade_thornlist_names();
    let meta = inst.meta()?;
    if meta.sim_home.is_none() || meta.test_home.is_none() {
        let machine = machine::resolve(ctx)?;
        inst.ensure_meta(&machine, &ctx.db.read()?, None)?;
        println!("Recorded this installation's sim-home and test-home.");
    }
    Ok(())
}

/// `config use [<name>] [--pin]`: the same for the active config of `inst`.
pub(super) fn config(ctx: &Ctx, inst: &Installation, name: Option<&str>, pin: bool) -> Res<()> {
    if let Some(name) = name
        && !crate::build::is_known(&inst.cactus_root()?, name)?
    {
        bail!("No config named \"{name}\" in this installation (see `cactup config list`)");
    }
    // The active config and the pin are in two files. A new config reads
    // the pin under the installation's lock (`build::switch_to_new_config`),
    // so holding it over both writes makes them one change to it; both
    // locks are held before either file is written.
    let locked = inst.locked()?;
    let mut meta = locked.meta()?;
    if let Some(name) = name {
        meta.active_config = Some(name.to_owned());
    }
    let active = meta
        .active_config
        .clone()
        .ok_or_else(|| anyhow!("No active config\nName one: `cactup config use NAME`."))?;
    let (repinned, other) = ctx.db.update(|database| {
        if name.is_some() {
            locked.set_meta(&meta)?;
        }
        Ok((database.repin(PIN_CONFIG, pin), not_active(database, inst)))
    })?;
    drop(locked);
    if name.is_some() {
        print_switched_config(&active, other.as_deref());
    }
    print_repinned("config", &active, PIN_CONFIG, repinned, name.is_some());
    Ok(())
}

/// The alias of `inst` where a message must name it: it is not the active
/// installation (`-I`).
pub(super) fn not_active(database: &crate::database::Database, inst: &Installation) -> Option<String> {
    (database.active_installation.as_deref() != Some(&inst.alias)).then(|| inst.alias.clone())
}

/// What a `use` says of the pin; `named` when it switched too, which it has
/// said already.
fn print_repinned(what: &str, active: &str, knob: &str, repinned: Repinned, named: bool) {
    let active = active.bold();
    match repinned {
        Repinned::Pinned => println!("{}", format!("Pinned {what} {active}.").bright_green()),
        Repinned::Unpinned if !named => println!("{}", format!("Unpinned {what} {active}.").bright_green()),
        Repinned::NotPinned if !named => println!("{} {active} is active.", capitalized(what)),
        Repinned::Unpinned | Repinned::NotPinned => {}
        Repinned::Always => {
            if !named {
                println!("{} {active} stays pinned.", capitalized(what));
            }
            println!("{}", format!("The knob {knob} is set to always.").yellow());
        }
    }
}

/// What a command that made installation `alias` says of the active one.
pub(super) fn print_new_installation(alias: &str, activation: &Activation) {
    match activation {
        Activation::Switched => {
            println!("{}", format!("Switched to installation {}.", alias.bold()).bright_green());
        }
        Activation::KeptPinned { active } => {
            println!("{}", format!("Installation {} is pinned and stays active.", active.bold()).yellow());
            println!("Switch with `{}`.", format!("cactup use {alias}").bold());
        }
        Activation::AlreadyActive => {}
    }
}

/// The same for config `name`, of installation `other` where that is not the
/// active one ([`not_active`]).
pub(super) fn print_new_config(name: &str, other: Option<&str>, activation: &Activation) {
    match activation {
        Activation::Switched => print_switched_config(name, other),
        Activation::KeptPinned { active } => {
            println!("{}", format!("Config {} is pinned and stays active.", active.bold()).yellow());
            let target = other.map(|alias| format!("-I {alias} ")).unwrap_or_default();
            println!("Switch with `{}`.", format!("cactup {target}config use {name}").bold());
        }
        Activation::AlreadyActive => {}
    }
}

fn print_switched_config(name: &str, other: Option<&str>) {
    let line = match other {
        Some(alias) => format!("Switched installation {} to config {}.", alias.bold(), name.bold()),
        None => format!("Switched to config {}.", name.bold()),
    };
    println!("{}", line.bright_green());
}

/// The mark of the active installation (config) in the lists, `knob` being
/// its pin.
pub(super) fn active_mark(database: &crate::database::Database, knob: &str) -> colored::ColoredString {
    let mark = match database.pin(knob) {
        crate::database::Pin::Never => " (active)",
        _ => " (active, pinned)",
    };
    mark.bold().bright_green()
}

fn capitalized(what: &str) -> String {
    let mut chars = what.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
