//! `cactup sim export` (spec §8.9): a simulation as a `.sim` file, the
//! Cactup ecosystem's portable record of a parfile plus the exact sources and
//! build it ran on (format: `cactup_ecosystem_common::sim`).
//!
//! Everything is read from what the simulation froze at create (§8.2 step 6)
//! — the config record with its per-repo commits, the source thornlist, the
//! parfile — never from the installation as it is now, which may have moved
//! on since the binary was built (a download's hash included: the build
//! froze it from the fetch record). The thornlist and parfile go in verbatim;
//! the pins go in a per-repo table beside them. Unless `--local`, nothing
//! goes into one that nobody else could fetch or reproduce
//! ([`check_and_pin`]).

use super::registered;
use super::shareable::shown_repo;
use super::Simulation;
use crate::args::{SimDescribeArgs, SimExportArgs, SimPackArgs};
use crate::build::{self, ConfigMeta, OptionlistSource};
use crate::commands::Ctx;
use crate::database::KNOWN_KNOBS;
use crate::fetch::{self, FetchState};
use crate::installation::Installation;
use crate::thornlist::{self, ComponentType};
use crate::Res;
use anyhow::{anyhow, bail, Context};
use cactup_ecosystem_common::sim::{
    Input, Parfile, ParfileKind, Provenance, RepoPin, RunHints, SimFile, SimMeta, ThornlistText,
};
use colored::Colorize;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub fn export(ctx: &Ctx, args: SimExportArgs) -> Res<()> {
    export_from(ctx, &Installation::resolve(ctx)?, args)
}

pub fn export_from(ctx: &Ctx, inst: &Installation, args: SimExportArgs) -> Res<()> {
    let sim = Simulation::locate(inst, &args.sim)?;
    let file = args.file.clone().unwrap_or_else(|| PathBuf::from(format!("{}.sim", sim.name)));
    refuse_overwrite(&file, &args.describe)?;

    let config = frozen_config(inst, &sim)?;
    let cfg_dir = sim.cactup_dir().join("cfg");
    let source_text = std::fs::read_to_string(cfg_dir.join(build::THORNLIST_SNAPSHOT)).with_context(|| {
        format!("Simulation \"{}\" has no copy of the thornlist that it was built from", sim.name)
    })?;
    // `!INCLUDE`s spliced in, resolved where the list the config was built
    // from lives: a `.sim` carries the whole list, verbatim otherwise.
    let recorded = Path::new(&config.thornlist);
    let list_path =
        if recorded.is_absolute() { recorded.to_owned() } else { sim.meta.sourcedir.join(recorded) };
    let source_text = splice(&source_text, &list_path)?;
    let list = thornlist::parse(&source_text)
        .context("Export needs the thornlist as a GetComponents (CRL) list")?;
    let parfile = parfile_at(&sim.cactup_dir().join("par").join(&sim.meta.parfile))?;
    let (source_text, list) =
        if args.trim { trimmed(source_text, &list, &sim.meta.sourcedir, &parfile)? } else { (source_text, list) };
    // A `.sim` whose list builds a thorn without what it needs would fail
    // every import's build (§8.9): never written, whatever built here.
    crate::closure::refuse_unmet(&list, &sim.meta.sourcedir, &format!("Not exporting \"{}\"", sim.name))?;

    // The pins, and the checks that decide whether anyone else could fetch them.
    let fetched = inst.fetch_state()?;
    // The download hashes the build froze: what it compiled from. A download
    // whose hash the build did not freeze (built before cactup recorded
    // download hashes) stays unpinned: hashing it now could pin a file the
    // binary was never built from.
    let hashes = config.downloads.clone();
    let pins_of = |list: &thornlist::Thornlist| {
        repo_pins(
            list,
            |repo| config.sources.as_ref().and_then(|s| s.get(repo)).cloned(),
            |repo| hashes.get(repo).cloned(),
        )
    };
    let repos_dir = sim.meta.sourcedir.join("repos");
    let fixes = Fixes {
        when: "when the binary was built",
        commit: "commit them and rebuild",
        unhashed: format!("the build recorded no hash; rebuild config {} to pin it", sim.meta.configuration),
        unpinned: format!("the build recorded no commit; rebuild config {} to pin it", sim.meta.configuration),
        unlisted: None,
        unknown_commits: false,
    };
    let (source_text, list, repos) = check_and_pin(
        ctx,
        &args.describe,
        Urls::Unchecked,
        (source_text, list),
        &pins_of,
        &|repos| check_repos(&repos_dir, repos, fetched.as_ref()),
        &fixes,
    )?;

    let processed = std::fs::read_to_string(cfg_dir.join(build::THORNLIST_PROCESSED)).unwrap_or_default();
    let mut provenance = provenance(&sim, &config, &list, &processed);
    add_overrides(&mut provenance, inst);
    let fallback_summary = format!("{} on {}", super::parfile_stem(&parfile.filename), sim.meta.machine);
    finish(
        ctx,
        &args.describe,
        &file,
        Parts {
            default_name: sim.name.clone(),
            fallback_summary,
            root: list.root().to_owned(),
            thornlist: ThornlistText { filename: thornlist_filename(&config.thornlist), text: source_text, untracked: Vec::new() },
            parfile,
            repos,
            run: run_hints(&sim),
            provenance,
            knobs: sim.meta.knobs.clone(),
        },
    )
}

/// `text` with its `!INCLUDE`s spliced in by the parser's own splicer
/// (local paths, against the directory of `path`, the file `text` came
/// from; a URL is an error), so a `.sim` carries the whole list. A list
/// without one comes back unchanged.
fn splice(text: &str, path: &Path) -> Res<String> {
    if !text.lines().any(|l| l.trim_start().starts_with("!INCLUDE")) {
        return Ok(text.to_owned());
    }
    cactup_ecosystem_common::crl::splice_includes(text, path.parent())
        .with_context(|| format!("Failed to splice the !INCLUDEs of '{}'", path.display()))
}

/// `text` (parsed as `list`) trimmed to what `parfile` needs, read from the
/// thorns under `cactus_root`, and the trimmed list parsed.
fn trimmed(
    text: String,
    list: &thornlist::Thornlist,
    cactus_root: &Path,
    parfile: &Parfile,
) -> Res<(String, thornlist::Thornlist)> {
    if parfile.kind != ParfileKind::Par {
        bail!("--trim does not work with a .py parfile");
    }
    let keep = super::trim::needed(list, cactus_root, &parfile.text)?;
    let trimmed = super::trim::trim_text(&text, list, &keep)?;
    let parsed = thornlist::parse(&trimmed).context("The trimmed thornlist does not parse")?;
    let before = list.components().len();
    println!("Trimmed the thornlist from {before} to {} component(s).", parsed.components().len());
    Ok((trimmed, parsed))
}

/// What a `.sim` is made of before its descriptive fields are settled.
struct Parts {
    default_name: String,
    /// The summary when the parfile has no leading comment.
    fallback_summary: String,
    root: String,
    thornlist: ThornlistText,
    parfile: Parfile,
    repos: Vec<RepoPin>,
    run: Option<RunHints>,
    provenance: Provenance,
    /// The simulation's own knob values (over the global ones): an input's
    /// value here, to compare a download with.
    knobs: indexmap::IndexMap<String, String>,
}

/// The §8.9 check of the URLs alone, for `sim pack` without an
/// installation, before it asks any remote for its tip (unless `--local`):
/// the thornlist `text` (parsed as `list`) that goes into the `.sim`, and
/// the input URLs given as flags. A URL refused fails here, with no remote
/// asked for its tip, in one error naming every URL refused (the ssh
/// remotes whose https URLs do not answer included) and every component
/// nobody else could fetch ([`content_problems`]). The text and list come
/// back with the ssh URLs that answer as https rewritten, so the tips are
/// asked of the https URLs.
fn shareable(
    describe: &SimDescribeArgs,
    text: String,
    list: thornlist::Thornlist,
    fixes: &Fixes,
) -> Res<(String, thornlist::Thornlist)> {
    if describe.local {
        return Ok((text, list));
    }
    let checked = super::shareable::classify(&list, &text, &input_urls(describe));
    // No installation: the only hashes are those the list gives.
    let more = content_problems(&list, &repo_pins(&list, |_| None, |_| None), fixes, &|r| checked.refuses(r)).lines;
    match super::shareable::settle(checked, &text, more)? {
        None => Ok((text, list)),
        Some(rewritten) => {
            let list = thornlist::parse(&rewritten).context("The rewritten thornlist does not parse")?;
            Ok((rewritten, list))
        }
    }
}

/// The input URLs given as flags: (KNOB, URL).
fn input_urls(describe: &SimDescribeArgs) -> Vec<(String, String)> {
    describe
        .input_urls
        .iter()
        .filter_map(|pair| pair.split_once('='))
        .map(|(knob, url)| (knob.to_owned(), url.to_owned()))
        .collect()
}

/// Whether [`check_and_pin`] still has the URLs to check, or [`shareable`]
/// checked them already.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Urls {
    Unchecked,
    Checked,
}

/// How a refusal words its fix, as the command it comes from would.
pub(crate) struct Fixes {
    /// When the sources had uncommitted changes.
    pub when: &'static str,
    /// The fix for uncommitted changes.
    pub commit: &'static str,
    /// Why a download has no hash, and the fix.
    pub unhashed: String,
    /// Why a git repo has no commit, and the fix.
    pub unpinned: String,
    /// The repos of the installation's own thornlist, and the fix for a git
    /// repo it lacks (which [`Fixes::unpinned`]'s refetch would not fetch).
    pub unlisted: Option<Unlisted>,
    /// No local check places the command's commits (a pack's
    /// `!REPO_COMMIT`s): one that Cactarium says the package's repo lacks
    /// is refused.
    pub unknown_commits: bool,
}

/// For `sim pack -I`: what [`Fixes::unlisted`] holds.
pub(crate) struct Unlisted {
    pub listed: std::collections::BTreeSet<String>,
    pub fix: String,
}

/// The §8.9 check that a `.sim` for others holds nothing nobody else could
/// fetch or reproduce, and the pins of what it holds (unless `--local`,
/// which takes the list and its pins as they are, asking nothing). The
/// thornlist `text` (parsed as `list`) and the input URLs given as flags;
/// `pins_of` pins a list, `published` says which of those pins' commits a
/// remote has (see [`Fixes::unknown_commits`] for what it cannot tell).
///
/// Offline first: URLs refused by their form ([`super::shareable::classify`]),
/// uncommitted changes, commits on no remote, components nobody else can
/// fetch. Then the network, all at once: every git remote probed
/// anonymously, and Cactarium asked, in one lookup, which package each git
/// pin is and whether each download is reviewed ([`registered::Query`]).
/// Everything refused fails in one error, a line each. Else the text, its
/// list, and the pins come back with the ssh URLs that answer as https
/// rewritten, and each git pin of a registered package labeled with it.
fn check_and_pin(
    ctx: &Ctx,
    describe: &SimDescribeArgs,
    urls: Urls,
    (text, list): (String, thornlist::Thornlist),
    pins_of: &dyn Fn(&thornlist::Thornlist) -> Vec<RepoPin>,
    published: &dyn Fn(&[RepoPin]) -> Res<Vec<bool>>,
    fixes: &Fixes,
) -> Res<(String, thornlist::Thornlist, Vec<RepoPin>)> {
    if describe.local {
        let repos = pins_of(&list);
        for c in list.components().iter().filter(|c| single_download(&list, c)) {
            if repos.iter().any(|r| r.name == c.repo && r.sha256.is_none()) {
                println!("{}", format!("{}: {}", c.checkout, fixes.unhashed).yellow());
            }
        }
        return Ok((text, list, repos));
    }
    let checked = match urls {
        Urls::Unchecked => super::shareable::classify(&list, &text, &input_urls(describe)),
        Urls::Checked => Default::default(),
    };
    let repos = pins_of(&list);
    let mut lines = state_problems(&repos, &published(&repos)?, fixes);
    let content = content_problems(&list, &repos, fixes, &|r| checked.refuses(r));
    lines.extend(content.lines);
    for (knob, url) in input_urls(describe) {
        if cactup_ecosystem_common::url::download_shareability(&url).download_refusal(&url).is_none()
            && let Some(why) = fetch::anonymous::private_download(&url)
        {
            lines.push(format!("input {knob}: {why}"));
        }
    }
    // Nothing refused offline is sent: a URL may carry a credential, or
    // name a private host.
    let query = registered::Query::of(&repos, |pin| match pin.commit {
        _ if checked.refuses(&pin.name) || content.private.contains(&pin.name) => None,
        Some(_) if urls == Urls::Unchecked => checked.published_as(&pin.url).map(str::to_owned),
        _ => Some(pin.url.clone()),
    });
    let client = crate::cactarium::Client::new(&ctx.db.read()?).patient();
    let settled = super::shareable::settle_with(checked, Some((&client, &query)))?;
    let mut refused = settled.refused.clone();
    refused.append(&mut lines);
    // A git repo with no commit, but one with a URL refused (offline or by
    // its probe): that refusal is its line.
    refused.extend(unpinned_git(&list, &repos, fixes, &|r| settled.refused_repos.contains(r)));
    let answer = match settled.looked_up.as_ref() {
        None => None,
        Some(Ok(answer)) => Some(answer),
        // One line among the rest: everything else refused is still said.
        Some(Err(e)) => {
            refused.push(registered::lookup_failed(e)?);
            None
        }
    };
    if let Some(answer) = answer {
        let refused_url = |repo: &str| settled.refused_repos.iter().any(|r| shown_repo(r) == repo);
        refused.extend(query.problems(answer, refused_url));
        if fixes.unknown_commits {
            refused.extend(query.unknown_commits(answer));
        }
    }
    if !refused.is_empty() {
        return Err(super::shareable::refusal(&refused));
    }
    let (text, list) = match settled.apply(&text)? {
        None => (text, list),
        Some(rewritten) => {
            let list = thornlist::parse(&rewritten).context("The rewritten thornlist does not parse")?;
            (rewritten, list)
        }
    };
    let mut repos = pins_of(&list);
    if let Some(answer) = answer {
        let labels = query.labels(answer);
        for pin in repos.iter_mut().filter(|p| p.commit.is_some()) {
            pin.cactarium = labels.get(shown_repo(&pin.name)).cloned();
        }
    }
    Ok((text, list, repos))
}

/// A line for each pin nobody else could reproduce: sources with
/// uncommitted edits, and commits no remote has (`published` says which,
/// pin by pin).
pub(crate) fn state_problems(repos: &[RepoPin], published: &[bool], fixes: &Fixes) -> Vec<String> {
    let mut lines = Vec::new();
    for r in repos.iter().filter(|r| r.dirty) {
        lines.push(format!("{}: uncommitted changes {}; {}", shown_repo(&r.name), fixes.when, fixes.commit));
    }
    for (r, _) in repos.iter().zip(published).filter(|(_, published)| !**published) {
        lines.push(format!(
            "{} ({}): commit on no known remote branch or tag; push it, then run `cactup inst refetch`",
            shown_repo(&r.name),
            short(r.commit.as_deref().unwrap_or(""))
        ));
    }
    lines
}

/// A line for each component of `list` (pinned as `repos`) nobody else can
/// fetch or reproduce: an `ignore` component (on this machine only), a
/// download with no hash to pin it by (nothing Cactarium could review) or
/// on a private address, and a repo of another kind than git that nothing
/// pins (svn, cvs, hg, darcs; several downloads from one
/// URL).
pub(super) fn content_problems(
    list: &thornlist::Thornlist,
    repos: &[RepoPin],
    fixes: &Fixes,
    refused: &dyn Fn(&str) -> bool,
) -> Content {
    let mut lines = Vec::new();
    let mut private = std::collections::BTreeSet::new();
    for c in list.ignored() {
        lines.push(format!(
            "{}: an ignore component, which nobody else can fetch; put it in a repo and register that with Cactarium",
            c.checkout
        ));
    }
    // A repo with a URL refused already is said once, by that refusal.
    for c in list.components().iter().filter(|c| single_download(list, c) && !refused(&c.repo)) {
        if repos.iter().any(|r| r.name == c.repo && r.sha256.is_none()) {
            lines.push(format!("{}: {}", c.checkout, fixes.unhashed));
        }
    }
    // A download on a private address.
    let mut asked = std::collections::BTreeSet::new();
    for c in list.components().iter().filter(|c| matches!(c.ty, ComponentType::Http | ComponentType::Https | ComponentType::Ftp)) {
        let Some(url) = c.url.as_deref().filter(|u| asked.insert(u.to_owned())) else { continue };
        if !refused(&c.repo) && let Some(why) = fetch::anonymous::private_download(url) {
            lines.push(format!("{}: {why}", c.checkout));
            private.insert(c.repo.clone());
        }
    }
    // Every other repo that nothing pins: a .sim for others is fully
    // specified. Max's decision 5 (plan §10).
    for r in repos.iter().filter(|r| r.commit.is_none() && r.sha256.is_none() && !refused(&r.name)) {
        let Some(c) = list.components().iter().find(|c| c.repo == r.name) else { continue };
        let line = match c.ty {
            ComponentType::Git | ComponentType::Ignore => continue,
            _ if single_download(list, c) => continue,
            ComponentType::Http | ComponentType::Https | ComponentType::Ftp => format!(
                "{}: several downloads from one URL, which no hash can pin; give each its own section with !CHECKSUM_SHA256",
                shown_repo(&r.name)
            ),
            ty => format!(
                "{}: {} repos cannot be pinned; move it to git, or to a download pinned by !CHECKSUM_SHA256",
                shown_repo(&r.name),
                format!("{ty:?}").to_ascii_lowercase()
            ),
        };
        lines.push(line);
    }
    Content { lines, private }
}

/// What [`content_problems`] found.
pub(super) struct Content {
    /// A line for each problem.
    pub lines: Vec<String>,
    /// The repos (as the thornlist names them) of downloads on a private
    /// address: refused, so never sent to Cactarium.
    pub private: std::collections::BTreeSet<String>,
}

/// A line for each git repo of `list` (pinned as `repos`) that no commit
/// pins: a .sim for others is fully specified (Max's decision 5).
pub(super) fn unpinned_git(
    list: &thornlist::Thornlist,
    repos: &[RepoPin],
    fixes: &Fixes,
    refused: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let git = |r: &RepoPin| list.components().iter().any(|c| c.repo == r.name && c.ty == ComponentType::Git);
    repos
        .iter()
        .filter(|r| r.commit.is_none() && r.sha256.is_none() && git(r) && !refused(&r.name))
        .map(|r| {
            let fix = match &fixes.unlisted {
                Some(unlisted) if !unlisted.listed.contains(&r.name) => &unlisted.fix,
                _ => &fixes.unpinned,
            };
            format!("{}: {fix}", shown_repo(&r.name))
        })
        .collect()
}

/// Record the installation's claim overrides in `provenance`, for whoever
/// reads the `.sim`: informational, since an import never resolves
/// dependencies.
// Plan misfit 4.
fn add_overrides(provenance: &mut Provenance, inst: &Installation) {
    // Best effort: information only, never worth failing an export over.
    let meta = match inst.meta() {
        Ok(meta) => meta,
        Err(e) => {
            let why = format!("{e:#}");
            println!("{}", format!("Claim overrides not recorded: {}", why.lines().next().unwrap_or("")).yellow());
            return;
        }
    };
    if !meta.claim_overrides.is_empty() {
        let keys: Vec<&str> = meta.claim_overrides.keys().map(String::as_str).collect();
        provenance.extra.insert("claims-overrides".to_owned(), keys.join("; "));
    }
}

fn refuse_overwrite(file: &Path, describe: &SimDescribeArgs) -> Res<()> {
    if file.exists() && !describe.force {
        bail!("'{}' already exists (use -f to overwrite it)", file.display());
    }
    Ok(())
}

/// Settle the descriptive fields — flags, else defaults, offered for editing
/// on a terminal — then write the file and say what it holds.
fn finish(ctx: &Ctx, describe: &SimDescribeArgs, file: &Path, parts: Parts) -> Res<()> {
    let Parts { default_name, fallback_summary, root, thornlist, parfile, repos, run, provenance, knobs } = parts;
    warn_about_paths(&parfile);
    let (lead_summary, lead_description) = leading_comment(&parfile.text);
    let interactive = !describe.yes && std::io::stdin().is_terminal();
    let ask = |question: &str, given: &Option<String>, default: String| -> Res<String> {
        match given {
            Some(value) => Ok(value.clone()),
            None if interactive => crate::commands::prompt_with_default(question, &default),
            None => Ok(default),
        }
    };
    let name = ask("Name", &describe.name, default_name)?;
    let summary = ask("Summary", &describe.summary, lead_summary.unwrap_or(fallback_summary))?;
    let authors = match describe.authors.as_slice() {
        [] => {
            let default = git_user_name().unwrap_or_default();
            let given = ask("Authors (comma-separated)", &None, default)?;
            given.split(',').map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned).collect()
        }
        given => given.to_vec(),
    };
    let license_default = ctx.db.read().ok().and_then(|db| db.knob("default-license").map(str::to_owned));
    let license = ask("License (SPDX, empty for none)", &describe.license, license_default.unwrap_or_default())?;
    let contact_default = ctx.db.read().ok().and_then(|db| db.knob("default-contact").map(str::to_owned));
    let contact = Some(ask(
        "Contact (https:// URL or mailto: address, empty for none)",
        &describe.contact,
        contact_default.unwrap_or_default(),
    )?)
    .filter(|c| !c.is_empty());
    if let Some(contact) = &contact {
        cactup_ecosystem_common::manifest::validate_contact(contact).map_err(|e| anyhow!("{e}"))?;
    }
    let mut inputs = inputs(&parfile);
    let pairs = |given: &[String], what: &str| -> Res<indexmap::IndexMap<String, String>> {
        let mut out = indexmap::IndexMap::new();
        for pair in given {
            let (knob, value) = pair.split_once('=').ok_or_else(|| anyhow!("--{what} wants KNOB=VALUE, not \"{pair}\""))?;
            if !inputs.iter().any(|i| i.knob == knob) {
                let known: Vec<&str> = inputs.iter().map(|i| i.knob.as_str()).collect();
                bail!("The parfile has no input {knob} (its inputs: {})", known.join(", "));
            }
            out.insert(knob.to_owned(), value.to_owned());
        }
        Ok(out)
    };
    let urls = pairs(&describe.input_urls, "input-url")?;
    let members = pairs(&describe.input_paths, "input-path")?;
    let db = ctx.db.read()?;
    for input in &mut inputs {
        if interactive {
            let answer = crate::commands::prompt_with_default(
                &format!("Description of input knob {}", input.knob),
                "",
            )?;
            input.description = Some(answer).filter(|a| !a.is_empty());
        }
        let url = match urls.get(&input.knob) {
            Some(url) => Some(url.clone()),
            None if interactive => Some(crate::commands::prompt_with_default(
                &format!("Download URL for knob {} (empty for none)", input.knob),
                "",
            )?)
            .filter(|u| !u.is_empty()),
            None => None,
        };
        if let Some(url) = &url
            && !describe.local
        {
            super::shareable::check_input_url(&input.knob, url)?;
        }
        let Some(url) = url else {
            if members.contains_key(&input.knob) {
                bail!("--input-path {} needs an --input-url for that input too", input.knob);
            }
            continue;
        };
        let local = knobs.get(&input.knob).map(String::as_str).or_else(|| db.knob(&input.knob)).map(PathBuf::from);
        let how = crate::inputs::Authoring {
            url: &url,
            local: local.as_deref().filter(|l| l.exists()),
            member: members.get(&input.knob).map(String::as_str),
            interactive,
        };
        let policy = crate::inputs::SizePolicy::new(interactive, describe.yes);
        for note in crate::inputs::author(&crate::inputs::inputs_dir(ctx)?, input, &how, &policy)? {
            println!("{}", note.yellow());
        }
    }
    drop(db);
    // An input's download, once its sha256 is known: reviewed by Cactarium,
    // as a download component must be.
    let mut query = registered::Query::default();
    query.add_inputs(&inputs);
    if !describe.local && !query.is_empty() {
        let client = crate::cactarium::Client::new(&ctx.db.read()?).patient();
        let lines = match registered::ask_alone(&client, &query) {
            Ok(answer) => query.problems(&answer, |_| false),
            Err(e) => vec![registered::lookup_failed(&e)?],
        };
        if !lines.is_empty() {
            return Err(super::shareable::refusal(&lines));
        }
    }

    let sim_file = SimFile {
        format: cactup_ecosystem_common::SIM_FORMAT,
        sim: SimMeta {
            name,
            summary: Some(summary).filter(|s| !s.is_empty()),
            description: describe.description.clone().or(lead_description),
            authors,
            license: Some(license).filter(|l| !l.is_empty()),
            contact,
            cactarium: None,
            root,
        },
        thornlist,
        parfile,
        inputs,
        repos,
        run,
        provenance: Some(provenance),
    };
    let text = sim_file.to_toml().map_err(|e| anyhow!("{e}"))?;
    std::fs::write(file, text).with_context(|| format!("Failed to write '{}'", file.display()))?;

    let pinned = sim_file.repos.iter().filter(|r| r.commit.is_some() || r.sha256.is_some()).count();
    println!(
        "Wrote '{}': {} with {pinned} of {} repo(s) pinned.",
        file.display(),
        sim_file.parfile.filename.bold(),
        sim_file.repos.len()
    );
    let missing = sim_file.unspecified();
    if !missing.is_empty() {
        println!("{}", "Cannot be published to Cactarium:".yellow());
        for what in &missing {
            println!("{}", format!("  {what}").yellow());
        }
    }
    Ok(())
}

/// `cactup sim pack` (§8.9): a `.sim` from a loose thornlist and parfile,
/// for whoever has those and no simulation. With `-I`, each repo is pinned
/// to what that installation has checked out (its live HEAD, checked like an
/// export's); without, to the commit its branch or tag names on the remote
/// today — a reproducible record of "the list as of now", and said so.
pub fn pack(ctx: &Ctx, args: SimPackArgs) -> Res<()> {
    let parfile = parfile_at(&args.parfile)?;
    let stem = super::parfile_stem(&parfile.filename).to_owned();
    let file = args.file.clone().unwrap_or_else(|| PathBuf::from(format!("{stem}.sim")));
    refuse_overwrite(&file, &args.describe)?;
    let text = std::fs::read_to_string(&args.thornlist)
        .with_context(|| format!("Failed to read '{}'", args.thornlist.display()))?;
    let text = splice(&text, &args.thornlist)?;
    let list = thornlist::parse(&text)
        .with_context(|| format!("'{}' is not a GetComponents (CRL) list", args.thornlist.display()))?;

    if args.trim && ctx.globals.installation.is_none() {
        bail!("--trim needs an installation; pass -I");
    }
    let fixes = Fixes {
        when: "in the installation",
        commit: "commit them",
        unhashed: "download with no hash; add !CHECKSUM_SHA256 to the thornlist".to_owned(),
        unpinned: "not fetched by the installation; run `cactup inst refetch`".to_owned(),
        unlisted: None,
        unknown_commits: false,
    };
    let (text, list, repos, provenance) = if ctx.globals.installation.is_some() {
        let inst = Installation::resolve(ctx)?;
        let (text, list) =
            if args.trim { trimmed(text, &list, &inst.cactus_root()?, &parfile)? } else { (text, list) };
        // Without an installation there are no sources to read: the
        // Cactarium's check is then the one that refuses.
        crate::closure::refuse_unmet(&list, &inst.cactus_root()?, &format!("Not packing '{}'", file.display()))?;
        let repos_dir = inst.cactus_root()?.join("repos");
        let states = installed_states(&repos_dir, &list)?;
        let hashes = installed_download_hashes(&inst.site()?, &list)?;
        let pins_of = |list: &thornlist::Thornlist| {
            repo_pins(list, |repo| states.get(repo).cloned(), |repo| hashes.get(repo).cloned())
        };
        let fetched = inst.fetch_state()?;
        let published = |repos: &[RepoPin]| check_repos(&repos_dir, repos, fetched.as_ref());
        // A repo the installation's own list lacks: a plain refetch would
        // not fetch it, a refetch from the list being packed does.
        let listed = inst
            .live_thornlist_to_read()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| thornlist::parse(&text).ok())
            .map(|own| own.components().iter().map(|c| c.repo.clone()).collect());
        let shown = args.thornlist.display().to_string();
        let shown = if shown.contains(char::is_whitespace) { format!("'{shown}'") } else { shown };
        let unlisted = listed.map(|listed| Unlisted {
            listed,
            fix: format!("not in the installation's thornlist; fetch it with `cactup inst refetch {shown}`"),
        });
        let fixes = Fixes { unlisted, ..fixes };
        let (text, list, repos) =
            check_and_pin(ctx, &args.describe, Urls::Unchecked, (text, list), &pins_of, &published, &fixes)?;
        let mut provenance = exporter();
        add_overrides(&mut provenance, &inst);
        (text, list, repos, provenance)
    } else {
        // Before any tip is asked: a refused URL fails without asking one,
        // and the tips are asked of the rewritten https URLs. With every
        // repo pinned, no tip is asked, and the URLs are checked with the
        // rest.
        let (text, list, urls) = if git_repos(&list).iter().any(|r| r.3.is_none()) {
            let (text, list) = shareable(&args.describe, text, list, &fixes)?;
            (text, list, Urls::Checked)
        } else {
            (text, list, Urls::Unchecked)
        };
        let tips = remote_tips(&list)?;
        // No installation, so no downloaded file to hash: only checksums the list gives.
        let pins_of =
            |list: &thornlist::Thornlist| repo_pins(list, |repo| tips.get(repo).map(ToString::to_string), |_| None);
        // Each commit is a remote tip by construction.
        let published = |repos: &[RepoPin]| Ok(vec![true; repos.len()]);
        let (text, list, repos) =
            check_and_pin(ctx, &args.describe, urls, (text, list), &pins_of, &published, &Fixes { unknown_commits: true, ..fixes })?;
        println!(
            "{}",
            "Pinned each repo to the tip of its branch or tag (-I pins an installation's checkouts instead)."
                .dimmed()
        );
        (text, list, repos, exporter())
    };

    let thornlist_name = thornlist_filename(&args.thornlist.to_string_lossy());
    finish(
        ctx,
        &args.describe,
        &file,
        Parts {
            default_name: stem.clone(),
            fallback_summary: stem,
            root: list.root().to_owned(),
            thornlist: ThornlistText { filename: thornlist_name, text, untracked: Vec::new() },
            parfile,
            repos,
            run: None,
            provenance,
            knobs: Default::default(),
        },
    )
}

/// Per git repo the list names, the source state (§7.4) of its checkout in
/// an installation — when it is a checkout of the very repo the list names.
/// One pointing elsewhere (a fork) is left out, so it is not pinned to a
/// commit of the wrong repo, and said so.
pub(crate) fn installed_states(repos_dir: &Path, list: &thornlist::Thornlist) -> Res<std::collections::BTreeMap<String, String>> {
    let repos = git_repos(list);
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let item = progress.add_child("read installed repos");
    item.init(Some(repos.len()), Some(prodash::unit::label("repos")));
    let item = std::sync::Mutex::new(item);
    let read = crate::par::parallel_map(&repos, |(repo, url, _, _)| {
        let current = item.lock().expect("pack progress poisoned").add_child(shown_repo(repo).to_owned());
        let dir = repos_dir.join(repo);
        let same_repo = gix::open(&dir)
            .ok()
            .and_then(|r| r.find_remote("origin").ok()?.url(gix::remote::Direction::Fetch).map(|u| u.to_bstring().to_string()))
            .is_some_and(|on_disk| fetch::git::normalize_url(&on_disk) == fetch::git::normalize_url(url));
        let state = if same_repo { fetch::git::source_state(&dir).ok() } else { None };
        drop(current);
        item.lock().expect("pack progress poisoned").inc();
        (repo.clone(), dir.exists() && !same_repo, state)
    });
    drop(item);
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    let mut states = std::collections::BTreeMap::new();
    for (repo, elsewhere, state) in read? {
        if elsewhere {
            let repo = shown_repo(&repo);
            println!("{}", format!("{repo}: checkout is of another repo; left unpinned").yellow());
        }
        if let Some(state) = state {
            states.insert(repo, state);
        }
    }
    Ok(states)
}

/// Per git repo the list names, the commit it pins (`!REPO_COMMIT`), else
/// the one its branch or tag (or default branch) names on its remote now.
/// Any remote that cannot be asked fails the whole pack: a silently unpinned
/// repo is worse than no file. Asked on the network fan-out, all within one
/// [`fetch::git::REMOTE_ASK_TIMEOUT`]; Ctrl-C fails it at once.
fn remote_tips(list: &thornlist::Thornlist) -> Res<std::collections::BTreeMap<String, gix::ObjectId>> {
    let (pinned, repos): (Vec<_>, Vec<_>) = git_repos(list).into_iter().partition(|r| r.3.is_some());
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let item = progress.add_child("ask remotes for their tips");
    item.init(Some(repos.len()), Some(prodash::unit::label("repos")));
    let item = std::sync::Mutex::new(item);
    let window = fetch::git::AskWindow::now();
    let asked = fetch::git::ask_all(&repos, |(repo, url, git_ref, _)| {
        let current = item.lock().expect("pack progress poisoned").add_child(shown_repo(repo).to_owned());
        let tip = fetch::git::ask_remote_tip(url, git_ref.as_deref(), window);
        drop(current);
        item.lock().expect("pack progress poisoned").inc();
        (repo.clone(), tip)
    });
    drop(item);
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    let mut tips = std::collections::BTreeMap::new();
    for (repo, _, _, commit) in pinned {
        let commit = commit.expect("partitioned on it");
        tips.insert(repo, gix::ObjectId::from_hex(commit.as_bytes()).context("The list pins an invalid commit")?);
    }
    let mut failed = Vec::new();
    for (repo, tip) in asked? {
        match tip {
            Ok(tip) => {
                tips.insert(repo, tip);
            }
            Err(e) => failed.push(format!("{}: {e:#}", shown_repo(&repo))),
        }
    }
    if !failed.is_empty() {
        bail!("Could not ask every remote for its tip:\n  {}", failed.join("\n  "));
    }
    Ok(tips)
}

/// Each git repo the list names once: (name, URL, branch or tag, pin).
type GitRepo = (String, String, Option<String>, Option<String>);
fn git_repos(list: &thornlist::Thornlist) -> Vec<GitRepo> {
    let mut repos: Vec<GitRepo> = Vec::new();
    for c in list.components().iter().filter(|c| c.ty == ComponentType::Git) {
        if !repos.iter().any(|r| r.0 == c.repo) {
            repos.push((c.repo.clone(), c.url.clone().unwrap_or_default(), c.branch.clone(), c.commit.clone()));
        }
    }
    repos
}

/// `cactup sim unpack` (§8.9): a `.sim` file back into the two files a
/// veteran works with — its thornlist, with every pinned repo pinned by
/// `!REPO_COMMIT`, and its parfile — both under the names they carried.
pub fn unpack(file: &Path, dir: &Path, force: bool) -> Res<()> {
    crate::bundle::refuse(file)?;
    let text = std::fs::read_to_string(file).with_context(|| format!("Failed to read '{}'", file.display()))?;
    let sim = SimFile::from_toml(&text).map_err(|e| anyhow!("'{}': {e}", file.display()))?;
    let pin_failed = || format!("Failed to pin the thornlist in '{}'", file.display());
    let (pins, unchecked) = thornlist::recorded_pins(&sim.thornlist.text, &sim.repos).with_context(pin_failed)?;
    let thornlist = thornlist::pin_text(&sim.thornlist.text, &pins).with_context(pin_failed)?;
    let outputs = [(&sim.thornlist.filename, thornlist), (&sim.parfile.filename, sim.parfile.text.clone())];
    for (name, _) in &outputs {
        let path = dir.join(name);
        if path.exists() && !force {
            bail!("'{}' already exists (use -f to overwrite it)", path.display());
        }
    }
    std::fs::create_dir_all(dir).with_context(|| format!("Failed to create '{}'", dir.display()))?;
    for (name, content) in outputs {
        let path = dir.join(name);
        std::fs::write(&path, content).with_context(|| format!("Failed to write '{}'", path.display()))?;
        println!("Wrote '{}'", path.display());
    }
    let unpinned: Vec<&str> =
        sim.repos.iter().filter(|r| r.pin().is_none()).map(|r| shown_repo(&r.name)).collect();
    if !unpinned.is_empty() {
        println!("{}", format!("Unpinned (following their branch): {}", unpinned.join(", ")).yellow());
    }
    if !unchecked.is_empty() {
        println!(
            "{}",
            format!("Unchecked (hash names no single file): {}", unchecked.join(", ")).yellow()
        );
    }
    for input in &sim.inputs {
        let what = input.description.as_deref().map(|d| format!(": {d}")).unwrap_or_default();
        println!("The parfile needs knob {}{what}", input.knob.bold());
    }
    Ok(())
}

/// The config record the simulation's binary was built from: the copy frozen
/// at create, or — for a simulation created before cactup froze it — the
/// config's own record, but only while it still describes that very build.
fn frozen_config(inst: &Installation, sim: &Simulation) -> Res<ConfigMeta> {
    if let Some(config) = sim.frozen_config()? {
        return Ok(config);
    }
    match ConfigMeta::load(&inst.cactus_root()?, &sim.meta.configuration)? {
        Some(config) if config.build_id == sim.meta.build_id => Ok(config),
        _ => bail!(
            "Simulation \"{}\" predates recorded build sources, and config \"{}\" has been rebuilt since\n\
             Create a new simulation to export.",
            sim.name,
            sim.meta.configuration
        ),
    }
}

/// One pin per repo the list names, in order of first appearance: a git repo
/// at the commit of its source state (§7.4's `<commit>[+<n>mod@…]`), dirty
/// when that state saw local edits; a download by the SHA-256 the list
/// already gives it, else the one `hash_of` finds for it; a repo with no
/// state, or anything else, unpinned.
pub(crate) fn repo_pins(
    list: &thornlist::Thornlist,
    state_of: impl Fn(&str) -> Option<String>,
    hash_of: impl Fn(&str) -> Option<String>,
) -> Vec<RepoPin> {
    let mut pins: Vec<RepoPin> = Vec::new();
    for c in list.components() {
        if pins.iter().any(|p| p.name == c.repo) {
            continue;
        }
        let state = if c.ty == ComponentType::Git { state_of(&c.repo) } else { None };
        let sha256 = if single_download(list, c) { c.checksum.clone().or_else(|| hash_of(&c.repo)) } else { None };
        pins.push(RepoPin {
            name: c.repo.clone(),
            url: c.url.clone().unwrap_or_default(),
            git_ref: c.branch.clone(),
            commit: state.as_deref().map(|s| fetch::committed(s).to_owned()),
            sha256,
            cactarium: None,
            dirty: state.is_some_and(|s| s.contains('+')),
        });
    }
    pins
}

/// Each single download's hash as the installation of `site` has
/// it: the fetch record's, else (fetched before cactup recorded hashes) the
/// file's own, hashed now with a line of progress each — `pack -I` pins the
/// installation as it is now.
fn installed_download_hashes(
    site: &fetch::Site,
    list: &thornlist::Thornlist,
) -> Res<std::collections::BTreeMap<String, String>> {
    let mut hashes = fetch::download_hashes(site, list)?;
    let missing: Vec<&thornlist::Component> = list
        .components()
        .iter()
        .filter(|c| single_download(list, c) && c.checksum.is_none() && !hashes.contains_key(&c.repo))
        .collect();
    if missing.is_empty() {
        return Ok(hashes);
    }
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let layout = crate::progress::Layout::for_names(missing.iter().map(|c| c.checkout.as_str()));
    let result = (|| -> Res<()> {
        for c in missing {
            let path = site.target(&c.target).join(fetch::download::derive_filename(c.name.as_deref(), &c.checkout));
            if !path.is_file() {
                continue;
            }
            let mut line = crate::progress::Line::counting(progress.add_child(c.checkout.clone()), &c.checkout, layout.clone());
            line.phase("hashing");
            hashes.insert(c.repo.clone(), crate::update::sha256_hex_counting(&path, &mut line)?);
        }
        Ok(())
    })();
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    result.map(|()| hashes)
}

/// Whether `c` is a download, and the only file the list fetches from its
/// repo: a recorded hash names one file, so only such a repo can carry one.
fn single_download(list: &thornlist::Thornlist, c: &thornlist::Component) -> bool {
    matches!(c.ty, ComponentType::Http | ComponentType::Https | ComponentType::Ftp)
        && list.components().iter().filter(|o| o.repo == c.repo).count() == 1
}


/// Per pin, whether its commit is on the remote (true for anything unpinned:
/// there is nothing to check). The repos are walked in parallel, with
/// progress: on a network filesystem, eighty history walks take a while.
pub(crate) fn check_repos(repos_dir: &Path, pins: &[RepoPin], fetched: Option<&FetchState>) -> Res<Vec<bool>> {
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let item = progress.add_child("check commits are published");
    item.init(Some(pins.len()), Some(prodash::unit::label("repos")));
    let item = std::sync::Mutex::new(item);
    let checked = crate::par::parallel_map(pins, |pin| {
        let current = item.lock().expect("export progress poisoned").add_child(shown_repo(&pin.name).to_owned());
        let published = match pin.commit.as_deref().map(|c| gix::ObjectId::from_hex(c.as_bytes())) {
            None => true,
            Some(Err(_)) => false,
            // cactup fetched exactly this commit from the remote.
            Some(Ok(id)) if fetched.and_then(|f| f.repos.get(&pin.name)).is_some_and(|r| r.head == id.to_string()) => {
                true
            }
            Some(Ok(id)) => fetch::git::is_published(&repos_dir.join(&pin.name), id).unwrap_or(false),
        };
        drop(current);
        item.lock().expect("export progress poisoned").inc();
        published
    });
    drop(item);
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    if gix::interrupt::is_triggered() {
        bail!("Interrupted");
    }
    checked
}

/// A parfile with the variables it uses, under its own file name.
fn parfile_at(path: &Path) -> Res<Parfile> {
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow!("'{}' names no file", path.display()))?;
    let text = std::fs::read_to_string(path).with_context(|| format!("Failed to read '{}'", path.display()))?;
    let kind = if filename.ends_with(".py") { ParfileKind::Py } else { ParfileKind::Par };
    // A `.py` parfile reads its variables through the preamble (§6.1), not
    // through `@…@` tokens, so there is nothing to scan.
    let vars = match kind {
        ParfileKind::Par => cactup_ecosystem_common::par::references(&text)?.vars,
        ParfileKind::Py => Vec::new(),
    };
    Ok(Parfile { filename, kind, vars, text })
}

/// One input per knob the parfile requires (`@KNOB(name)@` with no default)
/// that is not one of cactup's standard knobs: those are the user's own
/// settings (allocation, mail, …), not something the simulation needs.
fn inputs(parfile: &Parfile) -> Vec<Input> {
    if parfile.kind != ParfileKind::Par {
        return Vec::new();
    }
    let Ok(refs) = cactup_ecosystem_common::par::references(&parfile.text) else { return Vec::new() };
    refs.knobs
        .into_iter()
        .filter(|k| !k.optional && !KNOWN_KNOBS.iter().any(|s| s.name == k.name))
        .map(|k| Input { knob: k.name, description: None, url: None, sha256: None, unpack: false, path: None, fixups: vec![], repo_file: None })
        .collect()
}

/// Warn about absolute paths in the parfile's values: whoever imports the
/// simulation will not have `/scratch/me/initial-data`, and a knob input is
/// how a parfile asks for such a thing portably.
fn warn_about_paths(parfile: &Parfile) {
    if parfile.kind != ParfileKind::Par {
        return;
    }
    // Code only: the registry's check skips comments the same way.
    let mut code = parfile.text.clone();
    for span in cactup_ecosystem_common::par::comment_spans(&parfile.text) {
        code.replace_range(span.clone(), &" ".repeat(span.len()));
    }
    for (n, line) in code.lines().enumerate() {
        for (i, quoted) in line.split('"').enumerate() {
            if i % 2 == 1 && quoted.starts_with('/') && quoted != "/dev/null" && !quoted.starts_with("/dev/") {
                println!(
                    "{}",
                    format!(
                        "Line {}: \"{quoted}\" is an absolute path; consider a knob input such as @KNOB(my-data)@",
                        n + 1
                    )
                    .yellow()
                );
            }
        }
    }
}

/// The parfile's leading comment block (after any blank lines), `#`s
/// stripped: its first line as a summary, and the whole block.
fn leading_comment(text: &str) -> (Option<String>, Option<String>) {
    let block: Vec<&str> = text
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .take_while(|l| l.trim_start().starts_with('#'))
        .map(|l| {
            let l = l.trim_start().trim_start_matches('#');
            l.strip_prefix(' ').unwrap_or(l).trim_end()
        })
        .collect();
    let description = block.join("\n").trim().to_owned();
    let summary = block.iter().map(|l| l.trim()).find(|l| !l.is_empty()).map(str::to_owned);
    (summary, Some(description).filter(|d| !d.is_empty()))
}

fn provenance(sim: &Simulation, config: &ConfigMeta, list: &thornlist::Thornlist, processed: &str) -> Provenance {
    let (flavor, optionlist) = match &config.optionlist_source {
        OptionlistSource::Flavor(f) => (Some(f.clone()), None),
        OptionlistSource::Optionlist(p) => {
            (None, Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()))
        }
    };
    let flags = &config.flags;
    let flags = [("debug", flags.debug), ("optimize", flags.optimize), ("unsafe", flags.unsafe_build), ("profile", flags.profile)]
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| name.to_owned())
        .collect();
    // What the machine or flavor switched off: disabled in the list Cactus
    // was handed, but not in the source list.
    let machine_disabled = thornlist::parse(processed)
        .map(|p| {
            p.disabled_thorns().iter().filter(|t| !list.disabled_thorns().contains(t)).cloned().collect()
        })
        .unwrap_or_default();
    Provenance {
        machine: Some(sim.meta.machine.clone()),
        flavor,
        optionlist,
        universe: config.universe.clone(),
        flags,
        machine_disabled,
        ..exporter()
    }
}

/// Provenance that says only who wrote the file, and when.
fn exporter() -> Provenance {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let version = match crate::build_info::DIST {
        Some(stamp) => format!("cactup {} ({})", env!("CARGO_PKG_VERSION"), stamp.id),
        None => format!("cactup {} (dev)", env!("CARGO_PKG_VERSION")),
    };
    Provenance {
        exported_by: Some(version),
        exported_at: now.parse().ok(),
        machine: None,
        flavor: None,
        optionlist: None,
        universe: None,
        flags: Vec::new(),
        machine_disabled: Vec::new(),
        base: None,
        extra: Default::default(),
    }
}

/// The shape of the latest restart, as defaults for whoever imports it.
fn run_hints(sim: &Simulation) -> Option<RunHints> {
    let id = *super::restart::list_ids(&sim.dir).ok()?.last()?;
    let meta = super::restart::Restart::load(&sim.dir, id).ok()?.meta;
    Some(RunHints {
        tasks: Some(meta.tasks).filter(|&t| t > 0),
        cpus_per_task: Some(meta.cpus).filter(|&c| c > 0),
        gpus_per_task: Some(meta.gpus_per_task).filter(|&g| g > 0),
        walltime: Some(meta.walltime.to_string()),
    })
}

/// A thornlist path's file name.
fn thornlist_filename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "thornlist.th".to_owned())
}

/// The user's git `user.name`, from their global git configuration.
fn git_user_name() -> Option<String> {
    let config = gix::config::File::from_globals().ok()?;
    config.string("user.name").map(|n| n.to_string()).filter(|n| !n.trim().is_empty())
}

fn short(commit: &str) -> &str {
    &commit[..12.min(commit.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A git repo with no commit gets the fix of its case: a repo the
    /// installation's list lacks the refetch from the packed list, any other
    /// the plain refetch; one with a URL refused gets no line of its own.
    #[test]
    fn an_unpinned_repo_gets_the_fix_that_works() {
        let section = |name: &str| {
            format!("!TARGET = $ROOT/arrangements\n!TYPE = git\n!URL = https://h.test/o/{name}.git\n!CHECKOUT = {name}/One\n")
        };
        let list = thornlist::parse(&format!("!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n{}{}{}", section("a"), section("b"), section("c")))
            .unwrap();
        let repos = repo_pins(&list, |_| None, |_| None);
        let fixes = Fixes {
            when: "",
            commit: "",
            unhashed: String::new(),
            unpinned: "plain".into(),
            unlisted: Some(Unlisted { listed: ["a".to_owned()].into(), fix: "from the list".into() }),
            unknown_commits: false,
        };
        assert_eq!(unpinned_git(&list, &repos, &fixes, &|r| r == "c"), ["a: plain", "b: from the list"]);
    }

    /// The claim overrides are information: an installation.toml that does
    /// not read records none and fails nothing.
    #[test]
    fn overrides_are_recorded_at_best() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = Installation::new("x", tmp.path());
        std::fs::create_dir_all(inst.cactup_dir()).unwrap();
        std::fs::write(inst.cactup_dir().join("installation.toml"), "schema = 5\n[claim-overrides\n").unwrap();
        let mut provenance = exporter();
        add_overrides(&mut provenance, &inst);
        assert!(provenance.extra.is_empty());
    }

    /// A download is pinned by the checksum its list gives, else by the hash
    /// the fetch record kept for it (what a build freezes); a repo of several
    /// files gets none.
    #[test]
    fn downloads_are_pinned_by_their_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let given = "e".repeat(64);
        let list = thornlist::parse(&format!(
            "!CRL_VERSION = 1.0\n!DEFINE ROOT = Cactus\n\
             !TARGET = $ROOT/dl\n!TYPE = https\n!URL = https://x/zlib\n!CHECKOUT = zlib.tar.gz\n\n\
             !TARGET = $ROOT/dl\n!TYPE = https\n!URL = https://x/hdf5\n!CHECKSUM_SHA256 = {given}\n!CHECKOUT = hdf5.tgz\n\n\
             !TARGET = $ROOT/dl\n!TYPE = https\n!URL = https://x/many\n!CHECKOUT = a.tgz b.tgz\n"
        ))
        .unwrap();
        let fetched = "f".repeat(64);
        let records = fetch::FetchRecords {
            repos: Vec::new(),
            downloads: vec![("Cactus/dl/zlib.tar.gz".into(), fetched.clone()), ("Cactus/dl/a.tgz".into(), "a".repeat(64))],
        };
        fetch::FetchState::record(&fetch::Site::of_home(tmp.path()), &records).unwrap();
        let hashes = fetch::download_hashes(&fetch::Site::of_home(tmp.path()), &list).unwrap();
        let pins = repo_pins(&list, |_| None, |repo| hashes.get(repo).cloned());
        let sha = |repo: &str| pins.iter().find(|p| p.name == repo).unwrap().sha256.clone();
        assert_eq!(sha("zlib"), Some(fetched));
        assert_eq!(sha("hdf5"), Some(given));
        assert_eq!(sha("many"), None, "one hash names no single file");
    }
}
