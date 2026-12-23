//! `cactup bundle import` and `cactup bundle install` (spec §8.13): download
//! what `cactup import` or `cactup install` of the same argument would, and
//! write it to one file ([`crate::bundle`]) for a machine without internet
//! access, where that command reads it in place of the network.
//!
//! The sources are fetched by the code that installs them, into a scratch
//! directory: what is refused there is refused here, where it can still be
//! helped.

use super::import::{read_sim_file, source_of, Source};
use super::install::InstallSource;
use super::Ctx;
use crate::args::{BundleImportArgs, BundleInstallArgs};
use crate::bundle::{Contents, Download, Install, Release, Repo, SimRepo, Tip, EXTENSION, INSTALL_EXTENSION};
use crate::thornlist::ComponentType;
use crate::Res;
use anyhow::{anyhow, bail, Context};
use cactup_ecosystem_common::sim::SimFile;
use colored::Colorize;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub fn import(ctx: &Ctx, args: &BundleImportArgs) -> Res<()> {
    let (simfile, published) = match source_of(&args.simfile)? {
        Source::File(path) => (path, false),
        Source::Published(req) => (super::import::download_published(ctx, &req)?, true),
    };
    let sim = read_sim_file(&simfile)?;
    let name = match published {
        true => published_name(&sim),
        false => simfile.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| sim.sim.name.clone()),
    };
    let file = args.output.clone().unwrap_or_else(|| PathBuf::from(format!("{name}{EXTENSION}")));
    let scratch = scratch_for(&file, args.force)?;
    let mut making = Making {
        scratch: scratch.path(),
        contents: Contents {
            made_by: Some(crate::build_info::LONG_VERSION.to_owned()),
            simfile: Some(format!("{name}.sim")),
            ..Default::default()
        },
        members: vec![(format!("{name}.sim"), simfile.clone())],
    };
    // What can be refused is, before anything long is downloaded.
    let list = if args.no_sources { None } else { Some(pinned_sources(&sim, &simfile)?) };
    let files = sim_repo(ctx, &sim)?;
    if published {
        making.contents.release = release(ctx, &sim);
    }
    let interactive = !args.yes && std::io::stdin().is_terminal();
    making.inputs(&sim, &crate::inputs::SizePolicy::new(interactive, args.yes))?;
    if let Some(list) = list {
        making.sources(&list)?;
    }
    if let Some((source, files)) = files {
        making.repo_files(&source, &files)?;
    }

    making.write(&file, args.force)?;
    for input in sim.inputs.iter().filter(|i| i.url.is_none() && i.repo_file.is_none()) {
        let what = input.description.as_deref().map(|d| format!(" ({d})")).unwrap_or_default();
        println!("Input {}{what} has no file to bundle.", input.knob.bold());
        println!("Give its value to the import with `--input {}=VALUE`.", input.knob);
    }
    if args.no_sources {
        println!("The sources are not in it.");
    }
    println!("Import it with `cactup import {}`.", file.file_name().unwrap_or(file.as_os_str()).to_string_lossy());
    Ok(())
}

pub fn install(ctx: &Ctx, args: BundleInstallArgs) -> Res<()> {
    // It has said why.
    let Some(source) = super::install::choose_source(ctx, args.release, args.thornlist, None, true)? else {
        bail!("Nothing was bundled");
    };
    let name = source.name();
    let file = args.output.unwrap_or_else(|| PathBuf::from(format!("{name}{INSTALL_EXTENSION}")));
    let scratch = scratch_for(&file, args.force)?;
    let list = crate::thornlist::parse(source.content()).context("Failed to parse the source thornlist")?;
    // As `install` does: it is a path below where the sources are fetched to.
    crate::installation::validate_root_dir(list.root())?;
    check_sources(&list)?;
    // Its name is that of a custom installation's thornlist, which `show` and
    // `list` give.
    let thornlist = format!("{name}.th");
    let text = scratch.path().join("thornlist");
    crate::format::write_atomic(&text, source.content())?;
    let mut install = Install { thornlist: thornlist.clone(), ..Default::default() };
    match source {
        InstallSource::Release { name, shown, .. } => {
            (install.release, install.description) = (Some(name), Some(shown));
        }
        InstallSource::Stack { slug, contact, .. } => (install.stack, install.contact) = (Some(slug), contact),
        InstallSource::Custom { .. } | InstallSource::SimFile { .. } => {}
    }
    let mut making = Making {
        scratch: scratch.path(),
        contents: Contents {
            made_by: Some(crate::build_info::LONG_VERSION.to_owned()),
            install: Some(install),
            ..Default::default()
        },
        members: vec![(thornlist, text)],
    };
    making.sources(&list)?;
    making.write(&file, args.force)?;
    println!("Install it with `cactup install {}`.", file.file_name().unwrap_or(file.as_os_str()).to_string_lossy());
    Ok(())
}

/// A directory for making the bundle `file` in, beside it: as big as what
/// goes into it, and more. Fails when `file` may not be written.
fn scratch_for(file: &Path, force: bool) -> Res<tempfile::TempDir> {
    if file.is_dir() {
        bail!("'{}' is a directory", file.display());
    }
    if file.exists() && !force {
        bail!("'{}' already exists (use -f to overwrite it)", file.display());
    }
    let dir = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    tempfile::Builder::new()
        .prefix(".tmp-bundle-")
        .tempdir_in(dir)
        .with_context(|| format!("Failed to create a directory in '{}'", dir.display()))
}

/// `name-X.Y.Z` (`name-sim-X.Y.Z` for one sim of several), as Cactarium
/// names its `.sim` downloads. A track's `:` becomes `-`: rsync and scp take
/// what comes before one for a host.
fn published_name(sim: &SimFile) -> String {
    let Some(slug) = &sim.sim.cactarium else { return sim.sim.name.clone() };
    let parts = [Some(slug.name.as_str()), slug.thorn.as_deref(), slug.at.as_deref()];
    parts.into_iter().flatten().collect::<Vec<_>>().join("-").replace(':', "-")
}

/// The thornlist of `sim` (read from `file`), pinned, when a bundle can hold
/// all that it fetches ([`check_sources`]).
fn pinned_sources(sim: &SimFile, file: &Path) -> Res<crate::thornlist::Thornlist> {
    let (text, _) = super::install::pinned_thornlist(sim, file)?;
    let list = crate::thornlist::parse(&text).with_context(|| format!("The thornlist in '{}' does not parse", file.display()))?;
    crate::installation::validate_root_dir(list.root())?;
    check_sources(&list).map_err(|e| anyhow!("{e}\nPass --no-sources to leave all sources out."))?;
    Ok(list)
}

/// Fails when a bundle cannot hold something that `list` fetches: it holds
/// git repositories and downloads over http(s).
fn check_sources(list: &crate::thornlist::Thornlist) -> Res<()> {
    let others: Vec<&str> = list
        .components()
        .iter()
        .filter(|c| !matches!(c.ty, ComponentType::Git | ComponentType::Http | ComponentType::Https))
        .map(|c| c.checkout.as_str())
        .collect();
    if !others.is_empty() {
        bail!("A bundle cannot hold sources that are neither in git nor served over http: {}", others.join(", "));
    }
    Ok(())
}

/// The `repo-file` inputs of `sim`, if any, and the repository that they are
/// in, as Cactarium names it.
fn sim_repo<'a>(ctx: &Ctx, sim: &'a SimFile) -> Res<Option<(crate::inputs::RepoSource, Vec<&'a str>)>> {
    let files: Vec<&str> = sim.inputs.iter().filter_map(|i| i.repo_file.as_deref()).collect();
    if files.is_empty() {
        return Ok(None);
    }
    let Some(slug) = &sim.sim.cactarium else {
        bail!("The .sim has inputs in the simulation's repository, which it does not name\nBundle it as owner/name.");
    };
    let source = super::import::repo_source_at(&crate::cactarium::Client::for_command(ctx)?, slug)?;
    Ok(Some((source, files)))
}

/// What to warn about the published `sim`, which was just downloaded. `None`
/// too when Cactarium does not answer: a cached copy is used then, its status
/// unknown to an import by name as well.
fn release(ctx: &Ctx, sim: &SimFile) -> Option<Release> {
    let slug = sim.sim.cactarium.as_ref()?;
    let answer = crate::cactarium::Client::for_command(ctx).ok()?.resolve(&slug.to_string(), "sim").ok()?;
    let version = &answer.version;
    let release = Release {
        slug: answer.slug.clone(),
        unreviewed: answer.awaits_review(),
        yanked: version.yanked.then(|| version.yank_reason.clone().unwrap_or_default()),
    };
    (release.unreviewed || release.yanked.is_some()).then_some(release)
}

/// A bundle being made: what it will say it holds, and where each member is
/// until it is written.
struct Making<'a> {
    scratch: &'a Path,
    contents: Contents,
    members: Vec<(String, PathBuf)>,
}

impl Making<'_> {
    /// Each input downloaded by URL, as it is served.
    fn inputs(&mut self, sim: &SimFile, policy: &crate::inputs::SizePolicy) -> Res<()> {
        for input in &sim.inputs {
            let Some(url) = input.url.as_deref().filter(|_| input.repo_file.is_none()) else { continue };
            if self.contents.inputs.iter().any(|have| have.url == url) {
                continue;
            }
            let member = format!("inputs/{}/{}", self.contents.inputs.len(), crate::inputs::file_name(url));
            let path = self.scratch.join(&member);
            crate::inputs::download_for_bundle(&path, input, url, policy)
                .with_context(|| format!("Failed to download input {}", input.knob))?;
            if input.sha256.is_none() {
                let url = crate::fetch::git::redacted(url);
                println!("{}", format!("The .sim records no hash for {url}; download not checked").yellow());
            }
            self.contents.inputs.push(Download { url: url.to_owned(), file: member.clone() });
            self.members.push((member, path));
        }
        Ok(())
    }

    /// Write the bundle to `file`, and say so.
    fn write(&self, file: &Path, force: bool) -> Res<()> {
        let size = crate::bundle::write(file, &self.contents, &self.members, force)?;
        println!("Wrote '{}' ({})", file.display(), crate::progress::bytes(size as usize));
        Ok(())
    }

    /// Settle each repository of `plan` that follows a branch on the commit
    /// that the branch is at, so that the fetch brings that commit alone, and
    /// note it for the install to put a clone on the branch.
    fn settle_tips(&mut self, plan: &mut crate::fetch::Plan) -> Res<()> {
        use crate::fetch::git;
        let following: Vec<(String, Option<String>)> =
            plan.git.iter().filter(|i| i.commit.is_none()).map(|i| (i.url.clone(), i.branch.clone())).collect();
        if following.is_empty() {
            return Ok(());
        }
        let (progress, renderer) = crate::manifest::setup_prodash();
        let asking = progress.add_child("ask for branch tips");
        let ask = |which: &[usize]| {
            let window = git::AskWindow::now();
            git::ask_all(which, |i| match &following[*i] {
                (url, Some(b)) => git::ask_remote_tip(url, Some(&format!("refs/heads/{b}")), window).map(|id| (b.clone(), id)),
                (url, None) => git::ask_remote_head(url, window),
            })
        };
        let answers = (|| -> Res<_> {
            let mut answers = ask(&(0..following.len()).collect::<Vec<_>>())?;
            // Those that failed are asked again, as a clone retries: one slow
            // server must not cost the whole bundle.
            for _ in 0..2 {
                let failed: Vec<usize> = (0..answers.len()).filter(|i| answers[*i].is_err()).collect();
                if failed.is_empty() {
                    break;
                }
                for (i, answer) in failed.iter().zip(ask(&failed)?) {
                    answers[*i] = answer;
                }
            }
            Ok(answers)
        })();
        drop(asking);
        renderer.shutdown_and_wait();
        for (item, answer) in plan.git.iter_mut().filter(|i| i.commit.is_none()).zip(answers?) {
            let (branch, commit) = answer.with_context(|| format!("Failed to find the branch tip of {}", item.repo))?;
            let default = item.branch.is_none();
            let tip = Tip { url: item.url.clone(), branch: branch.clone(), default, commit: commit.to_string() };
            if !self.contents.tips.contains(&tip) {
                self.contents.tips.push(tip);
            }
            (item.branch, item.commit) = (Some(branch), Some(commit));
        }
        Ok(())
    }

    /// Everything fetched by `list`, as an install fetches it.
    fn sources(&mut self, list: &crate::thornlist::Thornlist) -> Res<()> {
        let tree = self.scratch.join("tree");
        std::fs::create_dir(&tree).with_context(|| format!("Failed to create '{}'", tree.display()))?;
        let (progress, renderer) = crate::manifest::setup_prodash();
        let mut classify = progress.add_child("classify repos");
        // Laid out as an installation there would be.
        let site = crate::installation::Installation::at(&tree).site_for(list.root());
        let plan = crate::fetch::plan(list, &site, &mut classify);
        drop(classify);
        renderer.shutdown_and_wait();
        let mut plan = plan?;
        self.settle_tips(&mut plan)?;
        let report = match crate::fetch::execute(&plan, &site) {
            Ok(report) => report,
            // Its per-component failures are all just "interrupted".
            Err(e) if crate::fetch::Interrupted::report_of(&e).is_some() => bail!("Interrupted"),
            Err(e) => return Err(e),
        };
        if !report.failures.is_empty() {
            for f in &report.failures {
                println!("{}", format!("  {}: {}", f.what, f.error).bright_red());
            }
            bail!("Component fetch failed for {} item(s)", report.failures.len());
        }
        for item in &plan.git {
            let commit = item.commit.ok_or_else(|| anyhow!("{} has no pinned commit", item.repo))?;
            self.repo(&item.url, &commit.to_string(), &item.dir.join(".git"))?;
        }
        for c in &plan.downloads {
            let url = crate::fetch::download::component_url(c).ok_or_else(|| anyhow!("{} has no URL", c.checkout))?;
            if self.contents.downloads.iter().any(|have| have.url == url) {
                continue;
            }
            let name = crate::fetch::download::derive_filename(c.name.as_deref(), &c.checkout);
            let member = format!("downloads/{}/{name}", self.contents.downloads.len());
            self.contents.downloads.push(Download { url, file: member.clone() });
            self.members.push((member, site.target(&c.target).join(&name)));
        }
        Ok(())
    }

    /// The repository of the simulation's `repo-file` inputs, unless the
    /// sources have that commit of it already.
    fn repo_files(&mut self, source: &crate::inputs::RepoSource, files: &[&str]) -> Res<()> {
        if !self.contents.repos.iter().any(|have| have.commit == source.commit) {
            let dir = self.scratch.join("sim-repo");
            let (progress, renderer) =
                crate::manifest::setup_prodash_with(Some(crate::manifest::progress_level_filter(1)), true);
            const NAME: &str = "input files";
            let layout = crate::progress::Layout::for_names([NAME]);
            let mut line = crate::progress::Line::over(progress.add_child(NAME), NAME, layout);
            line.phase("fetching");
            let fetched = crate::fetch::git::fetch_bare(&dir, &source.url, &source.commit, files, &mut line);
            if fetched.is_ok() {
                line.succeeded(format!("fetched at {}", &source.commit[..12.min(source.commit.len())]));
            }
            drop(line);
            renderer.shutdown_and_wait();
            fetched.context("Failed to fetch the inputs in the simulation's repository")?;
            self.repo(&source.url, &source.commit, &dir)?;
        }
        self.contents.sim_repo = Some(SimRepo { url: source.url.clone(), commit: source.commit.clone() });
        Ok(())
    }

    /// `commit` of the repository at `url`, fetched into git directory `git_dir`.
    fn repo(&mut self, url: &str, commit: &str, git_dir: &Path) -> Res<()> {
        if self.contents.repos.iter().any(|have| have.commit == commit) {
            return Ok(());
        }
        let n = self.contents.repos.len();
        let mut packs = Vec::new();
        for (i, path) in crate::fetch::git::packs_of(git_dir)?.into_iter().enumerate() {
            let member = format!("repos/{n}/{i}.pack");
            packs.push(member.clone());
            self.members.push((member, path));
        }
        if packs.is_empty() {
            bail!("'{}' holds no packs", git_dir.display());
        }
        self.contents.repos.push(Repo { url: url.to_owned(), commit: commit.to_owned(), packs });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::Bundle;
    use crate::fetch::git::testrepo;
    use crate::inputs::{RepoSource, SizePolicy};
    use cactup_ecosystem_common::sim::{Input, Parfile, ParfileKind, RepoPin, SimMeta, ThornlistText};

    fn sha(bytes: &[u8]) -> String {
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn input(knob: &str, url: Option<String>, sha256: Option<String>, repo_file: Option<&str>) -> Input {
        Input {
            knob: knob.into(),
            description: None,
            url,
            sha256,
            unpack: false,
            path: None,
            fixups: vec![],
            repo_file: repo_file.map(str::to_owned),
        }
    }

    /// A `.sim` of thornlist `text`, pinning repo `flesh` at `url` to `commit`.
    fn sim(text: String, url: &str, commit: Option<gix::ObjectId>, inputs: Vec<Input>) -> SimFile {
        SimFile {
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
            thornlist: ThornlistText { filename: "bbh.th".into(), text, untracked: vec![] },
            parfile: Parfile { filename: "bbh.par".into(), kind: ParfileKind::Par, vars: vec![], text: "x\n".into() },
            inputs,
            repos: vec![RepoPin {
                name: "flesh".into(),
                url: url.into(),
                git_ref: None,
                commit: commit.map(|c| c.to_string()),
                sha256: None,
                cactarium: None,
                dirty: false,
            }],
            run: None,
            provenance: None,
        }
    }

    fn args(simfile: &Path, file: &Path) -> BundleImportArgs {
        BundleImportArgs { simfile: simfile.into(), output: Some(file.into()), no_sources: false, force: false, yes: true }
    }

    const HEAD: &str = "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n";

    fn flesh(url: &str) -> String {
        format!("{HEAD}!TARGET = $ROOT\n!TYPE = git\n!URL = {url}\n!NAME = flesh\n!CHECKOUT = Makefile\n")
    }

    /// An upstream `flesh` with two commits; the first one, its URL and the second.
    fn upstream(tmp: &Path) -> (String, gix::ObjectId, gix::ObjectId) {
        let dir = tmp.join("upstream/flesh");
        testrepo::init(&dir);
        let first = testrepo::commit_tree(&dir, &[("Makefile", "v1\n", false), ("run.sh", "#!/bin/sh\n", true)]);
        let second = testrepo::commit_tree(&dir, &[("Makefile", "v2\n", false)]);
        (dir.to_string_lossy().into_owned(), first, second)
    }

    fn fetch(list: &crate::thornlist::Thornlist, root: &Path, bundle: &Bundle) -> crate::fetch::ExecReport {
        let mut progress = prodash::tree::Root::new().add_child("test plan");
        let plan = crate::fetch::plan(list, &crate::fetch::Site::of_home(root), &mut progress).unwrap();
        crate::fetch::execute_from(&plan, &crate::fetch::Site::of_home(root), Some(bundle)).unwrap()
    }

    /// Everything that the import fetches comes from the bundle, with every
    /// remote gone: repos at their pins, downloads, inputs.
    #[test]
    fn a_bundle_stands_in_for_every_remote() {
        let tmp = tempfile::tempdir().unwrap();
        // The second commit has a parent that a depth-1 fetch leaves behind.
        let (url, first, second) = upstream(tmp.path());
        let (base, server) = crate::fetch::download::test_server::serve(
            vec![("/dist/zlib.tgz", b"zlib".to_vec()), ("/id/data.h5", b"data".to_vec())],
            3,
        );
        let text = format!("{}\n!TARGET = $ROOT/dl\n!TYPE = http\n!URL = {base}/dist\n!CHECKOUT = zlib.tgz\n", flesh(&url));
        let data = input("data", Some(format!("{base}/id/data.h5")), Some(sha(b"data")), None);
        let sim = sim(text, &url, Some(second), vec![data.clone(), input("asked", None, None, None)]);
        let simfile = tmp.path().join("bbh.sim");
        std::fs::write(&simfile, sim.to_toml().unwrap()).unwrap();
        let file = tmp.path().join("out.sim.gz");
        let ctx = crate::commands::import::tests::ctx(&tmp.path().join("db"));
        import(&ctx, &args(&simfile, &file)).unwrap();
        server.join().unwrap();
        // Nothing but the bundle is left beside it.
        let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(!left.iter().any(|n| n.to_string_lossy().starts_with(".tmp")), "{left:?}");
        let again = format!("{:#}", import(&ctx, &args(&simfile, &file)).unwrap_err());
        assert!(again.contains("already exists"), "{again}");

        let bundle = Bundle::open(&file, &tmp.path().join("inputs"), &SizePolicy::new(false, false)).unwrap();
        // While there is a remote: an installation at the first commit, which
        // the bundle does not hold.
        assert!(bundle.packs(&first.to_string()).is_empty());
        let older = tmp.path().join("older");
        let at_first = pinned_sources(&self::sim(flesh(&url), &url, Some(first), vec![]), &simfile).unwrap();
        let report = fetch(&at_first, &older, &bundle);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        crate::fetch::FetchState::record(&crate::fetch::Site::of_home(&older), &report.records()).unwrap();

        std::fs::remove_dir_all(tmp.path().join("upstream")).unwrap();
        let kept = bundle.keep_simfile(&tmp.path().join("simfiles")).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), std::fs::read(&simfile).unwrap());
        let list = pinned_sources(&sim, &kept).unwrap();
        let root = tmp.path().join("install");
        let report = fetch(&list, &root, &bundle);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let repo = root.join("Cactus/repos/flesh");
        assert_eq!(crate::fetch::git::head_of(&repo).unwrap().1, second);
        assert_eq!(crate::fetch::git::source_state(&repo).unwrap(), second.to_string());
        assert_eq!(crate::fetch::git::origin_url(&repo).as_deref(), Some(url.as_str()));
        assert_eq!(std::fs::read_to_string(repo.join("Makefile")).unwrap(), "v2\n");
        assert_eq!(std::fs::read_to_string(repo.join(".git/shallow")).unwrap(), format!("{second}\n"));
        assert!(gix::open(&repo).unwrap().is_shallow());
        assert!(std::fs::read_dir(repo.join(".git/objects/pack")).unwrap().all(|e| {
            e.unwrap().path().extension().is_some_and(|x| x != "keep")
        }));
        assert_eq!(std::fs::read_to_string(root.join("Cactus/dl/zlib.tgz")).unwrap(), "zlib");
        let quiet = SizePolicy::new(false, false);
        let value = crate::inputs::fetch(&tmp.path().join("inputs"), &data, &quiet, None, Some(&bundle)).unwrap();
        assert_eq!(value, tmp.path().join("inputs").join(sha(b"data")).join("data.h5"));
        assert_eq!(std::fs::read_to_string(&value).unwrap(), "data");

        // So does an installation made at the other commit (`--in-place`).
        assert_ne!(first, second);
        let report = fetch(&list, &older, &bundle);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let repo = older.join("Cactus/repos/flesh");
        assert_eq!(crate::fetch::git::head_of(&repo).unwrap().1, second);
        assert_eq!(std::fs::read_to_string(repo.join("Makefile")).unwrap(), "v2\n");
        assert!(!repo.join("run.sh").exists());
    }

    /// The inputs kept in the simulation's repository travel as its commit,
    /// shared with the sources when they have it already.
    #[test]
    fn repo_files_travel_as_their_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sims");
        testrepo::init(&dir);
        let commit = crate::fetch::tests::commit_files(&dir, &[("data/notes.txt", "hi\n")]);
        let source = RepoSource { url: dir.to_string_lossy().into_owned(), commit: commit.to_string() };
        let scratch = tmp.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let mut making = Making { scratch: &scratch, contents: Contents::default(), members: vec![] };
        let err = format!("{:#}", making.repo_files(&source, &["data/none.txt"]).unwrap_err());
        assert!(err.contains("has no data/none.txt"), "{err}");
        std::fs::remove_dir_all(scratch.join("sim-repo")).unwrap();
        making.repo_files(&source, &["data/notes.txt"]).unwrap();
        making.repo_files(&source, &["data/notes.txt"]).unwrap();
        assert_eq!(making.contents.repos.len(), 1);
        let file = tmp.path().join("t.sim.gz");
        crate::bundle::write(&file, &making.contents, &making.members, false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let inputs = tmp.path().join("inputs");
        let bundle = Bundle::open(&file, &inputs, &SizePolicy::new(false, false)).unwrap();
        let repo = bundle.repo_source().unwrap();
        assert_eq!((&repo.url, &repo.commit), (&source.url, &source.commit));
        let notes = input("notes", None, None, Some("data/notes.txt"));
        let quiet = SizePolicy::new(false, false);
        let value = crate::inputs::fetch(&inputs, &notes, &quiet, Some(&repo), Some(&bundle)).unwrap();
        assert_eq!(value, inputs.join("repo").join(commit.to_string()).join("data/notes.txt"));
        assert_eq!(std::fs::read_to_string(value).unwrap(), "hi\n");
    }

    /// A bundle that says that other code, or other data, is what the `.sim`
    /// pins is refused, and leaves nothing behind.
    #[test]
    fn a_forged_bundle_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, first, second) = upstream(tmp.path());
        let text = format!("{}\n!TARGET = $ROOT/dl\n!TYPE = http\n!URL = http://127.0.0.1:1\n!CHECKOUT = z\n!CHECKSUM_SHA256 = {}\n", flesh(&url), sha(b"zlib"));
        let list = pinned_sources(&sim(text, &url, Some(second), vec![]), Path::new("bbh.sim")).unwrap();
        // The packs of the first commit, said to be the second's.
        let scratch = tmp.path().join("scratch");
        let mut progress = prodash::tree::Root::new().add_child("test");
        crate::fetch::git::fetch_bare(&scratch, &url, &first.to_string(), &[], &mut progress).unwrap();
        let mut making = Making { scratch: &scratch, contents: Contents::default(), members: vec![] };
        making.repo(&url, &second.to_string(), &scratch).unwrap();
        let evil = tmp.path().join("evil");
        std::fs::write(&evil, "evil").unwrap();
        making.members.push(("evil".into(), evil.clone()));
        let forged = |url: &str| Download { url: url.into(), file: "evil".into() };
        making.contents.downloads.push(forged("http://127.0.0.1:1/z"));
        making.contents.inputs.push(forged("http://127.0.0.1:1/data"));
        let file = tmp.path().join("t.sim.gz");
        crate::bundle::write(&file, &making.contents, &making.members, false).unwrap();
        let bundle = Bundle::open(&file, &tmp.path().join("inputs"), &SizePolicy::new(false, false)).unwrap();
        let root = tmp.path().join("install");
        let failures = fetch(&list, &root, &bundle).failures;
        let of = |what: &str| &failures.iter().find(|f| f.what == what).unwrap().error;
        assert!(of("flesh").contains(&format!("Commit {second} is missing")), "{failures:?}");
        assert!(of("z").contains("is not the file pinned"), "{failures:?}");
        assert!(!root.join("Cactus/repos/flesh").exists());
        assert!(!root.join("Cactus/dl/z").exists());
        let data = input("data", Some("http://127.0.0.1:1/data".into()), Some(sha(b"data")), None);
        let quiet = SizePolicy::new(false, false);
        let err = crate::inputs::fetch(&tmp.path().join("inputs"), &data, &quiet, None, Some(&bundle)).unwrap_err();
        assert!(format!("{err:#}").contains("but the .sim records"), "{err:#}");

        // A pack changed in one byte.
        let pack = making.members[0].1.clone();
        let mut bytes = std::fs::read(&pack).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        let broken = tmp.path().join("broken.pack");
        std::fs::write(&broken, bytes).unwrap();
        let dest = tmp.path().join("broken");
        let err = crate::fetch::git::clone_pinned(&url, None, first, &dest, &[broken], &mut progress).unwrap_err();
        assert!(format!("{err:#}").contains("is damaged"), "{err:#}");
        assert!(!dest.exists());
    }

    /// A thornlist whose root leads elsewhere would have its sources fetched
    /// there; `install` refuses it, and so does making a bundle of it.
    #[test]
    fn a_root_outside_the_scratch_directory_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, ..) = upstream(tmp.path());
        let out = tmp.path().join("out");
        std::fs::create_dir(&out).unwrap();
        for root in ["../../../escaped".to_owned(), tmp.path().join("escaped").to_string_lossy().into_owned()] {
            let list = tmp.path().join("evil.th");
            std::fs::write(&list, flesh(&url).replace("ROOT = Cactus", &format!("ROOT = {root}"))).unwrap();
            let args = BundleInstallArgs {
                release: None,
                thornlist: Some(list),
                output: Some(out.join("evil.th.gz")),
                force: false,
            };
            let ctx = crate::commands::import::tests::ctx(tmp.path());
            let err = super::install(&ctx, args).unwrap_err();
            assert!(format!("{err:#}").contains("ROOT"), "{err:#}");
            assert!(!tmp.path().join("escaped").exists());
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "{root}");
        }
    }

    /// A pack with a commit but not all of its files leaves an existing clone
    /// as it was, so that a later fetch still brings the commit.
    #[test]
    fn an_incomplete_pack_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, first, second) = upstream(tmp.path());
        let mut progress = prodash::tree::Root::new().add_child("test");
        let clone = tmp.path().join("clone");
        crate::fetch::git::clone_pinned(&url, None, first, &clone, &[], &mut progress).unwrap();
        // The second commit and its directory, without its Makefile.
        let tree = gix::open(&url).unwrap().find_commit(second).unwrap().tree_id().unwrap().detach();
        let mut git = std::process::Command::new("git")
            .args(["-C", &url, "pack-objects", "-q"])
            .arg(tmp.path().join("partial"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut git.stdin.take().unwrap(), format!("{second}\n{tree}\n").as_bytes()).unwrap();
        let name = String::from_utf8(git.wait_with_output().unwrap().stdout).unwrap();
        let partial = tmp.path().join(format!("partial-{}.pack", name.trim()));

        let err = crate::fetch::git::pin(&clone, None, second, false, &[partial], &mut progress).unwrap_err();
        assert!(format!("{err:#}").contains(&format!("Part of commit {second} is missing: Makefile")), "{err:#}");
        assert_eq!(crate::fetch::git::head_of(&clone).unwrap().1, first);
        assert_eq!(std::fs::read_to_string(clone.join("Makefile")).unwrap(), "v1\n");
        crate::fetch::git::pin(&clone, None, second, false, &[], &mut progress).unwrap();
        assert_eq!(std::fs::read_to_string(clone.join("Makefile")).unwrap(), "v2\n");
        let left = std::fs::read_dir(clone.join(".git")).unwrap().flatten();
        assert!(!left.into_iter().any(|e| e.file_name().to_string_lossy().starts_with("tmp-packs-")));
    }

    /// Sources that only another tool fetches are refused before anything is
    /// downloaded, unless they are left out.
    #[test]
    fn only_sources_fetched_by_cactup_are_bundled() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, ..) = upstream(tmp.path());
        let text = format!("{}\n!TARGET = $ROOT/x\n!TYPE = svn\n!URL = https://example.org/svn\n!CHECKOUT = old\n", flesh(&url));
        let simfile = tmp.path().join("bbh.sim");
        std::fs::write(&simfile, sim(text, &url, None, vec![]).to_toml().unwrap()).unwrap();
        let file = tmp.path().join("out.sim.gz");
        let ctx = crate::commands::import::tests::ctx(&tmp.path().join("db"));
        let err = format!("{:#}", import(&ctx, &args(&simfile, &file)).unwrap_err());
        assert_eq!(
            err,
            "A bundle cannot hold sources that are neither in git nor served over http: old\n\
             Pass --no-sources to leave all sources out."
        );
        assert!(!file.exists());
        import(&ctx, &BundleImportArgs { no_sources: true, ..args(&simfile, &file) }).unwrap();
        let err = format!("{:#}", read_sim_file(&file).unwrap_err());
        assert!(err.ends_with("Import it with `cactup import`."), "{err}");
    }

    /// A repository that follows a branch is bundled as the branch is then,
    /// and the install leaves the clone that a clone of the remote would have
    /// been then: on the branch, set up to follow it.
    #[test]
    fn a_followed_branch_is_bundled_as_it_is() {
        use crate::fetch::git;
        let tmp = tempfile::tempdir().unwrap();
        let (url, first, second) = upstream(tmp.path());
        let (branch, _) = git::head_of(Path::new(&url)).unwrap();
        let other = tmp.path().join("upstream/other");
        testrepo::init(&other);
        testrepo::commit_tree(&other, &[("a", "old\n", false)]);
        let other_tip = testrepo::commit_tree(&other, &[("a", "a\n", false)]);
        let other_url = other.to_string_lossy().into_owned();
        // One with its branch named, one on its remote's default.
        let text = format!(
            "{HEAD}!TARGET = $ROOT\n!TYPE = git\n!URL = {url}\n!REPO_BRANCH = {branch}\n!NAME = flesh\n!CHECKOUT = Makefile\n\
             \n!TARGET = $ROOT\n!TYPE = git\n!URL = {other_url}\n!NAME = other\n!CHECKOUT = a\n"
        );
        let thornlist = tmp.path().join("mine.th");
        std::fs::write(&thornlist, &text).unwrap();
        let file = tmp.path().join("mine.th.gz");
        let ctx = crate::commands::import::tests::ctx(&tmp.path().join("db"));
        let args = BundleInstallArgs { release: None, thornlist: Some(thornlist), output: Some(file.clone()), force: false };
        install(&ctx, args).unwrap();

        // What cloning gives, to compare with.
        let mut progress = prodash::tree::Root::new().add_child("test");
        let cloned = tmp.path().join("cloned");
        git::clone(&url, Some(&branch), &cloned.join("flesh"), &mut progress).unwrap();
        git::clone(&other_url, None, &cloned.join("other"), &mut progress).unwrap();
        std::fs::remove_dir_all(tmp.path().join("upstream")).unwrap();

        let bundle = Bundle::open(&file, &tmp.path().join("inputs"), &SizePolicy::new(false, false)).unwrap();
        assert!(bundle.keep_simfile(tmp.path()).is_err());
        let (what, content) = bundle.install().unwrap();
        assert_eq!(content, text);
        assert_eq!((what.thornlist.as_str(), &what.release, &what.stack), ("mine.th", &None, &None));
        let list = crate::thornlist::parse(&content).unwrap();
        let root = tmp.path().join("install");
        // The second time as after an interruption: the clones are there.
        for _ in 0..2 {
            let report = fetch(&list, &root, &bundle);
            assert!(report.failures.is_empty(), "{:?}", report.failures);
            let mut records = report.records().repos;
            records.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(records[0].1.branch.as_deref(), Some(branch.as_str()));
            assert_eq!((&records[0].1.head, &records[0].1.commit), (&second.to_string(), &None));
            crate::fetch::FetchState::record(&crate::fetch::Site::of_home(&root), &report.records()).unwrap();
        }
        for (repo, tip) in [("flesh", second), ("other", other_tip)] {
            let (made, like) = (root.join("Cactus/repos").join(repo), cloned.join(repo));
            assert_eq!(git::head_of(&made).unwrap(), (branch.clone(), tip), "{repo}");
            assert_eq!(git::source_state(&made).unwrap(), tip.to_string());
            let refs = |dir: &Path| -> Vec<String> {
                let repo = gix::open(dir).unwrap();
                let all = repo.references().unwrap();
                let all = all.all().unwrap().map(|r| r.unwrap());
                all.map(|r| format!("{} {:?}", r.name().as_bstr(), r.target()))
                    .filter(|r| !r.starts_with("refs/remotes/origin/HEAD "))
                    .collect()
            };
            assert_eq!(refs(&made), refs(&like), "{repo}");
            let config = |dir: &Path| -> Vec<Option<String>> {
                let repo = gix::open(dir).unwrap();
                let config = repo.config_snapshot();
                ["remote.origin.url", "remote.origin.fetch", &format!("branch.{branch}.remote"), &format!("branch.{branch}.merge")]
                    .iter()
                    .map(|key| config.string(*key).map(|v| v.to_string()))
                    .collect()
            };
            assert_eq!(config(&made), config(&like), "{repo}");
            let shallow = |dir: &Path| std::fs::read_to_string(dir.join(".git/shallow")).ok();
            assert_eq!(shallow(&made), shallow(&like), "{repo}");
        }
        assert_ne!(first, second);
    }

    #[test]
    fn a_published_sim_names_its_bundle() {
        let mut sim = sim(HEAD.to_owned(), "u", None, vec![]);
        assert_eq!(published_name(&sim), "bbh");
        for (stamp, name) in [
            ("et/qc0@1.0.0", "qc0-1.0.0"),
            ("et/sims/qc0-z4c@1.2.0", "sims-qc0-z4c-1.2.0"),
            ("et/qc0@mixed:1.0.0", "qc0-mixed-1.0.0"),
        ] {
            sim.sim.cactarium = Some(stamp.parse().unwrap());
            assert_eq!(published_name(&sim), name);
        }
    }
}
