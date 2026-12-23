//! Shared `log` machinery for `sim log`, `test log` and `build log`: print the
//! trailing tail of a run's stdout/stderr, and — depending on [`FollowMode`] —
//! keep streaming newly-appended bytes (`tail -f` style) until the run has
//! ended ([`RunRecord::has_ended`]) or Ctrl-C.
//!
//! [`LogTail`] is the reusable incremental-read poller behind every follow
//! mode: [`follow`] (one source raw, or both with headers on switch — the
//! latter also Part B's non-TTY fallback for the side-by-side TUI) and the
//! TUI's panes. [`PollBackoff`] paces how often they stat their files.

use crate::lock::{mtime_age, LinkLock, HEARTBEAT_STALE_SECS};
use crate::mdb::meta::JobIds;
use crate::scheduler::{JobRef, JobStatus, Scheduler};
use crate::Res;
use anyhow::{anyhow, bail, Context};
use colored::Colorize;
use std::fs;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod clipboard;
mod search;
mod tui;

/// Adaptive poll-interval backoff shared by every follow loop and by the
/// TUI's poll scheduling. We poll on a timer rather than use inotify (or
/// similar) because sim logs frequently live on network filesystems —
/// Lustre, NFS — where inotify events don't reliably fire. But those same
/// filesystems charge a metadata RPC per `stat`, so an idle follow must not
/// hammer them either: we hold the floor for near-live latency while a sim
/// is actively writing, and back off exponentially (capped at the ceiling)
/// once it has really gone quiet, snapping back to the floor the moment new
/// bytes show up.
///
/// Backing off begins only after a *grace period* of accumulated quiet.
/// Without one, a producer whose write cadence is slower than the interval
/// sits in an oscillation — interval grows past the cadence, a clump of
/// output lands, reset to the floor, repeat — which reads as bursty, bouncy
/// output in the follow views, and (worse) means we routinely sleep past
/// bytes that were already readable.
///
/// The grace period is measured in **elapsed quiet time, not rounds**,
/// because rounds are not a fixed unit once the interval starts growing.
/// The previous tuning (10 empty rounds ≈ 500ms) was sized for a producer
/// emitting a couple of lines per second, which is not what real sim output
/// looks like: the writer's stdio is block-buffered and its stdout goes
/// through the batch scheduler to a shared filesystem, so bytes arrive as
/// one ~8192-byte block roughly once every 0.9s — about 1.1 rounds-with-data
/// per second. Measured against a live job, the 500ms grace expired before
/// each block landed, the interval climbed 100 → 200 → … → 1000ms, and gaps
/// between consecutive writes by the follower hit 2.06s and once 3.06s
/// against a producer appending every ~0.9s. (The filesystem was not the
/// constraint: `stat` and `read` on that file both measured well under 5ms.)
///
/// So the grace period is at least [`Self::GRACE_MIN`] — comfortably longer
/// than that ~0.9s block cadence plus jitter — which pins a 1Hz block
/// writer to the floor indefinitely, for a worst-case added latency of one
/// floor interval (50ms).
///
/// A fixed grace only stretches so far, so we also remember the producer's
/// rhythm: [`Self::cadence`] is an envelope follower over the quiet
/// stretches that preceded recent rounds-with-data — it jumps straight to a
/// longer gap and decays only slowly toward shorter ones, so a *bursty*
/// producer (several rounds with data, then a long pause) is still paced by
/// its long pause rather than by its burst. The grace period is twice that
/// cadence, clamped to [`Self::GRACE_MIN`]..=[`Self::GRACE_MAX`], so any
/// roughly-periodic producer up to a ~1.5s cadence stays pinned at the
/// floor, and slower ones back off by at most one doubling step per further
/// quiet interval.
///
/// A truly dead log — a queued job, a finished run left open overnight —
/// still walks to the ceiling within ~3s (typical) to ~4.5s (worst case,
/// after a slow producer) of its last byte, and idles there at one `stat`
/// per second per followed file.
///
/// Quiet time is accumulated by summing the intervals we scheduled rather
/// than by reading a clock: it keeps the pacer pure and unit-testable
/// without sleeping, and it errs in the safe direction — a real round takes
/// the sleep *plus* the poll work, so we slightly under-count elapsed time
/// and are therefore slightly more patient than the constants suggest,
/// never less.
pub(crate) struct PollBackoff {
    current: std::time::Duration,
    /// Quiet time accumulated since the last round that saw bytes, summed
    /// from the intervals this pacer scheduled.
    quiet: std::time::Duration,
    /// Envelope-followed estimate of the producer's inter-arrival gap: the
    /// quiet stretch preceding recent rounds-with-data, attacking fast and
    /// decaying slowly (see the type docs).
    cadence: std::time::Duration,
}

impl PollBackoff {
    const FLOOR: std::time::Duration = std::time::Duration::from_millis(50);
    const CEILING: std::time::Duration = std::time::Duration::from_millis(1000);
    /// Shortest grace period: quiet time tolerated at the floor before
    /// growth starts, even for a producer we know nothing about yet. Sized
    /// to clear the measured ~0.9s block-write cadence with margin.
    const GRACE_MIN: std::time::Duration = std::time::Duration::from_millis(1500);
    /// Longest grace period, however slow the observed cadence: bounds how
    /// long a dead log keeps polling at the floor before it starts backing
    /// off.
    const GRACE_MAX: std::time::Duration = std::time::Duration::from_millis(3000);

    pub fn new() -> Self {
        PollBackoff {
            current: Self::FLOOR,
            quiet: std::time::Duration::ZERO,
            cadence: std::time::Duration::ZERO,
        }
    }

    /// The interval to wait before the next poll.
    pub fn interval(&self) -> std::time::Duration {
        self.current
    }

    /// How much accumulated quiet is tolerated at the current interval
    /// before growth starts, given the producer's observed cadence.
    fn grace(&self) -> std::time::Duration {
        self.cadence.saturating_mul(2).clamp(Self::GRACE_MIN, Self::GRACE_MAX)
    }

    /// Record the outcome of a polling round: any round that saw new bytes
    /// (from any source) resets to the floor and re-arms the grace period;
    /// an empty round adds the interval we just waited out to the quiet
    /// total, and once that total passes the grace period each further
    /// empty round doubles the interval, clamped to the ceiling.
    pub fn note(&mut self, had_data: bool) {
        if had_data {
            // Fast attack, slow decay: a single burst of back-to-back data
            // rounds (gap ≈ 0) must not erase what we learned about this
            // producer's long pauses.
            let gap = self.quiet;
            self.cadence = if gap > self.cadence {
                gap
            } else {
                (self.cadence.saturating_mul(3) + gap) / 4
            };
            self.current = Self::FLOOR;
            self.quiet = std::time::Duration::ZERO;
        } else {
            self.quiet = self.quiet.saturating_add(self.current);
            if self.quiet >= self.grace() {
                self.current = (self.current * 2).min(Self::CEILING);
            }
        }
    }
}

/// How `sim log` / `test log` should follow the run's output. The three
/// follow flags (`-f`/`-o`/`-e`) are mutually exclusive at the clap level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FollowMode {
    /// Static tail only — the original, unchanged behavior.
    None,
    /// Follow both stdout and stderr. On a TTY, Part B fronts this with a
    /// full-screen side-by-side TUI; [`follow`] is the combined
    /// `tail -f`-with-headers stream used as its non-TTY fallback (and, for
    /// now, Part A's whole implementation of this mode).
    Both,
    /// Follow stdout only, raw, no headers on stdout.
    Out,
    /// Follow stderr only, raw, no headers on stdout.
    Err,
}

impl FollowMode {
    /// Build a mode from the three mutually-exclusive CLI flags. clap
    /// enforces exclusivity via `conflicts_with`, so at most one is ever set.
    pub(crate) fn from_flags(follow: bool, follow_out: bool, follow_err: bool) -> Self {
        if follow {
            FollowMode::Both
        } else if follow_out {
            FollowMode::Out
        } else if follow_err {
            FollowMode::Err
        } else {
            FollowMode::None
        }
    }
}

/// What a run (a build attempt, a simulation restart, a test run) recorded
/// of itself, as far as telling whether it is over needs it. Read afresh for
/// every [`Self::has_ended`].
pub(crate) struct RunRecord<'a> {
    /// The run recorded that it started (holding `running_lock` already).
    pub started: bool,
    /// The run (or the command that stopped it) recorded its end.
    pub recorded_end: bool,
    /// The job that the run was submitted as; none for a foreground run.
    pub job: Option<JobRef<'a>>,
    /// The machine that the record was made for.
    pub machine: &'a str,
    /// The recorded end after which the job may have been requeued
    /// (`Scheduler::asks_after_end`); `None` where that is settled.
    pub requeue_end: Option<chrono::DateTime<chrono::Utc>>,
    pub running_lock: PathBuf,
    pub heartbeat: PathBuf,
}

impl RunRecord<'_> {
    /// Whether the run is over: nothing more will be written to its log
    /// (§8.6). While `running.lock` is held it is not, and nothing is asked.
    /// Otherwise the scheduler has a say ([`Self::may_go_on`]): after the
    /// recorded end only by listing the job, so that no answer is the end;
    /// before it no answer is an error, never an end. `sched` finds this
    /// host's scheduler, and is called only where there is a job to ask it
    /// about; `progress` draws a progress line meanwhile.
    pub fn has_ended<'s>(&self, sched: impl FnOnce() -> Res<Scheduler<'s>>, progress: bool) -> Res<bool> {
        if LinkLock::is_held_live(&self.running_lock)? {
            return Ok(false);
        }
        match self.may_go_on(sched, progress) {
            Err(e) if self.recorded_end && !gix::interrupt::is_triggered() => {
                let job = self.job.map_or("", |job| job.id);
                eprintln!(
                    "{} cannot ask whether job {job} was queued again after its run ended: {e:#}\n\
                     The run is taken to be over.",
                    "note:".yellow()
                );
                Ok(true)
            }
            other => Ok(!other?),
        }
    }

    /// Whether the run, with its lock free, may still write.
    fn may_go_on<'s>(&self, sched: impl FnOnce() -> Res<Scheduler<'s>>, progress: bool) -> Res<bool> {
        // No scheduler knows of the run: it held its lock from its start to
        // its end, so once started it is over.
        let on_its_own = || match self.started || self.recorded_end {
            true => Ok(false),
            false => bail!("it has not started, and no job is recorded"),
        };
        let Some(job) = self.job else { return on_its_own() };
        let sched = sched()?;
        if self.recorded_end && !sched.asks_after_end(self.machine, self.requeue_end) {
            return Ok(false);
        }
        if !sched.serves(self.machine) {
            bail!("job {} was submitted on machine {}, which is not this one", job.id, self.machine);
        }
        if sched.recorded_elsewhere(job).is_some() {
            return on_its_own();
        }
        let status = match progress {
            true => sched.get_status_shown(job, self.recorded_end)?,
            false => sched.get_status_of(job, self.recorded_end)?,
        };
        let silent = || mtime_age(&self.heartbeat).is_none_or(|age| age.as_secs() >= HEARTBEAT_STALE_SECS);
        Ok(match status {
            JobStatus::Queued | JobStatus::Holding | JobStatus::Running => true,
            // Gone, or listed in a state no pattern reads: the ended job.
            _ if self.recorded_end => false,
            // Suspended, exiting: the scheduler still has it.
            JobStatus::Error => true,
            JobStatus::Unknown if sched.job_ids() == JobIds::Pids => false,
            // The reaper's rule (§8.3): the scheduler may only have lost
            // sight of a run that was alive just now.
            JobStatus::Unknown if self.started => !silent(),
            JobStatus::Unknown if sched.tells_failed_queries() => false,
            JobStatus::Unknown => bail!("the scheduler does not list job {}, or could not be asked", job.id),
        })
    }
}

/// Say that the record of run `subject` could not be read (`e`), and where
/// its log is looked for instead.
pub(crate) fn note_unreadable_record(subject: &str, e: &anyhow::Error, sources: &[(&str, PathBuf); 2]) {
    eprintln!(
        "{} cannot read the record of {subject}: {e:#}\nIts log is taken to be '{}' and '{}'.",
        "note:".yellow(),
        sources[0].1.display(),
        sources[1].1.display()
    );
}

fn source_header(path: &Path, label: &str) -> colored::ColoredString {
    format!("==> {} ({}) <==", path.display(), label).bold()
}

/// Incremental reader over a single log file: remembers how far it has read
/// and hands back only newly-appended bytes on each [`LogTail::poll`]. Used
/// by every follow mode, and by Part B's TUI panes.
pub(crate) struct LogTail {
    path: PathBuf,
    offset: u64,
}

impl LogTail {
    pub fn new(path: PathBuf, offset: u64) -> Self {
        LogTail { path, offset }
    }

    /// Read any bytes appended since the last poll. Returns `None` if the
    /// file doesn't exist yet, or exists but has nothing new. Handles
    /// truncation/rotation: if the file has shrunk below the last-seen
    /// offset, restarts from the top and returns whatever is there now.
    pub fn poll(&mut self) -> Option<Vec<u8>> {
        let mut f = fs::File::open(&self.path).ok()?;
        let len = f.metadata().ok()?.len();
        if len < self.offset {
            self.offset = 0;
        }
        if len == self.offset {
            return None;
        }
        f.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        if buf.is_empty() {
            return None;
        }
        self.offset += buf.len() as u64;
        Some(buf)
    }
}

/// Trailing bytes of an existing file read to seed a static tail or a TUI
/// pane; bounds startup memory/IO against multi-GB sim logs.
pub(crate) const SEED_BYTES: u64 = 4 * 1024 * 1024;

/// Lines of backlog the static tail prints before a follow takes over.
const TAIL_LINES: usize = 100;

/// The seed of a static tail: the backlog to print, plus where a follow
/// should pick up. Produced by [`read_static_tail`].
pub(crate) struct StaticTail {
    /// Up to `max_lines` trailing lines, ready to print (no line endings).
    pub lines: Vec<String>,
    /// Byte offset the file had been read to — hand this straight to
    /// [`LogTail::new`] so the follow resumes on the first *unprinted* byte.
    pub offset: u64,
}

impl StaticTail {
    /// The lines, each with its newline.
    fn text(&self) -> String {
        self.lines.iter().flat_map(|line| [line, "\n"]).collect()
    }
}

/// Read the trailing backlog of `path`: at most `max_lines` lines taken from
/// the last [`SEED_BYTES`] of the file, decoded lossily, plus the byte offset
/// a follow should resume from. Returns `None` — and *only* — when the file
/// can't be opened or read at all, which is the genuine "no output yet" case
/// the callers report to the user.
///
/// Three things this deliberately does not do, each of which the old
/// `fs::read_to_string` did:
///
/// - It never reads the whole file. Sim logs run to tens of GB on Lustre;
///   slurping one to show its last 100 lines cost seconds of stall before a
///   single line appeared. Only a bounded window is touched, so a very long
///   line can push the yield below `max_lines` — an acceptable trade, which
///   is why the window is megabytes rather than kilobytes.
/// - It never fails on invalid UTF-8. Cactus logs carry the occasional stray
///   byte, and `read_to_string`'s `Err` made those files look *absent*: the
///   user was told there was no output about a file full of it. Decoding is
///   lossy (`U+FFFD` for the bad bytes) so the file displays like any other.
/// - It never measures the offset in decoded chars. `U+FFFD` is three bytes
///   standing in for as little as one, so a decoded string's length is not
///   the file's; the offset here comes from the raw read accounting, keeping
///   [`LogTail`] byte-exact — no re-printed and no skipped bytes.
fn read_static_tail(path: &Path, max_lines: usize) -> Option<StaticTail> {
    let mut f = fs::File::open(path).ok()?;
    // A file that grows between the `stat` and the read is fine: the window
    // start is only a lower bound, and the offset below is derived from what
    // was actually read, not from this length.
    let start = f.metadata().ok()?.len().saturating_sub(SEED_BYTES);
    let mut window = Vec::new();
    f.seek(SeekFrom::Start(start)).ok()?;
    f.read_to_end(&mut window).ok()?;
    // Everything up to here was consumed, partial leading line included, so
    // this is where the follow resumes regardless of what we end up printing.
    let offset = start + window.len() as u64;

    let mut seed = &window[..];
    if start > 0 {
        // Started mid-file: the first line is a fragment, so drop it.
        seed = match seed.iter().position(|&b| b == b'\n') {
            Some(i) => &seed[i + 1..],
            None => &[],
        };
    }
    let text = String::from_utf8_lossy(seed);
    let all: Vec<&str> = text.lines().collect();
    let first = all.len().saturating_sub(max_lines);
    let lines = all[first..].iter().map(|l| (*l).to_string()).collect();
    Some(StaticTail { lines, offset })
}

/// Register the Ctrl-C flag of the TUI's event loop.
fn install_sigint_flag() -> Res<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))
        .context("Installing Ctrl-C handler for --follow")?;
    Ok(stop)
}

/// Longest single sleep chunk used by [`sleep_interruptibly`] — bounds how
/// long SIGINT can take to be noticed even when `PollBackoff` has backed all
/// the way off to its 1s ceiling.
const SLEEP_CHUNK: std::time::Duration = std::time::Duration::from_millis(100);

/// Sleep `interval`, but in chunks of at most [`SLEEP_CHUNK`], checking
/// `stop` between each one and returning early the moment it's set. A plain
/// `thread::sleep(interval)` could delay a Ctrl-C exit by the full interval
/// — up to `PollBackoff`'s 1s ceiling — which reads as a hang.
fn sleep_interruptibly(interval: std::time::Duration, stop: &AtomicBool) {
    let mut remaining = interval;
    while !stop.load(Ordering::Relaxed) && !remaining.is_zero() {
        let chunk = remaining.min(SLEEP_CHUNK);
        std::thread::sleep(chunk);
        remaining -= chunk;
    }
}

/// How often a follow asks whether its run has ended, while the output is
/// quiet: far coarser than the output poll, since the answer may be a round
/// trip to the scheduler (as often as `build submit --follow` asks).
const ASK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// How long after a run is found to be over its last bytes may take to land:
/// what its job script prints once cactup has recorded the end.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Print the trailing tail of each labeled source and, per `mode`, keep
/// streaming appended bytes until the run is over or Ctrl-C ([`follow`]).
/// `subject` is the already-formatted run descriptor used in messages (e.g.
/// the bolded name plus the restart/results directory). `sources[0]` is
/// always `("stdout", ...)`, `sources[1]` `("stderr", ...)`; `running_lock`
/// is the run's.
///
/// `ended` says whether the run is over ([`RunRecord::has_ended`], of the
/// record as it is now; its argument: whether to draw a progress line). It
/// may ask the scheduler, so it is called only where the answer matters:
/// while a follow is quiet, and where there is no log (an error once the run
/// is over). An error from it is a state that could not be read: said, and
/// the run taken as not over.
pub(crate) fn tail_log(
    sources: &[(&str, PathBuf); 2],
    mode: FollowMode,
    subject: &str,
    running_lock: &Path,
    ended: impl FnMut(bool) -> Res<bool>,
) -> Res<()> {
    let out = &mut std::io::stdout();
    tail_log_until(sources, mode, subject, running_lock, ended, out, &gix::interrupt::IS_INTERRUPTED)
}

/// [`tail_log`] printing to `out`, following until `stop` is set.
fn tail_log_until(
    sources: &[(&str, PathBuf); 2],
    mode: FollowMode,
    subject: &str,
    running_lock: &Path,
    mut ended: impl FnMut(bool) -> Res<bool>,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Res<()> {
    let tui = mode == FollowMode::Both && std::io::stdout().is_terminal();
    let followed = match mode {
        // Raw, with nothing else on stdout, so that it stays pipeable
        // (e.g. into grep): headers and notices go to stderr.
        FollowMode::Out => Some(&sources[..1]),
        FollowMode::Err => Some(&sources[1..]),
        FollowMode::Both if !tui => {
            eprintln!("stdout is not a terminal; falling back to combined streaming");
            Some(&sources[..])
        }
        FollowMode::None | FollowMode::Both => None,
    };
    if let Some(followed) = followed {
        return follow(followed, subject, running_lock, ended, out, stop);
    }

    if !any_readable(sources) {
        let answer = ended(true);
        if stop.load(Ordering::Relaxed) {
            bail!("Interrupted");
        }
        if is_over(subject, answer, &mut false) {
            return Err(no_log(sources, subject));
        }
    }

    // `Both` on a TTY gets the full-screen side-by-side TUI, which seeds
    // its own panes from each file's contents — it does *not* want the
    // static tail printed to the normal screen first (that would just sit
    // behind the alternate screen and reappear, stale, on exit).
    if tui {
        return tui::follow_tui(sources, subject);
    }

    let mut shown = false;
    for (label, path) in sources {
        // Only a file we can't open at all counts as "not there yet"; one
        // that merely holds non-UTF-8 bytes still gets shown.
        let Some(seed) = read_static_tail(path, TAIL_LINES) else { continue };
        shown = true;
        if !put(out, format!("{}\n{}", source_header(path, label), seed.text()).as_bytes())? {
            return Ok(());
        }
    }
    if !shown {
        println!(
            "No output yet for {subject} in '{}' or '{}'",
            sources[0].1.display(),
            sources[1].1.display()
        );
    }
    Ok(())
}

fn any_readable(sources: &[(&str, PathBuf)]) -> bool {
    sources.iter().any(|(_, path)| fs::File::open(path).is_ok())
}

/// The error of a run that is over and left none of `sources`.
fn no_log(sources: &[(&str, PathBuf)], subject: &str) -> anyhow::Error {
    let paths: Vec<String> = sources.iter().map(|(_, path)| format!("'{}'", path.display())).collect();
    anyhow!("{subject} has no readable log\nLooked for {}", paths.join(" and "))
}

/// The `answer` of [`tail_log`]'s `ended`: a state that could not be read is
/// no end, and is said on stderr, once per command (`noted`).
fn is_over(subject: &str, answer: Res<bool>, noted: &mut bool) -> bool {
    answer.unwrap_or_else(|e| {
        if !std::mem::replace(noted, true) {
            eprintln!("{} cannot tell whether {subject} has ended: {e:#}", "note:".yellow());
        }
        false
    })
}

/// Write `bytes` to `out` at once. False where its reader has gone away
/// (`| head`), which ends the output without an error.
fn put(out: &mut impl Write, bytes: &[u8]) -> Res<bool> {
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        other => other.map(|()| true).context("Failed to write the log to stdout"),
    }
}

/// Copy `path` whole to `out`, byte for byte; with `lines`, ending in a
/// newline. Only one bounded piece is held at a time, and `stop` is checked
/// before each. The bytes read, or `None` where the reader has gone away.
fn print_whole(path: &Path, lines: bool, out: &mut impl Write, stop: &AtomicBool) -> Res<Option<u64>> {
    let Ok(mut file) = fs::File::open(path) else { return Ok(Some(0)) };
    let mut buf = vec![0u8; 256 * 1024];
    let (mut read, mut last) = (0, b'\n');
    loop {
        if stop.load(Ordering::Relaxed) {
            bail!("Interrupted");
        }
        let n = match file.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other.with_context(|| format!("Failed to read '{}'", path.display()))?,
        };
        let Some(&end) = buf[..n].last() else { break };
        (read, last) = (read + n as u64, end);
        if !put(out, &buf[..n])? {
            return Ok(None);
        }
    }
    Ok((!lines || last == b'\n' || put(out, b"\n")?).then_some(read))
}

/// Stream `sources` to `out` (`tail -f` style) until the run is over and all
/// that it wrote is printed, or `stop` is set (Ctrl-C). One source is
/// streamed raw, its header on stderr; several each under a header, printed
/// again whenever the output switches files.
///
/// A run that holds its lock is streamed from its last lines. Any other is
/// printed whole first: it has most likely ended, and what searches the pipe
/// must not be given a fragment. Only then, and from then on while the output
/// is quiet, is `ended` asked, so nothing waits for the scheduler to be seen.
fn follow(
    sources: &[(&str, PathBuf)],
    subject: &str,
    running_lock: &Path,
    mut ended: impl FnMut(bool) -> Res<bool>,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Res<()> {
    let headers = sources.len() > 1;
    let live = LinkLock::is_held_live(running_lock).unwrap_or(false);
    let mut tails = Vec::new();
    let mut last_src = None;
    for (i, (label, path)) in sources.iter().enumerate() {
        if !headers {
            eprintln!("{}", source_header(path, label));
        } else if fs::File::open(path).is_ok() {
            if !put(out, format!("{}\n", source_header(path, label)).as_bytes())? {
                return Ok(());
            }
            last_src = Some(i);
        }
        let printed = match live {
            true => match read_static_tail(path, TAIL_LINES) {
                Some(seed) => put(out, seed.text().as_bytes())?.then_some(seed.offset),
                None => Some(0),
            },
            false => print_whole(path, headers, out, stop)?,
        };
        let Some(offset) = printed else { return Ok(()) };
        tails.push(LogTail::new(path.clone(), offset));
    }

    // Print what was appended since: whether there was any, or `None` where
    // the reader has gone away.
    let mut print_new = || -> Res<Option<bool>> {
        let mut had_data = false;
        for (i, (label, path)) in sources.iter().enumerate() {
            let Some(mut buf) = tails[i].poll() else { continue };
            had_data = true;
            if headers && last_src.replace(i) != Some(i) {
                buf.splice(..0, format!("{}\n", source_header(path, label)).into_bytes());
            }
            if !put(out, &buf)? {
                return Ok(None);
            }
        }
        Ok(Some(had_data))
    };
    let mut backoff = PollBackoff::new();
    let mut asked: Option<std::time::Instant> = None;
    let mut noted = false;
    while !stop.load(Ordering::Relaxed) {
        let Some(had_data) = print_new()? else { return Ok(()) };
        if !had_data && asked.is_none_or(|at| at.elapsed() >= ASK_INTERVAL) {
            let nothing_yet = asked.is_none() && !any_readable(sources);
            let answer = ended(nothing_yet);
            if stop.load(Ordering::Relaxed) {
                break;
            }
            asked = Some(std::time::Instant::now());
            if is_over(subject, answer, &mut noted) {
                sleep_interruptibly(SETTLE, stop);
                if print_new()?.is_some() && !any_readable(sources) {
                    return Err(no_log(sources, subject));
                }
                eprintln!("{subject} has ended");
                return Ok(());
            }
            if nothing_yet {
                eprintln!("Waiting for output from {subject} (Ctrl-C to stop)…");
            }
        }
        backoff.note(had_data);
        sleep_interruptibly(backoff.interval(), stop);
    }
    if headers {
        println!();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_returns_none_for_nonexistent_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut tail = LogTail::new(tmp.path().join("missing.log"), 0);
        assert!(tail.poll().is_none());
    }

    #[test]
    fn poll_detects_appended_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        fs::write(&path, b"first\n").unwrap();

        let mut tail = LogTail::new(path.clone(), 0);
        assert_eq!(tail.poll().unwrap(), b"first\n");
        // Nothing new yet.
        assert!(tail.poll().is_none());

        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"second\n").unwrap();
        drop(f);

        assert_eq!(tail.poll().unwrap(), b"second\n");
    }

    #[test]
    fn poll_restarts_from_zero_on_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        fs::write(&path, b"0123456789").unwrap();

        let mut tail = LogTail::new(path.clone(), 0);
        assert_eq!(tail.poll().unwrap(), b"0123456789");

        // Simulate rotation: file replaced with something shorter than the
        // last-seen offset.
        fs::write(&path, b"new").unwrap();
        assert_eq!(tail.poll().unwrap(), b"new");
    }

    #[test]
    fn poll_starts_mid_file_from_given_offset() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        fs::write(&path, b"0123456789").unwrap();

        let mut tail = LogTail::new(path, 5);
        assert_eq!(tail.poll().unwrap(), b"56789");
    }

    #[test]
    fn static_tail_reports_a_missing_file_as_absent() {
        // The one case that legitimately means "no output yet" — callers key
        // their "No output files yet" / "Waiting for output" notices off it.
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_static_tail(&tmp.path().join("missing.log"), 100).is_none());
    }

    #[test]
    fn static_tail_keeps_only_the_last_n_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        let body: String = (0..250).map(|i| format!("line {i}\n")).collect();
        fs::write(&path, &body).unwrap();

        let seed = read_static_tail(&path, 100).unwrap();
        assert_eq!(seed.lines.len(), 100);
        assert_eq!(seed.lines[0], "line 150");
        assert_eq!(seed.lines[99], "line 249");
        assert_eq!(seed.offset, body.len() as u64);
    }

    #[test]
    fn static_tail_displays_a_file_with_invalid_utf8() {
        // The old `read_to_string` returned Err here, so the file was
        // reported as *missing* even though it was sitting there full of
        // output. It must display instead, with the bad bytes replaced.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        fs::write(&path, b"good\n\xff\xfe bad bytes\ntrailing\n").unwrap();

        let seed = read_static_tail(&path, 100).unwrap();
        assert_eq!(seed.lines.len(), 3);
        assert_eq!(seed.lines[0], "good");
        assert!(seed.lines[1].contains("bad bytes"));
        assert!(seed.lines[1].contains('\u{fffd}'));
        assert_eq!(seed.lines[2], "trailing");
    }

    #[test]
    fn static_tail_offset_is_raw_bytes_not_decoded_chars() {
        // `U+FFFD` is three bytes replacing one, so the decoded string is
        // longer than the file: an offset taken from it would make the first
        // poll skip real bytes (or, on a shrinking file, re-print them).
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        let raw = b"line one\n\xff\xff\xff\nline three\n";
        fs::write(&path, raw).unwrap();

        let seed = read_static_tail(&path, 100).unwrap();
        assert_eq!(seed.offset, raw.len() as u64);
        // The decoded backlog really is longer than the file it came from.
        let decoded: usize = seed.lines.iter().map(|l| l.len() + 1).sum();
        assert!(decoded > raw.len());

        // And resuming there sees nothing new — no double-printed tail.
        let mut tail = LogTail::new(path.clone(), seed.offset);
        assert!(tail.poll().is_none());
        // Only genuinely new bytes come back.
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"line four\n").unwrap();
        drop(f);
        assert_eq!(tail.poll().unwrap(), b"line four\n");
    }

    #[test]
    fn static_tail_reads_only_a_bounded_window_of_a_huge_file() {
        // A file bigger than SEED_BYTES must not be slurped whole, but must
        // still leave the follow positioned at its true end.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        let filler = "x".repeat(4095);
        let mut body = String::new();
        while body.len() < (SEED_BYTES as usize) + 1024 * 1024 {
            body.push_str(&filler);
            body.push('\n');
        }
        body.push_str("the very last line\n");
        fs::write(&path, &body).unwrap();

        let seed = read_static_tail(&path, 100).unwrap();
        assert_eq!(seed.offset, body.len() as u64);
        assert_eq!(seed.lines.last().unwrap(), "the very last line");
        // Only the window was read: the backlog can't exceed it, and is far
        // short of the whole file.
        let read: usize = seed.lines.iter().map(|l| l.len() + 1).sum();
        assert!(read <= SEED_BYTES as usize);
        assert!((read as u64) < body.len() as u64);
        // ...and the follow starts clean at the end.
        let mut tail = LogTail::new(path, seed.offset);
        assert!(tail.poll().is_none());
    }

    #[test]
    fn static_tail_drops_the_partial_line_when_the_window_starts_mid_file() {
        // The window lands mid-line by construction; that fragment must not
        // be printed as though it were a line of its own.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.log");
        let mut body = "A".repeat(SEED_BYTES as usize);
        body.push_str("cut-here\nwhole line\n");
        fs::write(&path, &body).unwrap();

        let seed = read_static_tail(&path, 100).unwrap();
        assert_eq!(seed.lines, vec!["whole line".to_string()]);
        assert!(!seed.lines.iter().any(|l| l.contains("cut-here")));
        assert_eq!(seed.offset, body.len() as u64);
    }

    #[test]
    fn backoff_starts_at_floor() {
        let backoff = PollBackoff::new();
        assert_eq!(backoff.interval(), PollBackoff::FLOOR);
    }

    /// Drive a backoff against a producer that appends strictly every
    /// `period`, simulating time by summing the intervals the pacer asks
    /// for (exactly how the pacer accounts for quiet time, and how the real
    /// follow loops spend it). Returns the widest interval the pacer ever
    /// asked for and the worst latency between a byte becoming readable and
    /// the round that picked it up, ignoring the first `warmup` of
    /// simulated time (during which the pacer has yet to observe the
    /// producer's cadence at all).
    fn drive_periodic(
        period: std::time::Duration,
        rounds: u32,
        warmup: std::time::Duration,
    ) -> (std::time::Duration, std::time::Duration) {
        let mut backoff = PollBackoff::new();
        let mut now = std::time::Duration::ZERO;
        let mut next_write = period;
        let mut worst_interval = std::time::Duration::ZERO;
        let mut worst_latency = std::time::Duration::ZERO;
        for _ in 0..rounds {
            // Sleep the interval the pacer asked for, then poll.
            now += backoff.interval();
            let had_data = now >= next_write;
            if had_data {
                if now >= warmup {
                    worst_latency = worst_latency.max(now - next_write);
                }
                // The producer keeps its own rhythm regardless of when we
                // got around to noticing.
                while next_write <= now {
                    next_write += period;
                }
            }
            backoff.note(had_data);
            if now >= warmup {
                worst_interval = worst_interval.max(backoff.interval());
            }
        }
        assert!(now > warmup, "not enough rounds to get past the warmup");
        (worst_interval, worst_latency)
    }

    #[test]
    fn backoff_holds_the_floor_through_the_grace_period() {
        let mut backoff = PollBackoff::new();
        let mut quiet = std::time::Duration::ZERO;
        // With no cadence learned yet the grace period is GRACE_MIN.
        while quiet + PollBackoff::FLOOR < PollBackoff::GRACE_MIN {
            backoff.note(false);
            quiet += PollBackoff::FLOOR;
            assert_eq!(backoff.interval(), PollBackoff::FLOOR);
        }
        // The round that takes accumulated quiet past the grace period is
        // the first to grow.
        backoff.note(false);
        assert_eq!(backoff.interval(), PollBackoff::FLOOR * 2);
        // A grace period measured in time, not rounds: GRACE_MIN of it.
        assert_eq!(quiet + PollBackoff::FLOOR, PollBackoff::GRACE_MIN);
    }

    #[test]
    fn backoff_doubles_past_grace_and_clamps_to_ceiling() {
        let mut backoff = PollBackoff::new();
        let mut seen = Vec::new();
        let mut quiet = std::time::Duration::ZERO;
        for _ in 0..80 {
            quiet += backoff.interval();
            backoff.note(false);
            seen.push((quiet, backoff.interval()));
        }
        // Each further empty round doubles, once the grace period is spent.
        let grown: Vec<_> =
            seen.iter().skip_while(|(_, d)| *d == PollBackoff::FLOOR).map(|(_, d)| *d).collect();
        assert_eq!(grown[0], PollBackoff::FLOOR * 2);
        assert_eq!(grown[1], PollBackoff::FLOOR * 4);
        // ...until it clamps at the ceiling and stays there.
        assert!(seen.iter().all(|(_, d)| *d <= PollBackoff::CEILING));
        assert_eq!(seen.last().unwrap().1, PollBackoff::CEILING);
    }

    #[test]
    fn backoff_reaches_a_filesystem_friendly_interval_when_idle() {
        // A genuinely dead log (queued job, finished run left open) must
        // stop hammering the fileserver within a few seconds of the last
        // byte, and idle at one stat/sec.
        let mut backoff = PollBackoff::new();
        // Worst case: the producer's last observed cadence was slow, so the
        // grace period is at its maximum.
        for _ in 0..(PollBackoff::GRACE_MAX.as_millis() as u32
            / PollBackoff::FLOOR.as_millis() as u32)
        {
            backoff.note(false);
        }
        backoff.note(true);
        assert_eq!(backoff.grace(), PollBackoff::GRACE_MAX);

        let mut quiet = std::time::Duration::ZERO;
        while backoff.interval() < PollBackoff::CEILING {
            quiet += backoff.interval();
            backoff.note(false);
        }
        assert_eq!(backoff.interval(), PollBackoff::CEILING);
        assert!(
            quiet <= std::time::Duration::from_millis(4600),
            "idle log took {quiet:?} to reach the ceiling"
        );
        // And it stays there — one stat per second per followed file.
        for _ in 0..100 {
            backoff.note(false);
            assert_eq!(backoff.interval(), PollBackoff::CEILING);
        }
    }

    #[test]
    fn backoff_resets_interval_and_grace_on_data() {
        let mut backoff = PollBackoff::new();
        for _ in 0..200 {
            backoff.note(false);
        }
        assert_eq!(backoff.interval(), PollBackoff::CEILING);
        backoff.note(true);
        assert_eq!(backoff.interval(), PollBackoff::FLOOR);
        // Data also re-arms the grace period, not just the interval.
        backoff.note(false);
        assert_eq!(backoff.interval(), PollBackoff::FLOOR);
    }

    #[test]
    fn backoff_stays_at_floor_for_steady_slow_producers() {
        // A writer slower than the floor but faster than the grace period —
        // e.g. one line every 4 rounds (~200ms) — must never leave the
        // floor, or delivery turns bursty (the "bouncy cadence" bug).
        let mut backoff = PollBackoff::new();
        for round in 0..100 {
            backoff.note(round % 4 == 0);
            assert_eq!(backoff.interval(), PollBackoff::FLOOR);
        }
    }

    #[test]
    fn backoff_stays_at_floor_for_a_1hz_block_buffered_producer() {
        // The measured real-world shape this tuning exists for: a
        // block-buffered writer whose stdout lands as one ~8KB block about
        // once every 0.9s — roughly 1.1 rounds-with-data per second. Under
        // the old 10-empty-rounds (500ms) grace this producer climbed to
        // the ceiling and the follower slept past readable bytes for 2s+ at
        // a time. It must now sit at the floor for as long as the job runs,
        // not just for the first few rounds.
        // 4000 rounds at the floor is over three minutes of simulated time
        // — "sustained indefinitely", not "for the first few rounds".
        let (worst_interval, worst_latency) =
            drive_periodic(std::time::Duration::from_millis(900), 4_000, std::time::Duration::ZERO);
        assert_eq!(
            worst_interval,
            PollBackoff::FLOOR,
            "a ~1Hz block writer must never leave the floor"
        );
        assert!(
            worst_latency <= PollBackoff::FLOOR,
            "added latency {worst_latency:?} exceeds one floor interval"
        );

        // Same story with jitter either side of 1s.
        for period_ms in [773, 935, 1_075, 1_222, 1_460] {
            let (worst_interval, worst_latency) = drive_periodic(
                std::time::Duration::from_millis(period_ms),
                4_000,
                std::time::Duration::ZERO,
            );
            assert_eq!(
                worst_interval,
                PollBackoff::FLOOR,
                "a producer writing every {period_ms}ms left the floor"
            );
            assert!(worst_latency <= PollBackoff::FLOOR);
        }
    }

    #[test]
    fn backoff_learns_a_slow_periodic_cadence_instead_of_oscillating() {
        // Past GRACE_MIN the remembered cadence takes over: a producer with
        // a steady multi-second rhythm is paced by that rhythm rather than
        // bouncing between the floor and the ceiling on every block.
        // (The very first gap is longer than GRACE_MIN and there is nothing
        // learned yet, so one warmup cycle is allowed to back off.)
        let (worst_interval, worst_latency) = drive_periodic(
            std::time::Duration::from_millis(2_500),
            2_000,
            std::time::Duration::from_millis(6_000),
        );
        assert_eq!(worst_interval, PollBackoff::FLOOR);
        assert!(worst_latency <= PollBackoff::FLOOR);

        // And beyond even GRACE_MAX, growth is bounded by one doubling per
        // quiet interval, so delivery stays inside the ceiling.
        let (worst_interval, worst_latency) = drive_periodic(
            std::time::Duration::from_millis(6_000),
            2_000,
            std::time::Duration::from_millis(12_000),
        );
        assert!(worst_interval <= PollBackoff::CEILING);
        assert!(
            worst_latency <= PollBackoff::CEILING,
            "latency {worst_latency:?} for a 6s producer"
        );
    }

    #[test]
    fn backoff_cadence_memory_survives_a_burst() {
        // Bursty producer: a run of back-to-back data rounds every ~1.2s.
        // The burst's zero-length gaps must not wipe out what we learned
        // from the pause, or the next pause re-enters the oscillation.
        let mut backoff = PollBackoff::new();
        let mut now = std::time::Duration::ZERO;
        let mut next_burst = std::time::Duration::from_millis(1_200);
        for _ in 0..2_000 {
            now += backoff.interval();
            let mut had_data = false;
            if now >= next_burst {
                // Five rounds of data in a row, then quiet until the next
                // burst.
                for _ in 0..5 {
                    backoff.note(true);
                    now += backoff.interval();
                }
                next_burst += std::time::Duration::from_millis(1_200);
                while next_burst <= now {
                    next_burst += std::time::Duration::from_millis(1_200);
                }
                had_data = true;
            }
            if !had_data {
                backoff.note(false);
            }
            assert_eq!(backoff.interval(), PollBackoff::FLOOR);
        }
    }

    /// A machine whose `get-status` is `query`; `CD` is read by no pattern.
    fn machine(job_ids: &str, query: &str) -> crate::mdb::meta::Meta {
        toml::from_str(&format!(
            r#"
            [machine]
            nickname = "fake"
            [scheduler]
            job-ids = "{job_ids}"
            get-status = "{query}"
            status-pattern = "^@JOB_ID@ "
            queued-pattern = " PD"
            running-pattern = " R"
            unknown-job-pattern = "no such job"
            [queues.local]
            default = true
            [submitscripts]
            "default" = ["local"]
            [runscripts]
            "default" = ["local"]
            "#
        ))
        .unwrap()
    }

    /// When a run is over: by its lock, what the scheduler says of its job,
    /// its recorded end and its heartbeat. A query without an answer is no
    /// end before the run recorded one, and no reason to wait after it.
    #[test]
    fn a_run_is_over_only_where_every_sign_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let running_lock = tmp.path().join("running.lock");
        let heartbeat = tmp.path().join("heartbeat");
        let beat = |age: u64| {
            let file = fs::File::create(&heartbeat).unwrap();
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age)).unwrap();
        };
        let run = |started: bool, recorded_end: bool, job: bool| RunRecord {
            started,
            recorded_end,
            job: job.then(|| JobRef::bare("42")),
            machine: "fake",
            requeue_end: recorded_end.then(chrono::Utc::now),
            running_lock: running_lock.clone(),
            heartbeat: heartbeat.clone(),
        };
        let says = |answer: &str| machine("scheduler", &format!("echo '{answer}'"));
        let (gone, queued, running, done, silent) =
            (says("no such job"), says("42 PD"), says("42 R"), says("42 CD"), says("timed out"));
        let ended =
            |run: &RunRecord, meta: &crate::mdb::meta::Meta| run.has_ended(|| Ok(Scheduler::named(meta, "fake")), false);
        let no_machine = |run: &RunRecord| run.has_ended(|| bail!("claimed by two"), false);

        // Its end recorded: over, unless the scheduler lists its job (queued
        // again, starting again or leaving). A state read by no pattern is
        // the ended job.
        for (meta, over) in [(&gone, true), (&done, true), (&silent, true), (&queued, false), (&running, false)] {
            assert_eq!(ended(&run(true, true, true), meta).unwrap(), over, "{:?}", meta.scheduler.get_status);
        }
        assert!(no_machine(&run(true, true, true)).unwrap());
        let long_ago = RunRecord { requeue_end: None, ..run(true, true, true) };
        assert!(ended(&long_ago, &queued).unwrap(), "past the requeue window");

        // A foreground run: the scheduler is never looked for. Its heartbeat
        // says nothing that its free lock does not.
        beat(0);
        assert!(no_machine(&run(true, true, false)).unwrap());
        assert!(no_machine(&run(true, false, false)).unwrap(), "interrupted");
        assert!(no_machine(&run(false, false, false)).is_err(), "about to start, or its submission is under way");

        // A submitted run without a recorded end: over once its job is gone,
        // and, where it started, it has gone silent too.
        assert!(!ended(&run(true, false, true), &gone).unwrap(), "it was alive just now");
        beat(HEARTBEAT_STALE_SECS + 60);
        for (started, meta, over) in [
            (true, &gone, true),
            (false, &gone, true),
            (true, &done, false),
            (true, &queued, false),
            (false, &queued, false),
        ] {
            assert_eq!(ended(&run(started, false, true), meta).unwrap(), over, "{:?}", meta.scheduler.get_status);
        }
        for started in [true, false] {
            assert!(ended(&run(started, false, true), &silent).is_err(), "no answer taken for an end");
            assert!(no_machine(&run(started, false, true)).is_err());
        }
        // Where the machine cannot tell an unknown job from a failed query,
        // a run that never started may still be in the queue.
        let mut vague = says("timed out");
        vague.scheduler.unknown_job_pattern = None;
        assert!(ended(&run(true, false, true), &vague).unwrap());
        assert!(ended(&run(false, false, true), &vague).is_err());

        // Its lock held: running, whatever else is recorded, and nothing asked.
        let _held = LinkLock::acquire(&running_lock).unwrap();
        for job in [true, false] {
            assert!(!no_machine(&run(true, true, job)).unwrap());
        }
    }

    /// A job of another machine, or a pid of another host, is never asked
    /// about: the run's own signs decide.
    #[test]
    fn a_run_from_elsewhere_is_judged_by_its_own_signs() {
        let tmp = tempfile::tempdir().unwrap();
        let asked = tmp.path().join("asked");
        let ended = |job_ids: &str, here: &str, started: bool, recorded_end: bool| {
            let meta = machine(job_ids, &format!("touch {}", asked.display()));
            let run = RunRecord {
                started,
                recorded_end,
                job: Some(JobRef::new("42", Some("some-other-host"), Some(7), None)),
                machine: "fake",
                requeue_end: recorded_end.then(chrono::Utc::now),
                running_lock: tmp.path().join("running.lock"),
                heartbeat: tmp.path().join("heartbeat"),
            };
            run.has_ended(|| Ok(Scheduler::named(&meta, here)), false)
        };
        assert!(ended("pids", "fake", true, true).unwrap());
        assert!(ended("pids", "fake", true, false).unwrap(), "started, and its lock is free");
        assert!(ended("pids", "fake", false, false).is_err());
        assert!(ended("scheduler", "other", true, true).unwrap());
        let err = ended("scheduler", "other", true, false).unwrap_err().to_string();
        assert!(err.contains("job 42 was submitted on machine fake"), "{err}");
        assert!(!asked.exists());
    }

    /// A run's two log files in a directory, for [`tail_log_until`].
    struct Logs {
        tmp: tempfile::TempDir,
        sources: [(&'static str, PathBuf); 2],
    }

    impl Logs {
        fn new() -> Logs {
            let tmp = tempfile::tempdir().unwrap();
            let sources = [("stdout", tmp.path().join("out")), ("stderr", tmp.path().join("err"))];
            Logs { tmp, sources }
        }

        fn lock(&self) -> PathBuf {
            self.tmp.path().join("running.lock")
        }

        /// What is printed, and how it ended.
        fn tail(
            &self,
            mode: FollowMode,
            stop: &AtomicBool,
            ended: impl FnMut(bool) -> Res<bool>,
        ) -> (String, Res<()>) {
            let mut out = Vec::new();
            let result = tail_log_until(&self.sources, mode, "sim attempt 0002", &self.lock(), ended, &mut out, stop);
            (String::from_utf8_lossy(&out).into_owned(), result)
        }
    }

    /// A follow goes on over every answer but "over", and then returns with
    /// all that was written before it.
    #[test]
    fn a_follow_returns_once_the_run_is_over_and_not_before() {
        let logs = Logs::new();
        let long: String = (0..300).map(|n| format!("line {n}\n")).collect();
        fs::write(&logs.sources[0].1, &long).unwrap();
        for held in [false, true] {
            let lock = held.then(|| LinkLock::acquire(&logs.lock()).unwrap());
            fs::write(&logs.sources[0].1, &long).unwrap();
            let mut asked = 0;
            let (out, result) = logs.tail(FollowMode::Out, &AtomicBool::new(false), |_| {
                asked += 1;
                if asked < 3 {
                    return if asked == 1 { bail!("no answer") } else { Ok(false) };
                }
                let mut log = fs::File::options().append(true).open(&logs.sources[0].1).unwrap();
                log.write_all(b"the last line\n").unwrap();
                Ok(true)
            });
            result.unwrap();
            assert_eq!(asked, 3);
            assert!(out.ends_with("line 299\nthe last line\n"), "{out}");
            // A live run from its last lines, any other whole.
            assert_eq!(out.starts_with("line 0\n"), !held);
            assert_eq!(out.starts_with("line 200\n"), held);
            drop(lock);
        }
        // No flag: the tail, with nothing asked.
        let (out, result) = logs.tail(FollowMode::None, &AtomicBool::new(false), |_| panic!("asked for nothing"));
        result.unwrap();
        assert!(out.contains("line 201\n") && !out.contains("line 200\n"), "{out}");
    }

    /// No log: an error once the run is over, naming the files looked for;
    /// before that the output may still come.
    #[test]
    fn a_missing_log_is_an_error_only_once_the_run_is_over() {
        let logs = Logs::new();
        let tail = |mode, ended: fn(bool) -> Res<bool>| logs.tail(mode, &AtomicBool::new(false), ended).1;
        for mode in [FollowMode::None, FollowMode::Both] {
            let err = tail(mode, |_| Ok(true)).unwrap_err().to_string();
            assert!(err.contains("sim attempt 0002 has no readable log"), "{err}");
            assert!(err.contains("out' and '"), "{err}");
        }
        tail(FollowMode::None, |_| Ok(false)).unwrap();
        tail(FollowMode::None, |_| bail!("no answer")).unwrap();

        // One of the two is enough, unless the other one was asked for.
        fs::write(&logs.sources[0].1, "a line\n").unwrap();
        tail(FollowMode::None, |_| Ok(true)).unwrap();
        tail(FollowMode::Out, |_| Ok(true)).unwrap();
        let err = tail(FollowMode::Err, |_| Ok(true)).unwrap_err().to_string();
        assert!(err.contains("Looked for '") && !err.contains(" and "), "{err}");
    }

    /// Ctrl-C while the run's state is being read stops the command there:
    /// the end of a follow, a failure where nothing was printed.
    #[test]
    fn an_interrupt_while_asking_is_not_streamed_past() {
        let logs = Logs::new();
        let interrupted = |mode| {
            let stop = AtomicBool::new(false);
            logs.tail(mode, &stop, |_| {
                stop.store(true, Ordering::Relaxed);
                bail!("no answer")
            })
            .1
        };
        interrupted(FollowMode::Out).unwrap();
        assert_eq!(interrupted(FollowMode::None).unwrap_err().to_string(), "Interrupted");
    }

    /// A finished run's log is printed whole and byte for byte; two of them
    /// each under a header that starts a line. Ctrl-C fails it (what was
    /// printed is a fragment); a reader that has gone away does not.
    #[test]
    fn a_finished_log_is_printed_whole() {
        let logs = Logs::new();
        let mut long: Vec<u8> = (0..60_000).flat_map(|n| format!("line {n}\n").into_bytes()).collect();
        long.extend(b"\xff no newline");
        fs::write(&logs.sources[0].1, &long).unwrap();
        fs::write(&logs.sources[1].1, "oops\n").unwrap();
        let follow_into = |mode, out: &mut dyn Write, stop: bool| {
            let mut out = out;
            tail_log_until(&logs.sources, mode, "x", &logs.lock(), |_| Ok(true), &mut out, &AtomicBool::new(stop))
        };

        let mut raw = Vec::new();
        follow_into(FollowMode::Out, &mut raw, false).unwrap();
        assert!(raw == long, "not byte for byte");

        let mut both = Vec::new();
        follow_into(FollowMode::Both, &mut both, false).unwrap();
        let both = String::from_utf8_lossy(&both);
        let headers: Vec<&str> = both.lines().filter(|l| l.contains("==> ")).collect();
        assert!(headers.len() == 2 && headers[0].contains("(stdout)") && headers[1].contains("(stderr)"), "{headers:?}");
        assert!(both.contains("line 0\n") && both.ends_with("oops\n"));

        let err = follow_into(FollowMode::Out, &mut Vec::new(), true).unwrap_err();
        assert_eq!(err.to_string(), "Interrupted");

        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        follow_into(FollowMode::Out, &mut Closed, false).unwrap();
    }
}
