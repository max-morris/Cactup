//! `cactup installation delete <alias>`: remove an installation (spec §3.1).
//!
//! Only what cactup put in the installation home is deleted: the Cactus tree,
//! `.cactup/`, the pristine thornlist and `imports/`. The home itself goes only
//! once that leaves it empty: `install --install-prefix` names the directory
//! the tree is created *in*, which may be one that holds the user's other work
//! (`~/src`), or the install-home that holds the shared build cache.
//!
//! With `--install-prefix $HOME`, `.cactup/` is cactup's own home: there only
//! the installation's own entries go, by name. Nothing that holds cactup's
//! home or another installation is ever removed ([`Deletion::new`]).

use super::{prompt_with_default, removal_takes, remove_tree_until, Ctx};
use crate::database::Database;
use crate::installation::Installation;
use crate::Res;
use anyhow::{anyhow, bail};
use colored::Colorize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub fn dispatch(ctx: &Ctx, alias: String, force: bool) -> Res<()> {
    let db = ctx.db.read()?;
    let Some(entry) = db.installations.get(&alias) else {
        bail!("No installation named \"{alias}\" (see `cactup list`)");
    };
    let inst = Installation::new(&alias, &entry.path);
    // Not even with -f: their files are links into this tree.
    let dependents = super::copy::dependents(&db, &inst.root);
    if !dependents.is_empty() {
        bail!("{alias} has symbolic copies: {}; reify or delete them first", dependents.join(", "));
    }

    let home_exists = inst.root.is_dir();
    // Read before anything is deleted: the recorded root-dir is in
    // `.cactup/installation.toml`.
    let deletion = match home_exists {
        true => Some(Deletion::new(&inst, &db, &crate::CACTUP_ROOT)?),
        false => None,
    };
    drop(db);
    // Only a tree that goes: not one shared with another installation.
    let cactus_root = deletion.as_ref().and_then(|d| d.tree.as_deref());

    if let Some(cactus_root) = cactus_root {
        let in_flight = builds_in_flight(cactus_root);
        if !in_flight.is_empty() && !force {
            bail!(
                "{}\nStop it with `cactup --installation {alias} build stop <config>`, or pass -f.",
                in_flight.join("; ")
            );
        }
    }

    if !force {
        // Best effort: the registries only feed the warning.
        let sims = inst.simulations().map(|r| r.simulations.len()).unwrap_or(0);
        let tests = inst.tests().map(|r| r.tests.len()).unwrap_or(0);
        let kept = match (sims, tests) {
            (0, 0) => "Simulation and test output is kept.".to_owned(),
            _ => format!(
                "The output of its {sims} simulation(s) and {tests} test run(s) is kept but no \
                 longer listed."
            ),
        };
        let question = match &deletion {
            Some(d) if d.tree.is_none() => format!("Really delete installation {}?\n", alias.bold()),
            _ => format!(
                "Really delete installation {} and its source tree in '{}'?\n",
                alias.bold(),
                inst.root.display()
            ),
        };
        let answer = prompt_with_default(&format!("{question}{kept}\nType \"yes\" to confirm"), "no")?;
        if !answer.eq_ignore_ascii_case("yes") {
            println!("Aborted.");
            return Ok(());
        }
    }

    let mut kept_home = None;
    let mut removed_link = None;
    if let Some(deletion) = &deletion {
        delete_with_progress(&deletion.targets, &alias)?;
        // What was kept in it says so itself.
        if deletion.kept.is_empty() {
            kept_home = remove_home_if_empty(&inst.root)?;
        }
        removed_link = cactus_root.map(remove_default_symlink).transpose()?.flatten();
    } else {
        println!(
            "{} '{}' no longer exists; removing the registration only",
            "note:".yellow(),
            inst.root.display()
        );
    }

    // Field-scoped RMW (§2.3): drop the entry and, if it was active, the
    // active pointer — never silently promote another installation.
    let was_active = ctx.db.update(|database| {
        database.installations.shift_remove(&alias);
        Ok(if database.active_installation.as_deref() == Some(&alias) {
            database.active_installation = None;
            true
        } else {
            false
        })
    })?;

    println!("{}", format!("Deleted installation {}.", alias.bold()).bright_green());
    if let Some(link) = removed_link {
        println!("Removed the symlink '{}'.", link.display());
    }
    for (path, why) in deletion.iter().flat_map(|d| &d.kept) {
        println!("Kept '{}': {why}.", path.display());
    }
    if let Some(why) = kept_home {
        println!("Kept '{}': {why}.", inst.root.display());
    }
    if was_active {
        println!("It was the active installation.");
        println!("Pick a new one with `{}`.", "cactup use <alias>".bold());
    }
    Ok(())
}

/// One line per in-flight build among the installation's configs (a build
/// writes into the tree being deleted until it finishes).
fn builds_in_flight(cactus_root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(cactus_root.join("configs")) else { return Vec::new() };
    let mut phrases: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            super::build::in_flight_build(&e.path(), &name, None)
        })
        .collect();
    phrases.sort();
    phrases
}

/// What deleting an installation removes, and what it leaves.
#[derive(Debug, Default)]
struct Deletion {
    /// The Cactus tree, unless it is kept.
    tree: Option<PathBuf>,
    /// What cactup put in the installation home, in deletion order, those
    /// that exist. The state directory comes last, and the record last in it:
    /// that names the root-dir, so a deletion cut short anywhere before it is
    /// finished by running the same command again.
    targets: Vec<PathBuf>,
    /// What stays because something else needs it, and why.
    kept: Vec<(PathBuf, String)>,
}

impl Deletion {
    /// Fails when another installation's home or Cactus tree is inside
    /// something that would go: it must be deleted first.
    fn new(inst: &Installation, db: &Database, cactup_home: &Path) -> Res<Deletion> {
        // One whose directory is gone has nothing to lose.
        let others: Vec<(&str, &Path)> = db
            .installations
            .iter()
            .map(|(alias, entry)| (alias.as_str(), Path::new(&entry.path)))
            .filter(|(alias, home)| *alias != inst.alias && home.exists())
            .collect();

        // Installed twice in one directory: one record and one tree for both,
        // which go with the last of them.
        let here = fs::canonicalize(&inst.root)
            .map_err(|e| anyhow!("Failed to resolve '{}': {e}", inst.root.display()))?;
        if let Some((other, _)) = others.iter().find(|(_, home)| fs::canonicalize(home).is_ok_and(|home| home == here)) {
            let why = format!("installation {other} uses it");
            return Ok(Deletion { kept: vec![(inst.root.clone(), why)], ..Default::default() });
        }

        // Homes may be nested, and a tree is anywhere below its home: the
        // tree of `~/src` may be in `~/src/a`, itself an installation.
        let mut trees: Vec<(&str, PathBuf)> = Vec::new();
        for (alias, home) in &others {
            match Installation::new(*alias, *home).cactus_root() {
                Ok(tree) => trees.push((alias, tree)),
                // Its tree is in its home, so not in this one's.
                Err(_) if !removal_takes(home, &here) => {}
                Err(e) => return Err(e.context(format!("Failed to find the source tree of installation {alias}"))),
            }
        }

        let tree = inst.cactus_root()?;
        let state = inst.cactup_dir();
        let imports = inst.root.join("imports");
        let mut candidates = vec![inst.source_thornlist(), inst.legacy_source_thornlist()];
        let mut deletion = Deletion::default();
        // An old installation may have its tree in the state directory, or be
        // it (`validate_new_root_dir` refuses that now).
        let tree_in_state = tree.starts_with(&state);
        let state_shared = removal_takes(&state, cactup_home)
            || is_cactup_home(&state)
            || (tree_in_state && is_cactup_home(&tree));
        if tree == state || tree == imports {
            // It goes, or stays, as that.
        } else if tree_in_state && state_shared {
            deletion.kept.push((tree.clone(), "it is in cactup's home".to_owned()));
        } else {
            candidates.insert(0, tree.clone());
        }
        // `import` records nothing of what it writes in `imports/`. Beside
        // files of the user's, that directory may be the user's too.
        let ours = |path: &Path| path == state || path == imports || candidates.iter().any(|c| c.starts_with(path));
        let shared = state_shared
            || fs::read_dir(&inst.root)
                .map_err(|e| anyhow!("Failed to list '{}': {e}", inst.root.display()))?
                .any(|entry| entry.map_or(true, |e| !ours(&e.path())));
        if !shared {
            candidates.push(imports);
        } else if fs::symlink_metadata(&imports).is_ok() {
            deletion.kept.push((imports, "it may hold files not put there by cactup".to_owned()));
        }
        if state_shared {
            candidates.extend(inst.state_entries());
            deletion.kept.push((state, "it is cactup's home".to_owned()));
        } else {
            candidates.push(state);
        }

        for target in candidates {
            if fs::symlink_metadata(&target).is_err() {
                continue;
            }
            let same = |other: &Path| removal_takes(&target, other) && removal_takes(other, &target);
            if target == tree && let Some((other, _)) = trees.iter().find(|(_, other)| same(other)) {
                deletion.kept.push((target, format!("installation {other} uses it")));
                continue;
            }
            let homes = others.iter().map(|(alias, home)| (*alias, *home));
            let mut inside: Vec<&str> = homes
                .chain(trees.iter().map(|(alias, tree)| (*alias, tree.as_path())))
                .filter(|(_, path)| removal_takes(&target, path))
                .map(|(alias, _)| alias)
                .collect();
            inside.sort_unstable();
            inside.dedup();
            if !inside.is_empty() {
                bail!("'{}' holds installation(s) {}; delete them first", target.display(), inside.join(", "));
            }
            if removal_takes(&target, cactup_home) {
                deletion.kept.push((target, "it holds cactup's home".to_owned()));
            } else {
                deletion.targets.push(target);
            }
        }
        deletion.tree = deletion.targets.contains(&tree).then_some(tree);
        Ok(deletion)
    }
}

/// Whether the state directory `dir` is also the home of a cactup, be it one
/// that this process does not use (`$CACTUP_HOME` names another) or one
/// reached by another path (a second mount of the same directory).
fn is_cactup_home(dir: &Path) -> bool {
    ["database.json", "bin", "mdb", "machines"].iter().any(|name| fs::symlink_metadata(dir.join(name)).is_ok())
}

/// Delete `targets`, counting files on one progress line (a whole tree is
/// one unlink per file: minutes on NFS), and stopping on Ctrl-C.
fn delete_with_progress(targets: &[PathBuf], alias: &str) -> Res<()> {
    use prodash::{Count, Progress};
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let layout = crate::progress::Layout::for_names([alias]);
    let mut line = crate::progress::Line::counting(progress.add_child(alias), alias, layout);
    line.phase("deleting");
    line.init(None, Some(prodash::unit::label("files")));
    let result = delete_until(targets, alias, &gix::interrupt::IS_INTERRUPTED, &|| line.inc());
    drop(line);
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    result
}

fn delete_until(targets: &[PathBuf], alias: &str, stop: &AtomicBool, removed: &dyn Fn()) -> Res<()> {
    for target in targets {
        remove_tree_until(target, stop, removed).map_err(|e| match stop.load(Ordering::Relaxed) {
            true => anyhow!(
                "Interrupted; installation {alias} is partly deleted.\n\
                 Run `cactup inst delete {alias}` again to finish."
            ),
            false => e,
        })?;
    }
    Ok(())
}

/// Remove the installation home if nothing is left in it. Says why when it was
/// kept: by now all that cactup put there is gone, so one that cannot be
/// removed must not keep the installation registered.
fn remove_home_if_empty(home: &Path) -> Res<Option<String>> {
    let mut entries = fs::read_dir(home).map_err(|e| anyhow!("Failed to list '{}': {e}", home.display()))?;
    if entries.next().is_some() {
        return Ok(Some("it holds files not put there by cactup".to_owned()));
    }
    Ok(match fs::remove_dir(home) {
        Ok(()) => None,
        // It was listed above, so it is a directory once followed.
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => Some("it is a symlink".to_owned()),
        Err(e) => Some(e.to_string()),
    })
}

/// `install`'s symlink is not recorded, so only the one at its default place
/// (`~/<root-dir's last component>`) is removed, and only while it still
/// points at the deleted tree. Returns the link removed.
fn remove_default_symlink(cactus_root: &Path) -> Res<Option<PathBuf>> {
    let Some(home) = std::env::home_dir() else { return Ok(None) };
    remove_symlink_to(&home, cactus_root)
}

fn remove_symlink_to(dir: &Path, cactus_root: &Path) -> Res<Option<PathBuf>> {
    let Some(name) = cactus_root.file_name() else { return Ok(None) };
    let link = dir.join(name);
    let points_here = fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink())
        && fs::read_link(&link).is_ok_and(|target| target == cactus_root);
    if !points_here {
        return Ok(None);
    }
    fs::remove_file(&link).map_err(|e| anyhow!("Failed to remove the symlink '{}': {e}", link.display()))?;
    Ok(Some(link))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An installation home as `install` leaves it, with a custom root-dir
    /// (so a rerun after an interruption must still find it) and a file of
    /// the user's beside it.
    fn fixture(home: &Path) -> Installation {
        let inst = Installation::new("et", home);
        let meta = crate::installation::InstallationMeta {
            root_dir: Some("MyTree".to_owned()),
            ..Default::default()
        };
        fs::create_dir_all(inst.cactup_dir()).unwrap();
        inst.locked().unwrap().set_meta(&meta).unwrap();
        let tree = home.join("MyTree");
        fs::create_dir_all(tree.join("repos/a/.git")).unwrap();
        fs::write(tree.join("repos/a/file"), "x").unwrap();
        fs::write(tree.join("repos/a/.git/HEAD"), "ref").unwrap();
        fs::create_dir_all(home.join("imports")).unwrap();
        fs::write(home.join("imports/p.par"), "").unwrap();
        fs::write(inst.source_thornlist(), "").unwrap();
        inst
    }

    /// [`delete_until`] of all that deleting `inst` removes when it is the
    /// only installation, and cactup's home is elsewhere.
    fn delete_alone(inst: &Installation, stop: bool, removed: &dyn Fn()) -> Res<()> {
        let deletion = Deletion::new(inst, &Database::new(), Path::new("/nonexistent/.cactup"))?;
        delete_until(&deletion.targets, &inst.alias, &AtomicBool::new(stop), removed)
    }

    /// A database with these installations, `(alias, home)`.
    fn registered(installations: &[(&str, &Path)]) -> Database {
        let mut db = Database::new();
        for (alias, path) in installations {
            let entry = serde_json::json!({ "alias": alias, "path": path });
            db.installations.insert((*alias).to_owned(), serde_json::from_value(entry).unwrap());
        }
        db
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    /// Delete `inst` for real, and return what was kept.
    fn delete_beside(inst: &Installation, db: &Database, cactup_home: &Path) -> Res<Vec<PathBuf>> {
        let deletion = Deletion::new(inst, db, cactup_home)?;
        delete_until(&deletion.targets, &inst.alias, &AtomicBool::new(false), &|| ())?;
        Ok(deletion.kept.into_iter().map(|(path, _)| path).collect())
    }

    /// Everything an installation keeps in its state directory, and a cactup
    /// home around it.
    fn fill_shared_home(inst: &Installation, cactup_home: &Path) {
        for name in ["thornlists", "pruning", "bin", "mdb", "machines/box", "cacti/other", "simulations/et/bbh"] {
            fs::create_dir_all(cactup_home.join(name)).unwrap();
        }
        fs::write(cactup_home.join("database.json"), "{}").unwrap();
        for entry in inst.state_entries() {
            if !entry.exists() {
                fs::write(entry, "").unwrap();
            }
        }
    }

    const CACTUP_HOME_ENTRIES: [&str; 6] = ["bin", "cacti", "database.json", "machines", "mdb", "simulations"];

    /// `install --install-prefix $HOME`: `.cactup/` is cactup's own home.
    #[test]
    fn cactups_home_loses_only_the_installations_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let inst = fixture(&home);
        let state = inst.cactup_dir();
        fill_shared_home(&inst, &state);
        let other = state.join("cacti/other");
        fixture(&other);
        let db = registered(&[("et", &home), ("other", &other)]);

        assert_eq!(delete_beside(&inst, &db, &state).unwrap(), [home.join("imports"), state.clone()]);
        assert_eq!(names(&home), [".cactup", "imports"]);
        assert_eq!(names(&state), CACTUP_HOME_ENTRIES);
        assert_eq!(names(&other), [".cactup", "MyTree", "imports", "installation-source.th"]);
        assert!(state.join("simulations/et/bbh").is_dir());
    }

    /// `~/.cactup` as a link to a work filesystem, and a home that this
    /// process does not use: `$CACTUP_HOME` names another.
    #[test]
    fn a_linked_or_foreign_cactup_home_is_recognized() {
        for foreign in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let (home, real) = (tmp.path().join("home"), tmp.path().join("work/cactup"));
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&real).unwrap();
            std::os::unix::fs::symlink(&real, home.join(".cactup")).unwrap();
            let inst = fixture(&home);
            fill_shared_home(&inst, &real);
            let used = if foreign { tmp.path().join("elsewhere") } else { home.join(".cactup") };

            let kept = delete_beside(&inst, &registered(&[("et", &home)]), &used).unwrap();
            assert_eq!(kept, [home.join("imports"), inst.cactup_dir()]);
            assert_eq!(names(&home), [".cactup", "imports"], "the link stays");
            assert_eq!(names(&real), CACTUP_HOME_ENTRIES);
        }
    }

    #[test]
    fn a_tree_that_holds_cactups_home_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("et");
        fs::create_dir_all(&home).unwrap();
        let inst = fixture(&home);
        let (tree, cactup_home) = (home.join("MyTree"), home.join("MyTree/work/.cactup"));
        fs::create_dir_all(&cactup_home).unwrap();
        assert_eq!(delete_beside(&inst, &registered(&[("et", &home)]), &cactup_home).unwrap(), [tree]);
        assert!(cactup_home.is_dir());
        assert_eq!(names(&home), ["MyTree"]);
    }

    #[test]
    fn an_installation_inside_the_tree_is_deleted_first() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("et");
        let inner = home.join("MyTree/inner");
        fs::create_dir_all(&inner).unwrap();
        let inst = fixture(&home);
        let inner_inst = fixture(&inner);
        let db = registered(&[("et", &home), ("inner", &inner)]);
        let elsewhere = tmp.path().join("cactup");

        let err = format!("{:#}", delete_beside(&inst, &db, &elsewhere).unwrap_err());
        assert!(err.contains("holds installation(s) inner; delete them first"), "{err}");
        assert!(inner.join("MyTree").is_dir() && home.join("imports").is_dir(), "nothing was deleted");

        let inner_inst = Installation::new("inner", &inner_inst.root);
        assert_eq!(delete_beside(&inner_inst, &db, &elsewhere).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(remove_home_if_empty(&inner).unwrap(), None);
        // Still registered, but gone: it holds nothing back.
        assert_eq!(delete_beside(&inst, &db, &elsewhere).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(names(&home), Vec::<String>::new());
    }

    /// `~/src` with the root `a/MyTree`, and `~/src/a` with the root `MyTree`:
    /// the homes differ, the tree is one.
    #[test]
    fn a_tree_used_by_another_installation_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, elsewhere) = (tmp.path().join("src"), tmp.path().join("cactup"));
        let inner_home = home.join("a");
        fs::create_dir_all(&inner_home).unwrap();
        fixture(&inner_home);
        let inner = Installation::new("inner", &inner_home);
        let tree = inner_home.join("MyTree");
        let outer = |root: &str| {
            let outer = Installation::new("outer", &home);
            fs::create_dir_all(outer.cactup_dir()).unwrap();
            let root_dir = Some(root.to_owned());
            let meta = crate::installation::InstallationMeta { root_dir, ..Default::default() };
            outer.locked().unwrap().set_meta(&meta).unwrap();
            Installation::new("outer", &home)
        };
        let db = registered(&[("outer", &home), ("inner", &inner_home)]);

        // Deleted either way around, the first leaves the tree to the other.
        let shared = outer("a/MyTree");
        assert_eq!(Deletion::new(&inner, &db, &elsewhere).unwrap().kept[0].0, tree);
        let deletion = Deletion::new(&shared, &db, &elsewhere).unwrap();
        assert!(deletion.tree.is_none() && !deletion.targets.contains(&tree), "{deletion:?}");
        assert_eq!(deletion.kept[0].1, "installation inner uses it");

        // A tree inside the tree that would go.
        let nested = outer("a/MyTree/repos");
        let err = format!("{:#}", Deletion::new(&inner, &db, &elsewhere).unwrap_err());
        assert!(err.contains("holds installation(s) outer; delete them first"), "{err}");
        assert_eq!(Deletion::new(&nested, &db, &elsewhere).unwrap().tree, Some(tree.join("repos")));

        // Nobody can tell what the outer one needs.
        outer("..");
        let err = format!("{:#}", Deletion::new(&inner, &db, &elsewhere).unwrap_err());
        assert!(err.contains("the source tree of installation outer"), "{err}");
        assert!(tree.is_dir());
    }

    /// Installed before `validate_new_root_dir`.
    #[test]
    fn a_tree_in_the_state_directory_goes_unless_that_is_cactups_home() {
        let tmp = tempfile::tempdir().unwrap();
        for (i, root) in [".cactup", ".cactup/MyTree"].into_iter().enumerate() {
            for is_home in [true, false] {
                let home = tmp.path().join(format!("{i}-{is_home}"));
                let inst = Installation::new("et", &home);
                let state = inst.cactup_dir();
                fs::create_dir_all(home.join(root).join("src")).unwrap();
                let root_dir = Some(root.to_owned());
                let meta = crate::installation::InstallationMeta { root_dir, ..Default::default() };
                inst.locked().unwrap().set_meta(&meta).unwrap();
                if is_home {
                    fs::create_dir(state.join("mdb")).unwrap();
                }
                delete_alone(&inst, false, &|| {}).unwrap();
                assert_eq!(home.join(root).join("src").is_dir(), is_home, "{root}");
                assert_eq!(state.join("mdb").is_dir(), is_home, "{root}");
                assert!(!state.join("installation.toml").exists(), "{root}");
            }
        }
    }

    #[test]
    fn a_linked_home_is_kept_and_the_deletion_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let (real, home) = (tmp.path().join("real"), tmp.path().join("link"));
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &home).unwrap();
        delete_alone(&fixture(&home), false, &|| {}).unwrap();
        assert_eq!(remove_home_if_empty(&home).unwrap().as_deref(), Some("it is a symlink"));
        assert_eq!(names(&real), Vec::<String>::new());
    }

    #[test]
    fn a_path_that_ends_in_dots_takes_what_it_leads_to() {
        let tmp = tempfile::tempdir().unwrap();
        let inner = tmp.path().join("a/b");
        fs::create_dir_all(&inner).unwrap();
        assert!(removal_takes(&inner.join(".."), &inner));
        assert!(removal_takes(&inner.join("../.."), &inner));
        assert!(!removal_takes(&inner, &tmp.path().join("a/c/..")));
    }

    /// Two aliases for one directory: the files go with the last of them.
    #[test]
    fn a_directory_installed_twice_goes_with_the_last_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("et");
        fs::create_dir_all(&home).unwrap();
        let inst = fixture(&home);
        let before = names(&home);
        let elsewhere = tmp.path().join("cactup");
        let db = registered(&[("et", &home), ("again", &home)]);
        assert_eq!(delete_beside(&inst, &db, &elsewhere).unwrap(), [home.clone()]);
        assert_eq!(names(&home), before);

        let again = Installation::new("again", &home);
        delete_beside(&again, &registered(&[("again", &home)]), &elsewhere).unwrap();
        assert_eq!(names(&home), Vec::<String>::new());
    }

    #[test]
    fn only_what_cactup_put_there_is_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("src");
        fs::create_dir_all(&home).unwrap();
        let inst = fixture(&home);
        fs::write(home.join("thesis.tex"), "mine").unwrap();
        fs::create_dir_all(home.join(".cactup-build-cache")).unwrap();

        let count = std::cell::Cell::new(0);
        delete_alone(&inst, false, &|| count.set(count.get() + 1)).unwrap();
        assert!(count.get() > 5, "each removed entry is counted");

        let mut left: Vec<_> = fs::read_dir(&home).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, [".cactup-build-cache", "imports", "thesis.tex"], "imports/ may be the user's too");
        assert!(remove_home_if_empty(&home).unwrap().is_some(), "a home holding the user's files is kept");
        assert!(home.is_dir());
    }

    #[test]
    fn an_empty_home_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("et");
        fs::create_dir_all(&home).unwrap();
        let inst = fixture(&home);
        delete_alone(&inst, false, &|| ()).unwrap();
        assert_eq!(remove_home_if_empty(&home).unwrap(), None);
        assert!(!home.exists());
    }

    #[test]
    fn an_interrupted_delete_says_so_and_can_be_finished() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("et");
        fs::create_dir_all(&home).unwrap();
        let inst = fixture(&home);

        let err = delete_alone(&inst, true, &|| ()).unwrap_err();
        assert!(format!("{err:#}").contains("cactup inst delete et"), "{err:#}");
        assert!(inst.cactup_dir().join("installation.toml").is_file(), "the root-dir record survives");

        // A fresh handle, as the rerun has: it still finds the custom root.
        let again = Installation::new("et", &home);
        assert_eq!(again.cactus_root().unwrap(), home.join("MyTree"));
        delete_alone(&again, false, &|| ()).unwrap();
        assert_eq!(remove_home_if_empty(&home).unwrap(), None);
    }

    #[test]
    fn only_a_symlink_to_the_deleted_tree_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let tree = tmp.path().join("inst/Cactus");
        let links = tmp.path().join("home");
        fs::create_dir_all(&links).unwrap();

        std::os::unix::fs::symlink(tmp.path().join("other/Cactus"), links.join("Cactus")).unwrap();
        assert_eq!(remove_symlink_to(&links, &tree).unwrap(), None, "points elsewhere: kept");
        assert!(fs::symlink_metadata(links.join("Cactus")).is_ok());

        fs::remove_file(links.join("Cactus")).unwrap();
        std::os::unix::fs::symlink(&tree, links.join("Cactus")).unwrap();
        assert_eq!(remove_symlink_to(&links, &tree).unwrap(), Some(links.join("Cactus")));
        assert!(fs::symlink_metadata(links.join("Cactus")).is_err());

        fs::create_dir_all(links.join("Cactus")).unwrap();
        assert_eq!(remove_symlink_to(&links, &tree).unwrap(), None, "a real directory is never touched");
        assert!(links.join("Cactus").is_dir());
    }
}
