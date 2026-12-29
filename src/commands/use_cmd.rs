//! `cactup use [<alias>] [--pin]`, the same as `installation use`: set the
//! active installation, and pin or unpin it (spec §3.4). Also the lines said
//! by every command that switches the active installation or config, or finds
//! it pinned.

use super::{machine, Ctx};
use crate::database::{Activation, Database, Pin, Repinned, PIN_CONFIG, PIN_INST};
use crate::installation::Installation;
use crate::Res;
use anyhow::{anyhow, bail};
use colored::Colorize;

/// Said wherever a pin goes without having been asked about.
pub(super) const PIN_CLEARED: &str = "The pin is cleared.";

pub fn dispatch(ctx: &Ctx, alias: Option<String>, pin: bool) -> Res<()> {
    // `-I` names it as well as the argument does.
    let alias = match (alias, ctx.globals.installation.clone()) {
        (Some(alias), Some(other)) if alias != other => {
            bail!("-I {other} and {alias} name different installations\nGive only one.")
        }
        (alias, other) => alias.or(other),
    };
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
    print_repinned("installation", &alias, None, PIN_INST, repinned, named);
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
    if !crate::build::is_known(&inst.cactus_root()?, &active)? {
        bail!("No config named \"{active}\" in this installation (see `cactup config list`)");
    }
    let repinned = ctx.db.update(|database| {
        if name.is_some() {
            locked.set_meta(&meta)?;
        }
        Ok(database.repin(PIN_CONFIG, pin))
    })?;
    drop(locked);
    let other = ctx.globals.installation.as_deref();
    if name.is_some() {
        print_switched_config(&active, other);
    }
    print_repinned("config", &active, other, PIN_CONFIG, repinned, name.is_some());
    Ok(())
}

/// The alias of `inst` where a message must name it: it is not the active
/// installation (`-I`).
pub(super) fn not_active(database: &Database, inst: &Installation) -> Option<String> {
    (database.active_installation.as_deref() != Some(&inst.alias)).then(|| inst.alias.clone())
}

/// What a `use` says of the pin; `named` when it switched too, which it has
/// said already. `other` is the installation of a config, given with `-I`.
fn print_repinned(what: &str, active: &str, other: Option<&str>, knob: &str, repinned: Repinned, named: bool) {
    let active = active.bold();
    let of = other.map(|alias| format!(" of installation {}", alias.bold())).unwrap_or_default();
    match repinned {
        Repinned::Pinned => println!("{}", format!("Pinned {what} {active}{of}.").bright_green()),
        Repinned::Unpinned if !named => println!("{}", format!("Unpinned {what} {active}{of}.").bright_green()),
        Repinned::Unpinned => println!("{PIN_CLEARED}"),
        Repinned::NotPinned if !named => println!("{}", is_active(what, &active, other)),
        Repinned::NotPinned => {}
        Repinned::Always => {
            if !named {
                println!("{} {active}{of} stays pinned.", capitalized(what));
            }
            println!("{}", format!("The knob {knob} is set to always.").yellow());
        }
    }
}

/// `active` is already bold.
fn is_active(what: &str, active: &str, other: Option<&str>) -> String {
    let place = other.map(|alias| format!(" in installation {}", alias.bold())).unwrap_or_default();
    format!("{} {active} is active{place}.", capitalized(what))
}

/// What a command that made installation `alias` says of the active one.
pub(super) fn print_new_installation(alias: &str, activation: &Activation) {
    match activation {
        Activation::Switched => {
            println!("{}", format!("Switched to installation {}.", alias.bold()).bright_green());
        }
        Activation::KeptPinned { active } => {
            println!("{}\n{}", stays_active("installation", active), switch_to_installation(alias));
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
            println!("{}\n{}", stays_active("config", active), switch_to_config(name, other));
        }
        Activation::AlreadyActive => {}
    }
}

fn stays_active(what: &str, active: &str) -> String {
    format!("{} {} is pinned and stays active.", capitalized(what), active.bold()).yellow().to_string()
}

fn switch_to_installation(alias: &str) -> String {
    format!("Switch with `{}`.", format!("cactup use {alias}").bold())
}

fn switch_to_config(name: &str, other: Option<&str>) -> String {
    let target = other.map(|alias| format!("-I {alias} ")).unwrap_or_default();
    format!("Switch with `{}`.", format!("cactup {target}config use {name}").bold())
}

/// What is active at the end of a command that made installation `new`, read
/// afresh: another command may have changed it meanwhile.
pub(super) fn active_installation_lines(database: &Database, new: &str) -> Vec<String> {
    let active = database.active_installation.as_deref();
    active_lines("installation", new, active, None, database.pin(PIN_INST), switch_to_installation(new))
}

/// The same for a build of config `new` in `inst`.
pub(super) fn active_config_lines(database: &Database, inst: &Installation, new: &str) -> Vec<String> {
    let Ok(meta) = inst.meta() else { return Vec::new() };
    let other = not_active(database, inst);
    let switch = switch_to_config(new, other.as_deref());
    active_lines("config", new, meta.active_config.as_deref(), other.as_deref(), database.pin(PIN_CONFIG), switch)
}

fn active_lines(
    what: &str,
    new: &str,
    active: Option<&str>,
    other: Option<&str>,
    pin: Pin,
    switch: String,
) -> Vec<String> {
    match active {
        Some(active) if active == new => vec![is_active(what, &active.bold().to_string(), other).bright_green().to_string()],
        Some(active) if pin != Pin::Never => vec![stays_active(what, active), switch],
        Some(active) => vec![is_active(what, &active.bold().to_string(), other), switch],
        None => vec![switch],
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
pub(super) fn active_mark(database: &Database, knob: &str) -> colored::ColoredString {
    let mark = match database.pin(knob) {
        Pin::Never => " (active)",
        _ => " (active, pinned)",
    };
    mark.bold().bright_green()
}

fn capitalized(what: &str) -> String {
    let mut chars = what.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
