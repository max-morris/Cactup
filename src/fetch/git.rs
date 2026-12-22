//! gix-backed git operations for the native fetcher (spec §3.2): the per-repo
//! dirtiness probe, depth-1 single-branch clone, and branch alignment.
//!
//! The fetcher never merges or rebases. Dirty repos are skipped by the planner
//! by definition, so [`align`] only ever has to make a *clean* worktree match
//! `origin/<branch>` — that property is what makes the gix-only (no external
//! `git`) choice viable.

use crate::Res;
use anyhow::{anyhow, bail, Context};
use gix::bstr::{BString, ByteSlice};
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::Target;
use gix::remote::fetch::Shallow;
use gix::remote::Direction;
use gix::ObjectId;
use std::path::Path;

/// What the probe concluded about a repo directory on disk.
#[derive(Debug)]
pub enum RepoState {
    /// No directory: clone it.
    Absent,
    /// Safe to fetch/align; `head_branch` is the currently checked-out branch.
    Clean { head_branch: String },
    /// HEAD detached at `head`, worktree clean — a pinned repo's normal state
    /// (§3.2). Whether it is safe to move depends on who put it there, which
    /// only the planner can tell (the pin, and cactup's own fetch record).
    Detached { head: ObjectId },
    /// Skipped unless forced; the reason is the user-facing contract.
    Dirty(DirtyReason),
}

#[derive(Debug)]
pub enum DirtyReason {
    /// Tracked files modified, staged, or deleted (repo-relative paths).
    WorktreeModified(Vec<String>),
    /// A checkout cactup itself started and Ctrl-C cut short: tracked files
    /// differ from HEAD, but every one holds either HEAD's version or the one
    /// from before cactup's align moved HEAD — nothing of the user's.
    UnfinishedCheckout(Vec<String>),
    /// Commits on HEAD that origin/<head-branch> does not have.
    LocalCommits(usize),
    DetachedHead(ObjectId),
    /// Mid-rebase/merge/cherry-pick/… (`gix::state::InProgress`).
    MidOperation(&'static str),
    /// The wanted branch exists locally but HEAD is deliberately elsewhere.
    BranchSwitched { head: String, expected: String },
    /// `modified` is the worktree's tracked-file changes (repo-relative
    /// paths), gathered eagerly here rather than left for a later dirty
    /// classification: this is the one `DirtyReason` a forced refetch can
    /// override (via [`set_origin_url`] + a normal align), so it is also the
    /// one whose backup pass needs to know what to save *before* that happens.
    RemoteUrlChanged { on_disk: String, wanted: String, modified: Vec<String> },
    /// Any probe failure. Never silently "clean".
    Unknown(String),
}

impl DirtyReason {
    /// One-line user-facing description.
    pub fn describe(&self) -> String {
        match self {
            DirtyReason::WorktreeModified(paths) => match paths.as_slice() {
                [one] => format!("local modifications ({one})"),
                many => format!("local modifications ({} files)", many.len()),
            },
            DirtyReason::UnfinishedCheckout(paths) => {
                format!("an interrupted checkout ({} file(s) behind, no local edits)", paths.len())
            }
            DirtyReason::LocalCommits(n) => format!("{n} local commit(s) not on origin"),
            DirtyReason::DetachedHead(id) => {
                format!("detached HEAD at {}", &id.to_string()[..12.min(id.to_string().len())])
            }
            DirtyReason::MidOperation(op) => format!("a {op} is in progress"),
            DirtyReason::BranchSwitched { head, expected } => {
                format!("checked out on branch {head} instead of {expected}")
            }
            DirtyReason::RemoteUrlChanged { on_disk, wanted, modified } => {
                let mut s = format!("remote URL is {}, thornlist wants {}", redacted(on_disk), redacted(wanted));
                if !modified.is_empty() {
                    s.push_str(&format!(" ({} local modification(s))", modified.len()));
                }
                s
            }
            DirtyReason::Unknown(err) => format!("could not inspect the repo ({err})"),
        }
    }
}

/// Probe result: the classification plus untracked paths, which never block a
/// fetch (git never overwrites them) but do block `--prune` and are reported
/// under `--verbose`.
#[derive(Debug)]
pub struct Probe {
    pub state: RepoState,
    pub untracked: Vec<String>,
}

/// Classify `repo_dir` against the thornlist's `wanted_url`/`wanted_branch`.
/// Infallible by design: any inspection error becomes `Dirty(Unknown)`.
pub fn probe(repo_dir: &Path, wanted_url: &str, wanted_branch: &str) -> Probe {
    let _span = crate::timing::span("git probe");
    if !repo_dir.exists() {
        return Probe { state: RepoState::Absent, untracked: Vec::new() };
    }
    match probe_inner(repo_dir, wanted_url, wanted_branch) {
        Ok(probe) => probe,
        Err(e) => Probe {
            state: RepoState::Dirty(DirtyReason::Unknown(format!("{e:#}"))),
            untracked: Vec::new(),
        },
    }
}

fn probe_inner(repo_dir: &Path, wanted_url: &str, wanted_branch: &str) -> Res<Probe> {
    let repo = gix::open(repo_dir).with_context(|| "not an openable git repository")?;

    if let Some(op) = repo.state() {
        use gix::state::InProgress::*;
        let name = match op {
            ApplyMailbox | ApplyMailboxRebase => "mailbox apply",
            Bisect => "bisect",
            CherryPick | CherryPickSequence => "cherry-pick",
            Merge => "merge",
            Rebase | RebaseInteractive => "rebase",
            Revert | RevertSequence => "revert",
        };
        return Ok(dirty(DirtyReason::MidOperation(name), Vec::new()));
    }

    // Remote URL check before worktree state: a repo pointing somewhere else
    // entirely is a different upstream no matter how clean it is.
    let remote = repo
        .find_remote("origin")
        .map_err(|e| anyhow!("no origin remote: {e}"))?;
    let on_disk_url = remote
        .url(Direction::Fetch)
        .map(|u| u.to_bstring().to_string())
        .ok_or_else(|| anyhow!("origin has no fetch URL"))?;
    if normalize_url(&on_disk_url) != normalize_url(wanted_url) {
        // A retargeted repo can *also* carry local edits — e.g. the fork
        // adoption workflow above is exactly "edit a thorn, then repoint
        // origin at your fork" — and the refetch backup pass (src/fetch/mod.rs)
        // needs `modified` to know what to save before a forced refetch
        // clobbers the worktree. So pay for the status walk here too, even
        // though a bare URL mismatch is the rare case: skipping it would
        // silently drop edits that were never backed up.
        // Interrupted, the walk saw only some files: never report its partial
        // (or empty) list as everything there is to back up.
        let (modified, untracked) = match status_paths(&repo, Untracked::List) {
            Ok(paths) => paths,
            Err(e) if gix::interrupt::is_triggered() => return Err(e),
            Err(_) => Default::default(),
        };
        return Ok(Probe {
            state: RepoState::Dirty(DirtyReason::RemoteUrlChanged {
                on_disk: on_disk_url,
                wanted: wanted_url.to_owned(),
                modified,
            }),
            untracked,
        });
    }

    let head = repo.head().with_context(|| "Failed to read HEAD")?;
    let Some(head_ref) = head.referent_name() else {
        let id = head
            .id()
            .map(|id| id.detach())
            .unwrap_or_else(|| ObjectId::null(gix::hash::Kind::Sha1));
        // Edits are edits wherever HEAD is; a clean detached HEAD is left for
        // the planner to judge.
        let (modified, untracked) = status_paths(&repo, Untracked::List)?;
        if !modified.is_empty() {
            return Ok(dirty(edits_reason(&repo, repo_dir, modified), untracked));
        }
        return Ok(Probe { state: RepoState::Detached { head: id }, untracked });
    };
    let head_branch = head_ref.shorten().to_string();

    // Worktree + index state. `into_iter(..)` covers both HEAD↔index (staged)
    // and index↔worktree (unstaged + untracked) changes.
    let (modified, untracked) = status_paths(&repo, Untracked::List)?;
    if !modified.is_empty() {
        return Ok(dirty(edits_reason(&repo, repo_dir, modified), untracked));
    }

    // Branch placement. An empty wanted branch means "no !REPO_BRANCH":
    // whatever branch the clone is on is the wanted one.
    let wanted =
        if wanted_branch.is_empty() { head_branch.clone() } else { wanted_branch.to_owned() };
    if head_branch != wanted {
        let wanted_local = format!("refs/heads/{wanted}");
        if repo.find_reference(&wanted_local).is_ok() {
            // The user has the wanted branch locally and deliberately moved
            // off it — that is their state to keep.
            return Ok(dirty(
                DirtyReason::BranchSwitched { head: head_branch, expected: wanted },
                untracked,
            ));
        }
        if repo.find_reference(&format!("refs/remotes/origin/{head_branch}")).is_err() {
            // The current branch has no remote-tracking ref at all: a
            // locally-created branch (in-progress work). Truthfully a
            // branch switch, not an inspection failure.
            return Ok(dirty(
                DirtyReason::BranchSwitched { head: head_branch, expected: wanted },
                untracked,
            ));
        }
        // Wanted branch absent locally, current branch tracks origin (e.g. a
        // release bump): fall through to the local-commits check, then Clean
        // — the planner emits an align, which creates and checks it out.
        // (Local commits on the current branch survive an align — the old
        // branch ref is left in place — but silently switching the worktree
        // away from in-progress work is still not ours to do unforced.)
    }

    // Local commits: HEAD commits that origin/<head-branch> does not have.
    let head_id = repo
        .head_id()
        .with_context(|| "HEAD points at no commit")?
        .detach();
    let upstream_name = format!("refs/remotes/origin/{head_branch}");
    let upstream_id = match repo.find_reference(&upstream_name) {
        Ok(mut r) => r.peel_to_id().with_context(|| "Failed to peel upstream")?.detach(),
        Err(_) => {
            // head == wanted but its tracking ref is missing: genuinely odd
            // (a clone cactup never made?); never silently "clean".
            return Ok(dirty(
                DirtyReason::Unknown(format!("no remote-tracking ref {upstream_name}")),
                untracked,
            ));
        }
    };
    if upstream_id != head_id {
        let ahead = repo
            .rev_walk(Some(head_id))
            .with_hidden(Some(upstream_id))
            .all()
            .with_context(|| "Failed to walk history")?
            .filter_map(|c| c.ok())
            .count();
        if ahead > 0 {
            return Ok(dirty(DirtyReason::LocalCommits(ahead), untracked));
        }
        // Behind origin only (e.g. an interrupted earlier fetch): still clean —
        // align fast-forwards it.
    }

    Ok(Probe { state: RepoState::Clean { head_branch }, untracked })
}

/// Why a worktree whose tracked files differ from HEAD is dirty: an align or
/// pin of cactup's that Ctrl-C cut short, when none of the differences is the
/// user's; otherwise their modifications.
fn edits_reason(repo: &gix::Repository, repo_dir: &Path, modified: Vec<String>) -> DirtyReason {
    if interrupted_align(repo).is_some() && local_edits(repo_dir, &modified).is_empty() {
        DirtyReason::UnfinishedCheckout(modified)
    } else {
        DirtyReason::WorktreeModified(modified)
    }
}

fn dirty(reason: DirtyReason, untracked: Vec<String>) -> Probe {
    Probe { state: RepoState::Dirty(reason), untracked }
}

/// Canonical comparison key for a remote URL, so that the fork-adoption
/// workflow — a thornlist re-pointing a repo at an `ssh://` fork of the same
/// project — doesn't read as a different repo just because of URL spelling.
/// `git@host:user/repo.git`, `https://host/user/repo`, and
/// `ssh://git@host:22/user/repo/` must all compare equal, or the probe
/// reports `RemoteUrlChanged` for a repo that is, upstream-identity-wise,
/// unchanged.
///
/// Rules: strip a leading scheme (`ssh://`, `git://`, `git+ssh://`,
/// `ssh+git://`, `https://`, `http://`, case-insensitive) or recognize
/// scp-style `[user@]host:path` (no `://`, first `:` before first `/`); drop
/// `user[:password]@` userinfo and a trailing `:<port>` from the authority;
/// lowercase the host (DNS is case-insensitive; hosting providers don't
/// distinguish `GitHub.com` from `github.com`); leave path case alone (POSIX
/// paths are case-sensitive, and repo/owner names on some forges are too, so
/// lowercasing here would conflate genuinely different repos); strip the
/// path's leading `/`, trailing `/`, and trailing `.git`. `file://` URLs and
/// bare local paths (`/…`, `./…`, `../…`, `~…`) have no authority: the result
/// is just the cleaned path. Empty input stays empty (the planner passes
/// `""` for "no wanted URL" in some code paths).
pub(crate) fn normalize_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() {
        return String::new();
    }

    // Local path forms have no authority to split off. A leading char alone
    // tells absolute from relative from home-relative apart, so — unlike the
    // host+path case below — the leading character is never stripped here.
    if let Some(rest) = url.strip_prefix("file://") {
        return clean_path(rest);
    }
    if url.starts_with('/') || url.starts_with("./") || url.starts_with("../") || url.starts_with('~') {
        return clean_path(url);
    }

    const SCHEMES: [&str; 6] = ["ssh://", "git://", "git+ssh://", "ssh+git://", "https://", "http://"];
    let schemeless = SCHEMES.iter().find_map(|scheme| {
        (url.len() >= scheme.len() && url[..scheme.len()].eq_ignore_ascii_case(scheme))
            .then(|| &url[scheme.len()..])
    });

    let (authority, path) = if let Some(rest) = schemeless {
        // URL-style: `[user[:password]@]host[:port][/path]`.
        rest.split_once('/').unwrap_or((rest, ""))
    } else {
        let colon = url.find(':');
        let slash = url.find('/');
        match colon {
            // scp-style `[user@]host:path` — no scheme, and the `:` precedes
            // any `/` (so e.g. a Windows path with a slash before its drive
            // colon, which can't happen, or any path-then-colon shape, isn't
            // misread as scp-style).
            Some(c) if slash.is_none_or(|s| c < s) => (&url[..c], &url[c + 1..]),
            // No recognized scheme and no scp form: opaque, treat as a path.
            _ => return clean_path(url),
        }
    };

    // Userinfo (`user[:password]@`) is login material, not repo identity.
    let host_port = authority.rsplit_once('@').map_or(authority, |(_userinfo, host)| host);
    // A trailing `:<port>` only exists in URL-style authorities — scp-style's
    // only `:` was already consumed as the host/path separator above, so
    // this is a no-op for that branch (no further `:` remains to match).
    let host = host_port
        .rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host_port, |(host, _port)| host)
        .to_ascii_lowercase();

    // Host+path form: unlike a bare local path, a leading `/` here is just
    // URL syntax (separating authority from path), not part of repo
    // identity, so it's stripped along with the trailing `/` and `.git`.
    // Case is left alone past this point — some forges have case-sensitive
    // owner/repo names, so lowercasing the path could conflate two distinct
    // repos (`/repo` vs `/Repo`) that the host treats as different.
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);

    if path.is_empty() {
        host
    } else {
        format!("{host}/{path}")
    }
}

/// Trailing-slash/`.git` cleanup for a bare local path (no host). See
/// [`normalize_url`] for why the leading character is untouched here.
fn clean_path(path: &str) -> String {
    let path = path.strip_suffix('/').unwrap_or(path);
    path.strip_suffix(".git").unwrap_or(path).to_owned()
}

/// How long a fetch or clone may go with nothing moving before it is given
/// up on as stalled: no answer to the connect or the handshake, no byte of
/// the pack, no step of its indexing. A silence, not a cap: every movement
/// starts it over, so a large fetch that is making progress runs as long as
/// it takes. Over http(s) gix's reqwest transport already gives up sooner (a
/// 20 s connect timeout, 30 s on any one wait for headers or body); this is
/// what bounds `git://` and ssh remotes, which have no timeout of their own.
/// Long enough for a server that thinks before it speaks: `git upload-pack`
/// reports its counting within a couple of seconds.
///
/// Over ssh, a prompt waiting for input (a key's passphrase, a password, a
/// second factor, an unknown host key) is silence too: one left unanswered
/// for longer than this is cut off and the repo fails. Accepted: a fetch
/// runs many repos at once under a progress display, where a prompt cannot
/// be answered well anyway, and a minute is ample for one that can; a host
/// that needs one is set up beforehand (an agent, a known host key).
pub const FETCH_SILENCE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a fetch given up on gets to unwind (and drop gix's lock and temp
/// files) before it is abandoned. A fetch that sees its cancel flag is out
/// in milliseconds; one hung in a read never sees it. Short, so a Ctrl-C
/// still feels instant.
const FETCH_WIND_DOWN: std::time::Duration = std::time::Duration::from_millis(300);

/// [`FETCH_SILENCE_TIMEOUT`], or a test's for its stalling `git://` server
/// or ssh command.
fn silence_timeout(url: &str) -> std::time::Duration {
    #[cfg(test)]
    {
        let ms = TEST_SILENCE_MS.load(std::sync::atomic::Ordering::Relaxed);
        if ms > 0 && (url.starts_with("git://") || url.starts_with("ssh://")) {
            return std::time::Duration::from_millis(ms);
        }
    }
    let _ = url;
    FETCH_SILENCE_TIMEOUT
}

/// A test's silence bound for `git://` and `ssh://` URLs (0: the real one;
/// no other test fetches one). Process-wide: fetches run on the pool's
/// threads.
#[cfg(test)]
pub(crate) static TEST_SILENCE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A remote that went quiet: a fetch given up on after
/// [`FETCH_SILENCE_TIMEOUT`] with nothing moving, or an ask whose window ran
/// out while it waited. Typed, so callers can tell it from a remote that
/// answered with a refusal.
#[derive(Debug)]
pub struct Unanswered {
    /// The remote, as it may be shown ([`redacted`]).
    pub url: String,
    /// How long it was waited on, in whole seconds.
    pub secs: u64,
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} did not answer within {} s", self.url, self.secs)
    }
}

impl std::error::Error for Unanswered {}

/// Whether `e` is, or was caused by, an [`Unanswered`].
pub fn is_unanswered(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.is::<Unanswered>())
}

/// `url` as it may be shown: the shared crate's redacted form
/// (`url::Redacted`), with a user name (but an ssh one), a password and a
/// query hidden; anything else as given.
pub fn redacted(url: &str) -> String {
    cactup_ecosystem_common::url::Redacted(url).to_string()
}

/// `text` with the credentials `url` carries hidden wherever it shows them —
/// an error from deeper down (a transport's, the HTTP client's) may quote
/// the URL whole, or parts of it: the URL itself becomes [`redacted`]'s
/// form, and then every secret of it, as given and percent-decoded — the
/// userinfo before an `@` (but an ssh user name: only its password), and
/// the query — is replaced by `***` wherever it still shows. So are the
/// forms the HTTP client re-encodes them in (`me:p%40ss@`, `?token=a%22b`):
/// the URL, its user name, password and query as `reqwest::Url` gives them.
pub fn scrub(text: &str, url: &str) -> String {
    let url = url.trim();
    let mut text = text.replace(url, &redacted(url));
    let (scheme, rest) = url.split_once("://").map_or((None, url), |(s, r)| (Some(s), r));
    let ssh = scheme.is_none_or(|s| ["ssh", "git+ssh", "ssh+git"].iter().any(|k| s.eq_ignore_ascii_case(k)));
    let authority = rest.split('/').next().unwrap_or(rest);
    let mut secrets: Vec<(String, &str)> = Vec::new();
    if let Some((userinfo, _)) = authority.rsplit_once('@') {
        // The whole userinfo first, then the password alone (as another
        // layer may quote it beside a user name of its own spelling).
        if !ssh {
            secrets.push((format!("{userinfo}@"), "***@"));
        }
        if let Some((_, password)) = userinfo.split_once(':') {
            secrets.push((format!(":{password}@"), ":***@"));
        }
    }
    if let Some((_, query)) = rest.split_once('?') {
        let query = query.split('#').next().unwrap_or(query);
        secrets.push((format!("?{query}"), "?***"));
    }
    if let Ok(parsed) = reqwest::Url::parse(url) {
        text = text.replace(parsed.as_str(), &redacted(parsed.as_str()));
        let (user, password) = (parsed.username(), parsed.password());
        if !ssh && !user.is_empty() {
            secrets.push((format!("{user}{}@", password.map_or(String::new(), |p| format!(":{p}"))), "***@"));
        }
        if let Some(password) = password {
            secrets.push((format!(":{password}@"), ":***@"));
        }
        if let Some(query) = parsed.query().filter(|q| !q.is_empty()) {
            secrets.push((format!("?{query}"), "?***"));
        }
    }
    for (secret, hidden) in secrets {
        let decoded = percent_decode(&secret);
        for form in [secret, decoded] {
            if form.len() > 2 {
                text = text.replace(&form, hidden);
            }
        }
    }
    text
}

/// `s` with its `%XX` escapes decoded (an invalid one, or bytes that are not
/// UTF-8, left as they were).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(&h), Some(&l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex(h), hex(l))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// `work`, the network half of a fetch from `url` (connecting through
/// receiving the pack), on a thread of its own and reporting on a handle of
/// `progress`'s, watched from this one (`super::watch`): Ctrl-C fails it
/// ("Interrupted") within a fraction of a second, and so does a silence of
/// [`FETCH_SILENCE_TIMEOUT`] ("<url> did not answer within N s"), whatever
/// gix is blocked in. `work` must hand gix the flag it is given, not the
/// global one: it is how work given up on is stopped, should the remote
/// ever wake up. Not retried by [`super::retry`]: a remote that went quiet
/// once is not waited on four more times.
pub(crate) fn watched<P, T>(
    url: &str,
    progress: &mut P,
    work: impl FnOnce(&mut super::watch::Watched<P>, &std::sync::atomic::AtomicBool) -> Res<T> + Send + 'static,
) -> Res<T>
where
    P: crate::progress::Handoff,
    T: Send + 'static,
{
    use super::watch::{abandonable, Bounds, Stop};
    let bounds = Bounds { stall: silence_timeout(url), total: None, wind_down: FETCH_WIND_DOWN };
    match abandonable(progress.handoff(), bounds, work) {
        Ok(value) => Ok(value),
        Err(Stop::Failed(e)) => Err(crate::neterr::of_git(e)),
        Err(Stop::Interrupted) => bail!("Interrupted"),
        Err(Stop::Stalled(after)) => Err(Unanswered { url: redacted(url), secs: after.as_secs().max(1) }.into()),
        Err(Stop::Overran(after)) => {
            bail!("The fetch from {} did not finish within {} s", redacted(url), after.as_secs())
        }
        Err(Stop::Vanished) => bail!("The fetch from {} stopped unexpectedly", redacted(url)),
    }
}

/// Depth-1 single-branch clone of `url` at `branch` into `dest`, with a full
/// worktree checkout — matching what GetComponents produced ($SHALLOW_CLONE).
/// `branch: None` clones the remote's default branch (no `!REPO_BRANCH`).
/// The fetch is [`watched`]; the checkout, all local, takes Ctrl-C itself.
pub fn clone(url: &str, branch: Option<&str>, dest: &Path, progress: &mut impl crate::progress::Handoff) -> Res<()> {
    let _span = crate::timing::span("git clone");
    let branch_desc = branch.unwrap_or("<default>");

    // Retried from the top on a transient failure: `dest` starts out empty,
    // and gix deletes a directory it found empty when the clone into it does
    // not finish, so a failed attempt leaves nothing behind.
    super::retry::with_backoff(progress, |progress| {
        // What gix cleans up after a clone that fails, and so what is
        // cleaned up here after one given up on, whose gix may never return.
        let fresh = dest.read_dir().map_or(true, |mut entries| entries.next().is_none());
        std::fs::create_dir_all(dest)
            .with_context(|| format!("Failed to create '{}'", dest.display()))?;
        let (owned_url, owned_dest, owned_branch) = (url.to_owned(), dest.to_owned(), branch.map(str::to_owned));
        let fetched = watched(url, progress, move |progress, cancel| {
            let (url, branch) = (owned_url.as_str(), owned_branch.as_deref());
            let shown = redacted(url);
            let mut prepare = gix::prepare_clone(url, &owned_dest)
                .with_context(|| format!("Failed to prepare clone of {shown}"))?
                .with_shallow(Shallow::DepthAtRemote(1.try_into().expect("nonzero")))
                .with_ref_name(branch)
                .with_context(|| format!("Invalid branch name {}", branch.unwrap_or("<default>")))?
                .configure_connection(crate::tls::configure_clone);
            if let Some(branch) = branch {
                // Single-branch: narrow the remote's fetch refspec to just this
                // branch, exactly like `git clone --single-branch`.
                let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
                prepare = prepare.configure_remote(move |mut r| {
                    r.replace_refspecs(Some(refspec.as_str()), Direction::Fetch)?;
                    Ok(r)
                });
            }
            let (checkout, _outcome) = prepare
                .fetch_then_checkout(&mut *progress, cancel)
                .with_context(|| format!("Failed to fetch {shown} (branch {})", branch.unwrap_or("<default>")))?;
            Ok(checkout)
        });
        let mut checkout = match fetched {
            Ok(checkout) => checkout,
            Err(e) => {
                if fresh {
                    let _ = std::fs::remove_dir_all(dest);
                }
                return Err(e);
            }
        };
        #[cfg(test)]
        BEFORE_CHECKOUT.with(|hook| hook.get().map(|hook| hook()));
        let checked = checkout
            .main_worktree(&mut *progress, &gix::interrupt::IS_INTERRUPTED)
            .with_context(|| format!("Failed to check out {} (branch {branch_desc})", redacted(url)));
        // gix's checkout returns `Ok` when interrupted, with only part of the
        // tree written: that clone must not be reported as done. One made in
        // a directory that was empty goes, as after a failed fetch; a later
        // fetch clones it again.
        let interrupted = gix::interrupt::is_triggered();
        if fresh && (interrupted || checked.is_err()) {
            let _ = std::fs::remove_dir_all(dest);
        }
        checked?;
        if interrupted {
            if fresh {
                bail!("Interrupted during the clone's checkout");
            }
            let name = dest.file_name().unwrap_or(dest.as_os_str()).to_string_lossy();
            bail!(
                "Interrupted during the clone's checkout: '{}' is incomplete; delete it, then fetch {name} again",
                dest.display()
            );
        }
        Ok(())
    })
}

/// The tip of a branch, held by a bundle ([`crate::bundle`]): what a fetch of
/// the branch got when the bundle was made.
#[derive(Clone, Copy, Debug)]
pub struct Tip<'a> {
    pub branch: &'a str,
    pub commit: ObjectId,
    pub packs: &'a [std::path::PathBuf],
}

/// Make a *clean* repo match `origin/<branch>`: fetch the branch by explicit
/// refspec at depth 1 (this is what makes a brand-new release branch reachable
/// in an existing depth-1 single-branch clone — the case the Perl script
/// silently no-ops), point `refs/heads/<branch>` and `HEAD` at it, then check
/// out the tree, deleting files the old checkout tracked that the new one
/// doesn't. Returns the commit the repo ends on.
///
/// Only what changed is written: a repo already at the fetched tip is left
/// alone entirely, and otherwise a file whose blob and mode are the same in
/// both trees keeps its bytes, mtime and index stat (a full rewrite costs a
/// create, write and close per file on NFS, and moves every mtime, so `make`
/// rebuilds what never changed). `force_overwrite` — a forced refetch of a
/// modified repo, or one whose `origin` was just repointed — opts out of
/// both: there the full checkout is exactly what discards the local edits.
///
/// With `tip`, a bundle's, the branch is where it says and nothing is fetched.
pub fn align(
    repo_dir: &Path,
    branch: &str,
    tip: Option<Tip>,
    force_overwrite: bool,
    progress: &mut impl crate::progress::Handoff,
) -> Res<ObjectId> {
    let _span = crate::timing::span("git align");
    let mut repo = gix::open(repo_dir)
        .with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    // Every ref the fetch below moves gets a reflog entry, and gix refuses
    // to write one without a committer identity — which an account with no
    // ~/.gitconfig doesn't have. Fall back to gix's generic in-memory
    // identity (never written to disk; a configured identity always wins).
    let _ = repo.committer_or_set_generic_fallback();

    // Fetch the wanted branch explicitly.
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    // Only the fetch is retried on a transient failure: nothing in the repo
    // moves until it has the whole pack. Never what follows — a second run
    // of a checkout cut short would find HEAD already at the tip and call
    // the half-written tree done.
    match tip {
        Some(tip) => {
            if !has_commit(&repo, tip.commit) {
                repo = take_packs(&repo, tip.packs, tip.commit, progress)?;
                let _ = repo.committer_or_set_generic_fallback();
            }
            let tracking = format!("refs/remotes/origin/{branch}");
            repo.reference(tracking, tip.commit, gix::refs::transaction::PreviousValue::Any, ALIGN_REFLOG_MESSAGE)
                .with_context(|| format!("Failed to set origin/{branch}"))?;
        }
        None => super::retry::with_backoff(progress, |progress| {
            fetch_refspec(&repo, &refspec, depth_one(), progress)
                .with_context(|| format!("Failed to fetch branch {branch}"))
        })?,
    }

    let target_id = repo
        .find_reference(&format!("refs/remotes/origin/{branch}"))
        .with_context(|| format!("origin/{branch} missing after fetch; does the branch exist upstream?"))?
        .peel_to_id()
        .with_context(|| format!("Failed to resolve origin/{branch}"))?
        .detach();

    let branch_ref: gix::refs::FullName = format!("refs/heads/{branch}")
        .try_into()
        .map_err(|e| anyhow!("Invalid branch name {branch}: {e}"))?;

    // Already there: HEAD names the branch and sits on the fetched tip, and
    // the probe found the worktree clean, so there is nothing to write.
    if !force_overwrite
        && repo.head_name().ok().flatten().as_ref() == Some(&branch_ref)
        && repo.head_id().ok().map(|id| id.detach()) == Some(target_id)
    {
        clear_align_marker(&repo);
        return Ok(target_id);
    }

    // Move refs/heads/<branch> (create or force-update — the probe guaranteed
    // no local commits) and point HEAD at it.
    let edits = vec![
        update_ref(branch_ref.clone(), Target::Object(target_id), ALIGN_REFLOG_MESSAGE),
        update_ref(head_ref_name(), Target::Symbolic(branch_ref), ALIGN_REFLOG_MESSAGE),
    ];
    // No context on the error: refetch recognizes an interrupted checkout by
    // how its message begins (`INTERRUPTED_CHECKOUT`).
    switch_tree(&repo, target_id, edits, force_overwrite, progress)?;
    Ok(target_id)
}

/// A ref edit that sets `name` to `new`, logged as `message`.
fn update_ref(name: gix::refs::FullName, new: Target, message: &str) -> RefEdit {
    RefEdit {
        change: Change::Update {
            log: LogChange { mode: RefLog::AndReference, force_create_reflog: false, message: message.into() },
            expected: PreviousValue::Any,
            new,
        },
        name,
        deref: false,
    }
}

fn head_ref_name() -> gix::refs::FullName {
    "HEAD".try_into().expect("HEAD is a valid ref name")
}

/// The tail [`align`] and [`pin`] share: apply `edits` (which move HEAD to
/// `target_id`), then check the commit's tree out over the worktree,
/// rewriting only what differs from the old index unless `force_overwrite`.
fn switch_tree(
    repo: &gix::Repository,
    target_id: ObjectId,
    edits: Vec<RefEdit>,
    force_overwrite: bool,
    progress: &mut (impl prodash::NestedProgress<SubProgress: 'static> + 'static),
) -> Res<()> {
    // The old index tells us which tracked files may need deleting after the
    // switch, and which ones are already right on disk. Read it before
    // touching anything.
    let old_index = repo.open_index().ok();
    let old_paths: Vec<BString> = old_index
        .as_ref()
        .map(|idx| idx.entries().iter().map(|e| e.path(idx).to_owned()).collect())
        .unwrap_or_default();

    // From here until its index is written, an interruption leaves the repo
    // between two trees; the marker is how a later probe tells that apart
    // from a user's edits (see `interrupted_align`).
    let before = repo.head_id().ok().map(|id| id.detach());
    write_align_marker(repo, before, target_id)?;
    repo.edit_references(edits).with_context(|| "Failed to update refs")?;

    // Check out the new tree over the existing worktree.
    let tree_id = repo
        .find_object(target_id)
        .with_context(|| "Fetched commit missing from odb")?
        .peel_to_tree()
        .with_context(|| "Fetched commit has no tree")?
        .id;
    let old = if force_overwrite { None } else { old_index.as_ref() };
    check_out_tree(repo, tree_id, old, &old_paths, progress, &gix::interrupt::IS_INTERRUPTED)?;
    clear_align_marker(repo);
    Ok(())
}

/// The reflog message [`pin`] writes when it moves HEAD.
const PIN_REFLOG_MESSAGE: &str = "cactup refetch: pin";

/// Where [`pin`] parks what it fetches until HEAD holds the commit; deleted
/// afterward, so a pinned repo carries no ref of cactup's own.
const PIN_REF: &str = "refs/cactup/pin";

/// Whether `commit` and its tree are in the object database: everything a
/// checkout of it needs (a depth-1 fetch brings both).
fn has_commit(repo: &gix::Repository, commit: ObjectId) -> bool {
    repo.find_commit(commit).ok().and_then(|c| c.tree_id().ok()).is_some_and(|tree| repo.has_object(tree))
}

/// The packs of the repo whose git directory is `git_dir`: everything that a
/// fetch into it brought (gix keeps what it fetches as packs, never loose).
pub fn packs_of(git_dir: &Path) -> Res<Vec<std::path::PathBuf>> {
    let dir = git_dir.join("objects/pack");
    let mut packs = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("Failed to read '{}'", dir.display()))? {
        let path = entry.with_context(|| format!("Failed to read '{}'", dir.display()))?.path();
        if path.extension().is_some_and(|e| e == "pack") {
            packs.push(path);
        }
    }
    packs.sort();
    Ok(packs)
}

/// Add the objects of `packs` (a bundle's, see [`crate::bundle`]) to `repo`
/// so that it holds `commit` ([`index_packs`]), and return the repo reopened.
/// History that the packs do not reach is recorded as a shallow boundary, as
/// a depth-1 fetch records it.
fn take_packs(
    repo: &gix::Repository,
    packs: &[std::path::PathBuf],
    commit: ObjectId,
    progress: &mut impl crate::progress::Handoff,
) -> Res<gix::Repository> {
    let repo = index_packs(repo, packs, commit, progress).context("The repository in the bundle is damaged")?;
    record_shallow(&repo, commit)?;
    let path = repo.path();
    gix::open(path).with_context(|| format!("Failed to open '{}'", path.display()))
}

/// Add the objects of `packs`, which come from anyone, to `repo`, and return
/// it reopened. Each pack is indexed here: that computes every object's id
/// from its content, so what `commit` names is what it names everywhere. They
/// go into `repo` only once all of `commit`'s files are known to be there: a
/// repo with the commit but not its files is never fetched into again
/// ([`has_commit`]), so it would stay broken.
pub fn index_packs(
    repo: &gix::Repository,
    packs: &[std::path::PathBuf],
    commit: ObjectId,
    progress: &mut impl crate::progress::Handoff,
) -> Res<gix::Repository> {
    use gix::odb::pack;
    let objects = repo.objects.store_ref().path();
    let objects = std::fs::canonicalize(objects).with_context(|| format!("Failed to read '{}'", objects.display()))?;
    // A repo of its own that sees the objects of `repo` too.
    let staged = tempfile::Builder::new()
        .prefix("tmp-packs-")
        .tempdir_in(repo.path())
        .with_context(|| format!("Failed to create a directory in '{}'", repo.path().display()))?;
    gix::init_bare(staged.path()).context("Failed to create a scratch repository")?;
    let staged_objects = staged.path().join("objects");
    let pack_dir = staged_objects.join("pack");
    for dir in [&pack_dir, &staged_objects.join("info")] {
        std::fs::create_dir_all(dir).with_context(|| format!("Failed to create '{}'", dir.display()))?;
    }
    let alternates = staged_objects.join("info/alternates");
    std::fs::write(&alternates, [objects.as_os_str().as_encoded_bytes(), b"\n"].concat())
        .with_context(|| format!("Failed to write '{}'", alternates.display()))?;

    let mut indexed = Vec::new();
    for path in packs {
        let file = std::fs::File::open(path).with_context(|| format!("Failed to open '{}'", path.display()))?;
        let written = pack::Bundle::write_to_directory(
            &mut std::io::BufReader::new(file),
            Some(&pack_dir),
            progress,
            &gix::interrupt::IS_INTERRUPTED,
            None::<gix::objs::find::Never>,
            pack::bundle::write::Options {
                thread_limit: None,
                iteration_mode: pack::data::input::Mode::Verify,
                index_version: pack::index::Version::V2,
                object_hash: repo.object_hash(),
            },
        );
        if gix::interrupt::is_triggered() {
            bail!("Interrupted");
        }
        let written = written.with_context(|| format!("Failed to index '{}'", path.display()))?;
        // The index last: it is what makes git see the pack.
        indexed.extend(written.data_path.into_iter().chain(written.index_path));
    }
    let scratch = gix::open(staged.path()).context("Failed to open the scratch repository")?;
    check_complete(&scratch, commit)?;
    drop(scratch);

    let dest = objects.join("pack");
    std::fs::create_dir_all(&dest).with_context(|| format!("Failed to create '{}'", dest.display()))?;
    for path in indexed {
        let to = dest.join(path.file_name().expect("a pack has a name"));
        std::fs::rename(&path, &to).with_context(|| format!("Failed to move '{}' into place", to.display()))?;
    }
    let path = repo.path();
    gix::open(path).with_context(|| format!("Failed to open '{}'", path.display()))
}

/// Fails unless `repo` has `commit` with every directory and file of it.
fn check_complete(repo: &gix::Repository, commit: ObjectId) -> Res<()> {
    let Ok(found) = repo.find_commit(commit) else { bail!("Commit {commit} is missing") };
    let files = found
        .tree()
        .map_err(anyhow::Error::from)
        .and_then(|tree| Ok(tree.traverse().breadthfirst.files()?))
        .with_context(|| format!("Part of commit {commit} is missing"))?;
    for file in files {
        if gix::interrupt::is_triggered() {
            bail!("Interrupted");
        }
        // A submodule's commit is in another repository.
        if !file.mode.is_commit() && !repo.has_object(file.oid) {
            bail!("Part of commit {commit} is missing: {}", file.filepath);
        }
    }
    Ok(())
}

/// Add to `repo`'s shallow file every commit, from `tip` back, that has a
/// parent missing from the object database.
fn record_shallow(repo: &gix::Repository, tip: ObjectId) -> Res<()> {
    let file = repo.shallow_file();
    let known = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("Failed to read '{}'", file.display())),
    };
    let mut boundary: std::collections::BTreeSet<String> = known.lines().map(str::to_owned).collect();
    let before = boundary.len();
    let mut seen = std::collections::HashSet::from([tip]);
    let mut queue = vec![tip];
    while let Some(id) = queue.pop() {
        if gix::interrupt::is_triggered() {
            bail!("Interrupted");
        }
        let commit = repo.find_commit(id).with_context(|| format!("Failed to read commit {id}"))?;
        for parent in commit.parent_ids().map(|p| p.detach()) {
            if !repo.has_object(parent) {
                boundary.insert(id.to_string());
            } else if !boundary.contains(&id.to_string()) && seen.insert(parent) {
                queue.push(parent);
            }
        }
    }
    if boundary.len() == before {
        return Ok(());
    }
    let text: String = boundary.iter().map(|id| format!("{id}\n")).collect();
    crate::format::write_atomic(&file, &text)
}

/// Fetch `refspec` from `origin` with the given depth, [`watched`].
fn fetch_refspec(
    repo: &gix::Repository,
    refspec: &str,
    shallow: Shallow,
    progress: &mut impl crate::progress::Handoff,
) -> Res<()> {
    // Only ever shown (`watched` redacts it), never connected to.
    let url = repo
        .find_remote("origin")
        .with_context(|| "No origin remote")?
        .url(Direction::Fetch)
        .map_or_else(|| "origin".to_owned(), |u| u.to_bstring().to_string());
    let (repo, refspec) = (repo.clone(), refspec.to_owned());
    watched(&url, progress, move |progress, cancel| {
        let mut remote = repo.find_remote("origin").with_context(|| "No origin remote")?;
        remote
            .replace_refspecs(Some(refspec.as_str()), Direction::Fetch)
            .with_context(|| "Failed to set fetch refspec")?;
        crate::tls::connect(&remote)
            .with_context(|| "Failed to connect to origin")?
            .prepare_fetch(&mut *progress, Default::default())
            .with_context(|| "Failed to prepare fetch")?
            .with_shallow(shallow)
            .receive(&mut *progress, cancel)?;
        Ok(())
    })
}

/// Bring `commit` into a repo that lacks it. First by its id alone at depth 1
/// — exactly the pinned commit and its tree, whatever branch it is on and
/// however far behind the tip. Not every server grants a want for an object
/// it did not advertise; then through `git_ref` (`!REPO_BRANCH`, a branch or
/// a tag, resolved by the remote), with full history, since nothing says how
/// deep below that ref the commit sits.
fn fetch_commit(
    repo: &gix::Repository,
    git_ref: Option<&str>,
    commit: ObjectId,
    progress: &mut impl crate::progress::Handoff,
) -> Res<()> {
    // Not retried: a server that refuses the want fails this way every time,
    // and a real network failure gets its retries in the fallback below.
    let by_id = fetch_refspec(repo, &format!("+{commit}:{PIN_REF}"), depth_one(), progress);
    if gix::interrupt::is_triggered() {
        by_id?;
        bail!("Interrupted while fetching commit {commit}");
    }
    // Given up on as gone quiet: no fallback. The remote is not answering,
    // and the abandoned fetch may still hold the repo's `shallow` lock.
    if let Err(e) = &by_id
        && is_unanswered(e)
    {
        return by_id;
    }
    if by_id.is_ok() && has_commit(repo, commit) {
        return Ok(());
    }
    let Some(git_ref) = git_ref else {
        let why = by_id.err().map(|e| format!("{e:#}")).unwrap_or_else(|| "the server sent something else".into());
        bail!(
            "Failed to fetch commit {commit} by its id ({why}); no !REPO_BRANCH to fetch it through"
        );
    };
    super::retry::with_backoff(progress, |progress| {
        fetch_refspec(repo, &format!("+{git_ref}:{PIN_REF}"), Shallow::undo(), progress)
            .with_context(|| format!("Failed to fetch {git_ref}"))
    })?;
    if !has_commit(repo, commit) {
        bail!("Commit {commit} is not in the history of {git_ref} on origin");
    }
    Ok(())
}

/// Fetch the whole history behind HEAD into the shallow clone at `repo_dir`, through its
/// `origin`: objects only, so HEAD, its branch and the work tree stay as they are. First HEAD's
/// commit by its id; a server that does not grant that want gets the remote's HEAD instead, which
/// unshallows the clone when HEAD's commit is in that history. Fails when the clone is still
/// shallow after both, and at once on Ctrl-C or a remote gone quiet.
pub fn unshallow(repo_dir: &Path, progress: &mut impl crate::progress::Handoff) -> Res<()> {
    let open = || gix::open(repo_dir).with_context(|| format!("Failed to open '{}'", repo_dir.display()));
    let repo = open()?;
    let head = repo.head_id().with_context(|| "The clone has no HEAD commit")?.detach();
    let by_id = fetch_refspec(&repo, &format!("+{head}:{PIN_REF}"), Shallow::undo(), progress);
    let done = |repo: &gix::Repository| -> Res<bool> {
        delete_pin_ref(repo);
        Ok(!open()?.is_shallow())
    };
    if gix::interrupt::is_triggered() {
        by_id?;
        bail!("Interrupted while fetching the history of '{}'", repo_dir.display());
    }
    if let Err(e) = &by_id
        && is_unanswered(e)
    {
        delete_pin_ref(&repo);
        return by_id;
    }
    if by_id.is_ok() && done(&repo)? {
        return Ok(());
    }
    let by_head = fetch_refspec(&repo, &format!("+HEAD:{PIN_REF}"), Shallow::undo(), progress);
    if gix::interrupt::is_triggered() {
        by_head?;
        bail!("Interrupted while fetching the history of '{}'", repo_dir.display());
    }
    let unshallowed = done(&repo)?;
    match (by_head, unshallowed) {
        (_, true) => Ok(()),
        (Err(e), false) => Err(e),
        (Ok(()), false) => bail!("The history fetched from origin does not reach HEAD ({head})"),
    }
}

fn depth_one() -> Shallow {
    Shallow::DepthAtRemote(1.try_into().expect("nonzero"))
}

fn delete_pin_ref(repo: &gix::Repository) {
    if let Ok(name) = gix::refs::FullName::try_from(PIN_REF)
        && repo.try_find_reference(PIN_REF).ok().flatten().is_some()
    {
        let _ = repo.edit_reference(RefEdit {
            change: Change::Delete { expected: PreviousValue::Any, log: RefLog::AndReference },
            name,
            deref: false,
        });
    }
}

/// Make a *clean* repo sit detached at exactly `commit` (a `!REPO_COMMIT`
/// pin, §3.2), fetching the commit only when the repo lacks it, and returning
/// it. A repo already at the commit is left alone without touching the
/// network — which is what keeps a refetch from ever moving a pinned repo,
/// and keeps it offline. `git_ref` is the branch or tag the pin was taken
/// from, used only to find the commit when the server will not hand it out
/// by id. With `packs`, a bundle's (see [`take_packs`]), a commit that the
/// repo lacks comes from them and nothing is fetched. As with [`align`], only
/// what changed is written unless `force_overwrite`.
pub fn pin(
    repo_dir: &Path,
    git_ref: Option<&str>,
    commit: ObjectId,
    force_overwrite: bool,
    packs: &[std::path::PathBuf],
    progress: &mut impl crate::progress::Handoff,
) -> Res<ObjectId> {
    let _span = crate::timing::span("git pin");
    let mut repo = gix::open(repo_dir)
        .with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    // Reflog entries need a committer identity (see `align`).
    let _ = repo.committer_or_set_generic_fallback();

    if !force_overwrite && repo.head_id().ok().map(|id| id.detach()) == Some(commit) {
        clear_align_marker(&repo);
        return Ok(commit);
    }
    if !has_commit(&repo, commit) && !packs.is_empty() {
        repo = take_packs(&repo, packs, commit, progress)?;
        let _ = repo.committer_or_set_generic_fallback();
    } else if !has_commit(&repo, commit) {
        let fetched = fetch_commit(&repo, git_ref, commit, progress);
        if fetched.is_err() {
            delete_pin_ref(&repo);
        }
        fetched?;
    }
    let edits = vec![update_ref(head_ref_name(), Target::Object(commit), PIN_REFLOG_MESSAGE)];
    let switched = switch_tree(&repo, commit, edits, force_overwrite, progress);
    // HEAD holds the commit now (or the fetch failed): the parking ref has
    // done its job either way.
    delete_pin_ref(&repo);
    // Bare, as in `align`: see `INTERRUPTED_CHECKOUT`.
    switched?;
    Ok(commit)
}

/// Create `dest` as a repo pinned at `commit`: an empty repo whose `origin`
/// is `url`, then [`pin`] — the clone a `!REPO_COMMIT` component gets, since
/// a branch clone would fetch a tip that may not be the pin (or, for a tag,
/// no branch at all). With `packs` (a bundle's), the commit comes from them
/// and `url` is only recorded. Like [`clone`], one made in a directory that was empty
/// or absent leaves nothing behind when it fails, interrupted mid-checkout
/// included; a directory that held anything is never deleted.
pub fn clone_pinned(
    url: &str,
    git_ref: Option<&str>,
    commit: ObjectId,
    dest: &Path,
    packs: &[std::path::PathBuf],
    progress: &mut impl crate::progress::Handoff,
) -> Res<ObjectId> {
    clone_with(url, commit, dest, |repo| {
        set_origin(repo, url, "*")?;
        pin(dest, git_ref, commit, false, packs, progress)
    })
}

/// Clone `url` into `dest` from a bundle, on the branch of `tip` at its
/// commit: the clone made by [`clone`] when that was the branch's tip, less
/// `origin/HEAD` and any tag of that commit, which no install reads.
pub fn clone_tip(
    url: &str,
    tip: Tip,
    dest: &Path,
    progress: &mut impl crate::progress::Handoff,
) -> Res<ObjectId> {
    clone_with(url, tip.commit, dest, |repo| {
        set_origin(repo, url, tip.branch)?;
        let id = align(dest, tip.branch, Some(tip), false, progress)?;
        set_upstream_if_absent(dest, tip.branch)?;
        Ok(id)
    })
}

/// A new repository in `dest`, filled by `fill`, for a clone of `url` at
/// `commit`.
fn clone_with(
    url: &str,
    commit: ObjectId,
    dest: &Path,
    fill: impl FnOnce(&gix::Repository) -> Res<ObjectId>,
) -> Res<ObjectId> {
    let _span = crate::timing::span("git clone");
    // A clone made in a directory that was empty (or absent) is this fetch's
    // own: whatever stops it, interrupted mid-checkout included, it goes.
    let fresh = dest.read_dir().map_or(true, |mut entries| entries.next().is_none());
    std::fs::create_dir_all(dest).with_context(|| format!("Failed to create '{}'", dest.display()))?;
    let pinned = gix::init(dest)
        .with_context(|| format!("Failed to create a repository in '{}'", dest.display()))
        .and_then(|repo| fill(&repo));
    let Err(e) = pinned else { return pinned };
    if fresh {
        let _ = std::fs::remove_dir_all(dest);
        if gix::interrupt::is_triggered() {
            bail!("Interrupted during the clone of {} at {commit}", redacted(url));
        }
        return Err(e.context(format!("Failed to clone {} at {commit}", redacted(url))));
    }
    if dest.join(".git").join("cactup-align").exists() {
        let name = dest.file_name().unwrap_or(dest.as_os_str()).to_string_lossy();
        return Err(e.context(format!(
            "'{}' is incomplete; delete it, then fetch {name} again",
            dest.display()
        )));
    }
    Err(e.context(format!("Failed to clone {} at {commit}", redacted(url))))
}

/// Give a fresh repo its `origin`: `url`, fetching `branch`, as a clone of one
/// branch would, or every branch (`*`), so that `git fetch` inside a pinned
/// repo still does what a user expects.
fn set_origin(repo: &gix::Repository, url: &str, branch: &str) -> Res<()> {
    let config_path = repo.git_dir().join("config");
    let mut file = gix::config::File::from_path_no_includes(config_path.clone(), gix::config::Source::Local)
        .with_context(|| format!("Failed to read '{}'", config_path.display()))?;
    let origin = Some("origin".into());
    file.set_raw_value_by("remote", origin, "url", gix::bstr::BStr::new(url.as_bytes()))
        .and_then(|_| {
            let fetch = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
            file.set_raw_value_by("remote", origin, "fetch", gix::bstr::BStr::new(fetch.as_bytes()))
        })
        .with_context(|| format!("Failed to set remote.origin in '{}'", config_path.display()))?;
    let mut text = Vec::new();
    file.write_to(&mut text).with_context(|| "Failed to render git config")?;
    std::fs::write(&config_path, text).with_context(|| format!("Failed to write '{}'", config_path.display()))
}

/// The reflog message [`align`] writes when it moves a branch and HEAD.
const ALIGN_REFLOG_MESSAGE: &str = "cactup refetch: align";

/// `<git_dir>/cactup-align`: present only while an [`align`] that moves HEAD
/// has not yet written its index — so, left behind, it means that align was
/// cut short. It holds `<commit moved from> <commit moved to>`.
fn align_marker(repo: &gix::Repository) -> std::path::PathBuf {
    repo.git_dir().join("cactup-align")
}

fn write_align_marker(repo: &gix::Repository, from: Option<ObjectId>, to: ObjectId) -> Res<()> {
    let from = from.unwrap_or_else(|| ObjectId::null(to.kind()));
    let path = align_marker(repo);
    std::fs::write(&path, format!("{from} {to}\n")).with_context(|| format!("Failed to write '{}'", path.display()))
}

fn clear_align_marker(repo: &gix::Repository) {
    let _ = std::fs::remove_file(align_marker(repo));
}

/// When an [`align`] was cut short on its way to the current HEAD, the commit
/// it moved from — whose tree the interrupted checkout left in the index and
/// partly on disk. `None` when no align was interrupted here (the marker is
/// absent, or names a different HEAD), or when it moved from nothing.
fn interrupted_align(repo: &gix::Repository) -> Option<ObjectId> {
    let marker = std::fs::read_to_string(align_marker(repo)).ok()?;
    let (from, to) = marker.trim().split_once(' ')?;
    let (from, to) = (ObjectId::from_hex(from.as_bytes()).ok()?, ObjectId::from_hex(to.as_bytes()).ok()?);
    (Some(to) == repo.head_id().ok().map(|id| id.detach()) && !from.is_null()).then_some(from)
}

/// The paths among `paths` that hold something of the user's: a file (or
/// symlink) whose content and kind (file, executable, symlink) match neither
/// HEAD's entry nor — only when an align was cut short here — the entry from
/// before that align. Those are the only files a forced refetch can lose; a
/// deleted file has nothing to lose. When a path cannot be checked it counts
/// as an edit, so the answer only ever errs toward backing up too much.
pub fn local_edits(repo_dir: &Path, paths: &[String]) -> Vec<String> {
    let Ok(repo) = gix::open(repo_dir) else { return paths.to_vec() };
    let tree_of = |commit: ObjectId| repo.find_object(commit).ok()?.peel_to_tree().ok();
    let head_tree = repo.head_id().ok().and_then(|id| tree_of(id.detach()));
    let before_tree = interrupted_align(&repo).and_then(tree_of);
    let entry_at = |tree: &Option<gix::Tree<'_>>, rel: &str| {
        let entry = tree.as_ref()?.lookup_entry_by_path(rel).ok()??;
        Some((entry.object_id(), entry.mode().kind()))
    };
    use gix::objs::tree::EntryKind;
    let hash_kind = repo.object_hash();
    paths
        .iter()
        .filter(|rel| {
            let path = repo_dir.join(rel);
            let Ok(meta) = std::fs::symlink_metadata(&path) else { return false }; // deleted
            let kind = if meta.file_type().is_symlink() {
                EntryKind::Link
            } else if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0 {
                EntryKind::BlobExecutable
            } else {
                EntryKind::Blob
            };
            let id = if meta.file_type().is_symlink() {
                use std::os::unix::ffi::OsStrExt;
                let Ok(target) = std::fs::read_link(&path) else { return true };
                gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, target.as_os_str().as_bytes()).ok()
            } else if meta.is_file() {
                let Ok(mut file) = std::fs::File::open(&path) else { return true };
                let discard = &mut gix::progress::Discard;
                let blob = gix::objs::Kind::Blob;
                let interrupt = &gix::interrupt::IS_INTERRUPTED;
                gix::objs::compute_stream_hash(hash_kind, blob, &mut file, meta.len(), discard, interrupt).ok()
            } else {
                return true; // a directory where a file was: not ours to judge
            };
            let Some(id) = id else { return true };
            let on_disk = Some((id, kind));
            // A link a symbolic copy put there stands for the file it resolves
            // to (see `stands_in_for`).
            let followed = meta.file_type().is_symlink().then(|| followed_file(&path, hash_kind)).flatten();
            let unchanged = |view: Option<(ObjectId, EntryKind)>| {
                view.is_some() && (view == entry_at(&head_tree, rel) || view == entry_at(&before_tree, rel))
            };
            !unchanged(on_disk) && !unchanged(followed)
        })
        .cloned()
        .collect()
}

/// The blob id and kind of the regular file `path` resolves to, following
/// links; `None` for anything else.
fn followed_file(path: &Path, hash_kind: gix::hash::Kind) -> Option<(ObjectId, gix::objs::tree::EntryKind)> {
    use gix::objs::tree::EntryKind;
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let kind = match std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 {
        0 => EntryKind::Blob,
        _ => EntryKind::BlobExecutable,
    };
    let mut file = std::fs::File::open(path).ok()?;
    let interrupt = &gix::interrupt::IS_INTERRUPTED;
    let id = gix::objs::compute_stream_hash(
        hash_kind,
        gix::objs::Kind::Blob,
        &mut file,
        meta.len(),
        &mut gix::progress::Discard,
        interrupt,
    )
    .ok()?;
    Some((id, kind))
}

/// How an [`align`] cut short by Ctrl-C mid-checkout begins its error, for
/// callers that want to add advice about such repos (a forced refetch finishes
/// it). An interrupted [`clone`] says something else: one made in an empty
/// directory is deleted, any other is to be deleted.
pub const INTERRUPTED_CHECKOUT: &str = "Interrupted during checkout";

#[cfg(test)]
thread_local! {
    /// What a test does just before a checkout starts (on the calling
    /// thread): an interrupt in the middle of one.
    pub(crate) static BEFORE_CHECKOUT: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) };
}

/// Check `tree_id` out over `repo`'s worktree and write its index, keeping the
/// entries of `old` that are already right on disk (`None`: rewrite all), and
/// delete the files `old_paths` tracked that the new tree does not.
///
/// gix's checkout returns `Ok` when `should_interrupt` cuts it short, with
/// only part of the tree written; that is reported as an "interrupted" error
/// here, never as a finished checkout. The index is left as it was: under the
/// HEAD that already moved it reads as staged changes, so the repo is plainly
/// modified, and it still lists the old tree's paths — which the recovering
/// refetch needs to delete the files the new tree dropped.
fn check_out_tree(
    repo: &gix::Repository,
    tree_id: ObjectId,
    old: Option<&gix::index::File>,
    old_paths: &[BString],
    progress: &mut (impl prodash::NestedProgress<SubProgress: 'static> + 'static),
    should_interrupt: &std::sync::atomic::AtomicBool,
) -> Res<()> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("'{}' is bare", repo.git_dir().display()))?
        .to_owned();
    let mut index = repo
        .index_from_tree(&tree_id)
        .with_context(|| "Failed to build index from tree")?;
    if let Some(old) = old {
        keep_unchanged_entries(&mut index, old);
    }
    let mut opts = repo
        .checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)
        .with_context(|| "Failed to read checkout options")?;
    opts.destination_is_initially_empty = false;
    opts.overwrite_existing = true;

    // Named exactly as gix names its own checkout progress, so both paths
    // collapse onto a component's one line the same way (see
    // `progress::role_of`): the bounded file count draws the bar, the
    // unbounded byte count beside it is dropped.
    let files = progress.add_child("checkout");
    let bytes = progress.add_child("writing");
    #[cfg(test)]
    BEFORE_CHECKOUT.with(|hook| hook.get().map(|hook| hook()));
    gix::worktree::state::checkout(
        &mut index,
        &workdir,
        repo.objects.clone().into_arc().with_context(|| "Failed to reopen odb")?,
        &files,
        &bytes,
        should_interrupt,
        opts,
    )
    .with_context(|| "Worktree checkout failed")?;
    // The way to finish it depends on the command (a refetch can force it; an
    // install that was never registered cannot be refetched), so the callers
    // say how: see `INTERRUPTED_CHECKOUT`.
    if should_interrupt.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("{INTERRUPTED_CHECKOUT}: '{}' is only partly updated", workdir.display());
    }

    reconcile_exec_bits(&mut index, &workdir);
    for entry in index.entries_mut() {
        entry.flags.remove(gix::index::entry::Flags::SKIP_WORKTREE);
    }
    index.write(Default::default()).with_context(|| "Failed to write index")?;

    // Delete tracked files that existed under the old checkout but not the
    // new one (gix's checkout only writes the new entries; it does not sweep).
    let new_paths: std::collections::HashSet<BString> =
        index.entries().iter().map(|e| e.path(&index).to_owned()).collect();
    let mut dirs = std::collections::BTreeSet::new();
    for old in old_paths {
        if !new_paths.contains(old) {
            let path = workdir.join(old.to_str_lossy().as_ref());
            let _ = std::fs::remove_file(&path);
            let mut parent = path.parent().map(Path::to_path_buf);
            while let Some(p) = parent {
                if p == workdir {
                    break;
                }
                dirs.insert(p.clone());
                parent = p.parent().map(Path::to_path_buf);
            }
        }
    }
    // Deepest-first so nested empty dirs collapse; remove_dir fails (and is
    // ignored) on non-empty dirs.
    for dir in dirs.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

/// gix's checkout adds the executable bit to a file it overwrites but never
/// removes one, so a 755 → 644 change between branches would linger and read
/// as a local modification on the next probe. Reconcile the bit for every
/// entry checkout wrote (`SKIP_WORKTREE` marks the kept ones, whose mode is
/// right by construction), and re-record the stat of each one changed: chmod
/// moves its ctime, which the index compares.
fn reconcile_exec_bits(index: &mut gix::index::File, workdir: &Path) {
    use gix::index::entry::{Flags, Mode};
    use std::os::unix::fs::PermissionsExt;
    for (entry, rela_path) in index.entries_mut_with_paths() {
        let want_exec = entry.mode == Mode::FILE_EXECUTABLE;
        if entry.flags.contains(Flags::SKIP_WORKTREE) || (!want_exec && entry.mode != Mode::FILE) {
            continue;
        }
        let path = workdir.join(rela_path.to_str_lossy().as_ref());
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.file_type().is_file() {
            continue;
        }
        let mode = meta.permissions().mode();
        if (mode & 0o111 != 0) == want_exec {
            continue;
        }
        let new_mode = if want_exec { mode | 0o111 } else { mode & !0o111 };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(new_mode));
        if let Ok(stat) = gix::index::fs::Metadata::from_path_no_follow(&path)
            .map_err(|_| ())
            .and_then(|m| gix::index::entry::Stat::from_fs(&m).map_err(|_| ()))
        {
            entry.stat = stat;
        }
    }
}

/// What [`settle_index`] did to one repo's index.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// No entry was racy: nothing to do.
    Clean,
    /// Rewritten with the same entries, so its mtime now post-dates them.
    /// (Serialized by gix like any index it writes — the same as `align`'s own
    /// write: optional extensions it does not carry, such as the untracked
    /// cache, are dropped, which git simply rebuilds.)
    Rewritten,
    /// Left as it was: `index.lock` was held, an entry's content did not
    /// verify, the only racy entries were future-dated, the second never
    /// passed, Ctrl-C, or an I/O error. The index is still valid — only slower
    /// to status.
    Left,
}

/// Rewrite `repo_dir`'s index unchanged when any entry is "racy" against it,
/// so later status walks match those entries by stat instead of hashing them.
///
/// git (and gix) cannot trust the stat of a file modified in the same second
/// the index was written — a same-size edit later in that second would look
/// identical — so status reads and hashes every such entry, every time. A
/// checkout writes its files and then its index within the same second(s), so
/// a fresh clone of a small repo is racy throughout, and gix's status never
/// writes the refreshed index back the way `git status` does. Rewriting the
/// same index once the fileserver's clock has moved past the newest entry
/// fixes that at the source.
///
/// Safe by construction: the rewrite happens under git's own `index.lock`
/// (a concurrent `git add` fails fast, or we skip), it re-reads the index
/// under that lock, and it vouches only for entries whose content it has
/// just hashed against the index. The remaining exposure — a same-size edit
/// in the same second, after that hash — is the one git's own refresh has.
/// Best effort throughout: any doubt leaves the index alone.
pub fn settle_index(repo_dir: &Path) -> Res<Settled> {
    use std::time::{Duration, Instant, UNIX_EPOCH};
    let repo = gix::open(repo_dir).with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    // Unlocked first look: most indexes are not racy, and this costs one
    // read. (It cannot tell future-dated entries apart — there is no "now"
    // yet — so a repo with any takes the lock below and lets go each time.)
    let index = repo.open_index().with_context(|| "Failed to read index")?;
    if !index.entries().iter().any(|e| is_racy_in(e, &index)) {
        return Ok(Settled::Clean);
    }
    drop(index);

    let index_path = repo.index_path();
    let Ok(mut lock) = gix::lock::File::acquire_to_update_resource(
        &index_path,
        gix::lock::acquire::Fail::Immediately,
        None,
    ) else {
        return Ok(Settled::Left);
    };
    // Dropping `lock` from here on rolls back: the index stays as it was.
    let index = repo.open_index().with_context(|| "Failed to re-read index under its lock")?;
    // The lock file was just created: its mtime is the fileserver's "now", in
    // exactly the clock gix later compares entry mtimes against. Entries more
    // than a second ahead of it are future-dated (a skewed writer, an
    // unpacked archive) and no rewrite can ever settle them.
    let now = lock.with_mut(|f| f.metadata()).with_context(|| "Failed to stat index.lock")?;
    let now_secs = file_secs(&now);
    let mut newest = None;
    // The earliest future-dated entry, which is never verified: if hashing
    // ran long enough that the write lands in its second, the rewrite would
    // vouch for it unchecked, so that write is rolled back instead.
    let mut first_unverified = None;
    for entry in index.entries() {
        if gix::interrupt::is_triggered() {
            return Ok(Settled::Left);
        }
        let secs = i64::from(entry.stat.mtime.secs);
        if !is_racy_in(entry, &index) {
            continue;
        }
        if secs > now_secs + 1 {
            first_unverified = Some(first_unverified.map_or(secs, |first: i64| first.min(secs)));
            continue;
        }
        if !content_matches(&repo, repo_dir, entry, entry.path(&index))? {
            return Ok(Settled::Left);
        }
        newest = newest.max(Some(secs));
    }
    let Some(newest) = newest else { return Ok(Settled::Left) };

    let mut bytes = Vec::new();
    let skip_hash = index.checksum().is_none_or(|c| c.is_null());
    index
        .write_to(&mut bytes, gix::index::write::Options { extensions: Default::default(), skip_hash })
        .with_context(|| "Failed to serialize index")?;
    // Write, then see what second the server stamped; while that is not past
    // the newest racy entry, wait out the rest of the second and write again
    // (the same bytes in place). At most two waits: `newest` is at most one
    // second ahead of `now`.
    for attempt in 0..3 {
        let written = lock
            .with_mut(|f| {
                use std::io::{Seek, Write};
                f.seek(std::io::SeekFrom::Start(0))?;
                f.write_all(&bytes)?;
                f.set_len(bytes.len() as u64)?;
                f.metadata()
            })
            .with_context(|| "Failed to write index.lock")?;
        if first_unverified.is_some_and(|first| file_secs(&written) >= first) {
            return Ok(Settled::Left);
        }
        if file_secs(&written) > newest {
            lock.commit().map_err(|e| e.error).with_context(|| "Failed to commit index.lock")?;
            return Ok(Settled::Rewritten);
        }
        if attempt == 2 || gix::interrupt::is_triggered() {
            break;
        }
        let stamped = written.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        let nanos = stamped.map_or(0, |d| d.subsec_nanos());
        let wait = Duration::from_nanos(1_000_000_000 - u64::from(nanos)) + Duration::from_millis(50);
        // Interrupt-aware: Ctrl-C leaves the index as it was.
        let until = Instant::now() + wait;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if gix::interrupt::is_triggered() {
                return Ok(Settled::Left);
            }
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
    }
    Ok(Settled::Left)
}

/// gix's racy test with its default (seconds-only) stat options: an entry
/// modified at or after the second its index was written.
fn is_racy_in(entry: &gix::index::Entry, index: &gix::index::File) -> bool {
    entry.stat.is_racy(index.timestamp(), gix::index::entry::stat::Options::default())
}

fn file_secs(meta: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.mtime()
}

/// Whether the worktree file behind `entry` still hashes to the entry's blob.
/// Only plain files, executables and symlinks can be checked; anything else
/// (a submodule's commit entry) counts as not verified. A file under a
/// clean/smudge filter also fails to match — such a repo is just not settled.
fn content_matches(
    repo: &gix::Repository,
    repo_dir: &Path,
    entry: &gix::index::Entry,
    rela_path: &gix::bstr::BStr,
) -> Res<bool> {
    use gix::index::entry::Mode;
    let path = repo_dir.join(rela_path.to_str_lossy().as_ref());
    let hash_kind = repo.object_hash();
    let id = if entry.mode == Mode::FILE || entry.mode == Mode::FILE_EXECUTABLE {
        // Streamed (and interrupt-aware): a racy entry can be a large file.
        let Ok(mut file) = std::fs::File::open(&path) else { return Ok(false) };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return Ok(false) };
        let discard = &mut gix::progress::Discard;
        match gix::objs::compute_stream_hash(
            hash_kind,
            gix::objs::Kind::Blob,
            &mut file,
            len,
            discard,
            &gix::interrupt::IS_INTERRUPTED,
        ) {
            Ok(id) => id,
            Err(_) => return Ok(false), // unreadable, or Ctrl-C
        }
    } else if entry.mode == Mode::SYMLINK {
        use std::os::unix::ffi::OsStrExt;
        let Ok(target) = std::fs::read_link(&path) else { return Ok(false) };
        gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, target.as_os_str().as_bytes())
            .with_context(|| "Failed to hash symlink target")?
    } else {
        return Ok(false);
    };
    Ok(id == entry.id)
}

/// Mark every entry of `new` that is already right on disk — same path,
/// blob and mode in `old`, an index the probe just found clean — so the
/// checkout skips it (`SKIP_WORKTREE`, honored by gix's checkout), and carry
/// its recorded stat over so status keeps matching it by stat alone. An entry
/// that was racy against `old` (modified in the same second `old` was written,
/// so its stat cannot vouch for its content) is rewritten instead: copying
/// that stat into a newer index would let a same-second, same-size edit hide.
fn keep_unchanged_entries(new: &mut gix::index::File, old: &gix::index::File) {
    use gix::index::entry::Flags;
    let old_written = old.timestamp();
    let stat_options = gix::index::entry::stat::Options::default();
    for (entry, path) in new.entries_mut_with_paths() {
        let Some(previous) = old.entry_by_path(path) else { continue };
        // An entry whose flags make its stat say nothing about the file on
        // disk (sparse, assume-unchanged, intent-to-add) is checked out
        // normally instead.
        let unreliable = Flags::SKIP_WORKTREE | Flags::ASSUME_VALID | Flags::INTENT_TO_ADD;
        if previous.id == entry.id
            && previous.mode == entry.mode
            && previous.stage_raw() == 0
            && !previous.flags.intersects(unreliable)
            && !previous.stat.is_racy(old_written, stat_options)
        {
            entry.stat = previous.stat;
            entry.flags.insert(Flags::SKIP_WORKTREE);
        }
    }
}

/// Rewrite `origin`'s fetch URL to `url`, persistently, in `<git_dir>/config`.
///
/// This is the heal path for `DirtyReason::RemoteUrlChanged` under a forced
/// refetch: [`align`] fetches from whatever `origin` names, and the plan
/// item's wanted URL is otherwise used only for [`clone`]. Without this, a
/// forced refetch of a re-pointed repo fetches the *old* upstream and dies
/// the moment the wanted branch is missing there. Persisting the change
/// (rather than fetching from an anonymous, one-off remote) is what stops
/// the very next probe from flagging the repo again.
///
/// `gix`'s `Repository::config_snapshot_mut` is in-memory only and never
/// reaches disk, so this edits `config` directly and writes it back with the
/// same temp-file-then-persist pattern as `FetchState::record`
/// (src/fetch/mod.rs) — a git config is a file every other git-aware tool
/// reads too, so a crash here must never leave a half-written one behind.
pub fn set_origin_url(repo_dir: &Path, url: &str) -> Res<()> {
    edit_local_config(repo_dir, |file, config_path| {
        file.set_raw_value_by("remote", Some("origin".into()), "url", gix::bstr::BStr::new(url.as_bytes()))
            .with_context(|| format!("Failed to set remote.origin.url in '{}'", config_path.display()))?;
        Ok(true)
    })
}

/// Give `branch` its upstream, `origin`'s branch of the same name, as `git
/// clone` and gix's clone write it (`branch.<name>.remote` and `.merge`):
/// `git status` and `git pull` in the clone rely on it. Only when the branch
/// has none: one the user set stays as it is.
pub fn set_upstream_if_absent(repo_dir: &Path, branch: &str) -> Res<()> {
    edit_local_config(repo_dir, |file, config_path| {
        let name: &gix::bstr::BStr = branch.as_bytes().into();
        if file.string_by("branch", Some(name), "remote").is_some() || file.string_by("branch", Some(name), "merge").is_some() {
            return Ok(false);
        }
        #[cfg(test)]
        if FAIL_UPSTREAM.lock().expect("test hook poisoned").iter().any(|d| d == repo_dir) {
            bail!("a test made writing '{}' fail", config_path.display());
        }
        file.set_raw_value_by("branch", Some(name), "remote", gix::bstr::BStr::new("origin"))
            .and_then(|_| {
                let merge = format!("refs/heads/{branch}");
                file.set_raw_value_by("branch", Some(name), "merge", gix::bstr::BStr::new(merge.as_bytes()))
            })
            .with_context(|| format!("Failed to set branch {branch}'s upstream in '{}'", config_path.display()))?;
        Ok(true)
    })
}

/// Every URL [`ask_remote`] asked, for a test to look for its own.
#[cfg(test)]
pub(crate) static ASKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Where [`ask_remote`] asks a URL instead (tests only): a local stand-in
/// for a host that does not exist. Recorded in [`ASKED`] as the URL given.
#[cfg(test)]
pub(crate) static ASK_ROUTES: std::sync::Mutex<std::collections::BTreeMap<String, String>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Clones whose upstream a test makes [`set_upstream_if_absent`] fail to write.
#[cfg(test)]
pub(crate) static FAIL_UPSTREAM: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Edit the repository's own `config` file with `edit` (`true`: it changed
/// something, and the file is written back, whole and atomically, with the
/// old file's permissions: a Cactus tree is often group-shared, and a
/// config only its owner can read breaks everyone else's git there).
fn edit_local_config(
    repo_dir: &Path,
    edit: impl FnOnce(&mut gix::config::File<'static>, &Path) -> Res<bool>,
) -> Res<()> {
    let repo = gix::open(repo_dir)
        .with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    let git_dir = repo.git_dir().to_owned();
    let config_path = git_dir.join("config");

    let mut file =
        gix::config::File::from_path_no_includes(config_path.clone(), gix::config::Source::Local)
            .with_context(|| format!("Failed to read '{}'", config_path.display()))?;
    if !edit(&mut file, &config_path)? {
        return Ok(());
    }

    let tmp = tempfile::NamedTempFile::new_in(&git_dir)
        .with_context(|| format!("Failed to create temp file in '{}'", git_dir.display()))?;
    {
        let mut writer = std::io::BufWriter::new(tmp.as_file());
        file.write_to(&mut writer)
            .with_context(|| "Failed to render updated git config")?;
        std::io::Write::flush(&mut writer).with_context(|| "Failed to flush git config temp file")?;
    }
    let mode = std::fs::metadata(&config_path)
        .with_context(|| format!("Failed to read the permissions of '{}'", config_path.display()))?
        .permissions();
    std::fs::set_permissions(tmp.path(), mode)
        .with_context(|| format!("Failed to give the new '{}' its permissions", config_path.display()))?;
    tmp.persist(&config_path)
        .with_context(|| format!("Failed to replace '{}'", config_path.display()))?;
    Ok(())
}

/// gix status threads per walk inside a [`crate::par::parallel_map`] fan-out.
const FAN_OUT_STATUS_THREADS: usize = 4;

/// Whether a status walk also lists untracked files.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Untracked {
    /// Walk every directory of the worktree for files git does not know.
    List,
    /// Skip that walk: the caller would throw the list away.
    Skip,
}

/// `(modified, untracked)` for a repo. Modified = tracked files differing from
/// HEAD or the index (staged *and* unstaged); untracked = files git does not
/// know about (always empty with [`Untracked::Skip`]). Shared by [`probe`] and
/// [`source_diff`], which need the same walk but draw different conclusions
/// from it.
fn status_paths(repo: &gix::Repository, untracked_files: Untracked) -> Res<(Vec<String>, Vec<String>)> {
    status_paths_until(repo, untracked_files, &gix::interrupt::IS_INTERRUPTED)
}

/// [`status_paths`], stopping when `should_interrupt` is set. A walk cut short
/// has not seen every file, so it fails rather than return a list that would
/// read as "nothing else changed".
fn status_paths_until(
    repo: &gix::Repository,
    untracked_files: Untracked,
    should_interrupt: &'static std::sync::atomic::AtomicBool,
) -> Res<(Vec<String>, Vec<String>)> {
    let walk_span = crate::timing::span("gix status walk");
    let mut modified = Vec::new();
    let mut untracked = Vec::new();
    let mut platform = repo
        .status(gix::progress::Discard)
        .with_context(|| "Failed to prepare status")?
        .should_interrupt_shared(should_interrupt);
    if untracked_files == Untracked::Skip {
        platform = platform.untracked_files(gix::status::UntrackedFiles::None);
    }
    // Inside a fan-out over repos the walks already run side by side, so
    // gix's own per-walk pool (as wide as the machine: ~100 threads per walk
    // on a big node, times the fan-out) only adds threads. A few are kept so
    // that one large repo finishing last still overlaps its lstats.
    if crate::par::in_fan_out() {
        platform = platform
            .index_worktree_options_mut(|o| o.thread_limit = Some(FAN_OUT_STATUS_THREADS));
    }
    let mut iter =
        platform.into_iter(Vec::<BString>::new()).with_context(|| "Failed to run status")?;
    // Read only once some entry needs it (see `stands_in_for`).
    let mut index = None;
    for item in iter.by_ref() {
        let item = match item {
            Ok(item) => item,
            // gix ends an interrupted walk with an error item; say what it is.
            Err(_) if should_interrupt.load(std::sync::atomic::Ordering::Relaxed) => bail!("Interrupted"),
            Err(e) => return Err(e).with_context(|| "Status iteration failed"),
        };
        match item {
            gix::status::Item::TreeIndex(change) => {
                modified.push(change.location().to_string());
            }
            gix::status::Item::IndexWorktree(item) => {
                use gix::status::index_worktree::Item::*;
                use gix::status::plumbing::index_as_worktree::{Change as Worktree, EntryStatus};
                // A link where a file is tracked reads as a type change, or,
                // for an executable, as its executable bit lost.
                if let Modification {
                    entry,
                    rela_path,
                    status: EntryStatus::Change(Worktree::Type { .. } | Worktree::Modification { .. }),
                    ..
                } = &item
                    && stands_in_for(repo, &mut index, rela_path.as_bstr(), entry)
                {
                    continue;
                }
                let path = match &item {
                    Modification { rela_path, .. } => rela_path.to_string(),
                    DirectoryContents { entry, .. } => entry.rela_path.to_string(),
                    Rewrite { dirwalk_entry, .. } => dirwalk_entry.rela_path.to_string(),
                };
                let is_untracked = matches!(
                    &item,
                    DirectoryContents { entry, .. }
                        if matches!(entry.status, gix::dir::entry::Status::Untracked)
                );
                if is_untracked {
                    untracked.push(path);
                } else {
                    modified.push(path);
                }
            }
        }
    }
    if should_interrupt.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("Interrupted");
    }
    drop(walk_span);
    if crate::timing::enabled()
        && let Some(outcome) = iter.outcome_mut()
    {
        use crate::timing::count;
        let tracked = &outcome.index_worktree.tracked_file_modification;
        count("status: entries", tracked.entries_processed as u64);
        count("status: lstat calls", tracked.symlink_metadata_calls as u64);
        count("status: racy-clean entries", tracked.racy_clean as u64);
        count("status: files read (hashed)", tracked.worktree_files_read as u64);
        count("status: bytes read", tracked.worktree_bytes);
        if let Some(dirwalk) = &outcome.index_worktree.dirwalk {
            count("status: dirwalk read_dir calls", dirwalk.read_dir_calls as u64);
        }
    }
    modified.sort();
    modified.dedup();
    Ok((modified, untracked))
}

/// Whether the worktree entry at `rela_path`, which status calls a type
/// change of `entry`, is a symlink standing in for that tracked file: one a
/// symbolic copy put there (`crate::cow`), resolving to a regular file with
/// the entry's content and executable bit. Such a link is the file,
/// unchanged: what a build reads through it is exactly what is committed.
/// `index` is the repo's index, read here the first time it is needed.
fn stands_in_for(
    repo: &gix::Repository,
    index: &mut Option<Option<gix::index::File>>,
    rela_path: &gix::bstr::BStr,
    entry: &gix::index::Entry,
) -> bool {
    use gix::index::entry::Mode;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if entry.mode != Mode::FILE && entry.mode != Mode::FILE_EXECUTABLE {
        return false;
    }
    let Some(workdir) = repo.workdir() else { return false };
    let Ok(rela_path) = gix::path::try_from_bstr(rela_path) else { return false };
    let path = workdir.join(rela_path);
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return false;
    }
    let Ok(meta) = std::fs::metadata(&path) else { return false };
    if !meta.is_file() || (meta.permissions().mode() & 0o111 != 0) != (entry.mode == Mode::FILE_EXECUTABLE) {
        return false;
    }
    // The stat the index recorded is the file's own while the repo's index
    // is a copy of the source's: no need to hash.
    let index = index.get_or_insert_with(|| repo.open_index().ok());
    let same_stat = meta.len() as u32 == entry.stat.size
        && meta.mtime() as u32 == entry.stat.mtime.secs
        && meta.mtime_nsec() as u32 == entry.stat.mtime.nsecs;
    if same_stat && index.as_ref().is_some_and(|index| !is_racy_in(entry, index)) {
        crate::timing::count("status: links matched by stat", 1);
        return true;
    }
    crate::timing::count("status: links hashed", 1);
    let Ok(mut file) = std::fs::File::open(&path) else { return false };
    let interrupt = &gix::interrupt::IS_INTERRUPTED;
    let blob = gix::objs::Kind::Blob;
    gix::objs::compute_stream_hash(repo.object_hash(), blob, &mut file, meta.len(), &mut gix::progress::Discard, interrupt)
        .is_ok_and(|id| id == entry.id)
}

/// What a build actually compiles out of this repo, as a compact string:
/// the HEAD commit, plus a summary of the tracked files that differ from it.
///
/// This is deliberately a *live* reading rather than a replay of
/// `fetch-state.toml`: editing a thorn in place and rebuilding is a normal
/// workflow, and so is `git checkout` inside a repo, and neither moves
/// anything cactup recorded at fetch time.
///
/// The worktree part is `<n>mod@<newest-mtime-nanos>`, which is mtime-based
/// exactly like the `make` that consumes these sources — editing a file, or
/// editing a second one, or reverting one, all change it. Untracked files are
/// excluded on purpose: the Einstein Toolkit test harness leaves output inside
/// the source tree, and that must not read as a source change.
pub fn source_state(repo_dir: &Path) -> Res<String> {
    // The untracked list plays no part in the state, so skip the directory
    // walk that would find it.
    Ok(source_diff_walking(repo_dir, Untracked::Skip)?.state())
}

/// The full reading behind [`source_state`], for `cactup inst delta` /
/// `cactup config delta`, which report *what* diverged rather than just that
/// something did.
#[derive(Debug)]
pub struct SourceDiff {
    pub head: ObjectId,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Tracked files differing from HEAD or the index.
    pub modified: Vec<String>,
    pub untracked: Vec<String>,
    /// Newest mtime among `modified`, in nanoseconds since the epoch. Part of
    /// the state string so that a *second* edit is distinguishable from the
    /// first — mtime-based exactly like the `make` that consumes these files.
    newest_mtime: u128,
}

impl SourceDiff {
    /// The compact form recorded in config metadata. See [`source_state`].
    pub fn state(&self) -> String {
        if self.modified.is_empty() {
            return self.head.to_string();
        }
        format!("{}+{}mod@{}", self.head, self.modified.len(), self.newest_mtime)
    }
}

pub fn source_diff(repo_dir: &Path) -> Res<SourceDiff> {
    source_diff_walking(repo_dir, Untracked::List)
}

fn source_diff_walking(repo_dir: &Path, untracked_files: Untracked) -> Res<SourceDiff> {
    let repo = gix::open(repo_dir)
        .with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    let head_ref = repo.head().with_context(|| "Failed to read HEAD")?;
    let branch = head_ref.referent_name().map(|r| r.shorten().to_string());
    let head = repo
        .head()
        .with_context(|| "Failed to read HEAD")?
        .id()
        .map(|id| id.detach())
        .unwrap_or_else(|| ObjectId::null(gix::hash::Kind::Sha1));
    let (modified, untracked) = status_paths(&repo, untracked_files)?;
    let newest_mtime = modified
        .iter()
        .filter_map(|rel| std::fs::metadata(repo_dir.join(rel)).ok()?.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .max()
        .unwrap_or(0);
    Ok(SourceDiff { head, branch, modified, untracked, newest_mtime })
}

/// The branch and commit a repo is currently on, for post-pass assertions and
/// `fetch-state.toml`.
/// Whether `commit` is on the remote as far as this repo knows, without
/// asking it: the tip of a remote-tracking branch or a tag, or in the
/// history of one. What a `.sim` export pins must pass this, or nobody else
/// can fetch it. Only the local copy of the remote's refs is consulted, so a
/// commit pushed since the last fetch reads as unpublished; and in a shallow
/// clone history stops at the boundary, so an old commit can too. Both err
/// toward asking the user, never toward publishing a dead pin. `Ok(false)`
/// for a commit the repo does not have at all.
pub fn is_published(repo_dir: &Path, commit: ObjectId) -> Res<bool> {
    let repo = gix::open(repo_dir).with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    if !repo.has_object(commit) {
        return Ok(false);
    }
    let mut tips = Vec::new();
    for prefix in ["refs/remotes/", "refs/tags/"] {
        let refs = repo.references().with_context(|| "Failed to list references")?;
        let iter = refs.prefixed(prefix).map_err(|e| anyhow!("Failed to list {prefix}: {e}"))?;
        for mut r in iter.filter_map(Result::ok) {
            if let Ok(id) = r.peel_to_id() {
                tips.push(id.detach());
            }
        }
    }
    if tips.contains(&commit) {
        return Ok(true);
    }
    if tips.is_empty() {
        return Ok(false);
    }
    for info in repo.rev_walk(tips).all().with_context(|| "Failed to walk history")? {
        if gix::interrupt::is_triggered() {
            bail!("Interrupted");
        }
        // A shallow boundary or a missing parent ends the walk without an
        // answer, which is "not published".
        let Ok(info) = info else { break };
        if info.id == commit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether each of `candidates` is `descendant` or in its history, as the repo at `repo_dir`
/// has it, in one walk of that history (a package's every version is asked at once). `false`
/// for a commit the repo does not have, and where a shallow boundary ends the walk first.
/// Interrupt-aware.
pub fn is_ancestor(repo_dir: &Path, candidates: &[ObjectId], descendant: ObjectId) -> Res<Vec<bool>> {
    let repo = gix::open(repo_dir).with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    let mut found: Vec<bool> = candidates.iter().map(|c| *c == descendant).collect();
    let mut left: std::collections::BTreeSet<ObjectId> =
        candidates.iter().filter(|c| **c != descendant && repo.has_object(**c)).copied().collect();
    if left.is_empty() || !repo.has_object(descendant) {
        return Ok(found);
    }
    for info in repo.rev_walk(Some(descendant)).all().with_context(|| "Failed to walk history")? {
        if gix::interrupt::is_triggered() {
            bail!("Interrupted");
        }
        // A shallow boundary or a missing parent ends the walk.
        let Ok(info) = info else { break };
        if left.remove(&info.id) {
            for (f, c) in found.iter_mut().zip(candidates) {
                *f |= *c == info.id;
            }
            if left.is_empty() {
                break;
            }
        }
    }
    Ok(found)
}

/// The bytes of `path` (relative to the worktree root) in `commit`'s tree, as the repo at
/// `repo_dir` has it: `None` when that tree has no such regular file.
pub fn file_in_commit(repo_dir: &Path, commit: ObjectId, path: &str) -> Res<Option<Vec<u8>>> {
    let repo = gix::open(repo_dir).with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    let tree = repo
        .find_commit(commit)
        .with_context(|| format!("No commit {commit} in '{}'", repo_dir.display()))?
        .tree()
        .with_context(|| format!("Failed to read the tree of {commit}"))?;
    let Some(entry) = tree.lookup_entry_by_path(path).with_context(|| format!("Failed to look up {path}"))? else {
        return Ok(None);
    };
    if !entry.mode().is_blob() {
        return Ok(None);
    }
    let blob = entry.object().with_context(|| format!("Failed to read {path} from {commit}"))?;
    Ok(Some(blob.data.clone()))
}

/// The repo's tags (`refs/tags/`), each with the commit it names (an annotated tag peeled).
pub fn local_tags(repo_dir: &Path) -> Res<Vec<(String, ObjectId)>> {
    let repo = gix::open(repo_dir).with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    let refs = repo.references().with_context(|| "Failed to list references")?;
    let mut out = Vec::new();
    for mut r in refs.prefixed("refs/tags/").map_err(|e| anyhow!("Failed to list tags: {e}"))?.filter_map(Result::ok) {
        let name = r.name().shorten().to_string();
        if let Ok(id) = r.peel_to_id() {
            out.push((name, id.detach()));
        }
    }
    Ok(out)
}

/// The tags the remote at `url` has now, each with the commit it names (an annotated tag
/// peeled): `git ls-remote --tags`, fetching nothing.
fn remote_tags(scratch: &Path, url: &str) -> Res<Vec<(String, ObjectId)>> {
    let shown = redacted(url);
    let repo = gix::open(scratch).with_context(|| format!("Failed to open '{}'", scratch.display()))?;
    let remote = repo
        .remote_at(url)
        .with_context(|| format!("Invalid remote URL {shown}"))?
        .with_refspecs(Some("+refs/tags/*:refs/cactup/tags/*"), Direction::Fetch)
        .context("Invalid refspec")?;
    let (map, _) = crate::tls::connect(&remote)
        .with_context(|| format!("Failed to connect to {shown}"))?
        .ref_map(gix::progress::Discard, Default::default())
        .with_context(|| format!("Failed to list {shown}'s tags"))?;
    let mut out = Vec::new();
    for m in &map.mappings {
        let gix::remote::fetch::refmap::Source::Ref(r) = &m.remote else { continue };
        let (name, target, peeled) = r.unpack();
        let Some(tag) = name.to_str().ok().and_then(|n| n.strip_prefix("refs/tags/")) else { continue };
        if let Some(id) = peeled.or(target) {
            out.push((tag.to_owned(), id.to_owned()));
        }
    }
    Ok(out)
}

/// [`remote_tags`], asked quietly within `window` and Ctrl-C (see [`ask_remote`]).
pub fn ask_remote_tags(url: &str, window: AskWindow) -> Res<Vec<(String, ObjectId)>> {
    ask_remote(url, window, remote_tags)
}

/// The commit `git_ref` (a branch or tag; `None`: the remote's default
/// branch, its `HEAD`) names on the remote at `url` right now — `git
/// ls-remote`, without fetching anything. An annotated tag yields the commit
/// it tags. `scratch` is any repository on disk: gix needs one to speak to a
/// remote from, and nothing is written to it.
fn remote_tip(scratch: &Path, url: &str, git_ref: Option<&str>) -> Res<ObjectId> {
    let shown = redacted(url);
    const LOCAL: &str = "refs/cactup/tip";
    let repo = gix::open(scratch).with_context(|| format!("Failed to open '{}'", scratch.display()))?;
    let name = git_ref.unwrap_or("HEAD");
    let spec = format!("{name}:{LOCAL}");
    let remote = repo
        .remote_at(url)
        .with_context(|| format!("Invalid remote URL {shown}"))?
        .with_refspecs(Some(spec.as_str()), Direction::Fetch)
        .with_context(|| format!("Invalid branch or tag name {name}"))?;
    let (map, _) = crate::tls::connect(&remote)
        .with_context(|| format!("Failed to connect to {shown}"))?
        .ref_map(gix::progress::Discard, Default::default())
        .with_context(|| format!("Failed to list {shown}'s branches and tags"))?;
    let mapping = map
        .mappings
        .iter()
        .find(|m| m.local.as_ref().is_some_and(|l| l == LOCAL))
        .ok_or_else(|| anyhow!("{shown} has no branch or tag {name}"))?;
    match &mapping.remote {
        gix::remote::fetch::refmap::Source::ObjectId(id) => Ok(*id),
        gix::remote::fetch::refmap::Source::Ref(r) => {
            let (_, target, peeled) = r.unpack();
            peeled.or(target).map(ToOwned::to_owned).ok_or_else(|| anyhow!("{shown}'s {name} points at no commit"))
        }
    }
}

/// The name of the remote's default branch (what its `HEAD` points at) and
/// the commit at its tip, from one listing (`git ls-remote --symref <url>
/// HEAD`), without fetching anything. `scratch` is as for [`remote_tip`].
fn remote_head(scratch: &Path, url: &str) -> Res<(String, ObjectId)> {
    let shown = redacted(url);
    const LOCAL: &str = "refs/cactup/head";
    let repo = gix::open(scratch).with_context(|| format!("Failed to open '{}'", scratch.display()))?;
    let spec = format!("HEAD:{LOCAL}");
    let remote = repo
        .remote_at(url)
        .with_context(|| format!("Invalid remote URL {shown}"))?
        .with_refspecs(Some(spec.as_str()), Direction::Fetch)
        .context("Invalid refspec")?;
    let (map, _) = crate::tls::connect(&remote)
        .with_context(|| format!("Failed to connect to {shown}"))?
        .ref_map(gix::progress::Discard, Default::default())
        .with_context(|| format!("Failed to list {shown}'s branches and tags"))?;
    let head = map
        .remote_refs
        .iter()
        .find_map(|r| match r {
            gix::protocol::handshake::Ref::Symbolic { full_ref_name, target, object, .. } if full_ref_name == "HEAD" => {
                Some((target.to_string(), *object))
            }
            _ => None,
        })
        .ok_or_else(|| anyhow!("{shown} does not say which branch is its default"))?;
    let (name, id) = head;
    Ok((name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned(), id))
}

/// How long the questions to remotes about their branches that one phase
/// asks may take, all of them together (each is given what is left of it):
/// a firewall that drops packets holds a connection for gix's own connect
/// timeout, a stalled server for ever.
pub const REMOTE_ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The window a phase's remote asks share: they must be answered by
/// `until`, the end of a window of `length` (what an unanswered ask says it
/// waited, rather than the part of it left when that ask began).
#[derive(Clone, Copy, Debug)]
pub struct AskWindow {
    pub until: std::time::Instant,
    pub length: std::time::Duration,
}

impl AskWindow {
    /// A window of `length` from `start`.
    pub fn from(start: std::time::Instant, length: std::time::Duration) -> AskWindow {
        AskWindow { until: start + length, length }
    }

    /// A window of [`REMOTE_ASK_TIMEOUT`] from now.
    pub fn now() -> AskWindow {
        AskWindow::from(std::time::Instant::now(), REMOTE_ASK_TIMEOUT)
    }
}

/// How many remotes a phase asks at once: an ask is one small listing, all
/// waiting, so the fan-out is wide (wider than the disk pool's), and a phase
/// of up to this many remotes takes one ask's time.
pub const REMOTE_ASKS_AT_ONCE: usize = 32;

/// A scratch repository at `dir` to ask a remote from, made so that asking
/// never stops for input while a progress display is drawn: no terminal
/// prompt for credentials, and ssh in batch mode (it fails where it would
/// ask for a password or about a host key) unless the user has an ssh
/// command of their own (`GIT_SSH_COMMAND`, `GIT_SSH`, `core.sshCommand`),
/// which is theirs to make quiet.
fn quiet_scratch(dir: &Path) -> Res<()> {
    gix::init_bare(dir).context("Failed to create a scratch repository")?;
    let repo = gix::open(dir).context("Failed to open the scratch repository")?;
    let own_ssh = std::env::var_os("GIT_SSH_COMMAND").is_some()
        || std::env::var_os("GIT_SSH").is_some()
        || repo.config_snapshot().string("core.sshCommand").is_some();
    let mut extra = String::from("[gitoxide \"credentials\"]\n\tterminalPrompt = false\n");
    if !own_ssh {
        // A connect timeout too, so an ssh left behind by an ask given up on
        // ends on its own soon after.
        let secs = REMOTE_ASK_TIMEOUT.as_secs();
        extra.push_str(&format!("[core]\n\tsshCommand = ssh -o BatchMode=yes -o ConnectTimeout={secs}\n[ssh]\n\tvariant = ssh\n"));
    }
    let config = repo.git_dir().join("config");
    let mut text = std::fs::read_to_string(&config).context("Failed to read the scratch repository's config")?;
    text.push_str(&extra);
    std::fs::write(&config, text).context("Failed to write the scratch repository's config")?;
    Ok(())
}

/// Where this process makes the scratch repositories it asks remotes from:
/// one directory per process (`cactup-remote-asks-<pid>` in the temporary
/// directory), each ask's repository inside it, removed when the ask ends.
/// An ask given up on (timed out, interrupted) leaves its repository behind
/// until its thread ends, or for good if the process ends first; so the
/// first ask of a process removes the directories of processes that are no
/// longer running (`/proc/<pid>`), and nothing accumulates.
fn scratch_parent() -> Option<&'static Path> {
    static PARENT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    PARENT
        .get_or_init(|| {
            let tmp = std::env::temp_dir();
            clean_stale_scratch(&tmp);
            let dir = tmp.join(format!("{SCRATCH_PREFIX}{}", std::process::id()));
            std::fs::create_dir_all(&dir).ok().map(|()| dir)
        })
        .as_deref()
}

/// How a process's scratch directory for remote asks is named, before its pid.
const SCRATCH_PREFIX: &str = "cactup-remote-asks-";

/// Remove the scratch directories in `tmp` of processes no longer running
/// (best effort: another user's, or one in use, stays).
fn clean_stale_scratch(tmp: &Path) {
    let Ok(entries) = std::fs::read_dir(tmp) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix(SCRATCH_PREFIX).and_then(|p| p.parse::<u32>().ok()) else { continue };
        if pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// `ask` (given a quiet scratch repository and `url`) run on a thread of its
/// own, watched from this one (`super::watch`): the gix connection takes no
/// interrupt flag of its own, and a stalled remote must outlast neither a
/// Ctrl-C ("Interrupted") nor `window` (an error saying so). Either way the
/// processes the ask started (ssh) are killed and the thread is left to
/// finish, or not, on its own (see [`scratch_parent`]).
fn ask_remote<T: Send + 'static>(
    url: &str,
    window: AskWindow,
    ask: impl FnOnce(&Path, &str) -> Res<T> + Send + 'static,
) -> Res<T> {
    use super::watch::{abandonable, Bounds, Stop};
    let left = window.until.saturating_duration_since(std::time::Instant::now());
    if left.is_zero() {
        bail!("{} was not asked: the time for asking remotes was up", redacted(url));
    }
    #[cfg(test)]
    ASKED.lock().expect("test record poisoned").push(url.to_owned());
    let owned = url.to_owned();
    #[cfg(test)]
    let owned = ASK_ROUTES.lock().expect("test routes poisoned").get(url).cloned().unwrap_or(owned);
    // An ask reports no progress: the silence is the whole ask.
    let bounds = Bounds { stall: left, total: Some(left), wind_down: std::time::Duration::ZERO };
    let answer = abandonable(gix::progress::Discard, bounds, move |_, _| {
        let scratch = match scratch_parent() {
            Some(parent) => tempfile::tempdir_in(parent),
            None => tempfile::tempdir(),
        }
        .context("Failed to create a scratch directory")?;
        quiet_scratch(scratch.path())?;
        ask(scratch.path(), &owned)
    });
    match answer {
        Ok(answer) => Ok(answer),
        // Its words with the URL's credentials hidden: an ask is never
        // retried, so nothing needs the typed chain.
        Err(Stop::Failed(e)) => Err(anyhow!(scrub(&format!("{:#}", crate::neterr::of_git(e)), url))),
        Err(Stop::Interrupted) => bail!("Interrupted"),
        // The window, not what was left of it: an ask begun a moment
        // into it would round its wait down ("within 29 s").
        Err(Stop::Stalled(_) | Stop::Overran(_)) => {
            let secs = (window.length.as_secs_f64().round() as u64).max(1);
            Err(Unanswered { url: redacted(url), secs }.into())
        }
        Err(Stop::Vanished) => bail!("Asking {} failed", redacted(url)),
    }
}

/// The remote's default branch, asked quietly within `window` and Ctrl-C
/// (see [`ask_remote`]).
pub fn ask_remote_default_branch(url: &str, window: AskWindow) -> Res<String> {
    ask_remote(url, window, remote_head).map(|(name, _)| name)
}

/// [`remote_head`], asked quietly within `window` and Ctrl-C (see
/// [`ask_remote`]).
pub fn ask_remote_head(url: &str, window: AskWindow) -> Res<(String, ObjectId)> {
    ask_remote(url, window, remote_head)
}

/// [`remote_tip`], asked quietly within `window` and Ctrl-C (see
/// [`ask_remote`]).
pub fn ask_remote_tip(url: &str, git_ref: Option<&str>, window: AskWindow) -> Res<ObjectId> {
    let git_ref = git_ref.map(str::to_owned);
    ask_remote(url, window, move |scratch, url| remote_tip(scratch, url, git_ref.as_deref()))
}

/// Map `f` over `items` on a network fan-out [`REMOTE_ASKS_AT_ONCE`] wide,
/// in order: for remote asks, which wait on the network rather than read
/// the disk (the disk pool, `par::parallel_map`, is narrower). Ctrl-C:
/// nothing more is started, and the map fails ("Interrupted").
pub fn ask_all<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Res<Vec<R>> {
    ask_all_at(items, REMOTE_ASKS_AT_ONCE, f)
}

/// [`ask_all`] on a fan-out `width` wide.
pub fn ask_all_at<T: Sync, R: Send>(items: &[T], width: usize, f: impl Fn(&T) -> R + Sync) -> Res<Vec<R>> {
    let slots: Vec<std::sync::Mutex<Option<R>>> = items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..width.min(items.len()) {
            scope.spawn(|| loop {
                if gix::interrupt::is_triggered() {
                    return;
                }
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(item) = items.get(i) else { return };
                let result = f(item);
                *slots[i].lock().expect("ask slot poisoned") = Some(result);
            });
        }
    });
    if gix::interrupt::is_triggered() {
        bail!("Interrupted");
    }
    Ok(slots.into_iter().map(|s| s.into_inner().expect("ask slot poisoned").expect("every item asked")).collect())
}

/// The URL the clone's `origin` fetches from, as its config says.
pub fn origin_url(repo_dir: &Path) -> Option<String> {
    let repo = gix::open(repo_dir).ok()?;
    let remote = repo.find_remote("origin").ok()?;
    remote.url(Direction::Fetch).map(|u| u.to_bstring().to_string())
}

/// The file `path` of `commit` in the repository at `url`, written to
/// `dest` (atomically): the commit is fetched by its id at depth 1 into a
/// scratch repository (a server must grant the want; GitHub and
/// Cactarium's hosts do), its tree walked to `path`, which must be a
/// regular file. With `packs` (a bundle's), the commit comes from them and
/// nothing is fetched. Interrupt-aware; reports on `progress`.
pub fn file_at_commit(
    url: &str,
    commit: &str,
    path: &str,
    packs: &[std::path::PathBuf],
    dest: &Path,
    progress: &mut impl crate::progress::Handoff,
) -> Res<()> {
    let id = ObjectId::from_hex(commit.as_bytes()).with_context(|| format!("\"{commit}\" is not a commit id"))?;
    let scratch = tempfile::tempdir().context("Failed to create a scratch directory")?;
    let repo = match packs {
        [] => fetch_to_scratch(scratch.path(), url, id, progress)?,
        _ => {
            let repo = gix::init_bare(scratch.path()).context("Failed to create a scratch repository")?;
            take_packs(&repo, packs, id, progress)?
        }
    };
    let data = file_of(&repo, &redacted(url), id, path)?;
    let dir = dest.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("Failed to create '{}'", dir.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).with_context(|| format!("Failed to write '{}'", dest.display()))?;
    std::io::Write::write_all(&mut temp, &data).with_context(|| format!("Failed to write '{}'", dest.display()))?;
    temp.persist(dest).with_context(|| format!("Failed to write '{}'", dest.display()))?;
    Ok(())
}

/// Fetch `commit` of the repository at `url` at depth 1 into a new bare
/// repository at `dir`, checking that each of `files` is a regular file of
/// it: what a bundle holds for a simulation's `repo-file` inputs.
pub fn fetch_bare(
    dir: &Path,
    url: &str,
    commit: &str,
    files: &[&str],
    progress: &mut impl crate::progress::Handoff,
) -> Res<()> {
    let id = ObjectId::from_hex(commit.as_bytes()).with_context(|| format!("\"{commit}\" is not a commit id"))?;
    let repo = fetch_to_scratch(dir, url, id, progress)?;
    files.iter().try_for_each(|file| file_of(&repo, &redacted(url), id, file).map(drop))
}

/// A new bare repository at `dir` holding `id`, fetched from `url` at depth 1.
fn fetch_to_scratch(
    dir: &Path,
    url: &str,
    id: ObjectId,
    progress: &mut impl crate::progress::Handoff,
) -> Res<gix::Repository> {
    let repo = gix::init_bare(dir).context("Failed to create a scratch repository")?;
    let spec = format!("+{id}:{PIN_REF}");
    let owned_url = url.to_owned();
    let repo = watched(url, progress, move |progress, cancel| {
        let url = owned_url.as_str();
        let shown = redacted(url);
        let remote = repo
            .remote_at(url)
            .with_context(|| format!("Invalid remote URL {shown}"))?
            .with_refspecs(Some(spec.as_str()), Direction::Fetch)
            .context("Invalid refspec")?;
        crate::tls::connect(&remote)
            .with_context(|| format!("Failed to connect to {shown}"))?
            .prepare_fetch(&mut *progress, Default::default())
            .with_context(|| format!("Failed to prepare a fetch from {shown}"))?
            .with_shallow(depth_one())
            .receive(&mut *progress, cancel)
            .with_context(|| format!("Failed to fetch commit {id} from {shown}"))?;
        Ok(repo)
    })
    // Its words with the URL's credentials hidden (not retried: nothing
    // needs the typed chain).
    .map_err(|e| anyhow!(scrub(&format!("{e:#}"), url)))?;
    if gix::interrupt::is_triggered() {
        bail!("Interrupted");
    }
    Ok(repo)
}

/// The content of regular file `path` of commit `id` in `repo`, whose remote
/// is `shown`.
fn file_of(repo: &gix::Repository, shown: &str, id: ObjectId, path: &str) -> Res<Vec<u8>> {
    let tree = repo
        .find_commit(id)
        .with_context(|| format!("{shown} did not send commit {id}"))?
        .tree()
        .with_context(|| format!("Commit {id} has no tree"))?;
    let entry = tree
        .lookup_entry_by_path(path)
        .with_context(|| format!("Failed to look up {path} in commit {id}"))?
        .ok_or_else(|| anyhow!("Commit {id} of {shown} has no {path}"))?;
    if !entry.mode().is_blob() {
        bail!("{path} in commit {id} of {shown} is not a regular file");
    }
    let mut blob = entry.object().with_context(|| format!("Failed to read {path} from commit {id}"))?;
    Ok(std::mem::take(&mut blob.data))
}

/// What [`head_of`] names the branch of a detached HEAD.
pub const DETACHED: &str = "(detached)";

pub fn head_of(repo_dir: &Path) -> Res<(String, ObjectId)> {
    let repo = gix::open(repo_dir)
        .with_context(|| format!("Failed to open '{}'", repo_dir.display()))?;
    let head = repo.head().with_context(|| "Failed to read HEAD")?;
    let branch = head
        .referent_name()
        .map(|n| n.shorten().to_string())
        .unwrap_or_else(|| DETACHED.to_owned());
    let id = repo.head_id().with_context(|| "HEAD points at no commit")?.detach();
    Ok((branch, id))
}

/// The branch a clone's remote has as its default: `origin/HEAD`'s target,
/// else the one branch the clone tracks of it; `None` when neither tells.
pub fn default_branch(repo_dir: &Path) -> Option<String> {
    let repo = gix::open(repo_dir).ok()?;
    if let Ok(head) = repo.find_reference("refs/remotes/origin/HEAD")
        && let gix::refs::TargetRef::Symbolic(name) = head.target()
    {
        return name.as_bstr().to_string().strip_prefix("refs/remotes/origin/").map(str::to_owned);
    }
    let refs = repo.references().ok()?;
    let branches: Vec<String> = (refs.prefixed("refs/remotes/origin/").ok()?)
        .filter_map(Result::ok)
        .map(|r| r.name().as_bstr().to_string())
        .filter_map(|n| n.strip_prefix("refs/remotes/origin/").map(str::to_owned))
        .filter(|n| n != "HEAD")
        .collect();
    match branches.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    }
}

/// A cheap early-out for the planner: is the repo already exactly at
/// origin/<branch> according to local refs alone (no network)?
pub fn at_local_origin_tip(repo_dir: &Path, branch: &str) -> bool {
    let Ok(repo) = gix::open(repo_dir) else { return false };
    let head = match repo.head_id() {
        Ok(id) => id.detach(),
        Err(_) => return false,
    };
    let origin = match repo.find_reference(&format!("refs/remotes/origin/{branch}")) {
        Ok(mut r) => match r.peel_to_id() {
            Ok(id) => id.detach(),
            Err(_) => return false,
        },
        Err(_) => return false,
    };
    head == origin
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scratch directories of processes that are gone are removed; this
    /// process's, and names that are not such directories, stay.
    #[test]
    fn stale_scratch_of_gone_processes_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join(format!("{SCRATCH_PREFIX}4294967294"));
        let mine = tmp.path().join(format!("{SCRATCH_PREFIX}{}", std::process::id()));
        let other = tmp.path().join("cactup-remote-asks-x");
        for d in [&gone, &mine, &other] {
            std::fs::create_dir_all(d.join(".tmpABC/objects")).unwrap();
        }
        clean_stale_scratch(tmp.path());
        assert!(!gone.exists() && mine.exists() && other.exists());
    }

    /// Remote asks go on a fan-out as wide as [`REMOTE_ASKS_AT_ONCE`], not
    /// the disk pool: that many waits take one wait's time.
    #[test]
    fn remote_asks_go_on_a_wide_fan_out() {
        let items: Vec<usize> = (0..REMOTE_ASKS_AT_ONCE).collect();
        let started = std::time::Instant::now();
        let out = ask_all(&items, |i| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            *i
        })
        .unwrap();
        assert_eq!(out, items);
        assert!(started.elapsed() < std::time::Duration::from_millis(900), "{:?}", started.elapsed());
    }

    /// The scratch repository a remote is asked from never lets the ask stop
    /// for input: no terminal prompt for credentials, and ssh in batch mode
    /// (as the ssh variant, so its port and protocol arguments still apply),
    /// unless the user has an ssh command of their own.
    #[test]
    fn a_remote_is_asked_from_a_scratch_that_never_prompts() {
        let tmp = tempfile::tempdir().unwrap();
        quiet_scratch(tmp.path()).unwrap();
        let repo = gix::open(tmp.path()).unwrap();
        let config = repo.config_snapshot();
        assert_eq!(config.boolean("gitoxide.credentials.terminalPrompt"), Some(false));
        // The user's own ssh command (environment, or their git config as a
        // plain repository sees it) is left to them.
        let plain = tempfile::tempdir().unwrap();
        let theirs = gix::init_bare(plain.path()).unwrap().config_snapshot().string("core.sshCommand").is_some();
        if theirs || std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() {
            return;
        }
        let options = repo.ssh_connect_options().unwrap();
        let command = format!("ssh -o BatchMode=yes -o ConnectTimeout={}", REMOTE_ASK_TIMEOUT.as_secs());
        assert_eq!(options.command.as_deref(), Some(std::ffi::OsStr::new(&command)), "{options:?}");
        assert_eq!(options.kind, Some(gix::protocol::transport::client::blocking_io::ssh::ProgramKind::Ssh));
    }

    /// Credentials in a URL are hidden wherever cactup shows it, as given
    /// and as another layer may quote it: a password, a token given as the
    /// user name, a query, in the forms the HTTP client re-encodes them in
    /// too; an ssh user name, and a URL without any, are shown as they are.
    #[test]
    fn credentials_in_a_url_are_hidden() {
        let url = "https://max:s%40cret@example.org/r.git";
        assert_eq!(redacted(url), "https://***@example.org/r.git");
        let said = "error sending request for url (https://max:s%40cret@example.org/r.git/info/refs), \
                    or https://max:s@cret@example.org/r.git";
        let scrubbed = scrub(said, url);
        assert!(!scrubbed.contains("cret"), "{scrubbed}");
        assert!(scrubbed.contains("https://***@example.org/r.git/info/refs"), "{scrubbed}");
        let token = "https://ghp_TOKEN@github.com/o/r.git";
        assert_eq!(redacted(token), "https://***@github.com/o/r.git");
        let scrubbed = scrub("Failed: https://ghp_TOKEN@github.com/o/r.git/info/refs said no; user ghp_TOKEN@github.com", token);
        assert!(!scrubbed.contains("ghp_TOKEN"), "{scrubbed}");
        let query = "https://gitlab.com/o/r.git?private_token=QTOKEN";
        assert!(!redacted(query).contains("QTOKEN"));
        assert!(!scrub("GET /o/r.git/info/refs?private_token=QTOKEN failed", query).contains("QTOKEN"));
        // As the HTTP client re-encodes them.
        let at = "https://me:p@ss@example.org/r.git";
        let said = "error sending request for url (https://me:p%40ss@example.org/r.git/info/refs): me:p%40ss@";
        assert_eq!(scrub(said, at), "error sending request for url (https://***@example.org/r.git/info/refs): ***@");
        let quoted = "https://example.org/f.h5?token=a\"b c";
        let said = "error sending request for url (https://example.org/f.h5?token=a%22b%20c)";
        assert_eq!(scrub(said, quoted), "error sending request for url (https://example.org/f.h5?***)");
        let ssh = "ssh://git:pa%20ss@example.org/r.git";
        assert_eq!(scrub("ssh://git:pa ss@example.org/r.git", ssh), "ssh://git:***@example.org/r.git");
        for plain in ["/tmp/up", "git://127.0.0.1:9/r.git", "git@github.com:max/r.git", "ssh://git@github.com/max/r"] {
            assert_eq!(redacted(plain), plain);
            assert_eq!(scrub(&format!("x {plain} y"), plain), format!("x {plain} y"));
        }
    }

    #[test]
    fn url_normalization_tolerates_cosmetics() {
        assert_eq!(normalize_url("https://x.org/repo.git"), normalize_url("https://x.org/repo"));
        assert_eq!(normalize_url("https://x.org/repo/"), normalize_url("https://x.org/repo"));
        assert_ne!(normalize_url("https://x.org/repo"), normalize_url("https://x.org/other"));
    }

    /// The fork-adoption workflow: a thornlist re-pointing a repo at an
    /// `ssh://` fork of the same project must not read as a different repo
    /// just because of URL spelling (scheme, userinfo, port, `.git`, trailing
    /// slash, host case all vary across the forms people paste).
    #[test]
    fn url_normalization_treats_scp_and_url_forms_as_the_same_repo() {
        let scp = normalize_url("git@github.com:max-morris/SpacetimeX.git");
        let https = normalize_url("https://github.com/max-morris/SpacetimeX");
        let ssh_with_port = normalize_url("ssh://git@github.com:22/max-morris/SpacetimeX/");
        let https_upper_host = normalize_url("https://GitHub.com/max-morris/SpacetimeX.git");
        assert_eq!(scp, https);
        assert_eq!(https, ssh_with_port);
        assert_eq!(ssh_with_port, https_upper_host);

        // Different owner is a genuinely different repo, not a spelling
        // variant — the path is compared verbatim past the host.
        assert_ne!(
            normalize_url("https://github.com/max-morris/SpacetimeX"),
            normalize_url("https://github.com/EinsteinToolkit/SpacetimeX"),
        );

        // Path case is left alone (only the host is lowercased): some forges
        // have case-sensitive repo/owner names, so folding case here could
        // conflate two distinct repos.
        assert_ne!(normalize_url("https://x.org/repo"), normalize_url("https://x.org/Repo"));

        // Local paths compare by path alone, with no host to normalize.
        assert_eq!(normalize_url("/srv/mirrors/repo.git"), normalize_url("/srv/mirrors/repo"));

        assert_eq!(normalize_url(""), "");
    }

    #[test]
    fn probe_absent_and_non_repo() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert!(matches!(probe(&missing, "u", "b").state, RepoState::Absent));

        // An existing plain directory is not silently "clean".
        let plain = dir.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert!(matches!(
            probe(&plain, "u", "b").state,
            RepoState::Dirty(DirtyReason::Unknown(_))
        ));
    }

    /// A repo that is both retargeted (thornlist wants a different origin)
    /// and locally edited must report the edit — the refetch backup pass
    /// needs `modified` to save it before a forced refetch clobbers the
    /// worktree. Before this fix `probe_inner` returned on the URL mismatch
    /// before ever walking the worktree, so `modified` was always empty.
    #[test]
    fn remote_url_changed_carries_modified_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        testrepo::init(&dir);
        testrepo::commit_file(&dir, "thorn.cc", "int a;\n");
        set_origin_url(&dir, "https://old.example.com/owner/repo.git").unwrap();
        std::fs::write(dir.join("thorn.cc"), "int a; int b;\n").unwrap();

        let probe = probe(&dir, "https://new.example.com/owner/repo.git", "");
        match probe.state {
            RepoState::Dirty(DirtyReason::RemoteUrlChanged { on_disk, wanted, modified }) => {
                assert_eq!(on_disk, "https://old.example.com/owner/repo.git");
                assert_eq!(wanted, "https://new.example.com/owner/repo.git");
                assert_eq!(modified, vec!["thorn.cc".to_owned()]);
            }
            other => panic!("expected RemoteUrlChanged with a modification, got {other:?}"),
        }
    }

    /// The heal path: rewriting `origin` persists, is visible to a fresh
    /// `gix::open`, and setting it twice never leaves a duplicate `url` key
    /// behind (which would otherwise make the "current" URL ambiguous to
    /// every other git-aware tool reading the same config).
    #[test]
    fn set_origin_url_persists_and_does_not_duplicate() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        testrepo::init(&dir);

        set_origin_url(&dir, "https://first.example.com/a/b.git").unwrap();
        let repo = gix::open(&dir).expect("reopen after first set_origin_url");
        let url = repo
            .find_remote("origin")
            .expect("origin exists after set_origin_url")
            .url(Direction::Fetch)
            .expect("origin has a fetch url")
            .to_bstring()
            .to_string();
        assert_eq!(url, "https://first.example.com/a/b.git");

        set_origin_url(&dir, "https://second.example.com/c/d.git").unwrap();
        let repo = gix::open(&dir).expect("reopen after second set_origin_url");
        let url = repo
            .find_remote("origin")
            .expect("origin exists after second set_origin_url")
            .url(Direction::Fetch)
            .expect("origin has a fetch url")
            .to_bstring()
            .to_string();
        assert_eq!(url, "https://second.example.com/c/d.git");

        // No duplicate `url` line left behind by the first write.
        let config_text = std::fs::read_to_string(dir.join(".git/config")).unwrap();
        assert_eq!(
            config_text.matches("url =").count(),
            1,
            "expected exactly one url entry, got:\n{config_text}"
        );
        assert!(!config_text.contains("first.example.com"));
    }
}


#[cfg(test)]
mod source_state_tests {
    use super::*;

    /// The user's edit-in-place workflow: change a thorn's source, rebuild.
    /// The commit never moves, so only the worktree half of the state string
    /// can carry the change.
    #[test]
    fn source_state_tracks_edits_without_a_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cactusbase");
        testrepo::init(&dir);
        testrepo::commit_file(&dir, "thorn.cc", "int a;\n");

        let clean = source_state(&dir).unwrap();
        assert!(!clean.contains('+'), "a fresh checkout is clean: {clean}");
        assert_eq!(source_state(&dir).unwrap(), clean, "reading twice must not drift");

        // Edit the tracked file: same commit, different worktree.
        std::fs::write(dir.join("thorn.cc"), "int a; int b;\n").unwrap();
        let edited = source_state(&dir).unwrap();
        assert_ne!(edited, clean, "a local edit must change the state");
        assert!(edited.starts_with(&clean), "the commit half must be unchanged: {edited}");
        assert!(edited.contains("1mod@"), "one modified file: {edited}");

        // Reverting the content restores the clean state.
        std::fs::write(dir.join("thorn.cc"), "int a;\n").unwrap();
        assert_eq!(source_state(&dir).unwrap(), clean, "reverting must read as clean again");

        // An untracked file is NOT a source change: the Einstein Toolkit test
        // harness leaves output inside the source tree.
        std::fs::write(dir.join("test_output.log"), "noise").unwrap();
        assert_eq!(source_state(&dir).unwrap(), clean, "untracked output must not count");

        // A new commit moves the commit half.
        testrepo::commit(&dir, "more");
        assert_ne!(source_state(&dir).unwrap(), clean);
    }

    /// A symbolic copy's repo is links to the source's files, with a `.git`
    /// of its own that borrows the source's objects: it reads as the source
    /// does, a link counting as the file it resolves to, and an edit made in
    /// the copy (a link become a file) is still an edit. Reified, it reads
    /// the same with objects of its own.
    #[test]
    fn a_symbolic_copy_reads_as_its_source() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        testrepo::init(&a);
        testrepo::commit_file(&a, "thorn.cc", "int a;\n");
        let stop = std::sync::atomic::AtomicBool::new(false);
        crate::treecopy::Copier::new(&root, &root, &stop, &|| ())
            .copy(&a, &b, crate::treecopy::Mode::Link)
            .unwrap();
        assert!(std::fs::symlink_metadata(b.join("thorn.cc")).unwrap().file_type().is_symlink());
        assert!(std::fs::symlink_metadata(b.join(".git/HEAD")).unwrap().is_file());
        assert!(b.join(".git/objects/info/alternates").is_file());

        let clean = source_state(&a).unwrap();
        assert_eq!(source_state(&b).unwrap(), clean);
        assert!(source_diff(&b).unwrap().untracked.is_empty());
        let probe = probe(&b, "", "");
        assert!(!matches!(probe.state, RepoState::Dirty(DirtyReason::WorktreeModified(_))), "{:?}", probe.state);

        // The copy's own edit, made the way copy-on-write makes it.
        crate::cow::Cow::linked_to(Some(a.clone())).reify_quietly(&b.join("thorn.cc")).unwrap();
        assert_eq!(source_state(&b).unwrap(), clean, "a reified file with the same content is unchanged");
        std::fs::write(b.join("thorn.cc"), "int b;\n").unwrap();
        assert_eq!(source_diff(&b).unwrap().modified, ["thorn.cc"]);
        assert_eq!(std::fs::read_to_string(a.join("thorn.cc")).unwrap(), "int a;\n");
        assert_eq!(local_edits(&b, &["thorn.cc".to_owned()]), ["thorn.cc"]);

        // A link whose file differs from the commit is an edit as well.
        std::fs::remove_file(b.join("thorn.cc")).unwrap();
        std::fs::write(root.join("other.cc"), "int c;\n").unwrap();
        std::os::unix::fs::symlink(root.join("other.cc"), b.join("thorn.cc")).unwrap();
        assert_eq!(source_diff(&b).unwrap().modified, ["thorn.cc"]);
        std::fs::write(root.join("other.cc"), "int a;\n").unwrap();
        assert!(source_diff(&b).unwrap().modified.is_empty(), "the same content through another link");
        assert!(local_edits(&b, &["thorn.cc".to_owned()]).is_empty());

        // Reified whole: the objects are its own, and nothing else changed.
        let reified = crate::cow::Cow::linked_to(Some(a.clone())).reify_quietly(&b).unwrap();
        assert!(reified.copied > 0);
        assert!(!b.join(".git/objects/info/alternates").exists());
        assert_eq!(source_state(&b).unwrap(), clean);
        std::fs::remove_dir_all(&a).unwrap();
        assert_eq!(source_state(&b).unwrap(), clean, "the copy no longer needs its source");
    }

    /// What a refetch does to a symbolic copy's repo needs no copy-on-write
    /// of its own: the checkout replaces each file it changes with a file of
    /// the copy's own and leaves the others links, its new objects land in
    /// the copy's store, and the source is untouched.
    #[test]
    fn a_checkout_in_a_symbolic_copy_writes_only_its_own_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        testrepo::init(&a);
        testrepo::commit_file(&a, "thorn.cc", "int a;\n");
        let two = testrepo::commit_tree(&a, &[("keep.cc", "same\n", false), ("thorn.cc", "int b;\n", false)]);
        let three = testrepo::commit_tree(&a, &[("keep.cc", "same\n", false), ("thorn.cc", "int c;\n", false)]);
        let mut progress = prodash::tree::Root::new().add_child("test checkout");
        pin(&a, None, two, false, &[], &mut progress).unwrap();
        // As a fetch leaves it: what the index says is known to be on disk.
        assert!(matches!(settle_index(&a).unwrap(), Settled::Rewritten | Settled::Clean));
        let stop = std::sync::atomic::AtomicBool::new(false);
        crate::treecopy::Copier::new(&root, &root, &stop, &|| ())
            .copy(&a, &b, crate::treecopy::Mode::Link)
            .unwrap();
        let is_link = |p: &Path| std::fs::symlink_metadata(p).unwrap().file_type().is_symlink();

        pin(&b, None, three, false, &[], &mut progress).unwrap();
        assert_eq!(head_of(&b).unwrap().1, three);
        assert!(!is_link(&b.join("thorn.cc")));
        assert_eq!(std::fs::read_to_string(b.join("thorn.cc")).unwrap(), "int c;\n");
        assert!(is_link(&b.join("keep.cc")), "an unchanged file stays a link");
        assert!(source_diff(&b).unwrap().modified.is_empty());

        assert_eq!(head_of(&a).unwrap().1, two);
        assert_eq!(std::fs::read_to_string(a.join("thorn.cc")).unwrap(), "int b;\n");
        assert!(source_diff(&a).unwrap().modified.is_empty());
    }
}

#[cfg(test)]
mod align_tests {
    use super::*;
    use std::path::PathBuf;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::time::{Duration, SystemTime};

    /// An upstream with `files`, cloned into `<tmp>/clone`; returns the
    /// upstream dir, the clone dir and the branch.
    /// Ctrl-C in the middle of a clone's checkout: a clone made in a
    /// directory that was absent goes (a later fetch clones it again, rather
    /// than finding "local modifications"), a branch clone and a pinned one
    /// alike; a directory that held anything stays. The flag is the
    /// process's: run in a child.
    #[test]
    fn an_interrupted_checkout_takes_away_only_a_clone_it_made() {
        let name = "fetch::git::align_tests::an_interrupted_checkout_takes_away_only_a_clone_it_made";
        if std::env::var_os("CACTUP_TEST_INTERRUPT_CHILD").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([name, "--exact", "--test-threads=1"])
                .env("CACTUP_TEST_INTERRUPT_CHILD", "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        use std::sync::atomic::Ordering;
        fn interrupt() {
            gix::interrupt::IS_INTERRUPTED.store(true, Ordering::SeqCst);
        }
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream");
        testrepo::init(&upstream);
        testrepo::commit_tree(&upstream, &[("a", "alpha\n", false), ("b", "beta\n", false)]);
        let (branch, commit) = head_of(&upstream).unwrap();
        let url = upstream.to_string_lossy().into_owned();
        let mut progress = prodash::tree::Root::new().add_child("test clone");
        BEFORE_CHECKOUT.with(|hook| hook.set(Some(interrupt)));

        let fresh = tmp.path().join("fresh");
        let err = clone(&url, Some(&branch), &fresh, &mut progress).unwrap_err();
        assert!(format!("{err:#}").contains("Interrupted"), "{err:#}");
        assert!(!fresh.exists(), "a branch clone it made goes");

        gix::interrupt::IS_INTERRUPTED.store(false, Ordering::SeqCst);
        let pinned = tmp.path().join("pinned");
        let err = clone_pinned(&url, None, commit, &pinned, &[], &mut progress).unwrap_err();
        assert!(format!("{err:#}").contains("Interrupted"), "{err:#}");
        assert!(!pinned.exists(), "a pinned clone it made goes");

        for clone_it in [true, false] {
            gix::interrupt::IS_INTERRUPTED.store(false, Ordering::SeqCst);
            let old = tmp.path().join(format!("old-{clone_it}"));
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("mine"), "x").unwrap();
            let failed = match clone_it {
                true => clone(&url, Some(&branch), &old, &mut progress).is_err(),
                false => clone_pinned(&url, None, commit, &old, &[], &mut progress).is_err(),
            };
            assert!(failed);
            assert_eq!(std::fs::read_to_string(old.join("mine")).unwrap(), "x", "a directory with anything in it stays");
        }
    }

    fn upstream_and_clone(tmp: &Path, files: &[(&str, &str, bool)]) -> (PathBuf, PathBuf, String) {
        let upstream = tmp.join("upstream");
        testrepo::init(&upstream);
        testrepo::commit_tree(&upstream, files);
        let (branch, _) = head_of(&upstream).unwrap();
        let clone_dir = tmp.join("clone");
        let mut progress = prodash::tree::Root::new().add_child("test clone");
        clone(&upstream.to_string_lossy(), Some(&branch), &clone_dir, &mut progress).unwrap();
        // Tests that commit inside the clone need an identity of its own, as
        // `testrepo::init` gives the upstream: the ambient user config must
        // not leak in (and CI runners have none).
        let config = clone_dir.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("\n[user]\n\tname = cactup-test\n\temail = test@invalid\n");
        std::fs::write(&config, text).unwrap();
        (upstream, clone_dir, branch)
    }

    /// An upstream of three commits whose middle one carries a track-style
    /// tag, and a depth-1 clone of its tip. The first commit — returned — is
    /// in the tag's history but no ref points at it, so a server that only
    /// grants advertised wants will not send it by id.
    fn tagged_upstream_and_clone(tmp: &Path) -> (PathBuf, PathBuf, ObjectId) {
        let (upstream, clone_dir, _) = upstream_and_clone(tmp, &[("v", "1\n", false)]);
        let old = head_of(&upstream).unwrap().1;
        let tagged = testrepo::commit_tree(&upstream, &[("v", "2\n", false)]);
        let repo = gix::open(&upstream).unwrap();
        repo.reference("refs/tags/mp/v1.0.0", tagged, PreviousValue::Any, "tag").unwrap();
        testrepo::commit_tree(&upstream, &[("v", "3\n", false)]);
        // Re-clone so the clone's tip is the new commit, not `old`.
        std::fs::remove_dir_all(&clone_dir).unwrap();
        let (branch, _) = head_of(&upstream).unwrap();
        let mut progress = prodash::tree::Root::new().add_child("test clone");
        clone(&upstream.to_string_lossy(), Some(&branch), &clone_dir, &mut progress).unwrap();
        assert!(!has_commit(&gix::open(&clone_dir).unwrap(), old), "fixture: the old commit is not fetched yet");
        (upstream, clone_dir, old)
    }

    /// A server that refuses a want for an object it did not advertise (git
    /// protocol v0 without `allowAnySHA1InWant`) still yields the pin: it is
    /// fetched through the tag named in `!REPO_BRANCH`.
    #[test]
    fn pin_falls_back_to_the_named_tag_when_the_server_refuses_the_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, clone_dir, old) = tagged_upstream_and_clone(tmp.path());
        let config = clone_dir.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("\n[protocol]\n\tversion = 0\n");
        std::fs::write(&config, text).unwrap();
        let mut progress = prodash::tree::Root::new().add_child("test pin");
        let by_id = fetch_refspec(&gix::open(&clone_dir).unwrap(), &format!("+{old}:{PIN_REF}"), depth_one(), &mut progress);
        assert!(by_id.is_err(), "fixture: the server must refuse the commit by id, or the fallback is not exercised");

        assert_eq!(pin(&clone_dir, Some("mp/v1.0.0"), old, false, &[], &mut progress).unwrap(), old);
        assert_eq!(head_of(&clone_dir).unwrap(), (DETACHED.to_owned(), old));
        assert_eq!(std::fs::read_to_string(clone_dir.join("v")).unwrap(), "1\n");
        let repo = gix::open(&clone_dir).unwrap();
        assert!(repo.try_find_reference(PIN_REF).unwrap().is_none(), "the parking ref is cleaned up");
        // Clean, detached, at the pin.
        assert!(matches!(probe(&clone_dir, &repo_url(&clone_dir), "").state, RepoState::Detached { head } if head == old));
    }

    /// A commit the remote does not have fails the pin with a message naming
    /// it, and a pinned clone that failed leaves no directory behind.
    #[test]
    fn a_pin_the_remote_lacks_fails_and_leaves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (upstream, _, old) = tagged_upstream_and_clone(tmp.path());
        let url = upstream.to_string_lossy().into_owned();
        let bogus = ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
        let mut progress = prodash::tree::Root::new().add_child("test clone");

        let dest = tmp.path().join("pinned-bogus");
        let err = format!("{:#}", clone_pinned(&url, Some("mp/v1.0.0"), bogus, &dest, &[], &mut progress).unwrap_err());
        assert!(err.contains("is not in the history of mp/v1.0.0"), "{err}");
        assert!(!dest.exists(), "a failed pinned clone leaves nothing behind");

        let err = format!("{:#}", clone_pinned(&url, None, bogus, &dest, &[], &mut progress).unwrap_err());
        assert!(err.contains("no !REPO_BRANCH"), "{err}");
        assert!(!dest.exists());

        // And the real tagged commit clones, detached, with origin set up.
        let dest = tmp.path().join("pinned");
        assert_eq!(clone_pinned(&url, Some("mp/v1.0.0"), old, &dest, &[], &mut progress).unwrap(), old);
        assert_eq!(head_of(&dest).unwrap(), (DETACHED.to_owned(), old));
        assert!(matches!(probe(&dest, &url, "").state, RepoState::Detached { head } if head == old));
    }

    fn repo_url(dir: &Path) -> String {
        let repo = gix::open(dir).unwrap();
        let remote = repo.find_remote("origin").unwrap();
        remote.url(Direction::Fetch).unwrap().to_bstring().to_string()
    }

    fn align_now(dir: &Path, branch: &str, force: bool) -> ObjectId {
        let mut progress = prodash::tree::Root::new().add_child("test align");
        align(dir, branch, None, force, &mut progress).unwrap()
    }

    /// (mtime, inode) — a rewrite moves the first, a replace the second.
    fn identity(path: &Path) -> (SystemTime, u64) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        (meta.modified().unwrap(), meta.ino())
    }

    fn set_mtime(path: &Path, when: SystemTime) {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    }

    /// Back-date every worktree file a few seconds (and re-record the index),
    /// so a later rewrite is visible in the mtime regardless of timestamp
    /// granularity.
    fn backdate(dir: &Path, names: &[&str]) {
        let past = SystemTime::now() - Duration::from_secs(30);
        for name in names {
            set_mtime(&dir.join(name), past);
        }
        let repo = gix::open(dir).unwrap();
        let mut index = repo.open_index().unwrap();
        for (entry, path) in index.entries_mut_with_paths() {
            let file = dir.join(path.to_str_lossy().as_ref());
            let meta = gix::index::fs::Metadata::from_path_no_follow(&file).unwrap();
            entry.stat = gix::index::entry::Stat::from_fs(&meta).unwrap();
        }
        index.write(Default::default()).unwrap();
    }

    #[test]
    fn align_at_the_tip_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let files = [("a", "alpha\n", false), ("b", "beta\n", false)];
        let (_, dir, branch) = upstream_and_clone(tmp.path(), &files);
        backdate(&dir, &["a", "b"]);
        let identities = || ["a", "b", ".git/index"].map(|name| identity(&dir.join(name)));
        let before = identities();
        let (_, head) = head_of(&dir).unwrap();
        assert_eq!(align_now(&dir, &branch, false), head);
        let after = identities();
        assert_eq!(before, after, "an up-to-date repo must not be touched");
    }

    #[test]
    fn align_rewrites_only_what_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let (upstream, dir, branch) = upstream_and_clone(
            tmp.path(),
            &[("a", "alpha\n", false), ("b", "beta\n", false), ("c", "gamma\n", false)],
        );
        backdate(&dir, &["a", "b", "c"]);
        let a_before = identity(&dir.join("a"));
        // Upstream: `b`'s content changes, `c` becomes executable, `a` stays.
        let changed = [("a", "alpha\n", false), ("b", "BETA\n", false), ("c", "gamma\n", true)];
        let tip = testrepo::commit_tree(&upstream, &changed);
        assert_eq!(align_now(&dir, &branch, false), tip);
        assert_eq!(identity(&dir.join("a")), a_before, "an unchanged file must be left alone");
        assert_eq!(std::fs::read_to_string(dir.join("b")).unwrap(), "BETA\n");
        assert_ne!(std::fs::metadata(dir.join("c")).unwrap().permissions().mode() & 0o111, 0);
        assert_clean_by_stat(&dir, tip);

        // And back: gix never clears an executable bit itself, so 755 → 644
        // is align's own chmod — after which the recorded stat (ctime
        // included) must still match the file.
        let back = [("a", "alpha\n", false), ("b", "BETA\n", false), ("c", "gamma\n", false)];
        let tip = testrepo::commit_tree(&upstream, &back);
        assert_eq!(align_now(&dir, &branch, false), tip);
        assert_eq!(std::fs::metadata(dir.join("c")).unwrap().permissions().mode() & 0o111, 0);
        assert_clean_by_stat(&dir, tip);
    }

    /// Status walks are read-only (the index is never written back) and list
    /// untracked files only when asked; skipping that walk changes nothing
    /// about the tracked changes reported.
    #[test]
    fn status_walks_are_read_only_and_skip_the_untracked_walk_on_request() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, _) = upstream_and_clone(tmp.path(), &[("a", "alpha\n", false)]);
        std::fs::write(dir.join("output.log"), "test output\n").unwrap();
        let index_before = identity(&dir.join(".git/index"));
        let repo = gix::open(&dir).unwrap();

        let (modified, untracked) = status_paths(&repo, Untracked::List).unwrap();
        assert!(modified.is_empty());
        assert_eq!(untracked, ["output.log"]);
        let (modified, untracked) = status_paths(&repo, Untracked::Skip).unwrap();
        assert!(modified.is_empty() && untracked.is_empty());
        // `delta` still sees untracked files; the state string never did.
        assert_eq!(source_diff(&dir).unwrap().untracked, ["output.log"]);
        let (_, head) = head_of(&dir).unwrap();
        assert_eq!(source_state(&dir).unwrap(), head.to_string());
        // Inside a fan-out (two items: one would not be one), too.
        let dirs = [dir.clone(), dir.clone()];
        let states = crate::par::parallel_map(&dirs, |d| source_state(d).unwrap()).unwrap();
        assert_eq!(states, [head.to_string(), head.to_string()]);

        assert_eq!(identity(&dir.join(".git/index")), index_before, "status must not write the index");

        // A dirty repo: an edited file, a deleted one, a new untracked one.
        // Both walks report the same tracked changes.
        let files = [("a", "alpha\n", false), ("b", "beta\n", false), ("c", "gamma\n", false)];
        let tmp2 = tempfile::tempdir().unwrap();
        let (_, dirty, _) = upstream_and_clone(tmp2.path(), &files);
        std::fs::write(dirty.join("a"), "edited\n").unwrap();
        std::fs::remove_file(dirty.join("b")).unwrap();
        std::fs::write(dirty.join("b-renamed"), "beta\n").unwrap();
        let repo = gix::open(&dirty).unwrap();
        let (listed, untracked) = status_paths(&repo, Untracked::List).unwrap();
        let (skipped, _) = status_paths(&repo, Untracked::Skip).unwrap();
        assert_eq!(listed, ["a", "b"]);
        assert_eq!(untracked, ["b-renamed"]);
        assert_eq!(skipped, listed);
    }

    /// Set from the start, so every interruptible step sees Ctrl-C at once —
    /// without touching the process-wide flag the other tests share.
    static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    /// A status walk under a set interrupt flag fails instead of returning a
    /// list that would read as "nothing else changed". (Whether gix itself
    /// stops early is gix's business; this pins cactup's verdict.)
    #[test]
    fn an_interrupted_status_walk_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, _) = upstream_and_clone(tmp.path(), &[("a", "alpha\n", false)]);
        std::fs::write(dir.join("a"), "edited\n").unwrap();
        let repo = gix::open(&dir).unwrap();
        let err = status_paths_until(&repo, Untracked::List, &INTERRUPTED).unwrap_err();
        assert_eq!(err.to_string(), "Interrupted");
    }

    /// A checkout cut short by Ctrl-C (gix returns `Ok` for it) is reported
    /// as interrupted and leaves the old index, so under the moved HEAD the
    /// repo reads as modified; the forced refetch the message suggests then
    /// finishes it — including deleting the file the new tree dropped, which
    /// it can only find in that old index.
    #[test]
    fn an_interrupted_checkout_fails_and_a_forced_one_finishes_it() {
        static NOT_INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let tmp = tempfile::tempdir().unwrap();
        let files = [("a", "alpha\n", false), ("gone", "x\n", false)];
        let (_, dir, _) = upstream_and_clone(tmp.path(), &files);
        let repo = gix::open(&dir).unwrap();
        // A new commit straight into the clone, moving HEAD the way align's
        // ref edit does before it checks out: `a` changes, `gone` is dropped,
        // `b` is new.
        let mut tree = gix::objs::Tree::empty();
        for (name, content) in [("a", "ALPHA\n"), ("b", "beta\n")] {
            let oid = repo.write_blob(content.as_bytes()).unwrap().detach();
            let mode = gix::objs::tree::EntryKind::Blob.into();
            tree.entries.push(gix::objs::tree::Entry { mode, filename: name.into(), oid });
        }
        let tree_id = repo.write_object(&tree).unwrap().detach();
        let parent = repo.head_id().unwrap().detach();
        let tip = repo.commit("HEAD", "new tree", tree_id, [parent]).unwrap().detach();
        let paths_of = |index: &gix::index::File| -> Vec<BString> {
            index.entries().iter().map(|e| e.path(index).to_owned()).collect()
        };
        let old = repo.open_index().unwrap();
        let old_paths = paths_of(&old);
        let index_before = identity(&dir.join(".git/index"));
        let mut progress = prodash::tree::Root::new().add_child("test checkout");

        let err = check_out_tree(&repo, tree_id, Some(&old), &old_paths, &mut progress, &INTERRUPTED)
            .unwrap_err();
        assert!(err.to_string().starts_with(INTERRUPTED_CHECKOUT), "{err}");
        // Nothing checked out, nothing swept, the index untouched…
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "alpha\n");
        assert!(dir.join("gone").exists() && !dir.join("b").exists());
        assert_eq!(identity(&dir.join(".git/index")), index_before);
        // …so under the new HEAD the repo reads as modified.
        assert!(source_state(&dir).unwrap().contains("mod@"));

        // The forced recovery: full checkout, sweeping by the old index.
        let repo = gix::open(&dir).unwrap();
        let old_paths = paths_of(&repo.open_index().unwrap());
        check_out_tree(&repo, tree_id, None, &old_paths, &mut progress, &NOT_INTERRUPTED).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "ALPHA\n");
        assert!(dir.join("b").exists());
        assert!(!dir.join("gone").exists(), "the dropped file must be swept");
        assert_eq!(source_state(&dir).unwrap(), tip.to_string());
    }

    /// What an align cut short by Ctrl-C leaves behind — the branch moved
    /// with align's reflog message, the checkout only partly done, the old
    /// index — probes as an unfinished checkout with nothing to back up. A
    /// real edit on top makes it ordinary local modifications again, and only
    /// that edit needs backing up.
    #[test]
    fn an_interrupted_align_probes_as_an_unfinished_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let files = [("a", "alpha\n", false), ("b", "beta\n", false)];
        let (upstream, dir, branch) = upstream_and_clone(tmp.path(), &files);
        let url = upstream.to_string_lossy().into_owned();
        let repo = gix::open(&dir).unwrap();
        // The new tip: `a` and `b` both change.
        let mut tree = gix::objs::Tree::empty();
        for (name, content) in [("a", "ALPHA\n"), ("b", "BETA\n")] {
            let oid = repo.write_blob(content.as_bytes()).unwrap().detach();
            let mode = gix::objs::tree::EntryKind::Blob.into();
            tree.entries.push(gix::objs::tree::Entry { mode, filename: name.into(), oid });
        }
        let tree_id = repo.write_object(&tree).unwrap().detach();
        let parent = repo.head_id().unwrap().detach();
        let tip = repo.new_commit("tip", tree_id, [parent]).unwrap().id;
        // What align does before its checkout: the marker, then the ref move.
        write_align_marker(&repo, Some(parent), tip).unwrap();
        let branch_ref = format!("refs/heads/{branch}");
        let any = gix::refs::transaction::PreviousValue::Any;
        repo.reference(branch_ref.as_str(), tip, any, ALIGN_REFLOG_MESSAGE).unwrap();
        // The checkout got as far as `a`, then Ctrl-C.
        std::fs::write(dir.join("a"), "ALPHA\n").unwrap();

        let probe = probe(&dir, &url, &branch);
        let RepoState::Dirty(DirtyReason::UnfinishedCheckout(paths)) = &probe.state else {
            panic!("expected an unfinished checkout, got {:?}", probe.state);
        };
        assert!(local_edits(&dir, paths).is_empty(), "nothing of the user's is there");

        // A real edit on top: ordinary modifications, and just that file.
        std::fs::write(dir.join("b"), "my edit\n").unwrap();
        let probe = super::probe(&dir, &url, &branch);
        let RepoState::Dirty(DirtyReason::WorktreeModified(paths)) = &probe.state else {
            panic!("expected local modifications, got {:?}", probe.state);
        };
        assert_eq!(local_edits(&dir, paths), ["b"]);
    }

    /// After an align that finished, nothing is "interrupted": a user who
    /// restores a file's pre-update version, or only changes its mode, has
    /// made a local edit that a forced refetch must back up first.
    #[test]
    fn after_a_completed_align_old_content_and_mode_changes_are_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let files = [("a", "alpha\n", false), ("b", "beta\n", false)];
        let (upstream, dir, branch) = upstream_and_clone(tmp.path(), &files);
        let url = upstream.to_string_lossy().into_owned();
        testrepo::commit_tree(&upstream, &[("a", "ALPHA\n", false), ("b", "beta\n", false)]);
        align_now(&dir, &branch, false);
        assert!(!dir.join(".git/cactup-align").exists(), "a finished align leaves no marker");

        std::fs::write(dir.join("a"), "alpha\n").unwrap(); // back to the old version
        std::fs::set_permissions(dir.join("b"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let probe = probe(&dir, &url, &branch);
        let RepoState::Dirty(DirtyReason::WorktreeModified(paths)) = &probe.state else {
            panic!("expected local modifications, got {:?}", probe.state);
        };
        assert_eq!(local_edits(&dir, paths), ["a", "b"]);
    }

    /// `source_state` really skips the untracked walk: an unreadable untracked
    /// directory breaks the walk (`source_diff` fails) but not the state.
    #[test]
    fn source_state_does_not_walk_untracked_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, _) = upstream_and_clone(tmp.path(), &[("a", "alpha\n", false)]);
        let locked = dir.join("unreadable");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("x"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            // Running as root: permissions do not bind, nothing to show.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let diff = source_diff(&dir);
        let state = source_state(&dir);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(diff.is_err(), "the untracked walk should trip over the unreadable directory");
        let (_, head) = head_of(&dir).unwrap();
        assert_eq!(state.unwrap(), head.to_string());
    }

    /// The chmod's ctime is re-recorded. (Inside a real align the chmod
    /// usually lands in the same coarse kernel clock tick as the checkout's
    /// write, so only a pause makes a missing re-read visible.)
    #[test]
    fn reconcile_exec_bits_rerecords_the_stat_it_moves() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, _) = upstream_and_clone(tmp.path(), &[("c", "gamma\n", false)]);
        let c = dir.join("c");
        std::fs::set_permissions(&c, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = gix::open(&dir).unwrap();
        let mut index = repo.open_index().unwrap();
        let stat_of = |path: &Path| {
            let meta = gix::index::fs::Metadata::from_path_no_follow(path).unwrap();
            gix::index::entry::Stat::from_fs(&meta).unwrap()
        };
        index.entries_mut()[0].stat = stat_of(&c);
        std::thread::sleep(Duration::from_millis(50));
        reconcile_exec_bits(&mut index, &dir);
        assert_eq!(std::fs::metadata(&c).unwrap().permissions().mode() & 0o111, 0);
        assert_eq!(index.entries()[0].stat, stat_of(&c), "the chmod's ctime must be recorded");
    }

    /// The repo reads clean at `tip`, every entry's recorded stat matches its
    /// file exactly (so status never has to hash it), and no skip flag is
    /// left behind.
    fn assert_clean_by_stat(dir: &Path, tip: ObjectId) {
        assert_eq!(source_state(dir).unwrap(), tip.to_string());
        let index = gix::open(dir).unwrap().open_index().unwrap();
        for entry in index.entries() {
            let file = dir.join(entry.path(&index).to_str_lossy().as_ref());
            let meta = gix::index::fs::Metadata::from_path_no_follow(&file).unwrap();
            let on_disk = gix::index::entry::Stat::from_fs(&meta).unwrap();
            assert_eq!(entry.stat, on_disk, "{} has a stale stat", file.display());
            assert!(!entry.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE));
        }
    }

    /// The forced path (a backed-up dirty repo, or a repointed one) keeps
    /// the full overwrite: it is what discards the local edit.
    #[test]
    fn forced_align_at_the_tip_restores_a_modified_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, branch) = upstream_and_clone(tmp.path(), &[("a", "alpha\n", false)]);
        std::fs::write(dir.join("a"), "local edit\n").unwrap();
        align_now(&dir, &branch, true);
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "alpha\n");
    }

    /// Make `dir`'s index racy: its mtime set to the newest entry's second.
    fn make_racy(dir: &Path) {
        let index = gix::open(dir).unwrap().open_index().unwrap();
        let newest = index.entries().iter().map(|e| e.stat.mtime.secs).max().unwrap();
        set_mtime(&dir.join(".git/index"), SystemTime::UNIX_EPOCH + Duration::from_secs(newest.into()));
    }

    fn racy_entries(dir: &Path) -> usize {
        let index = gix::open(dir).unwrap().open_index().unwrap();
        index.entries().iter().filter(|e| is_racy_in(e, &index)).count()
    }

    #[test]
    fn settle_rewrites_a_racy_index_and_status_stops_hashing() {
        let tmp = tempfile::tempdir().unwrap();
        let files = [("a", "alpha\n", false), ("b", "beta\n", false)];
        let (_, dir, _) = upstream_and_clone(tmp.path(), &files);
        make_racy(&dir);
        assert_eq!(racy_entries(&dir), 2);
        assert_eq!(settle_index(&dir).unwrap(), Settled::Rewritten);
        assert_eq!(racy_entries(&dir), 0);
        let (_, head) = head_of(&dir).unwrap();
        assert_eq!(source_state(&dir).unwrap(), head.to_string());
        // Settled once, it stays settled.
        assert_eq!(settle_index(&dir).unwrap(), Settled::Clean);
    }

    #[test]
    fn settle_leaves_an_index_alone_unless_it_can_vouch_for_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, _) = upstream_and_clone(tmp.path(), &[("a", "alpha\n", false)]);
        let index_path = dir.join(".git/index");

        // Not racy: nothing written.
        set_mtime(&index_path, SystemTime::now() + Duration::from_secs(60));
        let before = identity(&index_path);
        assert_eq!(settle_index(&dir).unwrap(), Settled::Clean);
        assert_eq!(identity(&index_path), before);

        // Racy, but the file's content no longer matches its entry.
        make_racy(&dir);
        std::fs::write(dir.join("a"), "ALPHA\n").unwrap();
        let before = identity(&index_path);
        assert_eq!(settle_index(&dir).unwrap(), Settled::Left);
        assert_eq!(identity(&index_path), before);
        std::fs::write(dir.join("a"), "alpha\n").unwrap();

        // Racy, but git holds the index lock.
        std::fs::write(dir.join(".git/index.lock"), "").unwrap();
        assert_eq!(settle_index(&dir).unwrap(), Settled::Left);
        assert_eq!(identity(&index_path), before);
        assert!(dir.join(".git/index.lock").exists(), "someone else's lock must survive");
        std::fs::remove_file(dir.join(".git/index.lock")).unwrap();
    }

    #[test]
    fn settle_ignores_future_dated_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, dir, _) = upstream_and_clone(tmp.path(), &[("a", "alpha\n", false)]);
        let repo = gix::open(&dir).unwrap();
        let mut index = repo.open_index().unwrap();
        let future = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() + 3600;
        for entry in index.entries_mut() {
            entry.stat.mtime.secs = future as u32;
        }
        index.write(Default::default()).unwrap();
        let before = identity(&dir.join(".git/index"));
        let started = std::time::Instant::now();
        assert_eq!(settle_index(&dir).unwrap(), Settled::Left);
        assert_eq!(identity(&dir.join(".git/index")), before, "no rewrite can settle a future entry");
        // Recognized up front, not after waiting out seconds for it.
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
    }
}

/// Test-only repo builder: a real on-disk git repo, created with gix so the
/// suite never depends on a `git` binary. Commits carry an empty tree — HEAD
/// movement is what the source-tracking tests need, and an empty tree keeps
/// the helper small.
#[cfg(test)]
mod unshallow_tests {
    use super::*;

    /// A depth-1 clone, on a branch or pinned (detached) at an older commit, gets its whole
    /// history: older commits are there, and HEAD, its branch and the work tree stay put.
    #[test]
    fn a_shallow_clone_gets_its_history_and_stays_where_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream");
        testrepo::init(&upstream);
        let c1 = testrepo::commit_tree(&upstream, &[("a", "1\n", false)]);
        let c2 = testrepo::commit_tree(&upstream, &[("a", "2\n", false)]);
        let c3 = testrepo::commit_tree(&upstream, &[("a", "3\n", false)]);
        let (branch, tip) = head_of(&upstream).unwrap();
        assert_eq!(tip, c3);
        let url = upstream.to_string_lossy().into_owned();
        let mut progress = prodash::tree::Root::new().add_child("test unshallow");

        let on_branch = tmp.path().join("on-branch");
        clone(&url, Some(&branch), &on_branch, &mut progress).unwrap();
        let pinned = tmp.path().join("pinned");
        clone_pinned(&url, None, c2, &pinned, &[], &mut progress).unwrap();
        for (dir, at, older) in [(&on_branch, (branch.clone(), c3), c1), (&pinned, (DETACHED.to_owned(), c2), c1)] {
            let repo = gix::open(dir).unwrap();
            assert!(repo.is_shallow() && !repo.has_object(older), "{}", dir.display());
            unshallow(dir, &mut progress).unwrap_or_else(|e| panic!("{}: {e:#}", dir.display()));
            let repo = gix::open(dir).unwrap();
            assert!(!repo.is_shallow(), "{}", dir.display());
            assert_eq!(is_ancestor(dir, &[older], at.1).unwrap(), [true], "{}", dir.display());
            assert_eq!(head_of(dir).unwrap(), at, "{}", dir.display());
            assert!(repo.try_find_reference(PIN_REF).unwrap().is_none(), "no ref of cactup's left");
            assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), if at.1 == c3 { "3\n" } else { "2\n" });
        }
    }
}

#[cfg(test)]
pub(crate) mod testrepo {
    use super::*;

    pub(crate) fn init(dir: &Path) -> gix::Repository {
        std::fs::create_dir_all(dir).unwrap();
        gix::init(dir).expect("init repo");
        // gix refuses to commit without a committer identity, and the ambient
        // user config must not leak into a test.
        std::fs::write(
            dir.join(".git/config"),
            "[user]\n\tname = cactup-test\n\temail = test@invalid\n",
        )
        .unwrap();
        gix::open(dir).expect("reopen repo")
    }

    /// Commit `name` with `content` and materialize it into the worktree and
    /// index, so it is a *tracked* file that editing on disk shows up as a
    /// modification. That is what the edit-in-place workflow needs to be
    /// testable without shelling out to `git`.
    pub(crate) fn commit_file(dir: &Path, name: &str, content: &str) -> ObjectId {
        let repo = gix::open(dir).expect("open repo");
        let blob = repo.write_blob(content.as_bytes()).expect("write blob").detach();
        let mut tree = gix::objs::Tree::empty();
        tree.entries.push(gix::objs::tree::Entry {
            mode: gix::objs::tree::EntryKind::Blob.into(),
            filename: name.into(),
            oid: blob,
        });
        let tree_id = repo.write_object(&tree).expect("write tree").detach();
        let parents: Vec<ObjectId> = repo
            .head()
            .ok()
            .and_then(|mut h| h.peel_to_commit().ok())
            .map(|c| vec![c.id])
            .unwrap_or_default();
        let id = repo.commit("HEAD", format!("add {name}"), tree_id, parents).expect("commit");

        let mut index = repo.index_from_tree(&tree_id).expect("index from tree");
        let mut opts = repo
            .checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)
            .expect("checkout options");
        opts.destination_is_initially_empty = false;
        opts.overwrite_existing = true;
        gix::worktree::state::checkout(
            &mut index,
            dir,
            repo.objects.clone().into_arc().expect("reopen odb"),
            &gix::progress::Discard,
            &gix::progress::Discard,
            &gix::interrupt::IS_INTERRUPTED,
            opts,
        )
        .expect("checkout");
        index.write(Default::default()).expect("write index");
        id.detach()
    }

    /// Commit a flat tree of `(name, content, executable)` files on HEAD —
    /// objects and refs only, no worktree checkout: an upstream for
    /// [`super::clone`] and [`super::align`] to fetch from.
    pub(crate) fn commit_tree(dir: &Path, files: &[(&str, &str, bool)]) -> ObjectId {
        let repo = gix::open(dir).expect("open repo");
        let mut tree = gix::objs::Tree::empty();
        for (name, content, executable) in files {
            let blob = repo.write_blob(content.as_bytes()).expect("write blob").detach();
            let kind = if *executable {
                gix::objs::tree::EntryKind::BlobExecutable
            } else {
                gix::objs::tree::EntryKind::Blob
            };
            let entry = gix::objs::tree::Entry { mode: kind.into(), filename: (*name).into(), oid: blob };
            tree.entries.push(entry);
        }
        tree.entries.sort();
        let tree_id = repo.write_object(&tree).expect("write tree").detach();
        let parents: Vec<ObjectId> = repo
            .head()
            .ok()
            .and_then(|mut h| h.peel_to_commit().ok())
            .map(|c| vec![c.id])
            .unwrap_or_default();
        repo.commit("HEAD", "tree", tree_id, parents).expect("commit").detach()
    }

    /// Add one commit on HEAD and return the new commit id. A repo [`init`]
    /// did not make (a clone cactup's fetch made, say) gets the same test
    /// identity first: gix refuses to commit without one, and a CI runner
    /// has no ambient one to fall back on.
    pub(crate) fn commit(dir: &Path, message: &str) -> ObjectId {
        let config = dir.join(".git/config");
        let text = std::fs::read_to_string(&config).unwrap_or_default();
        if !text.contains("[user]") {
            std::fs::write(&config, format!("{text}[user]\n\tname = cactup-test\n\temail = test@invalid\n")).unwrap();
        }
        let repo = gix::open(dir).expect("open repo");
        let tree = repo
            .write_object(gix::objs::Tree::empty())
            .expect("write empty tree")
            .detach();
        let parents: Vec<ObjectId> = repo
            .head()
            .ok()
            .and_then(|mut h| h.peel_to_commit().ok())
            .map(|c| vec![c.id])
            .unwrap_or_default();
        repo.commit("HEAD", message, tree, parents).expect("commit").detach()
    }
}
