# cactup: Subsuming SimFactory — Design Specification
<!-- spelling-check: skip -->

Status: draft for review
Audience: cactup implementers
Companion documents:
- `simfactory-docs.txt` — authoritative behavioral spec of simfactory2 (the system being replaced)
- `cactup-simfactory-design.txt` — the original cactup design notes (concepts, CLI sketch, MDB reorg)

This document is the consolidated, implementation-ready design for replacing
simfactory2 entirely with cactup. Where simfactory behavior is preserved, this
spec points at the relevant section of `simfactory-docs.txt` rather than
restating it. Where cactup diverges, the divergence and its rationale are stated
explicitly.

---

## 0. Decisions baked into this spec

These were settled during design review and are treated as fixed below.

| # | Question | Decision |
|---|----------|----------|
| D1 | Remote execution / source sync / `login` | **Dropped.** cactup is a local, per-machine tool. No `rsync` sync, no `--remote` SSH dispatch, no `login`, no trampoline/iomachine tunneling. You run cactup on the machine where the work happens. |
| D2 | Archive subsystem (petashare/uberftp) | **Dropped entirely.** No archive command, no drivers. |
| D3 | Cactus test-suite support | **Kept, as a first-class `cactup test run`/`test submit` command tree** separate from `sim` (§11). A testsuite runs against any built config — default the active config, or `--config C` — with **no separate test-config kind**. Test output lives under a dedicated, configurable **test-home** (`tests/`), *not* inside `simulations/`. Test run/submitscripts are marked `test = true` in the MDB and resolved by the §11.2 rules (this is the only test-marking; optionlists just use the §4.4 `default = true` flavor marker). simfactory's overloading of `sim` (empty-parfile sentinel, monster `output-NNNN/exe/` copytree) is *not* ported. |
| D4 | Restart / chaining & on-disk metadata | **On-disk simulation output preserved** (numbered `output-%04d` restarts, the `output-NNNN-active` symlink, `CACHE/`, `TRASH/`). simfactory's `SIMFACTORY/` metadata dir and `properties.ini` are an **implementation detail and are NOT preserved** — cactup uses its own TOML metadata. Per-simulation state lives in the simulation's own folder; the global cactup database holds only global cactup state and the installation registry. Checkpoint recovery is **out of scope**: the parfile and Cactus own it end to end (§8.8). |
| D5 | Where simulations live | `<sim-home>/<config>/<SimName>/...`, where the per-alias `<sim-home>` = `<machine simulation-home>/<alias>` (falling back to `~/.cactup/simulations/<alias>` when the machine omits `simulation-home`). The chosen sim-home is fixed at install time and recorded per-installation; a single simulation's directory may be overridden at create time with `--sim-dir` (see §8.1). There is no `--basedir` flag. |
| D6 | Config-level metadata storage | Per-installation **on-disk TOML**, not the global DB (see §7.4). |
| D7 | `@VAR@` substitution engine fidelity | **Literal `@NAME@` replacement plus two computed token families, `@ENV(…)@` and `@KNOB(…)@`**, each in a required form (unset or empty = hard error) and two `-OPTIONAL` forms (empty, or a quoted/bare default) — see §6.1. Comments (as the target file kind spells them) are copied through untouched. `ENV` reads the named environment variable at substitution time; `KNOB` reads the knob snapshot frozen with the variable set (§5). Everywhere (TOML and shell templates, parfiles). simfactory's `@(expr)@` Python-eval and ternary/word-operator sugar are **not** ported. Scripts and parfiles needing further logic use the Python `.py` escape hatch (see §6). |
| D8 | Machine-level thorn enable/disable toggles | **Kept** (see §7.5). |
| D9 | Optionlist on-disk format | **TOML + render step.** Optionlists are authored as TOML; cactup renders them to the native Cactus `NAME = value` optionlist before `make`. Render rules, the `VERSION` semantics, and ordering are specified in §7.8. |
| D10 | Pre-existing simfactory simulation dirs | **Greenfield / ignore.** cactup manages only simulations it created. A directory is recognized as a cactup simulation **iff** it contains `.cactup/simulation.toml`. cactup neither reads nor migrates legacy `SIMFACTORY/` simulations. |
| D11 | Global-DB locking | **Brief lock around DB access only.** The exclusive lock is held only while reading/mutating/persisting the database — never across a compile or a simulation run. Per-simulation coordination uses the simulation's own on-disk state, not the global lock (see §2.3). |
| D12 | Build flavor ↔ queue compatibility | **The flavor declares where its binary may run** (`[cactup.runs-on]`: `queues` and `gpu`). `sim submit`/`sim run` and `test run`/`test submit` enforce it; a `build submit` job's queue is never checked against it, since that job runs `make`, not the binary (see §4.4, §7.4, §7.9). |
| D13 | Linking & system libraries | **Fully static MUSL binary.** cactup deploys to clusters as a single copyable binary: the release artifact targets `x86_64-unknown-linux-musl` and must stay fully statically linked (`ldd`: "statically linked"). No crate that binds a system shared library (no openssl/native-tls — reqwest uses rustls; no libgit2 — git is pure-Rust gix; no pkg-config'd C deps); C code a dependency compiles in statically at cargo-build time is fine. Our own code never uses the `libc` crate directly — OS facts come from `/proc` or std (e.g. §2.3's pid probing). What neither offers, the build cache's compiler wrapper (§18.4) gets from `rustix`: sending a signal to another process and waiting on it by pid (`kill(2)`, `waitpid(2)`). The help gets the width of the terminal from it. `rustix` makes Linux system calls itself, without libc, so the binary stays static: the point is not to depend on the system's C library, not to avoid system calls std happens not to wrap. |
| D14 | Distribution, self-update & MDB generations | **CI builds, publishes and deploys; installed binaries keep themselves current.** Every passing `master` push builds static musl binaries for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` (reused unchanged when no build input changed), publishes `mdb/` as the `mdb` git branch, and deploys docs + binaries + `cactup-init.sh` + `latest.json` to GitHub Pages. A binary is a **dist** build iff CI stamped it (`CACTUP_DIST=1`, build id, date); any local cargo build is a **dev** build (repo `mdb/`, no sync, no self-update). Dist builds clone the MDB into `~/.cactup/mdb`, sync the newest commit of their own **MDB generation** (warning loudly when a newer generation exists), and update themselves per the `autoupdate` knob (`auto`/`notify`/`off`). Each build lives at `~/.cactup/bin/cactup-<build>` behind a `bin/cactup` symlink and substitutes that path for `@CACTUP@`, so a job runs the exact build it was submitted with. The published MDB is the one on-disk artifact with a compatibility promise, and the generation is its only mechanism (§17). |
| D15 | Shared build cache | **A compiler wrapper inside cactup, over an instance-wide store.** Objects one installation or configuration of an instance built are reused by the others whenever, and only when, compiling afresh would produce the same bytes. No existing compiler cache fits (none handles Fortran module files, and none shares a directory between hosts over NFS without POSIX locks), so cactup is its own: it stands in front of Cactus's object compiles, injected by a makefile fragment that leaves the optionlist and `config-data` untouched. The cache may only ever cost a miss: anything it does not fully understand compiles as if it were not there. Objects will be keyed by the cactup machine and by the host that compiles them, so that one filesystem spanning several architectures never mixes them, and nothing will be evicted automatically. On by default (knob `build-cache`, `serve`; decision 34); §18 says what it caches and how. |

Everything marked **ASSUMPTION** in this document is a smaller decision made to
keep the spec complete; flag any you want changed.

---

## 1. Overview & goals

cactup is a single, global command-line tool installed once per machine. It
manages multiple independent Cactus installations, builds configurations,
creates and runs simulations, and handles the cluster-specific drudgery
(scheduler interaction, templated submit/run scripts, machine detection) that
simfactory used to handle — but with a cleaner CLI and a global multi-install
model instead of one embedded simfactory per Cactus tree.

Hard goals:
1. **Preserve the on-disk simulation-output contract** so existing analysis
   tools that read simulation directories keep working (§9 is the binding
   contract).
2. Subsume every *user-facing* capability of simfactory that survives the §0
   decisions: build configs, create/run/submit/manage simulations, restart
   chaining, test suites, scheduler abstraction. (Checkpoint recovery is
   deliberately *not* on this list — it belongs to the parfile and Cactus, §8.8.)
3. Replace simfactory's embedded-per-tree model with one global tool managing
   N installations, each with M configs, each producing simulations.

Non-goals (dropped per §0): remote/SSH execution, source-tree sync, archiving.

### 1.1 Terminology (from `cactup-simfactory-design.txt`)

- **Cactus installation** — a self-contained Cactus tree. Identified by a unique
  **alias**. Typically lives at `~/.cactup/cacti/<alias>/Cactus`; the
  "installation directory" is one level above the Cactus root. `Cactus` is the
  ordinary case, not a fixed name: it is the thornlist's `!DEFINE ROOT`
  (`root-dir`, recorded once at install time — §8.1), which must name a real
  subdirectory of the installation directory — a `!DEFINE ROOT` that is
  absent, `.`, absolute, or contains `..` is a hard error at install.
- **Active installation** — the default target for installation-local commands.
- **config** — a particular build of Cactus within an installation (compile
  flags + thornlist). Each installation has an **active config**.
- **simulation** — a run of a config with a given parfile; owns its output
  directory and supports checkpoint/restart.
- **test run** (**test-sim**) — one execution of a config's testsuite (`make
  <config>-testsuite`); the simplified, one-shot analog of a simulation,
  living under **test-home** (§11.5). Runs against any built config (default the
  active config); there is no separate test-config kind (§11.1).
- **MDB (machine database)** — per-cluster scripts and metadata.
- **knob** — a global default value (allocation, email, queue, …).
- **task** — one MPI rank / process. Always. (`--tasks`, `TASKS`,
  `TASKS_PER_NODE` count ranks.)
- **CPU** — one core / hardware thread. Always. (`--cpus`, `CPUS_PER_TASK`,
  `MAX_CPUS_PER_NODE` count cores.) A task uses `CPUS_PER_TASK` CPUs.
- **availability vs. request** — hardware facts a node/queue *has* (the `max-`
  `[hardware]` keys, e.g. `MAX_CPUS_PER_NODE`) are distinct from what a job
  *asks for* (the §8.5 topology flags). The fill-the-node defaults bridge the
  two: a request left unset is filled from availability.

---

## 2. Process model & global state

### 2.1 The global database (`~/.cactup/database.json`)

Already implemented (`src/database.rs`). It is the **only** global mutable state
and is concerned **exclusively** with global cactup state:

- `cactup-version`
- `installations`: alias → `{ alias, release, path, thornlist?,
  current-release?, current-thornlist?, unfetched-repos? }`. `release` is
  `null` for a **custom installation** (`install --thornlist`), in which case
  `thornlist` records the absolute path it was installed from — the only thing
  that identifies such an installation, and what `show`/`list` name in place of
  a release. Omitted entirely for release installs.
  `release`/`thornlist` are **install-time provenance and are never rewritten**.
  `installation refetch --release TAG` / `refetch THORNLIST` instead record the
  optional `current-release` / `current-thornlist` keys (absent until the first
  explicit-source refetch; serde `default` + `skip_serializing_if`, so no
  `schema` bump), and `list`/`show` render both, e.g. "ET_2026_05, now on
  ET_2026_11". They are recorded whenever the refetched thornlist is adopted
  on disk, even if some repos were skipped as dirty or failed — the
  installation now tracks that list as authoritatively as the fetch allowed.
  `unfetched-repos` (optional, same serde `default` + `skip_serializing_if`,
  so no `schema` bump) is a map of repo name → `{ reason, thorns, detail? }`,
  recording exactly which repos the refetch did **not** fetch and why:
  `reason` is `skipped` (dirty local state, preserved on purpose — a
  supported workflow) or `failed` (an error — the user asked for the fetch
  and did not get it), `thorns` the thorns that repo backs (a failed
  download/external/symlink component backs itself, so counts stay
  consistent), and `detail` the dirty-state description or error text.
  Non-empty means the tree only **partially** conforms to the recorded
  thornlist — those thorns on disk still hold their previous contents, which
  `show`/`list`/`config show` report as a conformance caveat, failures
  angrier than skips (§3.2). It is cleared by any refetch that fetches every
  repo the thornlist names — the DB must not assert a tree state that does
  not exist; it now records the shortfall explicitly rather than withholding
  the provenance.
- `active-installation`
- **knobs** (new; see §5) — global defaults, one flat map (a `~/.cactup` lives
  on exactly one machine).
- **`detected`** (new; see §4.3) — the discovered machine, stamped with the
  hostname and login session that last verified it:
  `{ "name": "mike", "hostname": "mike1.hpc.lsu.edu", "session": "19840:590094" }`.
  One record, not one per hostname: a `~/.cactup` logically lives on one
  machine, and login and compute nodes of a cluster share it — but a
  `~/.cactup` on a filesystem shared between clusters does not get to carry
  one cluster's machine onto another unnoticed, because the stamp is what
  decides whether the name is trusted or re-verified.

**Version guard & on-disk schema policy.** On-disk state is versioned by an
integer **`schema`**, separate from the human `cactup-version` string. A newer
cactup reads every older `schema` it ever shipped and refuses a newer one with
"upgrade cactup"; the full rules (upgrade chains, sticky versions on write,
unknown keys put back, `frozen_read` records, fixtures) are §2.5.

The database does **NOT** store config metadata or simulation state. Those live
on disk next to the things they describe (D4, D6). Rationale: a simulation
directory is portable and self-describing; analysis happens long after the run;
the global DB must not become a single point of failure for per-sim state.

### 2.2 Path constants

| Constant | Value |
|----------|-------|
| `CACTUP_ROOT` | `$CACTUP_HOME` when set (non-empty, absolute), else `~/.cactup` (D14; the installer honors the same variable) |
| Installations root (default) | `<install-home>/<alias>/`, where `install-home` defaults to `~/.cactup/cacti` when the machine omits it (§4.2) |
| System MDB (production = dist build) | `~/.cactup/mdb/gen-<N>` → `<sha>/`: a per-generation symlink to a tree exported from `~/.cactup/mdb/repo/` (a bare fetch-only clone of the `mdb` branch); **read-only** to cactup, swapped atomically on sync (D14, §17.4) |
| System MDB (development = dev build) | `<project root>/mdb` (`CARGO_MANIFEST_DIR` at compile time) |
| Built-in `generic` | `~/.cactup/mdb-builtin/<hash>/generic` (extracted from the binary, keyed by a content hash of `mdb/generic`; used only when the system MDB lacks `generic/`) |
| cactup binaries | `~/.cactup/bin/cactup` → `cactup-<build>` (symlink to the current versioned build; retired builds are removed only by `cactup update --prune` — §17.2) |
| **User MDB (writable overlay)** | `~/.cactup/machines/` (user-created/customized machines; never touched by MDB updates) |
| Database | `~/.cactup/database.json` |

~~**ASSUMPTION:**~~ **Resolved by D14 (§17).** MDB source resolution mirrors the manifest repo handling already
in `src/manifest.rs`: in production cactup clones/updates the MDB git repo into
`~/.cactup/mdb`; in development a compile-time-selected constant points at the
in-repo `mdb/`. A `--mdb-path` global flag overrides for testing. "Production"
vs "development" is the CI build stamp (dist vs dev), not the cargo profile.

### 2.3 Locking & long-running commands (D11)

**The existing `Database::load()` holds the exclusive lock for the entire
process lifetime; this must change.** cactup now owns commands that run for
minutes-to-days — `cactup build` (compiles Cactus) and `sim run` (runs the
simulation in the foreground) — and the generated submit script re-invokes
`cactup sim run` on the **compute node** (§8.3). A machine-wide, whole-command
lock would (a) serialize all cactup activity on the machine, and (b) let a
login-node invocation collide with a compute-node `cactup sim run`, causing the
queued job to die on `try_lock`.

**Single-instance intent, best-effort safety.** The design assumes a user runs
**one** cactup instance at a time for a given `~/.cactup`; the locking below is a
best-effort guard to keep a careless second invocation (or a login/compute-node
overlap) from corrupting the database or per-sim state, not a full concurrent
multi-writer story.

Required model (D11):

1. A mutation acquires the global DB lock, re-reads the DB, mutates and
   persists it, and **releases the lock before** any long-running work begins.
   A command that needs to write a result at the end **re-acquires the lock,
   re-reads the on-disk DB, and applies a field-scoped write** (mutating only the
   specific keys it owns — e.g. one `installations` entry or one `knobs` entry —
   then persisting), rather than serializing a stale in-memory snapshot over the
   whole file. This prevents a long-running command from clobbering an unrelated
   change another invocation made while it worked. Field-scoped writes are
   the reason the persist path must re-read first: the whole-file
   `serde_json::to_string_pretty(self)` in `src/database.rs` is replaced by
   read-modify-write under the held lock.

   **Reads take no lock.** A plain read (`Db::read`, a snapshot nothing will
   persist) opens `database.json` directly. That is safe because the only
   writer is the locked read-modify-write above, which renames a complete,
   fsynced temp file into place: the path always names one whole version, so
   a reader sees either it or its successor, never a torn mix, and the lock
   would only have serialized readers against writers that rename already
   keeps apart. Locking each read cost every command several synchronous
   round trips on NFS (create, link, fstat, unlink, read back, remove) and
   made a read that raced an update fail outright. Fallbacks keep the worst
   case at the locked behavior: a missing file goes straight to the locked
   read (before the first write ever, every read takes it — the old cost); a
   stale NFS file handle (`ESTALE`, the file renamed over mid-read) or an
   unparsable file is retried a few times first; the schema guard's verdict
   is final. Freshness: a read returns a complete version, normally the
   current one — NFSv4 opens by name, and on a default (close-to-open)
   NFSv3 mount a renamed-over file's handle goes stale and the kernel looks
   the name up again. It can be a *previous* version only on a `nocto` mount
   (cached attributes and pages, up to `acregmax`), or on NFSv3 when a
   process on the writing host still had the old file open during the rename
   (that client keeps the old inode alive by silly-renaming it), until the reader's
   cached lookup revalidates (about `acdirmax`). That is harmless here,
   since a snapshot is never persisted and every mutation re-reads under the
   lock.
2. **`cactup sim run --restart-id N` (the compute-node path) does not depend on
   the global DB at all.** Everything it needs — the Cactus root, the
   executable, the config, the parfile, topology — is read from
   the simulation's own on-disk metadata (§9.3) and the explicit flags the
   submit script passes (§8.3). This decouples compute-node execution from
   login-node state and from the lock.
3. Per-simulation mutual exclusion (two `submit`s racing the same simulation)
   uses a lock file inside the simulation's `.cactup/` dir, not the global lock,
   so unrelated simulations never contend.
4. **Per-config build lock.** `cactup build` releases the global lock before
   invoking `make`, so two `cactup build <name>` for the *same* config in one
   installation could otherwise both write `configs/<name>/` and corrupt it. A
   lock file at `configs/<name>/.cactup-build.lock` serializes builds of the same
   config; builds of *different* configs never contend.
5. **Per-installation lock.** The per-installation on-disk TOML files
   (`installation.toml` — active config, sim-home; and `simulations.toml` — the
   name→dir registry, §8.1) are mutated by `sim create`, `sim delete`,
   `config use`, and `config delete`. A `link()`-based lock file at
   `<installation home>/.cactup/.cactup-install.lock` serializes those mutations
   so two commands in the same installation cannot race the registry or the
   active-config pointer; different installations never contend. These
   per-installation writes are **not** covered by the global DB lock (the global
   DB does not hold per-installation state — D6).
6. **Per-installation fetch lock.** `install`'s checkout and `installation
   refetch` mutate `<root-dir>/repos/` and the arrangement symlinks for
   minutes-to-an-hour. That is *not* a mutation of the item-5 TOML files, so it
   does not hold the per-installation lock (which would block `sim create`
   etc. for the whole fetch, against this section's premise). Instead a
   `link()`-based lock at `<installation home>/.cactup/.cactup-fetch.lock`,
   held **with a heartbeat** (like the item-4 build lock) for the duration of
   the fetch, serializes concurrent fetches of one installation. If a refetch
   ultimately changes a TOML or the DB, it acquires those locks briefly at the
   end, in the item-1 field-scoped style.

**NFS-safe locking (required).** `~/.cactup` and the sim-home are frequently on
NFS/Lustre, where `flock`/POSIX advisory locks are unreliable or silently a
no-op. All cactup locks — the global DB lock, the per-simulation lock, the
per-config build lock, and the per-installation lock — therefore use the
**`link()`-based** protocol (create a unique temp file, `hard-link` it to the
canonical lock path; the link succeeding is the atomic acquire; unlink on
release), which is atomic on POSIX including over NFS. cactup does not rely on
`flock` for correctness on shared filesystems.

**Stale-lock detection & cross-host liveness.** Each lock file records
the holder's `hostname` **and** `pid` and is (re-)stamped by touching its mtime.
Reclaiming a lock:

- **Same host** (recorded `hostname` == ours): the holder is alive iff `kill(pid,
  0)` succeeds; a dead pid means the lock is stale and may be broken immediately.
- **Different host** (the login-node-vs-compute-node case — you cannot probe a
  remote pid): liveness falls back **solely** to the mtime timeout. A lock whose
  mtime has not advanced for **`LOCK_STALE_SECS = 900`** (15 min) is treated as
  stale and broken. A live holder must re-stamp its lock mtime well within that
  window (see heartbeat cadence below). This is best-effort and assumes NFS
  clock skew between a cluster's nodes is bounded (minutes, not hours); cactup
  compares against the *file's* mtime as seen on the shared filesystem rather
  than mixing in local wall-clock, which keeps the comparison on one clock
  domain.

**Concrete liveness constants.** A live `sim run` (§8.4) touches its restart
`heartbeat` file and re-stamps any lock it holds every **`HEARTBEAT_SECS = 60`**;
the stale-restart reaper (§8.3) considers a restart's heartbeat stale only after
**`HEARTBEAT_STALE_SECS = 300`** (5× the cadence, to tolerate a missed touch or
NFS mtime lag) *and* only when live job status is `U` *and* the `running.lock`
is unheld — all three must agree. `LOCK_STALE_SECS` (900) is deliberately
larger than `HEARTBEAT_STALE_SECS` (300) so lock-breaking is strictly more
conservative than restart-reaping. These constants live in one place in the code
and are documented here as the source of truth.

**Persistence on exit.** The signal-/drop-based whole-file persistence in
`src/database.rs` is **removed for the long-running commands**, because under the
early-release model the process no longer holds the lock at exit and its
in-memory DB is stale — a drop/signal `persist()` would overwrite whoever holds
the lock now. Instead: every DB mutation is completed as a self-contained
locked read-modify-write (item 1) *before* the long-running work starts, so there
is no pending in-memory state to flush at exit. The `Drop`/signal hook is kept
only for the short, DB-only commands that legitimately hold the lock for their
whole (brief) lifetime, and it persists **only while the lock is still held**;
otherwise it is a no-op.

### 2.4 Interrupts & progress (required for every long-running path)

**Interrupt contract.** `main.rs` installs the process signal handler with a
grace count of 1: the **first** Ctrl-C prints a notice ("stopping…, Ctrl-C
again aborts instantly") and sets the global interrupt flag
(`gix::interrupt::is_triggered()`); the **second** aborts on the spot. The
notice is a promise, so every long-running path — any loop over
repos/thorns/files, child-process wait, network operation, or polling loop —
**must poll the flag** at per-item/per-tick granularity and stop within a
fraction of a second:

- Fail with an explicit "interrupted" error rather than returning partial
  results shaped like success. Where results are per-item reports
  (`fetch::execute`), unstarted items are recorded as *failures*, never
  silently dropped — an interrupted run must not masquerade as complete.
- `par::parallel_map` implements the contract for fan-out work; prefer it.
- Foreground children receive the terminal's SIGINT themselves; wait ~2 s,
  then kill (`sim::start::spawn_and_wait`). gix APIs take
  `&gix::interrupt::IS_INTERRUPTED` and abort in-flight work internally.
- Graceful wind-down is also what releases §2.3's locks and cleans
  tempfiles; an abort leaves lock corpses that block other hosts for up to
  `LOCK_STALE_SECS`.

**Progress contract.** No silent multi-second phases — a quiet pause reads
as a hang. Any phase that can plausibly exceed ~1 s on a real tree (~80
repos / ~400 thorns on NFS) renders prodash progress: a phase-scoped
renderer (`manifest::setup_prodash*`, shut down before normal printing
resumes), an item init'ed with a count and unit, a short-lived child naming
each in-flight unit, `inc()` per completion. The renderer's 500 ms initial
delay means fast runs never flash a bar, so "usually quick" is not a reason
to skip it. `setup_prodash_if_tty` is only for phases whose items never call
`info()`/`fail()` — those messages are printed by the render thread even on
a non-tty, and skipping the renderer would drop them.

One line per unit of work, and no nested bars. gix reports a whole progress
subtree — a status line it renames per fetch phase, a bar per phase, and
per-thread delta-resolution workers under those — and narrates throughput as
`info` messages; drawn verbatim, four concurrent component fetches are a
dozen flickering bars and a wall of `done 12.3MB in 1.2s` lines. Anything
handed to gix is therefore wrapped in a `progress::Line`, which collapses
that subtree onto its one item: labeled with the phase running now, filled
by whichever phase is actually *moving* (the server's "Compressing objects"
until the pack starts, then the pack's bytes, then the checkout's files),
and silent about gix's own chatter. The renderer's level filter stops at the
wrapped item. Every line is `<name>  <phase> <numbers>` anchored left, then
a bar of one constant width anchored right. prodash cannot lay a line out
that way on its own — it right-aligns each line's numbers against the widest
line drawn and gives the bar whatever is left, so both drift as the phases
change — so one `progress::Layout`, built per renderer from every name the
batch will carry, composes the numbers into the item's name, padded or
clipped to one text column, and gives the item a unit that prints nothing:
prodash is left drawing the bar alone, from the item's own step and bound.
The layout sizes the columns to the terminal (a third for the bar), fixes
the width of the name column across all of its lines (the headline and the
scrollback included), and renders the component's name louder than the
phase it is in, since prodash paints a task's whole name in one style and
the only way to split the two is to end that style inside the string. A
layout's clock rewrites every live line's numbers ten times a second, which
is what keeps gix's checkout current — it counts through the counter it
takes, never through the handle. Lines under a headline hang from it by
`├─`, the last one by `└─`: the headline numbers its children so the corner
lands on the line prodash draws last, and it is passed on the moment that
line finishes. Work that counts for itself with no phases — a plain download
— uses `Line::counting` instead. Every finished unit of work leaves exactly
one line in the scrollback: `succeeded` (green), `warned` (yellow: it
changed something the user did not ask for, like overwriting a dirty repo or
re-pointing an `origin`) or `failed` (red). Work that did nothing — a repo
already at the wanted commit — leaves nothing; the command's summary reports
those counts.

**§-reference hygiene.** Annotate code with spec section references (`§8.5`)
liberally — they are how contributors (human or agent) jump from a feature to
its contract here. But they are internal navigation, never user-facing: no
§-refs in anything cactup shows or emits — clap help (in `src/args.rs`, every
`///` doc comment and `help =`/`about =` string IS help output), `bail!`/
`anyhow!`/`println!` message strings, or generated file content (e.g. the
`.py` preamble). Put the reference in a plain `//` comment adjacent to the
string instead — trailing on the line, or just above the statement. Test
assertion messages, `#[cfg(test)]` fixtures, and comments in `mdb/` source
files are internal and may carry §-refs freely.

### 2.5 On-disk formats and versioning

This is the one place that states how cactup's files are versioned, read and
written; §7.4, §9.3 and the CLAUDE.md rule point here. The mechanism is
`src/format.rs`; the plan it came from is `design/format-versioning-plan.md`.

**Principles.**

1. **One version per format.** Every local record cactup writes and reads
   back has a `static` `Format` descriptor in the module that owns the record
   (the table below); `.sim`, `latest.json` and the caches have none. A local
   record carries an integer **`schema`** as its first key; a missing key
   reads as 1, and its struct holds no version field: `format::read` strips
   the key before the typed parse and `format::write` puts it back, first.
   The shared crate's interchange formats (`.sim`, `cactarium.toml`, the stack
   release) carry **`format`** as a required field of their own struct,
   checked by the crate's `generation::check` before the typed parse (a
   missing `format` is an error). Both are separate from the human
   `cactup-version` string.
2. **Read: version first.** The raw document is parsed, its version read, and
   a version newer than `Format::current` is refused with one message naming
   the file (`'<path>' was written by a newer cactup (<name> schema N; this
   cactup, <VERSION>, reads up to M); upgrade cactup`) before any typed parse.
   The verdict is final, including in the database's lock-free read; only a
   raw document that does not parse, or a stale NFS file handle, is retried
   (a torn or half-visible read). The
   closed `legacy` normalization (below) runs on every read, then an older
   file runs the upgrade chain `vN → vN+1` over the raw document, and the
   result is parsed. **Upgrades are
   kept forever. A read never rewrites the file** (rewriting on read races a
   concurrent writer): an old file reaches the current version the next time
   it is saved.
3. **Write: atomic, never over a newer file, sticky, keeping what it does
   not know.** Every write is a temp file in the same directory, fsync, and
   rename, so a reader sees the old file or the new one. `write` re-reads
   the target first: a newer version is refused, so a newer cactup's file is
   never overwritten; one that does not parse is overwritten with nothing put
   back. A writer serialized by a lock may instead read once with
   `read_for_write` and write with `write_over` (`Db::update`,
   `BuildAttempt::store_meta_keeping_job`): the refusal and the put-back come
   from that one read, and a file that does not parse fails the read instead
   of being overwritten. Use the pair only under the lock. The version written is the **oldest version, no older than the file
   on disk, that the format's down-chain reaches** while the content fits it
   (a down-step answers `CannotExpress` when the document uses something the
   older version cannot hold); a new file is written at the oldest version
   that holds its content. A format with no down-steps writes `current`.
4. **Unknown keys are put back, decided from disk.** Records are not
   `deny_unknown_fields` (the config record's `[runs-on]` reuses the MDB's
   strict `RunsOn` but is read through `tolerant_runs_on`, which drops unknown
   keys, so the rule holds). At write time the helper takes the disk document
   (after `legacy` and the upgrades), types and re-serializes it, and treats
   every key that does not survive the round trip as one this binary does not
   model. Those are copied into the new document only where the key is absent
   there, recursing into **maps only** (never into array elements: a
   reordered array would graft a key onto the wrong element), keeping the
   file's key order. So an older binary's rewrite keeps a newer one's
   additions (cactup releases from before November 2026 do not), and a key the writer cleared stays cleared. Two invariants
   follow: `skip_serializing_if` may only skip the field's deserialize
   default, and the version key never takes part in the comparison. A flattened
   `extra` table and `serde_ignored` were rejected: flatten buffers through
   serde's `Content` and keeps keys as they were when loaded (a compute-node
   write two days later would restore stale values), and `serde_ignored`
   reports nothing under `flatten`.
5. **`write`, `replace`, `write_replacing`, `write_private`.** `write` edits
   the record on disk (put-back as above). `replace` writes a record made
   anew (a build finishing, `BuildAttempt::create`, a test re-run in the same
   directory, the frozen config copy of `sim create`; the submit binary's
   build-finish config write is one): the same refusal of a newer file and the same
   sticky version, but **nothing is put back**, since a key a newer binary
   added to the old record says nothing about the new one.
   `Format::replace_whole` names sub-records a writer always rebuilds whole
   (dotted paths, `*` for any one key, for example
   `installations.*.unfetched-repos.*`); put-back never enters them, and
   `write_replacing` adds more for one write. `write_private` is `write` for a
   file that holds a secret (`~/.cactup/credentials`): the file is created
   owner-only (0600) and never has a wider mode, not even between the write
   and a later chmod.
6. **Modes.** A new file gets the mode a plain write would give it (0666 less
   the umask), not the temp file's owner-only 0600, because records in a
   group-shared Cactus tree must stay readable by the group. An existing file
   keeps its mode. Credentials are always 0600. (The umask is read from
   `/proc`; the binary links no C library, D13.)
7. **When a change needs a bump.**

   | Change | Bump? | Mechanism |
   |---|---|---|
   | New optional key whose absence means the old behavior and that an older binary can safely ignore | No | Older readers ignore it; older writers put it back (4), except inside array elements (`installation.toml`'s `[[added]]`, `[[added.thorns]]`), where an older writer drops it: accept that loss or bump. |
   | New key an older binary would get *wrong* by ignoring it | Yes | The down-step answers `CannotExpress` only when the key is used, so only files using the feature get the new version (the `.sim` `unpack` pattern). |
   | Rename, retype, removal, new meaning, stricter validation, new required key | Yes | The `vN → vN+1` upgrade, a new fixture, and, for a `frozen_read` record, the `vN+1 → vN` down-step. |
   | A change inside a cache | n/a | A fresh namespace (store `FORMAT`/`KEY_LABEL`, §18). |

8. **`legacy` is a closed list.** `Format::legacy` runs on every read, before
   the upgrades, on the raw document and holds same-version normalizations that shipped before
   versioning existed: the database's bare `detected-machine` string, and
   `build.toml`'s `variant` → `flavor` rename (which also brings the embedded
   config record to the current schema, so put-back compares it in the shape
   its writer writes). New changes bump; they do not join the list, and no entry is ever
   removed (a queued build may carry any of them).
9. **Embedded records.** The config record inside `build.toml` keeps its own
   `schema` through `parse_embedded` / `upgrade_embedded`: the same chain, a
   newer embedded record refusing the outer file on every path, read and
   write. The embedded copy is always *written* at `CONFIG.current`
   (`ConfigMeta::serialize_versioned`), and `BUILD`'s `legacy` lifts it to
   current. So the next bump of `CONFIG` must first make the embedded copy
   sticky; otherwise a newer binary's stop rewrites a queued build's record
   into one its older binary refuses, losing the build's outcome.

**Fixtures and the shape pin.** `fixtures/formats/<format>/` holds one file per
shipped shape (`v1.toml`, a `-noschema` variant where a format once had no
key, the `legacy` shapes) plus `current.{toml,json}`. A committed fixture is
never edited or deleted, with the one exception of `current.*`; the early
ones come from real files written by the code before the change, not by the
new serializer. Generic tests in `format::testing` run on every descriptor:
(1) every fixture loads, and writing it back and reading it again gives the
same value at the expected version; (2) the **shape pin**: each format builds
an `exhaustive_sample()` (a struct literal without `..`, so a new field fails
to compile; every `Option` is `Some`, every collection non-empty), and its
serialized form, compared as a parsed table, must equal `current.*`. When it
fails, an additive change copies the old `current` to a numbered fixture and
re-pins; anything else bumps. (3) A newer file is refused before the typed
parse, naming the file, and is left unchanged. (4) Unknown top-level and
nested keys survive a write, and a key the writer cleared stays cleared.
(5) A `frozen_read` format has every down-step: `downgrades.len() == current -
down_floor`. `tests/formats.rs` runs the compute path (`sim run --sim-dir`) on
a hand-built sim directory to check the same against the real binary.

**Who can be older than whom.** An older reader of a file comes from three
sources: (a) a queued job's **frozen binary** (`@CACTUP@`, §17.2), which runs
for months against files a newer login binary also rewrites; (b) **another
login binary** sharing `~/.cactup` (autoupdate off, an explicit
`bin/cactup-<old>`, a home shared between clusters); (c) **deployed clients**
of a server or update site.

| Format | Writers | Older readers | Newer → older | Older → newer |
|---|---|---|---|---|
| `database.json`, `installation.toml`, `simulations.toml`, `tests.toml`, `fetch-state.toml`, `credentials` | login binaries only (D11) | (b) | Same version: older binaries ignore new keys and put them back on write. A bump: older binaries refuse with "upgrade", which `cactup update` fixes, so avoid bumping. | Upgrade chain. |
| `simulation.toml` | `sim create`, `set_knobs` (login) | (a) every queued restart's compute binary | Sticky version and put-back: a newer binary writes nothing that must be understood into an existing file. | Chain. |
| `restart.toml` | the submitting binary S (submit, compute start/finish) and a newer login binary L (stop, clean, reaper, `job-stopped`) | (a) S | Sticky and put-back. | Chain. |
| `build.toml` (with the embedded config record) | S (submit, compute), L (stop) | (a) S | Sticky and put-back; the embedded record is written at `CONFIG.current`, so it must be made sticky before `CONFIG` next bumps (principle 9). | Chain, plus `legacy`. |
| `test.toml` | S, L | (a) S | Sticky and put-back. | Chain. |
| `cactup-config.toml` | S at build finish; L on build, the up-to-date refresh and the thornlist retarget | (a) S at `execute` start | Sticky and put-back. The 1 → 2 bump predates down-steps and is grandfathered (`down_floor` 2): §7.4's accepted narrow window. | Chain `[1 → 2]`. |
| `<sim>/.cactup/cfg/cactup-config.toml` | `sim create`, once, by `replace` | login readers (`sim export`) | Written once, at the oldest version that holds it. | The config chain. |
| `.sim` | `cactup export` | (c) every cactup import, the server | Written at the oldest generation that holds the content (`SimFile::required_format`), so a file needing nothing new stays readable by older cactups. | Reads generations 1 to `SIM_FORMAT`; a newer one is refused with an upgrade message, and a file claiming a generation older than its content needs is refused as invalid. |
| `bundle.toml` in a bundle (§8.13) | `cactup bundle` | (c) the cactup on another machine | Written once, whole. A newer one is refused with "upgrade". | Chain. |
| `cactarium.toml`, `cactarium-stack.toml`, `cactarium-sim.toml` | authors | the server | Read 1..=`MANIFEST_FORMAT` forever: tags are immutable. | n/a |
| Stack release (API JSON, `FrozenStack`) | the server | (c) all clients | Gated by the `api-generation` header, and cactup checks the release's `format` against the shared crate's `STACK_FORMAT` before the typed parse, so a newer one says to upgrade rather than failing on an unknown key. The server should keep answering older-generation clients in their generation beside the new one until a deliberate cutoff (a rule for the Cactarium repository). | n/a |
| `latest.json` | CI (`ci/assemble-site.sh`) | (c) every deployed binary and the installer | **Never versioned and never broken**: a refusal would leave old binaries unable to update themselves. It carries no version key; **the path is the version**. Keys may only be added (it is read leniently), and a change that cannot be additive is published at a new path beside the old one. | n/a |

**The hard case.** A newer L rewriting `restart.toml` at a bumped version
would make the older frozen S of a queued job refuse its own record. Three
rules prevent it: (1) a rewrite never raises a file's version unless its
content needs it; (2) a breaking bump of a `frozen_read` record ships its
down-step (test 5 enforces it), so L writes an old file back at its old
version; (3) L never writes something that must be understood into an
**existing** `frozen_read` record (a new restart created by L is run by L, so
it may carry the new version). If the rules are broken anyway, S fails
cleanly: at load, before it runs anything, with the upgrade message; or, mid
run, at its finish write, which refuses to overwrite the newer file (the
outcome is not recorded, but the file is never corrupted).

**Every format.** `frozen_read` marks records a queued job's frozen binary
reads; `down_floor` is the oldest version the down-chain reaches (nothing is
written older).

| File | Descriptor | Key | Current | `frozen_read` |
|---|---|---|---|---|
| `~/.cactup/database.json` | `database::DATABASE` (JSON; `legacy`: bare `detected-machine`) | `schema` | 1 | no |
| `<inst>/.cactup/installation.toml` | `installation::INSTALLATION` (chain `[1 → 2, 2 → 3, 3 → 4, 4 → 5]`, no-ops; down-step `[2 → 1]` unless some `[[added]]` has `libraries`, which an older writer would drop; down-step `[3 → 2]` unless the record has `linked-to` (a symbolic copy, §3.1), into which an older binary would write through its links; down-step `[4 → 3]` unless some `[[added]]` has `flesh` (a flesh package), which an older writer would drop, composing the base's flesh back beside the package; down-step `[5 → 4]` unless the record has a `claim-overrides` entry (`cactup claims override`), which an older binary would resolve without (`remove` could sweep a package that only an added dependency holds); once written as N a file stays N. Binaries released before the first bump read a schema-2 file's `root-dir` as `Cactus` on some paths, so with a custom `!DEFINE ROOT` they may report a missing tree instead of "upgrade") | `schema` | 5 | no |
| `simulations.toml` | `installation::SIM_REGISTRY` | `schema` | 1 | no |
| `tests.toml` | `installation::TEST_REGISTRY` | `schema` | 1 | no |
| `<inst>/.cactup/fetch-state.toml` | `fetch::FETCH_STATE` | `schema` | 1 | no |
| `~/.cactup/credentials` | `cactarium::CREDENTIALS` (written by `write_private`) | `schema` | 1 | no |
| `<sim>/.cactup/simulation.toml` | `sim::SIMULATION` | `schema` | 1 | yes |
| `output-NNNN/.cactup/restart.toml` | `sim::restart::RESTART` | `schema` | 1 | yes |
| `<test>/.cactup/test.toml` | `testsuite::TEST` | `schema` | 1 | yes |
| `.cactup-builds/NNNN/build.toml` | `build::attempt::BUILD` (`legacy`: `variant` → `flavor`) | `schema` | 1 | yes |
| `configs/<c>/cactup-config.toml` (and the sim's frozen copy) | `build::CONFIG` (chain `[1 → 2]`, `down_floor` 2) | `schema` | 2 | yes |
| `.sim` | shared crate, `SimFile` (`SIM_FORMAT`) | `format` | 4 | n/a |
| `bundle.toml` in a bundle (§8.13) | `bundle::BUNDLE` | `format` | 1 | no |
| `cactarium.toml`, `cactarium-stack.toml`, `cactarium-sim.toml` | shared crate (`MANIFEST_FORMAT`) | `format` | 2 | n/a |
| Stack release JSON | shared crate (`STACK_FORMAT`) | `format` | 1 | n/a |
| `latest.json` | none: the path is the version | n/a | n/a | n/a |

`replace_whole` per descriptor: `DATABASE` (`detected`,
`installations.*.unfetched-repos.*`); `SIMULATION` (`knobs`); `RESTART`
(`vars`, `knobs`); `BUILD` (`vars`, `knobs`, `outcome`); `TEST` (`vars`,
`knobs`, `results`); `CONFIG` (`sources`, `downloads`, `thorn-providers`,
`thorn-shapes`, `thorn-stamps`); the rest none.

**Deliberately unversioned.** *Caches*: the build cache's store (a
`v<FORMAT>/` namespace, each entry's format and label checked on read: a bump
is a fresh namespace, §18), compiler memos, `cc/events.jsonl` (kept per
build; the reader counts lines it cannot parse, §18.6), the inputs store
(content-addressed; its tree key carries its own label). *`cc/config.toml`*
in a build attempt: it names the exact binary that reads it
(`BuildConf.cactup`), a stronger stamp than an integer. *Lock stamps*: only
ever append lines; the parser ignores extras. *`log.txt`* is simfactory's
format; *CRL thornlists* are an external format. *`update-check` and
`*.retired`* are markers whose mtime is the content. The MDB sync stamp
(`.synced-<N>`) is best effort: a stamp that does not read is a missing one. The **MDB** is out of
scope: its generation mechanism (D14, §17) is its only one.

**The next change.** The shape is a read-side upgrade in one place, the
record's own `schema` bumped, never a rewrite on read. `build::CONFIG`'s 1 → 2
bump is the model for the upgrade only: it shipped no down-step and is
grandfathered (`down_floor` 2), so a `frozen_read` bump must also ship its
down-step, and `CONFIG`'s next bump needs the embedded copy made sticky first
(principle 9).

### 2.6 Certificate validation

The global `--no-validate-certs` accepts any certificate on every HTTPS
connection of the command: git, downloads, Cactarium, the update check and the
self-update that it may lead to, the MDB sync, and the probe of a remote before it
is published. It is per command; there is no knob, so nothing stays insecure
by accident. `src/tls.rs` is the one place that knows of it: each HTTP client
starts from its builder and each gix connection is opened or configured by it.
gix 0.85 cannot turn validation off with reqwest, and drops the cause of a
failed request, so git always speaks HTTP through a transport of cactup's own
over the same client.
svn gets `--trust-server-cert-failures`, hg `--insecure`; darcs has no option.
`cactup-init.sh --no-validate-certs` does the same for the installer's
downloads. Checksums and pinned commits are checked as ever. An update found
this way has only the checksum served beside it.

**Why a request failed** is said in a few words by `src/neterr.rs`, the same
for git, downloads, Cactarium and the probe: `invalid certificate (expired)`,
`connection refused`, `dns lookup failed`, `timed out`, `HTTP status 404 Not
Found`. `fetch::retry` decides by the same value: a refused certificate is not
asked again. A command that failed after one ends with a hint of one line.

---

## 3. CLI surface

Top-level (clap, mirroring `src/args.rs` style). Global flags: `-v/--verbose`,
`--manifest-url`, `--no-validate-certs` (§2.6), `--mdb-path` (new), `--machine <name>` (new; overrides
discovery — §4.3), `--installation <alias>` (new; target a non-active
installation for one command instead of `cactup use`-ing it first), and
`-K/--knob NAME=VALUE` (new, repeatable; overlay a knob for this one command —
§5.1). `-K` also accepts the two-token spelling `-K NAME VALUE`: a pre-pass
over argv folds it into `NAME=VALUE` before clap parses (clap's own variable
arity would swallow the subcommand name as the value), stopping at `--` and
never pairing a flag-like next token.

**`-f/--force` is per-command, not global.** The existing global `force` flag in
`src/args.rs` is removed in favor of per-subcommand `-f`, because its meaning
differs by command (overwrite an existing config/sim, force-stop a running job,
permanently delete instead of trash). Each use is defined at its command below.
Where a single command has more than one thing to force, `-f` is a **generic
"bypass all nagging"** umbrella that implies the specific flags; the specific
flags exist for callers who want to force exactly one thing. On `sim submit`/`sim
run`: `--overwrite` (replace an existing sim on implicit create),
`--no-sim-check` (use a config that does not match a `.sim` given in place of
the parfile, §8.3), `--force-queue` (bypass the optionlist↔queue compatibility
check, §4.4) and `--ignore-machine` (§7.4) are the specific flags, and `-f`
implies them all. `sim create` has `--overwrite`, `--no-sim-check` and
`--ignore-machine`; its `-f` implies them and also proceeds while a build of
the config is running.

There is no `--basedir` flag. A simulation's directory is fixed at create time
(defaulting under the installation's sim-home) and may be overridden only then,
with `sim create --sim-dir <path>` (§8.1, §8.2). Later `sim` subcommands locate
the simulation by name via the per-installation registry (§8.1), so they need no
path flag.

```
cactup install [release] [--alias …] [--no-prompt] [--install-prefix …] …   (existing)
cactup show                        (aggregate state view: active installation +
                                    active config + resolved machine; read-only,
                                    never prompts, never writes the DB)

cactup installation list [--all]                  (list installations)
cactup installation show [<alias>]                (details of one installation)
cactup installation use <alias>                   (set active installation)
cactup installation refetch [THORNLIST | --release TAG] [-f]
       [--overwrite-modified] [--overwrite NAMES] [--replace-thornlist]
       [--prune] [--quiet] [-n|--dry-run]         (re-run the component fetch —
                                                   see §3.2)
cactup installation delta [<alias>]               (how the source trees diverged
                                                   from the last fetch — §3.3)
cactup installation delete <alias> [-f]           (delete an installation: the
                                                   Cactus tree and cactup's files
                                                   beside it; the directory only
                                                   once empty, the default symlink
                                                   if it points there; refuses
                                                   while a build is in flight
                                                   unless -f)
cactup installation cp <alias> <new-name>         (copy an installation: the
       [--install-prefix P] [-s|--symbolic]        Cactus tree without configs/
                                                   and exe/, imports/, the
                                                   pristine thornlist, and the
                                                   installation record and fetch
                                                   state; new sim-home/test-home
                                                   for the new alias, no active
                                                   config, no simulations or test
                                                   runs; staged in
                                                   P/.cactup-cp-<new>.partial and
                                                   registered last; holds the
                                                   fetch locks of the source and
                                                   of what it links into; DB
                                                   entry records `copied-from`.
                                                   -s: a symbolic copy, below)
cactup installation reify <alias> [PATH…]         (make a symbolic copy's files
                                                   its own: every copy link under
                                                   PATH, or all of them, becomes
                                                   a copy, a repo's borrowed
                                                   objects are copied in, a link
                                                   to a file the source no longer
                                                   has is removed; all of them:
                                                   `linked-to` goes. Holds its own
                                                   and the source's fetch locks)
cactup inst …                      (the name shown in the help;
                                    `installation` is its alias)
cactup list [--all]                (top-level equivalent of `installation list`)
cactup use <alias>                 (top-level equivalent of `installation use`)

cactup build [<name>] [-f] [--thornlist P] [--flavor F] [--universe U | --no-universe] [BUILD FLAGS] [BUILD TOPOLOGY]
                                    (auto-selects foreground vs. queued per the
                                    machine's MDB entry — §7.9)
cactup build run    [<name>] …    [--config-dir P --attempt-id N]
                                    (force foreground build; the flagged form is
                                    the compute-node re-invocation — §7.9.1)
cactup build submit [<name>] … [--follow | --block]
                                    (force a queued build — §7.9)
cactup build list   [--long] [--all]
cactup build show   [<name>] [--long]
cactup build log    [<name>] [-f|--follow] [-o|--follow-out] [-e|--follow-err]
cactup build stop   [<name>] [-f]
cactup build prune  [<name>] [--keep N]
                                    (`build run`/`submit`/`list`/`show`/`log`/
                                    `stop`/`prune` monitor and manage a build
                                    attempt exactly as the `sim` equivalents
                                    monitor a simulation — §7.9. `<name>`
                                    defaults to the active config everywhere,
                                    like `config show`/`config delta`.
                                    **`cactup config build` no longer exists** —
                                    `cactup build` is the only spelling.)
cactup config show [<name>]
cactup config use <name>
cactup config delete <name>
cactup config delta [<name>]         (how the sources diverged from the last
                                      build of this config — §3.3)

cactup sim create [-f] [--overwrite] [--no-sim-check] <sim> <parfile> [--config C] [--sim-dir P]
cactup sim submit [-f] [--overwrite] [--no-sim-check] [--force-queue] [--universe U | --no-universe] <sim> [<parfile> --config C] <TOPOLOGY…> [--checkpt-buffer W]
cactup sim run    [-f] [--overwrite] [--no-sim-check] [--force-queue] [--universe U | --no-universe] <sim> [<parfile> --config C] <TOPOLOGY…> [--debug] [--checkpt-buffer W] [--restart-id N --sim-dir P]
cactup sim stop   <sim> [-f]
cactup sim clean <sim>
cactup sim delete <sim> [-f]
cactup sim show [<sim>] [--long] [--all]           (--all: across every installation — §8.1)
cactup sim output-dir <sim> [--restart-id N]      (prints active/Nth restart dir)
cactup sim log <sim>                              (tail stdout/err / formaline)

cactup test run    [--config C] [-f] [--overwrite] [--force-queue] [--universe U | --no-universe] <TOPOLOGY…> [<test>…]   (§11)
cactup test submit [--config C] [-f] [--overwrite] [--force-queue] [--universe U | --no-universe] <TOPOLOGY…> [<test>…]
cactup test list       [--long] [--all]
cactup test show       <name>
cactup test stop       <name> [-f]
cactup test delete     <name> [-f] [--purge]

cactup knob [<name> [<value>]]                    (§5)

cactup update [--check] [--prune]                 (D14, §17.3: install the newest
                                                   build, then force an MDB sync;
                                                   --check compares and modifies
                                                   nothing; --prune also removes
                                                   builds retired > 30 days, §17.2;
                                                   dev builds refuse)

cactup machine show [<name>] [--flavors]         (replaces print-mdb / list-machines)
cactup machine whoami                             (which machine am I on)
cactup machine create [<name>] [--from-existing [B]] [--no-prompt] [--no-discover]   (§4.7)
cactup machine delete <name>                      (§4.7; user-MDB machines only)
cactup machine forget                             (clear the cached detected machine — §4.3)
```

Most simulation/config commands operate on the **active installation** and its
**active config** unless overridden. `config`/`sim` commands fail fast if no
installation is active.

**Help.** The grammar is `cactup <SUBJECT> <VERB> [NAME] [OPTIONS]`, beside
plain commands (`install`, `import`, `show`, …). Every command with subcommands
gets a help page of cactup's own, written by `src/cli/mod.rs` over the clap
tree: usage lines, examples, "Common commands", and "Other commands"
(alphabetical in each), arguments, options, and the global options under a
heading of their own. A row says `<VERB>` after a command that needs one and
`[VERB]` after one that also works alone (`build`, `knob`). Which commands are
common, the usage lines, and the examples are the tables of `src/cli/tables.rs`;
everything else comes from the clap definitions, so a new command appears under
"Other commands" with no entry anywhere. A command without an entry in the
common table has one list, "Commands". `-h`, `--help`, `cactup help X`, and a bare
command that needs a verb show the same page. The usage line of every other
command is made there too, from its arguments: names first, then required
options, then `[OPTIONS]` (clap has the options first). Placeholders are in
capitals on every page. A page is laid out for the width of
the terminal, at most 100 columns, and 100 when there is none. The
documentation generator reads the same tables. The layout runs on every start,
compute nodes included, and does no I/O beyond asking for that width (D11).
What parses is defined by `src/args.rs` alone.

**What the help says.** The help of an option is one line of a page 100 columns
wide, without a final period, and there is no second paragraph. It says what the
option does, and names a real danger (`--no-validate-certs`: insecure;
`--in-place`: replaces the thornlist; `-f` of a start: replaces the simulation).
Defaults that take a formula, reasons, what an option implies, and what a server
does are in the user docs, never only in the help. A command may add up to eight
lines to its first one, for what a reader needs before typing it. "Cactus" is
what cactup installs; "Einstein Toolkit" is that one distribution, named for its
releases (`releases`, `--manifest-url`). A test (`help_is_terse`) holds all help
to this.

**Questions.** A command that can ask has an option that keeps it from asking:
`--no-prompt` (`install`, `machine create`: use the defaults), `-y`/`--yes`
(`add`, `remove`, `import`, `bundle import`, `sim export`, `sim pack`; the hidden
`--no-prompt` is the same option), and `-f`/`--force` (`inst delete`, `inst
refetch --prune`). `main` reads the first two (`Commands::asks_nothing`) and
calls `commands::never_ask`, so that no question of the command, however deep,
is asked: which machine this is (§4.3) and an untrusted snapshot (§8.10) are
then refused with the option that settles them. These questions are asked by
commands without such an option:

- the inputs of a .sim file (§8.9), by `sim create`, `sim run`, and `sim submit`;
- which machine this is, by any command (`--machine` answers it);
- an untrusted snapshot, by `inst refetch --release` and `bundle install`
  (`--risky-allow-untrusted-artifacts` answers it);
- the token, by `login` (its argument answers it).

The questions of `install`, `machine create`, `inst delete`, `inst refetch
--prune`, and `login` are asked with or without a terminal: the answers may come
from a pipe, and at the end of the input the default is taken (nothing is
deleted or pruned, and `login` fails). A question asked again after a refused
answer (the alias, the release) fails there instead, naming the option
(`commands::prompt_until`). All others need a terminal. Without one
`add`, `remove`, an untrusted snapshot, and an ambiguous machine are refused,
naming the option; `import`, `bundle import`, and a .sim file's inputs are
refused only where an answer is needed; `sim export` and `sim pack` take the
defaults.

`--quiet` prints less: `inst refetch` only the number of skipped repos, `sim run`,
`sim submit`, `test run`, and `test submit` no note about changed sources (which
names the option, but not when `import` started the simulation). It has
no short form, `-q` being the queue. `-s`/`--silent` was the name of both. It
still works everywhere, is hidden, and gets one yellow line on stderr before the
command runs, `Warning: --silent is deprecated. Use --no-prompt.` (or
`--quiet`), only when stderr is a terminal and never in a job (D11).

**Options where they act.** A command shows an option only where its own work
reads it. `tables::GLOBALS` has a row for every command that does something,
naming the global options read by it; `-K` is shown everywhere, a command with
verbs shows what any of its verbs shows, and `cactup --help` shows all. A new
command without a row shows none of the others, and a test asks for the row. A
global option is accepted everywhere all the same, without a word where it does
nothing: an alias may give it with every command (`--no-validate-certs` holds
for every connection of any command, updates included, shown or not).
`tables::HIDDEN` names a command's own options that do nothing there, or next to
nothing: the job options and `--block` of `build run`, `-o` and `-e` of `build`
and `build submit`, `--virtual-executable` of `build submit`, `-f` of `test
stop`, `-a`, `-m`, `-M`, `-J`, `-o`, and `-e` of `sim run` and `test run`, and
`-w` of `test run`. They still parse. `-J` still sets `@JOB_NAME@` and `-w`
`@WALLTIME@` (§8.5), and `-a`, `-m`, and `-M` their knobs (§5.1); a job option
that a foreground command ignores gets one line, `Warning: ignored in the
foreground: --queue, --nodes`, and `-o` or `-e` of any build `Warning: ignored
by builds: --out, --err` (§7.9, §8.5); `--block` is refused on `build run`,
`--virtual-executable` on `build submit` (§7.9). The options that only a job
script gives (`--config-dir`/`--attempt-id`, `--sim-dir`/`--restart-id` of `sim
run`, `--test-dir`/`--results-id`) are hidden with `hide = true`, and those runs
print no warning.

`main` parses through `cli::parse`, never `Args::parse`. The tests of
`src/cli` hold the tables to the tree, parse every example and every cactup
line of the job scripts in `mdb/`, and compare six pages with
`fixtures/help/*.txt` (`CACTUP_BLESS=1` rewrites them).

**Retired flags.** A flag that has been renamed stays *reserved* where it was
once accepted: it is never declared to clap — so no help text, completion, or
user doc ever shows it — and it is caught on the raw command line before clap
parses anything, stopping the command with a rename notice and the corrected
command line, whatever else is on it. A flag removed with nothing in its
place gets a notice saying why, and the suggested command simply drops it.
Retired so far: `--variant` on `build` (and `build run`/`build submit`), now
`--flavor`; `--variant` on `test run`/`test submit`, removed — the queue picks
test scripts, as it picks every script (§11.2); `--variants` on `machine
show`, now `--flavors`. They are kept indefinitely (`args::RETIRED_FLAGS`). This
paragraph is the one place they are documented: user docs never mention them.

**Symbolic copies (`installation cp -s`).** A symbolic copy makes the same
real directories as a copy, and in them, for every file of the Cactus tree
and of `imports/`, an absolute symlink to the same file in the source (a
*copy link*). Real all the same: `.cactup/`, the pristine thornlist, the
live thornlist (edited by hand, and an editor writes through a link), every
repo's `.git` (git accepts no `HEAD` that links elsewhere, and writes refs,
the index and reflogs in place), and any file named `.git*` (git reads
`.gitignore`/`.gitattributes` only from a file). A repo's object store
borrows the source's through `objects/info/alternates`, under a
`# cactup: …` marker line that tells it from the user's own lines. The
record names the source home (`installation.toml` `linked-to`, which made it
version 3: an older binary must refuse the copy rather than write through
its links).

Copy-on-write: nothing may open a copy link for writing. A checkout (gix's,
and git's) unlinks a link before writing the file, so a refetch gives every
file it changes a copy of the installation's own and leaves the rest links;
new objects land in the copy's store. cactup's whole-file writes (the
thornlists, `import`'s parfile, a download's temp file) remove a link first
(`cow::Cow::before_replace`); what writes in place (an svn/cvs/hg checkout)
has its directory reified first (`cow::Cow::reify`). Status reads
(`fetch::git::status_paths_until`, `local_edits`) count a link that resolves
to a regular file with the index entry's content and executable bit as that
file, unchanged (stat first, while the index is the copied one; else hashed),
so refetch's dirty guard, `inst delta`, a build's source state and
`sim export` see a symbolic copy as they see its source. Plain `git status` in
the copy still reports each link as a type change.

A symbolic copy follows its source: a file it has not made its own changes
when the source's does. So `installation delete` refuses a source while any
installation's `linked-to` names it (not even `-f`); refetch and add in a
source say which symbolic copies see the change; refetch and add in a copy
hold the source's fetch lock. A plain copy of a symbolic copy copies what its
links point at and copies in its borrowed objects; a symbolic copy of one
links to its paths (a chain). `installation reify` ends the dependence.

### 3.1 Command mapping from simfactory

| simfactory command | cactup equivalent | Notes |
|--------------------|-------------------|-------|
| `sim build` | `cactup build` (foreground or queued, auto-selected — §7.9) | §7, §7.9 |
| `sim create` | `cactup sim create` | §8.2 |
| `sim submit` | `cactup sim submit` | §8.3 |
| `sim run` / `run-debug` | `cactup sim run [--debug]` | §8.4 |
| `sim create-submit` / `create-run` | `cactup sim submit/run <sim> <parfile> …` | implicit create (§8.3) |
| `sim stop` | `cactup sim stop` | §8.6 |
| `sim cleanup` | `cactup sim clean` | §8.6 |
| `sim purge` | `cactup sim delete` | moves to `TRASH/` (§8.7) |
| `sim get-output-dir` | `cactup sim output-dir` | |
| `sim show-output` | `cactup sim log` | |
| `list-simulations` / `list-sim` | `cactup sim show` | |
| `list-configurations` / `list-conf` | `cactup config show` | |
| `sim create --testsuite` / `--select-tests` / test-suite run | `cactup test run`/`test submit [--config C] [<test>…]` | Own command tree, not a `sim` flag (§11). Runs any built config (default active); selection is the positional `[<test>…]` (default all); no empty-parfile sentinel. |
| `list-machines` / `print-mdb*` / `whoami` | `cactup machine show` / `whoami` | §4 |
| `interactive` | *dropped* | **ASSUMPTION**: rarely used; reintroduce later if needed. |
| `sync`, `--remote`, `login`, `execute` | *dropped* (D1) | |
| `checkout` | `cactup installation refetch` | Native CRL fetcher (§3.2); the Perl `GetComponents` is no longer downloaded or invoked anywhere. `install` uses the same fetch path. |
| `get-archived-simulation`, `list-archived-simulations` | *dropped* (D2) | |
| `setup` / `setup-silent` | `cactup machine create [--no-prompt]` (§4.7); `install` calls that form on an unrecognized host | Creates a local machine in the user MDB from `generic` with autodetected hardware, made into the kinds of machine inferred for the host (Slurm, CUDA). No per-tree `defs.local.ini`. |
| `remove-submitscript` | *dropped* | Submit/run scripts are resolved at submit time from the MDB, not baked into the config (§7.6), so there is nothing to remove. |

### 3.2 `installation refetch` and the native fetcher

cactup owns the component fetch natively (`src/thornlist.rs` CRL 1.0 parser +
`src/fetch/`): git via gix, http/https/ftp via reqwest, svn/cvs/hg/darcs by
invoking the system tool. The Perl `GetComponents` is neither downloaded nor
invoked; `install` and `installation refetch` share this one fetch path.

**Where the source tree lives.** The thornlist's `!DEFINE ROOT` names the
source-tree directory, and must name a real subdirectory of the installation
home: `install` validates the value before fetching anything, and a
`!DEFINE ROOT` that is absent, `.`, absolute, or contains `..` is a hard
error — the installation home holds `.cactup/` and the source tree side by
side, which is why the source tree cannot be the home itself (and why
escaping the home, via an absolute path or `..`, is likewise refused). The
resolved value is recorded **once, at install time**, as `root-dir` in
`installation.toml` (§8.1) and never re-derived — an installation's source
tree cannot move; the remedy for a thornlist that wants a different one is a
fresh install (and `installation refetch` runs the same validation, so a
thornlist that newly omits `ROOT` fails there too, before the recorded-value
comparison below). From here on this section writes `<root-dir>` for the
resolved directory (`Cactus` in the ordinary Einstein Toolkit case) and
`<installation home>` for the directory one level up. `install`'s optional
convenience symlink (`--symlink-prefix`/`--symlink-name`/`--no-symlink`)
follows suit: its default *name* is `<root-dir>`'s final component (every
valid `root-dir` has one).

Because `root-dir` cannot change after install, `installation refetch`
refuses — before touching anything, `--dry-run` included — a thornlist whose
`!DEFINE ROOT` differs from the recorded value; the error names both and
points at a fresh install as the remedy.

Refetch decisions come from **live git state only** (per-repo probe), never a
diff against the previously recorded thornlist. Classification per repo:
absent → clone; clean on the thornlist branch → fetch + fast-forward; clean
with the desired branch absent locally → fetch + create + check out. Everything
else — modified/staged/deleted tracked files, local commits, detached HEAD or
mid-rebase/merge, HEAD on another branch, changed remote URL, or a failed
probe — is **skipped and reported**, and fetched only under
`--overwrite-modified` (every skipped repo) or a targeted `--overwrite NAMES`
(just the named ones: a repo dir under `<root-dir>/repos/`, a full thorn
checkout, or a bare thorn name — case-insensitive, comma/space-separated,
repeatable).
Either way modified files are backed up first, to
`~/.cactup/refetch-backups/<alias>/<ts>/<repo>/`. Untracked files never block
a fetch but do block `--prune`.

The remote-URL comparison is canonical, not textual: scp-style
(`git@host:user/repo`), `ssh://`, `git://`, `https://`, `http://`, and
`file://`/local-path forms all normalize to the same key (userinfo, a numeric
port, host case, and a trailing `/` or `.git` are ignored); the path past the
host is still compared exactly, so a different owner is a genuinely different
repo. Forcing a repo skipped for a URL change — via `-f`/`--overwrite-modified`
or by naming it in `--overwrite` — rewrites its `origin` fetch URL to the
thornlist's URL, persisted to `.git/config` and always reported, before
fetching and checking out from it; this is the fork-adoption path (point the
thornlist at a fork of a component, then `refetch --overwrite <that repo>`).

**Pinned repos: `!REPO_COMMIT`.** A git section may carry
`!REPO_COMMIT = <full commit id>` (40 hex digits, or 64 for a SHA-256 repo;
abbreviations are refused, and so is a pin on any other `!TYPE`). It is a
cactup extension: GetComponents ignores directives it does not know, so an
older tool fetches the branch unpinned rather than failing. A pinned repo is
checked out **detached at exactly that commit** and is **never
fast-forwarded**: a refetch of an unchanged pin finds the repo already there
and leaves it alone without touching the network. `!REPO_BRANCH` keeps
naming where the pin came from — a branch, or a tag such as a Cactarium
track tag `mixed-precision/v1.4.0` — and is only a label plus the place to
look for the commit. The commit is fetched by its id alone at depth 1 when the
repo lacks it; a server that will not hand out an unadvertised commit
(protocol v0/v1 without `allowAnySHA1InWant`) gets the fallback of fetching
`!REPO_BRANCH` with full history and finding the commit there. Every
component of one repo must agree on the pin, as on URL and branch. A fresh
pinned repo is created empty with `origin` set to the URL (fetching every
branch, as a clone would) and then pinned; a failure before its checkout
began leaves nothing behind.

**Checked downloads: `!CHECKSUM_SHA256`.** A download section (`http`,
`https`, `ftp`) that checks out exactly one file may carry
`!CHECKSUM_SHA256 = <64 hex digits>`; on any other type, on a section of
several files (a hash names one), or with any other value it is refused. The
same kind of extension as `!REPO_COMMIT`: GetComponents keeps the directives
it does not know without reading them, and Cactus's ThornList readers drop
every `!` line, so the list still works anywhere, only unchecked. cactup
downloads to the usual temporary name and hashes it: a mismatch fails that
component, is not retried, and leaves the old file in place; a file already
there with the pinned content is kept without touching the network and,
like a repo already at its pin, leaves no line.

Classification of a pinned repo follows the rules above with one change:
the branch it happens to be on is no reason to skip it — local edits and
local commits still are. A clean **detached** HEAD is a pinned repo's normal
state, and whether cactup may move it depends on who put it there:
`fetch-state.toml` records, per repo, the commit each fetch left HEAD at and
the pin it fetched to (`commit`). Detached at the pin, or where cactup's
last fetch left it, the repo is cactup's to move — to a new pin, or back
onto its branch when the list drops the pin. Detached anywhere else is the
user's doing and is skipped (`detached HEAD at …`) unless forced; forcing a
pinned repo pins it. `installation delta` compares a pinned repo by commit
alone (its recorded branch is a label, not a branch HEAD should be on), and
`refetch --prune` treats an orphan detached exactly at cactup's pin as
clean.

**The arrangement link pass.** After every fetch, each git component's
`$TARGET/$CHECKOUT` is materialized as a **relative symlink** into
`<root-dir>/repos/<repo>[/<REPO_PATH>]`. This is what actually puts a thorn into
the build — a repo checkout on its own does nothing — so the links are as much
part of a conforming tree as the repos are. (Only git components get one:
downloads and external checkouts land straight under their `!TARGET`.)

cactup is deliberately stricter here than GetComponents' `ln -nsf`, which
overwrites whatever it can `unlink()` — any symlink, including a hand-made one
pointing somewhere unrelated — while its plain-checkout branches skip relinking
whenever *anything* already exists at the path, even a symlink resolving to the
wrong repo. cactup inspects instead: a correct link is left alone, a link into
`repos/` pointing at the wrong place is repointed, and anything else — a real
file or directory, or a symlink resolving outside `repos/` — is **never touched
and always reported**. Components whose target deliberately routes *through*
another component's arrangement symlink (the Einstein Toolkit list has one) are
linked last, so the path they resolve through already exists.

A fetch only reports what it encountered while running. `installation delta`
(§3.3) reports the standing state of these links at any later time, which is
where a link that was hand-replaced *after* the fetch shows up.

Flags follow the §3 umbrella rule: `-f` implies `--overwrite-modified`,
`--replace-thornlist`, and the prune confirmation, but not `--prune` itself
(a mode, not a nag); it supersedes any `--overwrite` selection (naming both
is not an error, just a note that `-f` already covers everything). An
`--overwrite` name matching nothing in the thornlist is a hard error, checked
before anything is fetched (so `-n` catches it too); a name matching a repo
that isn't skipped is not an error, just a note that there's nothing to
overwrite there. `--quiet` silences the skip-warning block only — it never
authorizes deletion. `-n/--dry-run` prints the full classification —
marking exactly the repos that would be forced under the given flags — and
touches nothing.

Reporting follows the decision, so the two can never disagree: the force
selection is resolved **before** anything about the plan is printed, and each
dirty repo is then announced exactly once, under the verdict this run will
actually apply to it. Repos being fetched over are reported as such (red,
"local state NOT preserved") and are never first announced as "skipped (local
state preserved)" and quietly overwritten later; the skipped group keeps the
yellow headline and is the only group offered the `-f`/`--overwrite` remedy,
which therefore always names a repo the remedy still applies to. `-n` marks
the same split with `FORCE:`/`SKIP:` labels rather than tagging a "SKIP:" line
with a contradicting "would be fetched" suffix.

**Selecting what to fetch: releases and `master`.** `install`'s positional
argument and `refetch --release` name a release tag in the manifest repo — or
the literal `master`, the tip of the manifest's master branch, which is newer
than every release. The manifest is fetched before either resolves, so
`master` always means the newest commit; it resolves through
`refs/remotes/origin/master`, never the local `master` that a clone leaves
frozen at clone time. `master` is never a default: `install` with no argument
— and the default its interactive prompt offers — is still the newest
release, and `cactup releases` lists tags only, closing with a line saying
master is there for the asking. The DB records the selector itself (the tag
name, or `master`); printed messages additionally name master's commit, since
`master` alone pins nothing.

A refetched thornlist (from `--release` or a positional `THORNLIST`) is
written verbatim to `<root-dir>/thornlists/installation-default.th` (the
**live, editable copy** — what a build reads by default) and
`<installation home>/installation-source.th` (the **pristine as-fetched
copy** — the source the installation was fetched from); divergence of the
live copy from the pristine one (compared as parsed component sets, not
text) means a hand edit → refetch refuses to replace it without
`--replace-thornlist`/`-f`. The DB records `current-release`/
`current-thornlist` (§2.1) without touching
install-time provenance, and does so on adoption even when repos were skipped
as dirty or failed; the shortfall is recorded in `unfetched-repos` (§2.1) and
reported by `show`, `list`, and `config show` alike, in two tones: **failed**
repos are an error (red, reported first, header word `INCOMPLETE`, remedy:
retry the refetch) while **skipped** repos are a supported choice (yellow,
header word `PARTIAL` when nothing failed, remedy: `refetch -f`/
`--overwrite-modified` if the skip was unintended). Refetch itself prints a
loud "Partial adoption" block with the same FAILED/skipped split whenever this
happens. A refetch does not rebuild configs; it warns per config (§7.4).

Both names are recent: before the rename both copies were called
`einsteintoolkit.th`, which said nothing about which was which and read as
"stock Einstein Toolkit" even when it held a custom list. An installation
created under the old scheme is migrated in place — both files renamed, and
any config that recorded the old live path retargeted — by the first `cactup`
command that resolves it; the migration is best-effort and idempotent, and a
read falls back to the old name if it hasn't run yet, so nothing breaks if it
can't.

### 3.3 `installation delta` and `config delta`

Two read-only views of "how does the tree on disk differ from what cactup
believes about it". Neither takes a lock, writes anything, or touches the
network. They differ in the **baseline** they compare against:

- **`installation delta [<alias>]`** — against **the last fetch**
  (`<installation home>/.cactup/fetch-state.toml`): *what have I changed
  since cactup put these sources here*. An installation with no fetch record
  says so rather than rendering every repo as diverged; local modifications
  are still reported.
- **`config delta [<name>]`** — against **the last build of that config**
  (`sources`, `thorn-providers`, `thorn-shapes` and `thorn-stamps` in its
  metadata, §7.4): *what would rebuilding pick up*. These are exactly the
  source-derived inputs the rebuild decision acts on (§7.8 rules 4 and 5), so
  the two can never disagree. A changed thorn is named once, under the
  strongest of its changes: a new provider, then a new shape (both cost the
  thorn its build state), then edited files.

**`installation delta` reports two independent things, because the tree can
diverge in two independent ways.**

1. **Per repo**, from a git status walk of `<root-dir>/repos/<repo>`: a moved
   HEAD, a changed branch, modified tracked files, untracked files (which never
   affect a build but do block `--prune`; a path the thornlist itself checks
   another component out into — a `!TARGET` that resolves, through the
   arrangement links, to inside this repo, as pretty-bhns puts FUKA inside
   KadathThorn — is that component's, not an untracked file here), a repo the fetch recorded that is no
   longer on disk, and a repo directory that **cannot be inspected as a git
   repo at all** — most often because someone replaced the checkout with a
   hand-built variant that has no `.git/`.
2. **Per thorn**, from the arrangement symlink each git component owns (the
   link pass, §3.2). A repo can be a pristine checkout while the arrangement
   entry that puts its thorn into the build is something else entirely, and no
   per-repo walk can see that — the divergence is not *inside* any repo. Each
   link is classified without touching it: sound; **a real file or directory
   standing in for the link** (a hand-placed thorn — cactup will never
   overwrite it and the build compiles it as-is); a symlink pointing **outside
   `repos/`** (hand-made or another tool's, equally untouchable); a symlink
   into `repos/` at the **wrong thorn** (a refetch would repoint it); a link
   whose **target is not there**; and **no link at all** for a thorn the
   thornlist names.

   The fetcher collapses the first two into one "not mine, don't touch"
   outcome, which is right for *acting* on them and wrong for *reporting* them:
   a hand-placed thorn and a foreign symlink call for different responses, so
   this view keeps them apart. Both the report and the fetcher resolve the link
   path through the same code, so they cannot disagree about which path on disk
   is a given thorn's link.

Resolving ~400 thorn links walks each path component with a `canonicalize` at
each step, so both phases fan out over the parallel pool under progress, like
every other whole-tree walk.

## 4. The machine database (MDB)

Reorganized per `cactup-simfactory-design.txt`. The goal is **minimal divergence
from simfactory's MDB content** — only the structural/feature-driven changes
below.

### 4.1 Layout

```
mdb/
  <machine>/
    meta.toml                       # machine metadata (TOML + literal @templating@)
    hostname.regexp                 # one Rust regex claiming this machine's hosts (optional)
    discover.py                     # def is_machine(hostname: str) -> bool (optional)
    optionlists/
      <flavor>.toml                 # build option lists (TOML + @templating@);
                                    # each file IS one flavor (§4.4)
    runscripts/
      <script>.sh                   # or <script>.py
    submitscripts/
      <script>.sh                   # or <script>.py
    buildsubmitscripts/             # optional (§7.9)
      <script>.sh                   # or <script>.py
```

**No top-level index (D1).** There is no `mdb/meta.toml`; the authoritative data
is the per-machine `<machine>/meta.toml` only. `cactup machine show` and
discovery enumerate machines by listing the (few) per-machine directories and
reading each `meta.toml` — a directory scan whose cost is negligible for the
machine counts cactup deals with, and one fewer file to keep in sync. (The
top-level `GENERATION` and `GENERATIONS.md` files are not an index; they
version the published MDB — D14, §17.5 — and machine enumeration skips them.)

**Two-layer MDB (read-only system + writable user overlay).** cactup resolves
machines from two roots:

1. **System MDB** — `~/.cactup/mdb` (prod, git-cloned) or the dev path. Read-only
   to cactup; an MDB update overwrites it. Ships the built-in `generic` machine
   (§4.6) and any ported clusters.
2. **User MDB** — `~/.cactup/machines/`. Writable; holds machines created by
   `cactup machine create` (§4.7). Never modified by MDB updates.

A machine present in **both** layers resolves from the **user MDB** (it wins),
so a user can override a shipped machine without editing the cloned repo (which
would be clobbered on update). Discovery (§4.3) and `machine show` scan both
layers, but name-shadowing is applied **first**: when a machine name exists in
both layers, only the user-MDB copy participates — only its matchers are run
for that name, and only it is listed — so overriding a shipped machine never
produces a spurious double-match (§4.3) against its own system-layer original.
Each layer has the same internal structure (per-machine directories; no
top-level index — D1).

### 4.2 `<machine>/meta.toml`

TOML port of simfactory's `mdb/machines/<name>.ini` (`simfactory-docs.txt` §8).
**All recognized simfactory machine keys are carried over**, with these changes:

- Keys that only existed for the dropped subsystems are removed: `iomachine`,
  `trampoline`, `rsynccmd`, `rsyncopts`, `sshcmd`, `sshopts`, `localssh*`,
  `archivetype`, `archiveuser`, `archivebasepath`, `archivehostname`,
  `archivetoolspath`. (Remote/archive are gone — D1, D2.)
- `aliaspattern` (hostname regex) is **removed**; replaced by the
  `hostname.regexp` / `discover.py` matcher files (§4.3).
- `submitscript` / `runscript` / `optionlist` single-filename keys are
  **replaced** by the per-machine `optionlists/`, `runscripts/`,
  `submitscripts/` directories: optionlist **flavors** discovered from the
  directory, and the **queue→script routes** of `[submitscripts]` /
  `[runscripts]` described in §4.4. (This is the headline MDB change.)
- `env-setup` (shell setup, usually module loads) is kept verbatim. Unlike
  simfactory (where it fed only submit/run scripts), cactup applies `env-setup`
  to **all three** execution phases by default — **build**, **submit**, and
  **run** — because a Cactus build usually needs the same module environment as
  the eventual run (compilers, MPI, etc.), and requiring the user to duplicate it
  was a common footgun. For phase-specific additions there are three optional
  companion keys — **`build-env-setup`**, **`submit-env-setup`**, and
  **`run-env-setup`** — each *appended* to `env-setup` for that phase only. The
  effective environment for a phase is `env-setup` followed by the matching
  `<phase>-env-setup` (empty when unset). This is opt-in granularity: a machine
  that needs no per-phase difference sets only `env-setup`; a machine that (say)
  loads a debugger module only when building sets `build-env-setup`. §6.1
  specifies how each block is injected for `.sh` vs `.py` templates and for the
  build's `make` invocation. (Generations 1 and 2 spelled the companions
  `env-build-setup` / `env-submit-setup` / `env-run-setup`; generation 3
  renamed them, with no reader for the old names — §17.5.)
- **Provisioning keys (generation 3).** Beside each setup, a provisioning
  step of its own: **`provision`** runs wherever `env-setup` does (every
  phase), and **`build-provision`**, **`submit-provision`** and
  **`run-provision`** in their phase only. A setup *describes* the
  environment (exports, module loads) and must run through anywhere; a
  provisioning step *makes or fetches* what the phase needs (a conda
  environment, a stub file under `$HOME`), which only works on the machine
  itself. Within a phase the order is: the effective setup (a provisioning
  step may need it, e.g. a module that provides `curl`), then `provision`,
  then the phase's own `<phase>-provision`. Each runs in a subshell of its
  own, under `set -e`, so nothing it exports or changes in its shell reaches
  the phase, and a failure stops the script it is in (the build, the submit
  script, the run script) with its status, whether or not that script runs
  `set -e` itself. They are frozen and injected exactly where the setups are
  (§6.1), never before the scheduler's own commands (`submit`,
  `blocking-submit`, `get-status`, `get-status-many`, `stop`, `exec-host`:
  run on the login node, the queries over and over), never
  run by `cactup cache doctor` or the MDB's setup check (§18.12), and not
  part of the build cache's key (§18.5: they cannot change the environment a
  compile sees).
- **Universe-level env-setup overrides.** A `[universes.<name>]` table (§4.8)
  may itself carry `env-setup` / `build-env-setup` / `submit-env-setup` /
  `run-env-setup` and `provision` / `build-provision` / `submit-provision` /
  `run-provision`, alongside its wrapper keys (or with no wrapper at all — an
  identity universe, §4.8). Where set, a key in the universe table **replaces**
  the machine `[environment]` key of the same name, **key-by-key**, for any
  phase executed in that universe; a key the universe table omits still falls
  back to the machine's `[environment]` value. The concatenation that produces
  the effective per-phase block (`env-setup` then `<phase>-env-setup`, §6.1) is
  otherwise unchanged — it is simply evaluated against whichever of the two
  (universe or machine) key is in force. The provisioning keys follow the
  same rule, so a universe that sets none inherits the machine's and runs
  them: inside its wrapper (a container) in a build or run script, which
  cactup starts through the universe, and wherever the scheduler starts it
  in a submit script, whose universe only picks the setup and the
  `submit` command's wrapping; a universe sets
  an empty value (`provision = ""`, `build-provision = ""`, …) to turn the
  machine's step off there. (Generation-2 overlays need care here: a
  universe that set its own `env-setup` used to replace the machine's whole
  setup, creation lines included, so moving those lines into the machine's
  `provision` makes that universe run them unless it sets `provision = ""`;
  `GENERATIONS.md` says so.) See §4.8 for the full resolution
  story (including which universe is "in effect" for a given phase).
- Scheduler keys carried over (semantics unchanged; names kebab-normalized —
  see the key-naming note below): `submit`, `interactive-cmd`, `get-status`,
  `stop`, `submit-pattern`, `status-pattern`, `queued-pattern`, `running-pattern`,
  `holding-pattern`, `exec-host`, `exec-host-pattern`, `stdout`, `stderr`,
  `stdout-follow`, `max-queue-slots`.
- One scheduler key is new, with no simfactory ancestor: **`blocking-submit`**
  (§7.9, §10) — the exact analog of `submit` except that it does not return
  until the job it queues has *finished*: `sbatch --wait @SCRIPTFILE@` where
  `submit` is plain `sbatch @SCRIPTFILE@`, `qsub -W block=true @SCRIPTFILE@` on
  PBS Pro, or (on a machine whose `submit` backgrounds the script and echoes
  `$!`) that same command with `wait $pid` appended. It is optional and read
  only for `cactup build submit --block`; a machine that omits it still
  supports `--block`, via the emulated poll-until-outcome loop instead of a
  native blocking command. It is a *flavor* of `submit`, never a replacement:
  every other submission on the machine still goes through `submit`, so
  declaring `blocking-submit` without it fails validation rather than
  producing a machine that submits nothing.
- **Walltime ceiling (single, unambiguous rule):** the per-queue
  `[queues.<q>].max-walltime` is authoritative. The machine-level `max-walltime`
  (under `[scheduler]`) is the **fallback** used only for a queue that omits
  `max-walltime`. The effective ceiling for auto-chaining (§8.8) is therefore:
  chosen queue's `max-walltime` → machine `max-walltime` → built-in
  `365-00:00:00` (one year). Both keys share the same kebab name `max-walltime`
  and are disambiguated purely by **table scope** (`[queues.<q>]` vs
  `[scheduler]`), not by spelling. Both use the canonical walltime form defined
  in §8.5 — `[D-]H:M:S` — parsed to an integer number of seconds internally,
  so comparisons and the chaining division are unit-consistent regardless of how
  the value was written.
- Hardware/capacity keys **stripped to what submit/run scripts actually
  consume**, and renamed for what they mean to cactup (honoring the task=rank
  / CPU=core terminology): `ppn` → `max-cpus-per-node` (it is CPUs/cores per
  node, **not** ranks), `num-threads` → `default-cpus-per-task` (the default
  `CPUS_PER_TASK` when `--cpus` is omitted), `num-smt` → `threads-per-cpu`,
  `memory` kept (plus the `autodetect` control flag, §4.6). Two keys are new,
  with no simfactory ancestor: `max-gpus-per-node` and `default-gpus-per-task`,
  the GPU counterparts of the two CPU keys (§8.5). simfactory's
  informational keys (`spn`, `mpn`, `nodes`, `max-num-threads`, `max-num-smt`,
  `min-ppn`, `cpu-freq`, `flop-per-cycle`, cache descriptors, `efficiency`,
  `quota`, `cpu`) are dropped on port — nothing consumed them. Each kept key
  may be set machine-wide in `[hardware]` and/or overridden per-queue in
  `[queues.<q>]` (§4.2).
- **`[paths]` values resolve at use time, not at MDB load** — `@USER@` plus
  any `@ENV(NAME)@` reads (§6.1; unset or empty env var = hard error). Use-time
  resolution lets an entry whose paths need the machine's own environment
  (e.g. `simulation-home = "@ENV(SCRATCH)@/simulations"` for TACC's hashed
  scratch root) load and validate on any host; the hard error fires only when
  a path is actually needed (`install` / `sim create` / `test`). `machine
  show` prints resolved paths when the host can resolve them and the raw
  templates otherwise.
- **`simulation-home`** (the renamed successor to simfactory's `basedir`) and
  **`install-home`** (the renamed successor to simfactory's `sourcebasedir`) are
  the two per-machine root-path keys; both are **optional** and behave the same
  way — a machine may set either, both, or neither, and each has its own fallback:
  - `simulation-home` is the per-machine **simulation-output root**; omitted →
    fall back to `~/.cactup/simulations`. Simulations live under
    `<simulation-home>/<alias>/…` (§8.1). Real clusters set it to fast/large
    storage (e.g. `simulation-home = "/work/@USER@/simulations"`) so output does
    not land on the small-quota home filesystem.
  - `install-home` is the per-machine **default install prefix** — the
    machine-scoped default for `cactup install` when `--install-prefix` is not
    given; omitted → fall back to `~/.cactup/cacti`. Installations live under
    `<install-home>/<alias>/` (as today). A cluster whose `$HOME` is too small to
    hold a Cactus build sets `install-home` to roomier storage (e.g.
    `install-home = "/work/@USER@/cacti"`), the same home-quota escape valve
    `simulation-home` provides for output. `--install-prefix` on `cactup install`
    still overrides per-install. (This subsumes simfactory's `sourcebasedir`,
    whose other jobs — remote-sync paths and machine disambiguation — are gone
    under D1/§4.3.)
- **`test-home`** is the per-machine **testsuite-output root**, the direct
  analog of `simulation-home` for the `cactup test` subsystem (§11.5); optional,
  omitted → falls back to `~/.cactup/tests`. Test runs live under
  `<test-home>/<alias>/…`, kept entirely out of `simulation-home`. Clusters set it
  to fast/large storage (e.g. `test-home = "/work/@USER@/tests"`) for the same
  home-quota reason as `simulation-home`.
- `scratch-home` kept. If set, it is exposed to scripts as `@SCRATCH_HOME@`
  (with `@USER@` substituted) for run scripts that stage to fast scratch; it is
  otherwise unused by cactup itself. A machine that does not set it leaves
  `@SCRATCH_HOME@` empty.
- **`build-cache-home`** (optional) is where the build cache keeps its
  objects (§18.7); omitted → `<install-home>/.cactup-build-cache`, beside the
  installations (the `install-home` fallback applies, so
  `~/.cactup/cacti/.cactup-build-cache`). A serving build writes a cold
  Einstein Toolkit's worth of objects (about half a gigabyte in some three
  thousand files) there, from compute nodes too; next to the installations is
  where builds already do their I/O, and storage a site gave them is purged
  less than scratch. No machine in the MDB sets it: the default follows
  `install-home`. It is for a site whose builds belong somewhere else.
  `@USER@` and `@ENV(NAME)@` work as in `simulation-home`; a per-user
  directory, since anyone who can write in a store can put objects into
  every build that reads it. Unlike the other paths it is resolved leniently
  (`objcache::store_root`): a value that cannot be resolved (an `@ENV(…)@`
  unset) is passed over for the next place with one line, never failing a
  build, a simulation or an install. A purge of the store's storage costs
  misses later, never a wrong object.
- **`inputs-home`** (optional) is where `cactup import` keeps a `.sim`'s
  downloaded and unpacked inputs (§8.9); omitted → `~/.cactup/inputs`. A
  cluster puts it on a work or scratch filesystem the compute nodes see,
  beside `simulation-home`: inputs are often large, and the simulation reads
  them where they were unpacked. `@USER@` and `@ENV(NAME)@` work as in
  `simulation-home`. Like `build-cache-home` it is left out of
  `Meta::paths_for` and resolved only by its one user (`inputs::inputs_dir`),
  so a value that cannot be resolved here fails an import, never a build or
  a simulation. A fixup bakes an unpacked tree's absolute path into its
  files, so a tree is good only where it was unpacked: moving `inputs-home`
  means unpacking again there.
- **Every `[paths]` key has a knob of the same name** (§5): `install-home`,
  `simulation-home`, `test-home`, `scratch-home`, `build-cache-home`,
  `inputs-home`, an
  absolute path that wins over the machine's value for the user who sets it
  (`Meta::path_for`/`Meta::paths_for`; a machine value a knob overrides is
  not resolved at all). They are read where the machine's are, on the login
  node: `simulation-home` and `test-home` when an installation's homes are
  fixed (install time, or `cactup use` backfilling them), `install-home` for
  the install-prefix default and the build cache's place, `scratch-home`
  when a restart's, a test's or a build's variables are assembled — so a
  compute-node run sees the value frozen into its metadata (D11).
- Thorn-toggle keys kept (D8, §7.5): `enabled-thorns`, `disabled-thorns`, and
  their `-default`/`-local` variants collapse to plain `enabled-thorns` /
  `disabled-thorns` arrays in TOML (the `-default`/`-local` split existed only
  for the `defs.local.ini` layering, which is gone — §5.3).
- `make` / `make-jobs` kept (§7.7).
- **Queued builds (§7.9): new `[build]` keys and a new script kind.** Some
  clusters forbid `make` on a login node — the build itself has to go through
  the batch queue, the same way a simulation does. `[build]` gains seven
  optional keys for this: **`default-action`** (`"run"` or `"submit"`; forces
  an unqualified `cactup build` to one or the other instead of the §7.9
  auto-selection) and six job-shape defaults consulted only when a build is
  submitted — **`queue`**, **`walltime`**, **`nodes`**, **`tasks`**,
  **`cpus-per-task`** (falls back to `make-jobs` when unset, so a machine that
  already tunes `make-jobs` for its node size gets a matching job shape for
  free), and **`gpus-per-task`**. None of the six affect a foreground build.
  Alongside them, a machine that can submit builds declares a
  **build-submit script** kind — a third sibling of the submit and run
  scripts, with its own `buildsubmitscripts/<script>.{sh,py}` directory and
  `[buildsubmitscripts]` table (identical route shape to `[submitscripts]`:
  queues, an optional `universe`/`build-universes`, a `default` marker —
  §4.4). It is the **only** optional script kind — a machine that never hands
  a build to the scheduler declares no `[buildsubmitscripts]` routes at all,
  and MDB load validation skips the usual queue-coverage check for a kind with
  none (§7.9 states the precise rule for when submitting is even possible).

**Key-naming convention (kebab-case everywhere).** Every user- and disk-facing
identifier is **kebab-case**: TOML keys (`meta.toml`, optionlists, and cactup's
own `cactup-config.toml`, `installation.toml`, `simulations.toml`,
`simulation.toml`, `restart.toml`), **JSON keys** in the global DB
(`database.json` — `cactup-version`, `active-installation`, `detected-machine`;
serialized via serde `rename_all = "kebab-case"` so Rust struct fields stay
idiomatic snake while the on-disk keys are kebab), **CLI long flags**
(`--install-prefix`, `--sim-dir`, `--restart-id`, `--mail-type`, …), and **knob
keys** (`allocation`, `mail`, `mail-type`, `queue`). simfactory's smushed
spellings are normalized on port (`getstatus` → `get-status`, `submitpattern` →
`submit-pattern`, `exechost` → `exec-host`, `maxqueueslots` → `max-queue-slots`,
`envsetup` → `env-setup`, `makejobs` → `make-jobs`, `maxwalltime` →
`max-walltime`, `scratchbasedir` → `scratch-home`, …), and cactup's own keys
use hyphens too
(`config-id`, `build-id`, `job-id`, `chained-job-id`,
`simulation-id`, `runs-on`). The **only** identifiers that keep
underscores are **template substitution variables**, which stay `UPPER_SNAKE`
inside `@…@` (a deliberately separate namespace — `@JOB_ID@`, `@SCRATCH_HOME@`,
`@TASKS_PER_NODE@`).

**meta.toml table structure.** Scalar keys are grouped into tables for clarity
(TOML requires top-level keys before any table, so grouping avoids ordering
pitfalls). The tables are: `[machine]` (descriptive + access), `[paths]`
(`install-home`, `simulation-home`, `test-home`, `scratch-home`, `build-cache-home`), `[hardware]` (`max-cpus-per-node`,
`default-cpus-per-task`, `threads-per-cpu`, `memory` — machine-wide defaults, each overridable per-queue; see below), `[build]` (`make`, `make-jobs`,
`enabled-thorns`, `disabled-thorns`, and the queued-build keys `default-action`,
`queue`, `walltime`, `nodes`, `tasks`, `cpus-per-task`, `gpus-per-task` — §7.9),
`[environment]` (`env-setup` and the
phase-specific `build-env-setup` / `submit-env-setup` / `run-env-setup`, and the
provisioning keys `provision` / `build-provision` / `submit-provision` /
`run-provision` — §6.1;
grouped here rather than under `[scheduler]` because `env-setup` now spans build
as well as submit/run), `[scheduler]` (`submit`, `get-status`, `stop`, the
`*-pattern`s, `exec-host`, `max-walltime`, `job-ids` — §10), then `[queues.*]`, the script
route tables `[submitscripts]`, `[runscripts]` and — only on a machine that
submits builds — `[buildsubmitscripts]` (§4.4, §7.9),
and (optional) `[universes.*]` (§4.8 — a wrapper spec and/or per-universe
environment-key overrides; the always-available `"host"` universe needs no table
at all unless it is being customized).

**The schema is closed.** Every table above rejects keys it does not model: an
unrecognized key is a load-time error naming it (and listing the accepted
spellings), never a silent no-op — a typo'd `max-cpu-per-node` must not read as
"do nothing". Keys kept purely for the human reader are therefore *modeled*
rather than tolerated (`[machine].webpage`, `[universes.<name>].kind`), and
anything simfactory carried that cactup dropped — `allocation` (a per-user knob,
§5), `stdout`/`stderr`/`stdout-follow`, `max-queue-slots`, the capacity keys
below — belongs in a TOML comment if it is worth recording at all, not in a key.

```toml
[machine]
name = "mike"
nickname = "mike"
status = "production"          # personal|experimental|production|storage|outdated
hostname = "mike.hpc.lsu.edu"
# … location, description, etc …

[hardware]                     # machine-wide defaults; OPTIONAL if every queue
max-cpus-per-node = 16         # CPUs/cores per node (see [queues.*] overrides)
memory = 196608                # MB per node
# default-cpus-per-task = 1    # optional; default CPUS_PER_TASK when -c omitted
# max-gpus-per-node = 4        # optional; GPUs/node (absent on CPU-only machines)
# default-gpus-per-task = 1    # optional; default GPUS_PER_TASK when -G omitted
# threads-per-cpu = 1          # optional; defaults to 1 (§8.5)

[build]
make = "make -j@MAKEJOBS@"
make-jobs = 16
# default-action = "submit"    # optional (§7.9): force `cactup build` to
                                # submit even where running is also possible;
                                # requires [buildsubmitscripts] below
                                # AND [scheduler].submit — the queued-build job
                                # shape a submitted build uses:
# queue         = "checkpt"    # optional; -q, then the `build-queue` knob, then this, then the default queue
# walltime      = "4:00:00"    # optional; else -w, else the queue's ceiling
# nodes         = 1            # optional; else -n, else 1
# tasks         = 1            # optional; else -T
# cpus-per-task = 16           # optional; else -c, else make-jobs, else 1
# gpus-per-task = 0            # optional; else -G

[scheduler]
submit = "sbatch @SCRIPTFILE@ 2>&1"
get-status = "squeue -j @JOB_ID@"
# … patterns, stop, … …

[environment]
env-setup = """
module load gcc/11 openmpi/4
"""                            # applied to build, submit, AND run (§6.1)
build-env-setup = "module load cmake/3.27"   # appended only for `cactup build`
# submit-env-setup / run-env-setup: appended only for submit / run (optional)
# provision / build-provision / …: steps that make what a phase needs (optional)

[queues.checkpt]               # one table per queue
gpu = false
max-walltime = "72:00:00"
default = true                 # the queue used when -q is omitted (one queue may be default)

[queues.gpu]
gpu = true
max-walltime = "24:00:00"
max-cpus-per-node = 64         # per-queue hardware override (heterogeneous
threads-per-cpu = 2            # partitions); any key not set here inherits
                               # the [hardware] value (memory, in this example)
# name = "gpu_part"            # optional: the scheduler's REAL queue/partition
                               # name when it differs from the table key. @QUEUE@
                               # resolves to it (default: the key itself). Lets
                               # several cactup queues — e.g. queues with
                               # different D12 gpu flags or build-universes —
                               # map onto one real queue without hardcoding it
                               # in scripts.

# Queue → script routes (§4.4). Every key names a script file
# (submitscripts/<key>.{sh,py}); there are no reserved keys. A route is either
# the array shorthand (queues only) or the inline-table form `{ queues = [...],
# universe = "…", build-universes = […], test = …, tasks = … }`
# when it carries a universe to run *in* (§4.8 step 3), a build-universe
# COMPATIBILITY list for routing (below), a test marker (§11.2), or a default
# task count (`tasks = N`: the TASKS used when no -n/-T/-t
# flag is given, instead of filling the node — §8.5). `universe` and
# `build-universes` are independent and may both be set: `universe` is what
# THIS script's own execution is wrapped in; `build-universes` is which configs'
# BUILD universes this script serves (omitted = all — the common case).
# A script serves exactly the queues it lists; there is no fallback script.
# Scripts are never chosen by the user; the queue routes them (§4.4, §11.2).
[submitscripts]
"slurm-cpu" = ["checkpt", "single"]
"slurm-gpu" = ["gpu"]
"slurm-test" = { queues = ["checkpt", "single"], test = true }   # testsuite submit (§11.2); no testsuite runs on gpu

[runscripts]
"cpu" = ["checkpt", "single"]
"gpu-sing" = { queues = ["gpu"], universe = "et-sif" }   # runs inside a universe (§4.8)
"sing" = { queues = ["gpu"], build-universes = ["et-sing", "et-sing-cpu"] }
                               # selected only for configs whose BUILD universe
                               # (§7.4) is "et-sing" or "et-sing-cpu" (§4.4,
                               # §4.8); replaces the old trick of minting a
                               # synthetic queue per build universe purely to
                               # route script selection (see the db1 MDB port)
"test-cpu" = { queues = ["checkpt", "single"], test = true }   # drives make <config>-testsuite (§11.6)
                               # no machine-wide universe fallback: a route that
                               # runs inside a universe names it itself

# OPTIONAL — only on a machine that hands builds to the scheduler (§7.9): same
# route shape as [submitscripts], one buildsubmitscripts/<key>.{sh,py} per key.
# Routed by the BUILD JOB's queue; `build-universes = ["X"]` here means "serves
# builds of configs whose build universe is X". Omitted entirely (no table at
# all) ⇒ this machine can never submit a build; `cactup build`/`build submit`
# always run in the foreground.
[buildsubmitscripts]
"slurm-cpu" = { queues = ["checkpt", "single"] }

# No table for optionlists: the machine's flavors are the *.toml files under
# optionlists/ (here cpu.toml, gpu.toml, cpu-debug.toml). Each declares where
# its binary may run ([cactup.runs-on]: queues, gpu) and an optional
# `default = true` marker in its own [cactup] header (D12, §7.8, §4.4). With
# one flavor it is implicit; with several, the default-marked one is the
# implicit pick and the rest need --flavor.
```

**Hardware keys.** `[hardware]` carries **only** the keys cactup actually
feeds to submit/run scripts, named for what they mean to cactup (task = MPI
rank, CPU = core — §1.1): `max-cpus-per-node` (simfactory's `ppn`; the
availability fact = **cores** per node, **not** ranks and **not** hardware
threads — a node may boot with SMT disabled and the process layout must not move
under it, so SMT is the separate `threads-per-cpu`; drives the §8.5
process-layout defaults and `@MAX_CPUS_PER_NODE@`), `default-cpus-per-task`
(simfactory's `num-threads`; the request-side default for `CPUS_PER_TASK` when
`--cpus` is omitted — §8.5), `max-gpus-per-node` (the GPUs available per node;
a **ceiling** §8.5 refuses to exceed, plus `@MAX_GPUS_PER_NODE@` — it does not
set `GPUS_PER_TASK`, which defaults to 1; routinely **absent**, since most
machines and most partitions have no GPUs, and absence simply means nothing is
checked), `default-gpus-per-task` (the request-side default for `GPUS_PER_TASK`
when `--gpus-per-task` is omitted — worth setting only on a partition that wants
something other than one GPU per rank),
`memory` (`@MEMORY@`, per-node MB), and
`threads-per-cpu` (simfactory's `num-smt`; `@THREADS_PER_CPU@`, default 1) —
plus the `autodetect` control flag (§4.6). simfactory's other
capacity/documentation keys (`nodes`, `min-ppn`, `spn`, `mpn`,
`max-num-threads`, `max-num-smt`, `cpu-freq`, `flop-per-cycle`, …) are dropped:
nothing consumed them (`@CPUFREQ@` is likewise no longer produced — no script
ever used it). Each hardware key may **also** be set inside a
`[queues.<name>]` table as a per-queue override for machines with
heterogeneous partitions (e.g. fatter GPU nodes). Resolution is key-by-key:
the queue's value where set, else the top-level `[hardware]` value. The
top-level table is therefore **optional** — a machine may define hardware
entirely per-queue — and a queue with no overrides simply inherits everything.
Topology derivation (§8.5) and the machine-derived script variables (§6.3) use
the **queue-effective** values for the queue the job targets.

**No fallback script.** **DEVIATION (from the original design note, which
gave submit and run scripts a default for queues no script names).** A script
serves exactly the queues its route lists.
Generation 1 had a fallback — a `default = true` route, or a partition's
sole route, served every queue no route listed — and generation 2 removed it:
every in-repo flag was redundant (each machine listed every queue anyway),
and the one fallback actually exercised was the implicit sole-script one,
which handed qbd's and saturn's GPU-only test scripts the CPU queues. A queue
must be named to be served.

**No reserved keys.** Every key of `[submitscripts]`, `[runscripts]` and
`[buildsubmitscripts]` names a script file, so a script may be named `default`
(or anything else) with no special meaning. The former table-level
`default-universe` key — a universe for every route that named none — is
**removed**: a route that runs inside a universe says so with its own
`universe = "…"`, so the table holds nothing but routes (§4.8).

Queue/script consistency requirement: every queue listed in `[queues.*]` must
be listed by some normal (not test-marked) `[submitscripts]` route and some
normal `[runscripts]` route. cactup validates this at MDB load and errors on a
queue with no script, rather than failing cryptically at submit time. Test
scripts and buildsubmitscripts owe no such coverage: a machine may offer
testsuites, or queued builds, on some partitions only, and choosing a queue
none of them lists is a **selection-time** error naming the queues that are
served ("no build-submit script serves queue \"bigmem\" (served: single,
gpu2); pick one of those with -q"; a test command narrows the list to the
queues the config's binary may run on, §11.2). Each key must name an existing `<kind>/<key>.sh` or `.py`,
and every queue a route lists must be a declared `[queues.*]` table.

**Build-universe compatibility list (`build-universes`).** The inline-table
route form may carry `build-universes = ["name", …]` — the set of build
universes this script serves (§4.8). Omitted (the default) means
compatible with every universe. An explicitly empty list (`build-universes =
[]`) is a validation error (omit the key instead). Every name listed must be a
declared `[universes.<name>]` or the literal `"host"` (§4.8's always-available
implicit universe). Selection filters on the **config's build universe** —
`"host"` when the config records none — never on the run/submit universe
context; this is the parity `build-universes` enforces: a config built in
universe X gets X-compatible run/submit scripts (§4.4) — e.g. a binary built
inside apptainer image A must run in A, or in an image B designed to run
A-built binaries. On a `[buildsubmitscripts]` route the same key filters on the
build universe of the config being built, i.e. the universe the build job's
own `make` runs in (§7.9). The `build-` prefix on
the key name records exactly this: the gate is on the universe a config was
*built* in, not the one it is run or submitted in.

**Queues carry the same key.** A `[queues.<name>]` table may likewise declare
`build-universes = ["name", …]` (same semantics, same validation), so a machine
that unifies several upstream clusters behind one set of scheduler queues can
restrict a queue to the configs whose build universes it serves. When `-q` is
omitted, the default-queue pick is restricted to the queues compatible with the
config's build universe; naming an incompatible queue explicitly (via `-q`, the
`queue` knob, or a config's `runs-on` queues) is a **hard error** naming the
universe — there is no `--force-queue` escape, since the gate is structural
(like script routing) rather than advisory (like the GPU / `runs-on` queue
guards). A queue with no `build-universes` list serves every build universe.
The gate applies to `sim` and `test` only: a `build submit` job's queue is
never checked against it (§7.9).

Validation adds an **ambiguity check per universe context**: for each *u* in
{`"host"`} ∪ the machine's declared universes, and separately within each
partition (normal/test, §11.2), no queue *compatible with u* may be served by
more than one *u*-compatible route (a route with no `build-universes` list
is compatible with every *u*, and so counts toward every *u*'s check; a queue
gated away from *u* is skipped in that context). Queue **coverage** (every
queue served-or-default, above) is enforced at MDB load time only for *u* =
`"host"`, exactly as before, and only for the queues compatible with host; for
any other declared universe, a queue left unserved by that universe's compatible
routes is instead a **selection-time** error — "no script compatible with
universe \"X\" serves queue \"Y\" and none is a compatible default" ("no
test script …" in the test partition) — since exhaustively checking every declared universe against every
queue at load time would reject machines that intentionally scope a universe
to a subset of queues. A machine with no `build-universes` lists anywhere
validates and selects **byte-identically to today**.

The `@templating@` inside `meta.toml` values uses **literal `@NAME@`
substitution only** (D7): the only variables meaningful here are the install-
context ones (`@USER@`, etc.). Example: `simulation-home = "/work/@USER@/simulations"`.

### 4.3 Discovery: `hostname.regexp` and `discover.py`

Replaces simfactory's `aliaspattern` hostname regex (`simfactory-docs.txt` §9).

- cactup determines the local `hostname` (`--hostname` override → `~/.hostname` →
  system FQDN) and asks each machine whether it claims that host. A machine
  may ship either or both of two **matcher files**:
  - `mdb/<machine>/hostname.regexp` — the whole file, trimmed, is one pattern
    in the Rust `regex` dialect (there is no comment syntax; a `#` is part of
    the pattern). It claims the host when it matches the hostname as resolved
    **or** its short form (the first label), so `^ln[1-4]$` claims both `ln1`
    and `ln1.cosma.dur.ac.uk` — the two probes every ported simfactory pattern
    made. A file that is empty or not a valid regex is an authoring bug: cactup
    warns (always, not only under `-v`) and treats it as "did not match".
  - `mdb/<machine>/discover.py` — `def is_machine(hostname: str) -> bool:`.
    The implementation may use the supplied string or ignore it and do its own
    probing (e.g. read an env var, check a sentinel file). A script that raises
    (or calls `sys.exit`) is "did not match", with a warning under `-v`.
- The regexp is tried first and is decisive when it matches; `discover.py` runs
  only for machines whose regexp is absent or did not match. Every shipped
  machine's pattern is a regexp, so a stock MDB never spawns Python for
  discovery; `discover.py` is the escape hatch for a site that needs more than
  the hostname. A machine with neither file is simply not discoverable — it is
  selectable only via `--machine`.
- Exactly one claim → that machine. More than one → **prompt the user to
  disambiguate** — **except in non-interactive mode** (`--no-prompt`,
  `--yes`, or no tty), where cactup cannot prompt: it then **errors and
  requires `--machine <name>`** to pick one explicitly. (Recall name-shadowing already removes the
  common self-collision, §4.1, so a genuine multi-match means two distinct
  machines both claim this host.)
- **Zero claims → fall back to `generic`, do not fail (§4.6).** An unrecognized
  host (e.g. a personal laptop with no scheduler) is the *common* case for
  newcomers, not an error. cactup uses the built-in `generic` machine — with
  hardware autodetected at runtime — so the command works out of the box, and
  prints a one-line notice suggesting `cactup machine create` (§4.7) to persist a
  tuned local machine. (`generic` ships no matcher file, so it never
  participates in matching; it is *only* the zero-match fallback.)
- `--machine <name>` overrides outright and skips discovery entirely (e.g.
  `--machine generic`).

**The result is cached persistently, with a verification stamp.** The resolved
machine (including a disambiguation choice) is one record in the global DB —
**not** one per hostname — stamped with the hostname it was resolved for and
the login session that did it:

```jsonc
// database.json
"detected": { "name": "mike", "hostname": "mike1.hpc.lsu.edu", "session": "19840:590094" }
```

The session is the session leader's pid and start time from `/proc/self/stat`
(field 6, then field 22 of the leader) — for an interactive login that is the
login shell; a `setsid`/cron/`nohup` invocation is its own session, and a
platform without `/proc` records none, which never compares equal. On every
resolution:

1. `--machine` given → use it; the cache is neither read nor written.
2. The stamp names this hostname **and** this session → trust the name. No
   matcher runs; this is every command after the first in a shell.
3. Otherwise **re-verify**: run only the cached machine's own matchers against
   the current hostname. Still claimed → restamp and use it. That is what a new
   login shell, or the first command on another node, costs: one regex, or one
   `python3` if the machine only has a `discover.py`.
4. Not claimed → say so and run full discovery. A *different* machine claiming
   the host replaces the cached one ("Detected machine changed from A to B").
   **Nobody** claiming it keeps the cached machine, with a one-time note and a
   restamp so the session stays quiet: an interactive allocation puts the user
   on a compute-node hostname that a login-only pattern never claims, and that
   is not a different machine — dropping to `generic` there would be wrong.
   `cactup machine forget` is the way out when it really is one.

Rationale for one record: a given `~/.cactup` logically belongs to one machine,
so keying by hostname would only fragment the cache across a cluster's many
login/compute node FQDNs (`mike1`, `mike2`, …) and re-prompt on each. The stamp
is what closes the gap that a bare string left open: a `~/.cactup` on a home
filesystem *shared* between two distinct clusters used to carry cluster A's
machine onto cluster B silently; now the first command on B re-verifies, finds
A does not claim B's host, and discovers B. `cactup machine forget` clears the
record.

**ASSUMPTION (Python runtime):** cactup shells out to a `python3` on `PATH` to
evaluate `discover.py` and `.py` scripts (cactup is Rust; embedding
CPython is heavier than needed).

**Security & cost note.** `discover.py` (and `.py` scripts) are arbitrary
code from the MDB git repo, executed on the user's machine. The MDB repo is
therefore a **trust boundary**: cactup runs only the MDB it cloned from the
configured `manifest`/MDB URL, and the spec assumes that repo is trusted. Cost:
the regexps are evaluated in-process; every `discover.py` that still needs to
run is evaluated in **one** `python3` process (each script in its own `runpy`
namespace, its stdout diverted to stderr so it cannot corrupt the protocol) —
interpreter start-up is the whole cost (~15 ms per spawn against well under a
millisecond per module; 38 machines went from ~570 ms to ~20 ms), so there is
nothing to gain from stitching the scripts into one module and a lot of
fragility (name collisions, imports, error isolation) to lose. And matchers run
only on a stamp miss (step 3 above), never on the steady-state command. The
`.py` calling convention (§6.1) likewise batches all variable injection into a
single `python3` invocation per script.

### 4.4 Flavors and scripts (the headline new feature)

From `cactup-simfactory-design.txt`. simfactory faked variants with separate
machine definitions (e.g. `db-sing-cpu.run` / `db-sing-nv.run`); cactup makes
them first-class within one machine, as two distinct concepts that the user
meets in different ways: **flavors** (optionlists, which the user picks) and
**scripts** (submit/run/build-submit scripts, which the queue routes and the
user never picks). (Both were once called "variants" and shared one CLI flag;
that is how `build submit --variant` came to pick a build-submit script. The
word is retired for both.)

- **Flavors** select compile configuration. A flavor is an optionlist file,
  `optionlists/<flavor>.toml`; the machine's flavors are exactly the `*.toml`
  files in that directory — there is no table in `meta.toml` listing them. If a
  machine has exactly one flavor, it is used implicitly. If it has more than
  one, the one whose `[cactup]` header says `default = true` is the implicit
  pick, and the user picks any other at `cactup build` time via `--flavor`;
  with several flavors and none marked default, `--flavor` is required, and
  the refusal lists each flavor with its description. A flavor is marked
  default only when it suits nearly every build (a GPU build where every
  queue has GPUs); a machine of CPU and GPU partitions marks none (`qbd`,
  `rostam`, `athena`, `saturn`), so no build lands on the wrong hardware
  unnoticed. The
  chosen flavor is recorded in the config metadata (§7.4) and is
  **sticky**: later rebuilds of that config reuse it without the flag, and
  `--flavor` is repeated only to switch flavors, or to move a config back off a
  `--optionlist` file (§7.8). A recorded flavor the machine has since renamed
  or dropped is a hard error naming it, never a silent fallback: the error
  lists the flavors for `--flavor`, and naming the one that it became builds
  nothing when its options are the same.
  `cactup build --optionlist PATH` displaces this selection entirely, building
  from a file outside the MDB — an MDB-shaped `.toml`, an `[options]`-only
  `.toml`, or a native Cactus `.cfg`. It is mutually exclusive with `--flavor`,
  and a file that carries a `[cactup]` header is validated by it exactly as an
  MDB flavor would be; §7.8 has the forms, the detection rule, and what gets
  recorded. `--flavor` never selects a script, for any command.
- **Runs-on: where a flavor's binary may run (D12).** Each optionlist TOML
  declares, in its `[cactup.runs-on]` table (§7.8), a `queues` list and a
  `gpu` flag, snapshotted into the config record's `[runs-on]` (§7.4). At
  `sim submit`/`sim run` and `test run`/`test submit`, cactup checks the chosen
  queue against the built config's `runs-on.queues` (empty = any queue); a
  mismatch is a **hard error**
  (overridable with `--force-queue`/`-f` for experts). This is what prevents
  submitting a GPU binary to a CPU queue. The **gpu/binary cross-check is
  one-directional**: refuse (absent `--force-queue`/`-f`) only when the
  config's `runs-on.gpu` flag is set and the effective context (`-g/--gpu`, or
  else the chosen queue's `gpu` flag) is **not** — a GPU-built config on a non-GPU queue
  is refused, but a non-GPU config on a GPU queue is **allowed**: nothing about
  running a CPU-only binary on GPU hardware is wrong, and some machines' only
  real partition is GPU-flagged (a cluster like this makes GPU flags on
  otherwise-CPU queues a routing convenience rather than a hardware
  distinction — the db1 MDB port, §4.8, is the worked example). cactup prints
  an advisory note in that (allowed) case only when the machine has at least
  one non-GPU queue the user could have used instead; a machine with no
  non-GPU queue at all never sees it. `-g/--gpu` itself still defaults from
  the chosen queue's `gpu` flag when not passed explicitly. An optional
  `runs-on.default-queue` names where a sim or test of the binary goes when
  neither `-q` nor a usable `queue` knob names a queue, ahead of the
  machine's default queue (§8.5) — which matters exactly when the machine
  default is a queue this binary may not use (a CPU flavor on a machine whose
  default partition is GPU-flagged). It must be one of `runs-on.queues` when
  that list is non-empty (checked when the optionlist is parsed) and a queue
  of the machine (checked at build). Unlike the rest of `runs-on`, it is read
  from the flavor's **current** header when the job is submitted, for a
  config built from one of the machine's flavors: `queues` and `gpu` describe
  the compiled binary, but which allowed queue a job lands on is a routing
  preference, so an MDB edit reaches existing configs without a rebuild. A
  config built from an `--optionlist` file, or from a flavor the machine has
  since dropped, uses the recorded one.

  **The queue chain for a sim or test** is `-q` → the `queue` knob → the
  flavor's `default-queue` → the machine default. The knob is only ever set
  by the user (`cactup knob set`, or `-K` for one command), so it outranks the
  MDB's suggestion — but a knob naming a queue this binary may not run on (by
  the checks below) is passed over, with a one-line note, rather than failing
  every submit of a flavor it cannot serve; `--force-queue` keeps it. Build
  jobs never read the `queue` knob; they have their own, `build-queue`
  (§7.9).

  `runs-on` describes the binary only: a `build submit` job's queue (where
  `make` runs) is never checked against it, nor defaulted from it (§7.9).
- **Submit, run and build-submit scripts** are each associated with one or more
  **queues** by a **route** (the `[submitscripts]` / `[runscripts]` /
  `[buildsubmitscripts]` tables in §4.2) and, optionally, a
  **build-universe compatibility list** (`build-universes = […]`, §4.8) — a
  second, orthogonal routing dimension alongside queue: queue narrows *which
  partition* a script serves; `build-universes` narrows *which build
  universe's* configs it serves. At submit/run time cactup first filters the
  routes to those compatible with the config's **build
  universe** (§4.8 — `"host"` when the config records none), then picks among the
  survivors: the script whose route lists the chosen `-q/--queue`. There is
  no fallback script; a queue no surviving route lists is an error. `test`
  commands route among test-marked scripts only, and never borrow a normal
  one (§11.2). Scripts are never chosen by the user, by name or otherwise:
  the queue alone routes them, so choosing a different script means choosing
  a different queue. Omitting `build-universes` (the common case, and the
  only case before this mechanism existed) means "compatible with every
  universe," so a machine with no universe-routing need is unaffected. The
  **queues** themselves (`[queues.*]`, §4.2) accept the same
  `build-universes` key with identical semantics, gating which configs' binaries may
  target a queue at all (for `sim`/`test`; never for a build job). The
  normal submit-script and run-script routes are independent of each other
  but must each cover every queue, for every universe context in play —
  validated at MDB **load** time for `"host"`; for any other declared
  universe, an uncovered queue is instead a **selection-time** error (§4.2). A route is written either
  as the **array shorthand** (`"<script>" = ["q1", "q2"]` — queues only) or, when it
  must carry a field beyond its queues, the **inline-table form**
  `"<script>" = { queues = ["q1", …], universe = "<name>", build-universes = ["…"], test = true, tasks = N }`
  where `universe` (the universe this script's *own* execution runs inside,
  §4.8), `build-universes` (the build-universe compatibility list, above), `test`
  (§11.2), and `tasks` (§8.5) are each optional and independent of one another; a
  table entry with only `queues` is equivalent to the shorthand. Every key names
  a script file — there are no reserved keys (`default-universe` is gone; §4.8) — so a script may be named `default`
  with no special meaning.
- Scripts may be `.sh` (literal `@NAME@` templating) or `.py` (emits a
  shell script to stdout; variables are injected per the §6.1 calling
  convention).

### 4.5 Reference port: `mel5`

For development/testing, exactly one machine is ported to the new format and
committed under the dev MDB (`<project root>/mdb/`); **no other machine is
ported** (MDB porting is otherwise out of scope). `mel5` (Melete 05) is a
single-node CCT workstation with no batch scheduler, which makes it a good
end-to-end test target (you can actually build and run locally). The port:

```
mdb/
  mel5/
    meta.toml                    # grouped tables (§4.2); single "local" queue;
                                 #   normal + test-marked script routes (§11.2);
                                 #   test-home under [paths] (§11.5)
    hostname.regexp              # ^melete05(\.cct\.lsu\.edu)?$
    optionlists/default.toml     # ported from mel5.cfg; [cactup.runs-on] gpu=false + [options]
    optionlists/debug.toml       # DEBUG optionlist; reached with cactup build --flavor debug (§4.4)
    runscripts/default.sh        # @NUM_PROCS@→@TASKS@, @NUM_THREADS@→@CPUS_PER_TASK@
    runscripts/test.sh           # test=true; drives make <config>-testsuite → test-home (§11.6)
    submitscripts/default.sh     # @SIMFACTORY@→@CACTUP@, +--installation, PID-wait chaining
    submitscripts/test.sh        # test=true; re-invokes `cactup test run`, no chaining (§11.6)
```

It exercises every load-bearing new mechanism: discovery matcher, grouped
`meta.toml`, single-queue/single-script resolution, the optionlist
TOML→native render (§7.8), the renamed topology variables (§6.3), the
compute-node re-invocation locator (§8.3.1), and — via the `test`-marked
scripts — the whole `cactup test` subsystem (§11): the `test = true` marking and
its respective-defaults resolution (§11.2), the testsuite-only variables (§11.9),
and the results-into-test-home redirect (§11.6). Because mel5 has no scheduler,
its `submit` backgrounds the script and echoes a PID; chaining is emulated by
waiting on that PID in plain bash (no `.py` script needed), and the testsuite
`submit` re-invokes `cactup test run` directly (a testsuite is one-shot — no
chaining, §11.6).

### 4.6 The `generic` machine & runtime hardware detection

`generic` is a built-in machine shipped in the system MDB — the port of
simfactory's `generic.ini`/`.cfg`/`.run`/`.sub` (`simfactory-docs.txt` §9, §20).
It describes a single-node workstation with **no batch system**:

- `submit` = `exec setsid nohup @SCRIPTFILE@ … & echo $!` (background, in a
  session and process group of its own, echo PID as job id), `get-status` =
  `ps @JOB_ID@`, `stop` = `pkill` the process group (§10: cactup stops only
  a job that leads its own group).
- A single `local` queue (`gpu = false`, `default = true`) and a single
  `default` script of each kind — submit, run and build-submit — plus a
  single `default` flavor. The build-submit script lets `cactup build submit`
  background a build like any other job (§7.9); `[build].default-action =
  "run"` keeps a bare `cactup build` in the foreground, as on any workstation.
- It ships no matcher file — `generic` is never auto-matched; it is the
  explicit zero-match fallback (§4.3) and is always selectable via
  `--machine generic`.

**Hardware autodetection.** `generic` declares `[hardware].autodetect = true`
instead of fixed core/RAM counts. When a machine has `autodetect = true` (or
some queue would otherwise resolve no `max-cpus-per-node`/`memory` value —
counting both the top-level `[hardware]` keys and the per-queue overrides,
§4.2), cactup fills the missing top-level values at load time from the OS.
A **CPU is a core** here as everywhere (§1.1), so a hyperthreaded node detects
as its core count with the SMT factor recorded separately — a thread count would
inflate every derived layout by it, and would move if the node rebooted with
hyperthreading off:

| Var | Linux | macOS |
|-----|-------|-------|
| `max-cpus-per-node` | `/proc/cpuinfo`, counted in **cores** — distinct `(physical id, core id)` pairs, not `processor` lines | `sysctl -n hw.physicalcpu` |
| `threads-per-cpu` | `/proc/cpuinfo` threads ÷ cores, when it divides evenly | `sysctl -n hw.logicalcpu` ÷ cores |
| `memory` (MB) | `/proc/meminfo` `MemTotal` | `sysctl -n hw.memsize` |
| `max-gpus-per-node` | `/proc/driver/nvidia/gpus`, amdkfd topology, or PCI class `0x0302` | not detected |

`threads-per-cpu` and `max-gpus-per-node` are filled *opportunistically* only:
neither joins the "would some queue resolve no value" trigger, since no SMT and
no GPUs is the ordinary case, and §8.5 already falls back to one thread per CPU
and one GPU per task. A kernel that reports no CPU topology at all (some VMs)
falls back to one core per thread and claims nothing about SMT.

A detected `max-cpus-per-node` is marked as such: it still sizes the
fill-the-node default, but §8.5 derives no node count from it and refuses no
layout on it, since on a cluster it is the login node's, not a compute node's.
A user overlay's top-level value counts as detected for the same reason
(§4.7, §8.5). `max-gpus-per-node` filled here is not marked, and on a GPU run
it bounds a node's room; see §14.

This is the same detection simfactory's `CREATE_MACHINE` did at setup time
(`simfactory-docs.txt` §20), but done at runtime so the built-in `generic`
works on any laptop with zero configuration. Explicit `meta.toml` values always
win over autodetection. `generic` omits both `simulation-home` and
`install-home`, so it takes the `~/.cactup/simulations` and `~/.cactup/cacti`
fallbacks respectively (§8.1, §4.2).

### 4.7 `cactup machine create` / `delete`

Replaces simfactory's `sim setup`/`setup-silent` machine-creation path
(`simfactory-docs.txt` §20). Persists a tuned local machine into the **user
MDB** (§4.1) so it survives MDB updates and is auto-detected next time.

```
cactup machine create [<name>] [--from-existing [<base>] | --kind <kind>[,<kind>…]] [--no-prompt] [--no-discover]
cactup machine delete <name>
```

- Copies a base machine into `~/.cactup/machines/<name>/`. Without
  `--from-existing`, the base is `generic`, made into the kinds of machine
  given or inferred (below); `--from-existing <base>` clones the named machine
  as it is, and `--from-existing` with **no argument** clones the
  currently-detected machine (§4.3). This is the coarse-override path (D2):
  the whole machine directory is copied.
- **Kinds (`--kind`).** Without a base, the copy of `generic` is made into
  kinds of machine. Each kind fills a slot: how jobs run (`generic`, no batch
  system, or `slurm`) and what the build targets (`cpu` or `cuda`). `--kind`
  names kinds; kinds of different slots combine (`--kind slurm,cuda`,
  `--kind "slurm cuda"`, or the flag repeated); two of one slot are refused,
  and `--kind` never combines with `--from-existing`. A bare `--kind` lists
  the kinds. **A slot that `--kind` leaves open is inferred**: `slurm` when
  `sinfo` answers (an installed `sinfo` that fails is a note, and `generic`);
  `cuda` when a partition has NVIDIA GPUs, or, on a machine without Slurm,
  when `nvidia-smi` lists a GPU on this host. A GPU on a Slurm login node
  never implies `cuda`: the partitions describe the nodes. An inferred
  `slurm` or `cuda` is said in a note. `generic` with `cpu` (nothing found)
  leaves the copy of `generic` as it is, which is what a bare `create` made
  before kinds. The same inference serves the machine created for an
  unrecognized host at install (§4.7 install integration). The templates
  are embedded in the binary (`src/commands/machine/kind/`), not published
  in the MDB, so they always match the generation that the overlay is
  stamped with.
  - `slurm` replaces `[scheduler]` with Slurm's (sbatch/squeue/scancel, as on
    `mike`), and asks `sinfo` for the partitions: one queue each, marked
    `gpu` where its GRES names GPUs, with its time limit as `max-walltime`.
    `[hardware]` describes the default partition's nodes; another partition
    overrides `max-cpus-per-node`/`memory`/`max-gpus-per-node` where it
    differs, and a GPU partition gets `default-cpus-per-task` = cores / GPUs
    (one rank per GPU fills a node, as on `qbd`). A partition whose nodes
    differ is described by its smallest one. The scripts — `.sh` submit and
    build-submit scripts, whose optional directives are drop-line tokens
    (`--partition` and `--account` only when set, `--gpus-per-task` only on a
    GPU run, mail only with an address; §6.1), `srun` run scripts — serve
    every queue. A bare `build` still compiles on this host; `[build]` sizes a
    `build submit` job as one whole node of the default CPU partition, and
    `create` ends with one line saying how to make the queue the default
    (`[build] default-action = "submit"`). With
    no `sinfo` answer the machine gets one queue whose scheduler `name` is
    empty, so jobs go to Slurm's default partition.
  - **GPU vendors.** A GPU partition's vendor comes from the words of its
    GRES types and node features (`sinfo %f`): NVIDIA where one is
    `nvidia`, `tesla`, `cuda` or a known NVIDIA GPU (`a100`, `h100_80gb`,
    `nvidia_a100-sxm4-80gb`), checked first, since `amd` or `intel` in the
    features usually names the CPUs; another vendor's where one is an AMD or
    Intel GPU (`mi250x`, `gfx90a`, `radeon`, `pvc`, `max1550`); unknown
    otherwise. Unknown GPUs are taken for NVIDIA's (most Slurm GPUs are),
    and a note says so.
  - `cpu` keeps `generic`'s optionlist as the one flavor (`default`), its
    `runs-on` opened to every queue (`queues` absent, `gpu = false`).
  - `cuda` writes two flavors. `cpu` is `generic`'s optionlist: it builds
    without nvcc and runs on every queue, GPU partitions included. Neither
    is marked default, so every build names its flavor; only where every
    queue runs `cuda` (a workstation, or NVIDIA partitions only, the
    partitions known from `sinfo`) is `cuda` marked `default = true`. `cuda` is the CUDA optionlist (nvcc as CUCC and LD,
    relocatable device code, `DISABLE_INT16`/`DISABLE_REAL16`,
    `AMREX_ENABLE_CUDA`, `-DSIMD_DISABLE`, as on `athena`/`qbd`), with
    `runs-on` listing the partitions of NVIDIA (or unknown) GPUs and `gpu =
    true`; a partition of another vendor's GPUs gets only `cpu`. Alone (no
    Slurm), `cuda` marks the `local` queue `gpu` and lists it. The
    architecture comes from the GPU names of its partitions, else from
    `nvidia-smi --query-gpu=compute_cap`, else `sm_80`; several become
    `-gencode` pairs.
  - **Default queues.** A flavor gets a `runs-on.default-queue` only when
    the machine's default queue is not among its preferred ones: the CPU
    build (`cpu`, or kind `cpu`'s lone `default`) the first partition
    without GPUs, `cuda` the first of its own. So without `-q` a CPU build lands on a CPU partition
    even where Slurm's default partition has GPUs.
  - **CPU target.** On a Slurm machine, `-march=native` in either flavor
    (generic's, the CUDA template's) becomes the least x86-64 level of the
    partitions and this host, spelled as a CPU gcc 8 knows: v4
    `skylake-avx512`, v3 `haswell`, v2 `nehalem`, each with
    `-mtune=generic`. A partition's level comes from its node features
    (`sinfo %f`), the least of its node shapes; this host's from the flags
    in `/proc/cpuinfo`. A name that spans generations takes the lower level
    (`skylake` is v3). One partition that names no CPU drops the flag
    altogether, with a note. Arm partitions are left out of the minimum.
    A workstation keeps `-march=native`.
  - The probes (`sinfo`, `nvidia-smi`) run before the first file is written
    and are bounded (20 s each); `sinfo` is skipped for `--kind generic` and
    `nvidia-smi` for `--kind cpu`. A missing or failing tool is a printed
    note and a fallback, never an error. Ctrl-C stops `create` with nothing
    written.
- **Override provenance & staleness warning (D2).** When a machine is created
  with `--from-existing`, cactup records the source machine name and a
  content hash of the source machine dir at clone time in the new machine's
  `meta.toml` (`[cactup.origin] from = "<base>"`, `hash = "…"`). Whenever that
  overriding machine is subsequently *used*, cactup re-hashes the current
  system-MDB source; if it differs, cactup prints a one-line warning that the
  upstream machine has changed since the override was taken (the override will
  **not** pick up the upstream change — coarse override is an accepted limitation;
  the user may re-create to refresh). If the source no longer exists, the warning
  says so instead.
- `<name>` defaults to the local hostname's short form.
- **Autodetects and writes concrete hardware** (`max-cpus-per-node`, `memory`,
  `max-gpus-per-node` via §4.6) so the persisted machine is stable rather than
  re-detecting each run — for a base whose jobs run on this host (`job-ids =
  "pids"`: `generic`, a workstation), over whatever the base says, since this
  host is the node. A batch machine keeps what its base declares, which
  describes the base's nodes (the host running `machine create`, a login node,
  need not be one of them), and gets only `memory`/`max-gpus-per-node` filled
  where the base has none; a missing `max-cpus-per-node` is left to load-time
  detection. Either way an overlay's top-level `max-cpus-per-node` counts as
  detected, so no node count is derived from it (§8.5).
- Sets `simulation-home`/`install-home` (prompted; defaults are the
  `~/.cactup/simulations` and `~/.cactup/cacti` fallbacks, §4.2) and prompts for
  `mail`/`allocation` knobs unless `--no-prompt` (which takes defaults — the
  successor to `setup-silent`).
- **Generates a `hostname.regexp`** claiming the current host (exact FQDN or
  short name, escaped) so the machine is auto-detected on subsequent runs,
  *and* sets the `detected` record for this host and session (§4.3). The
  base's own matcher files are never copied — a clone of `mike` must not be
  claimed by `^mike\d+`. Pass `--no-discover` to write no matcher at all: the
  machine is then only selectable via `--machine` (useful for cloning a remote
  cluster's def to inspect/edit locally).
- `machine delete <name>` removes a **user-MDB** machine (refuses to delete a
  system-MDB machine; suggest overriding instead).

**Install integration.** `cactup install` (existing) calls
`cactup machine create --no-prompt` when the host is unrecognized — the direct
successor to its current `sim setup-silent` invocation (`src/main.rs`). This is
where the unprompted persist happens: at install time, an operation that is
already interactive and already writes files, rather than as a side effect of an
arbitrary later `sim`/`config` command.

> **Zero-match default behavior (open).** As specified (§4.3), a
> bare `sim`/`config` command on an unrecognized host that was *not* set up via
> `install` uses `generic` in-place (with autodetect) and merely *suggests*
> `machine create`; it does not silently write a machine file mid-command. An
> alternative policy — auto-persisting a local machine on first touch (zero
> friction, one unprompted write) — is a one-line change if preferred.

### 4.8 Universes (wrapped / containerized execution)

A **universe** lets a cactup-driven command run in a different execution context
than the invoking user's — the motivating case being **building and running
Cactus inside a Singularity/Apptainer image** rather than against the host
toolchain. The wiring is deliberately generic: a universe is nothing more than a
**command-wrapper** that cactup applies around a command it would otherwise run
directly.

**Scope: the three execution seams cactup owns.** A universe can attach at any of
the seams where *cactup itself* spawns a process:

- **build** — the `make` invocations of `cactup build` (§7.2).
- **run** — the runscript execution of `sim run` (§8.4), both the interactive path
  and the compute-node `sim run --restart-id` (§8.3.1). This is the meaningful
  case for containerized simulations.
- **submit** — the machine `submit` command, e.g. `sbatch @SCRIPTFILE@` (§10).
  Wired for generality, but rarely useful: `submit` normally just hands the job to
  the scheduler, which then runs `sim run` on a compute node — so the container
  you actually care about is the **run** universe, recorded at submit time and
  applied on the compute node (below), not a wrapper around `sbatch` itself. A
  submit universe only makes sense when the *scheduler client* lives in a context
  the login shell lacks (e.g. `sbatch` only inside an image, or an
  `ssh headnode …` wrapper).

The mechanism is phase-agnostic by construction — nothing below is
phase-specific except which seam consults the resolved universe. Discovery and
`.py` script evaluation (cactup's own plumbing) are never wrapped.

**Registry (`meta.toml`, machine-level).** Universes are declared per machine
(images/contexts are machine-specific) and are user-MDB-overridable like anything
else in `meta.toml` (§4.1):

```toml
[universes.et-sif]
kind = "apptainer"                    # documentation only; cactup does not switch on it
wrapper-argv = ["apptainer", "exec", "--bind", "@SOURCEDIR@", "/work/@USER@/et.sif"]

# Template power-form (mutually exclusive with wrapper-argv):
# [universes.head-ssh]
# wrapper = "ssh headnode 'cd @SOURCEDIR@ && @COMMAND@'"

# A universe may ALSO (or ONLY) customize env-setup — see "env-setup runs
# inside the universe" below. With no wrapper key at all it is an identity
# universe: no wrapping happens, only the env override applies. This is the
# shape a machine uses to customize the implicit "host" universe (below)
# without introducing any wrapping:
# [universes.host]
# build-env-setup = """
# module purge
# module load gcc/9.3.0 cuda/12.4.0
# """
```

**Two representation forms, or neither:**

1. **`wrapper-argv` (prefix form — default, recommended).** An argv *prefix*.
   cactup runs `<wrapper-argv…> /bin/sh -c <inner>`, where `<inner>` is the
   env-setup-prepended build snippet (below). cactup owns the trailing
   `/bin/sh -c`, so there is **no quoting for the author to get wrong**. Covers
   `apptainer exec`, `docker run`, `chroot`, `env -i`, `numactl`, `taskset`, etc.
2. **`wrapper` (template form — power option).** A single shell-command string
   containing exactly one reserved **`@COMMAND@`** placeholder. cactup
   shell-quotes `<inner>` and substitutes it for `@COMMAND@`. Needed only when the
   command must not sit at the end (e.g. `ssh host 'cd … && @COMMAND@'`). The
   author owns any surrounding quoting.
3. **Neither (identity universe).** A universe may declare **neither**
   `wrapper-argv` nor `wrapper`. It then wraps nothing: cactup runs `<inner>`
   via a plain `/bin/sh -c <inner>` — exactly what every no-universe path does
   already. This is not a degenerate/error case; it is how a universe whose
   only job is the env-setup override below (typically `[universes.host]`,
   below) is declared. Declaring **both** `wrapper-argv` and `wrapper` remains
   an error.

Both forms (when present) are first `@NAME@`-substituted with the full §6.3
variable set (so `@SOURCEDIR@`, `@USER@`, `@SCRATCH_HOME@`, … resolve in bind
specs); `@COMMAND@` is reserved, filled **last**, and meaningful only in the
template form. It is an error for a universe to define both `wrapper-argv` and
`wrapper`, or for `wrapper` to omit `@COMMAND@`.

**A wrapper MUST propagate the wrapped command's exit status.** cactup decides a
build failed by the wrapper's exit code; a wrapper that exits 0 while the wrapped
command failed makes a failed build look successful, and only the §7.2
completeness backstop then catches it (and only for builds — a lying run wrapper
is not caught at all). This is a real hazard for **scheduler-fronting `wrapper`
scripts**: a site may replace `sbatch` with a shim that returns 0 even when
submission fails or the job dies (observed on LONI QB4, whose lua shim swallowed
both a submission error and a failed job's exit code). Do **not** trust such a
shim's rc — derive the outcome yourself: require a `Submitted batch job <id>`
match (no id ⇒ submission failed), and after `sbatch --wait` returns query the
scheduler for the job's real result (`sacct -j <id> --format=State,ExitCode`,
falling back to `scontrol show job <id>`) rather than the shim's exit code. The
`[universes.compute]` wrapper in `mdb/qbd/meta.toml` is the worked example.

**The implicit `host` universe.** `"host"` always exists as a universe name —
even on a machine whose `meta.toml` has no `[universes.host]` table at all —
as cactup's name for "the invoking context, unwrapped." Any reference to a
universe name (`[build].universe`, a flavor's or script route's `universe`,
or a route's `build-universes` compatibility list, §4.4) may say `"host"` and it is
never an unknown-universe error, declared or not. A machine may *optionally*
declare `[universes.host]` to **customize** host — almost always to attach the
env-setup overrides below, since host is by definition the identity case and
so has no reason to also carry a wrapper (though it legally could). When
`[universes.host]` is undeclared, `Meta::universe("host")` resolves to a
built-in identity universe (no wrapper, no env overrides) — i.e. bare
execution, indistinguishable from "no universe at all" — which is why the
resolution precedence below only changes *materially* for machines that do
declare it (see step 5).

**`env-setup` runs *inside* the universe.** The `<inner>` snippet cactup wraps is
the phase's effective env-setup followed by the phase command — build:
`<ENV_SETUP>\n<make …>`; run: the substituted runscript (with its `ENV_SETUP`
already prepended for a `.sh` script, §6.1); submit: the `submit` command — so
the phase's `<phase>-env-setup` module loads resolve against the universe's
environment (e.g. the container's modules), which is almost always what a
containerized phase wants. Authors needing host-then-universe ordering use a
`.py`-emitted script as usual.

**Universe-level env-setup overrides (§4.2).** A `[universes.<name>]` table
may itself carry `env-setup` / `build-env-setup` / `submit-env-setup` /
`run-env-setup` and the provisioning keys, on top of any wrapper keys — or, per the identity case above,
with no wrapper at all. Where set, a universe's key **replaces** the machine
`[environment]` key of the same name, **key-by-key**, for any phase executed
in that universe; a key the universe table omits still falls back to the
machine's `[environment]` value. The §6.1 concatenation that produces the
effective per-phase block (`env-setup` then `<phase>-env-setup`) is otherwise
unchanged — it simply reads whichever of the two (universe- or
machine-scoped) key is in force for each half. Concretely, the effective
env-setup for phase P in universe U is `(U.env-setup ?? machine.env-setup)`
followed by `(U.<P>-env-setup ?? machine.<P>-env-setup)`, and its
provisioning steps `(U.provision ?? machine.provision)` then
`(U.<P>-provision ?? machine.<P>-provision)`, an empty value turning a step
off. The env block used
for a given phase always resolves against **the universe in effect for that
phase** — the same universe the resolution chain below picks — so a
build-phase env override, for instance, only ever applies while building.
This is what lets a machine give its native build the modules it needs
without a stray `module purge` in the machine-wide `env-setup` clobbering a
*different* universe's own loads (a real problem for a machine whose
container universes rely on the container's own module state): scope the
purge-and-load sequence to `[universes.host].build-env-setup` instead of
`[environment].env-setup`, and leave the machine-wide block minimal. See the
MDB porting guide's db1 write-up for the full worked example.

**Resolution precedence.** Each phase (build / run / submit) resolves its own
chain independently, highest first. `--no-universe` is a **true bare escape
hatch**: at any phase it always resolves to no universe at all, skipping every
step below — **even when the machine declares `[universes.host]`**.

1. CLI `--universe <name>` / `--no-universe` (on `cactup build`, `sim run`, or
   `sim submit`).
2. **(run only) Config build-universe coercion.** If the config being run was
   *built* in a universe (§7.4 records it) and the optionlist did **not** opt out
   (`[cactup].coerce-run-universe = false`, §7.8), the run defaults to **that same
   universe** — a container-built binary generally needs its build image at
   runtime (its dynamic libs, toolchain, MPI live there), so running it bare is
   usually broken. This coercion is inherited **by name**: cactup re-resolves the
   build universe's name against the current machine's `[universes.*]` and
   re-expands its wrapper with the **run** variable set, so run-specific binds
   (e.g. `@RUNDIR@`) are correct — it does not reuse the build-time expanded
   wrapper. It is deliberately stronger than the per-script/machine defaults below
   (only an explicit CLI flag or the optionlist opt-out escapes it). If the routed
   runscript *also* names a universe that differs from the coerced one, cactup uses
   the coerced (build) universe and notes the override under `-v`.
3. **Per-script association.** For **build**, the flavor's
   `[cactup].universe` (§7.8). For **run** / **submit**, the routed script's
   `universe` field in `[runscripts]` / `[submitscripts]`
   (§4.4) — the inline-table route form `"<script>" = { queues = [...], universe = "…" }`.
   This is where "an optionlist/script that only works in a given image names that
   image" lives.
4. **Machine phase default.** build: `[build].universe`; run/submit: none.
   (The former table-level `default-universe` key is gone: the script tables
   hold only routes, so a route that needs a universe names it in step 3.)
5. **The machine's declared `[universes.host]`, if present.** The final
   fallback of every chain is now the machine's own customization of `host`
   (above) — but only *materially* when the machine actually declares
   `[universes.host]`; this step exists so that a machine which has opted into
   a host override (e.g. build-phase env-setup scoping, above) gets it applied
   whenever nothing more specific named a universe, without requiring every
   optionlist/script/`[build]` entry to spell out `universe = "host"`. A
   machine that has **not** declared `[universes.host]` falls straight through
   to step 6 — on-disk metadata and behavior for every pre-existing machine
   are therefore unchanged.
6. None — run the phase in the invoking context, bare (today's behavior; and,
   per the `--no-universe` escape hatch above, always the outcome of
   `--no-universe` regardless of a declared host).

An unknown universe name is a hard error at resolution time (listing the
machine's known universes; `"host"` is always in that list, declared or not).
The build-universe coercion (step 2) can therefore fail if the config's build
universe no longer exists on this machine; the error names it and points at
`--no-universe` / a rebuild as the escape.

**Universe-compatibility routing is a separate mechanism from resolution.**
Everything above answers "which universe does this phase run *in*." A
different question — "which run/submit **script** does a config get
routed to, given the universe it was *built* in" — is answered by each
route's optional `build-universes` compatibility list (§4.4), not by this
precedence chain: `sim run`/`sim submit` filter the candidate routes
for the chosen queue down to those whose `build-universes` list (if set) includes
the config's build universe (default `"host"`), before applying the usual
queue → script selection (§4.2). This is what lets one
machine ship, say, a native run/submit script and a Singularity run/submit
script over the **same** queue, distinguished purely by the build universe of
the config being run/submitted — replacing the older trick of minting a
synthetic queue per build universe purely to multiplex script selection (the MDB
porting guide's db1 write-up documents exactly this collapse). `build-universes` is
orthogonal to the `universe` key used by this
resolution chain: a route's `build-universes` list says what build universes it is
*compatible with* (a selection filter); its own `universe` key (if any, step
3) says what universe *its execution runs inside* (a wrapper choice) — a
route may set either, both, or neither.

**Where the resolved universe is recorded, and when it is applied.**

- **build:** the resolved universe (name + expanded wrapper) is written to
  `cactup-config.toml` (§7.4) and applied immediately around the `make` snippet. A
  build produced in a universe is not interchangeable with one produced on the
  host, so it participates in the rebuild decision (§7.8 rule 5): changing the
  universe forces a full realclean + rebuild.
- **run:** resolved at `sim run` / `sim submit` time and recorded in
  `restart.toml` (§9.3). The interactive `sim run` applies it directly; for a
  submitted job the **compute-node** `sim run --restart-id` re-reads it from
  `restart.toml` and wraps the runscript there — satisfying the D11 rule that the
  compute-node path reads only on-disk metadata, not the global DB (§8.3.1). This
  is why the run universe is resolved on the login node at submit time (where the
  MDB/knobs/CLI are available) and frozen into the restart, not re-resolved on the
  compute node. Note that "resolved" here includes the build-universe coercion
  (step 2): a config built in a universe gets that universe frozen into every
  restart's `restart.toml` by default, so its simulations run in the build image
  even with no `--universe` flag and no runscript-route universe.
- **submit:** resolved at `sim submit` time and applied around the `submit`
  command on the spot; nothing about it needs persisting (it affects only the
  one-shot `sbatch`-equivalent invocation).

**Known boundary (MPI + containers).** Wrapping the *whole* runscript in a run
universe runs the entire job in one context (correct for single-node / `generic`
and typical single-image workflows). Per-rank containerization
(`mpirun apptainer exec … cactus`, or a container-per-rank launcher) is a
runscript-authoring concern and stays inside the author's runscript — cactup's
universe wrapper is deliberately the coarse "whole command in a context" tool, not
an MPI-launch rewriter.

---

## 5. Knobs

Global default values, replacing simfactory's `defs.local.ini [default]`
section and the per-run `GetMachineOption` overrides.

```
cactup knob                       # print all knobs and values (standard, then custom)
cactup knob <name>                # print one knob
cactup knob <name> <value>        # set one knob
cactup knob -c <name> <value>     # create a CUSTOM knob (first time only)
cactup knob delete <name>         # delete a custom knob / unset a standard one
cactup -K <name>=<value> <cmd> …  # overlay a knob for one command (§5.1)
```

**Two kinds of knob share one map.** The **standard** knobs below always
exist and each has a `KnobSpec`. A **custom** knob is user-named: a
free-form value that exists to be read by `@KNOB(name)@` in parfiles,
scripts and optionlists (§6.1) — a path to initial data, a resolution tag,
anything a user would otherwise hand-edit into a parfile per machine. Knob
names (both kinds) are **kebab-case identifiers**: lowercase `a-z` only,
digits allowed after the first character, dashes allowed anywhere but first
or last (`validate_knob_name`). Creating a custom knob requires
`-c/--custom`; setting a name that is neither standard nor an existing custom
knob is an error naming the standard knobs and the `-c` form, so a typo can
never quietly mint a knob nothing reads. Once a custom knob exists it is set
like any other (no flag). `cactup knob delete <name>` **removes** a custom
knob (creating it again needs `-c`); on a standard knob — which always exists
— it only **unsets** the stored value, so the derived/built-in default applies
again. Deleting a name that is neither standard nor an existing custom knob
is an error, not a no-op. `delete` is a subcommand beside the positionals
(`args_conflicts_with_subcommands`, as `build` does), so it is a reserved
word no knob can be named (`validate_knob_name` rejects it, hence also
`-K delete=…` and `@KNOB(delete)@`). `cactup knob` lists the two kinds under
separate headings.

Recognized knobs (from `cactup-simfactory-design.txt`): `allocation`, `mail`,
`mail-type`, `queue`, `build-queue`. `mail` is derived from `git config
user.email` when unset, the way simfactory's `setup` did. `mail-type` has no
default of its own: its values are the scheduler's words (`ALL`, `END,FAIL`
for Slurm; `abe`, `n` for PBS), passed through as written, so a script names
its scheduler's default (`@KNOB-OPTIONAL(mail-type, ALL)@`). A knob is the
user's choice and holds across invocations; a fact of one invocation is a
variable (§6), never a knob, and a knob is never copied into a variable.

**Retired knobs** (`RETIRED_KNOBS`, MDB generation 6): `user` (cactup runs
on the cluster, so the user is whoever runs it: `@USER@` is the login name,
`mdb::whoami`) and `email` (merged into `mail`, named to match `mail-type`).
A stored value of either stays on disk for an older binary, but is no knob:
it is left out of the snapshot and of the custom knobs, `cactup knob NAME
VALUE` and `-K NAME=…` refuse it, `cactup knob delete NAME` removes it
(`email` moves to `mail` instead when no `mail` is stored, so a blank one
does not turn into git's address), and
`cactup knob` lists it under "Retired knobs". A stored `email` still stands
in for an unset `mail`, before the git identity, so no answer is asked for
twice (`Database::knob_answered`). This needs no `database.json` bump: the
file keeps its keys, and only their reading changed.

Additionally `wisdom-frequency` and `wisdom-kind` (§16). Unlike the free-form
knobs above, these have closed value sets: each knob is described by a
`KnobSpec` — a name plus a `validate` fn (checks + normalizes a user value
into the stored form; the set path rejects bad values with the list of valid
ones) and a `render` fn (stored form → display form). Free-form knobs use
identity fns; future knobs opt into validation by supplying their own.
`wisdom-frequency` accepts `off|rare|normal|chatty|always`, stores the
ordinal `0`–`4`, and is always rendered as the name (`cactup knob` shows
`normal`, `database.json` holds `"2"`). `wisdom-kind` accepts and stores
`relevant|all`.

Additionally four **maintenance** knobs for distribution and the registry (D14, §17, §8.10):
`autoupdate` (`auto`, the default, `|notify|off`; read leniently — garbage
means `auto`), `update-url` (https base of the site serving `latest.json` —
plain `http://` only for a loopback host, `127.0.0.1`/`localhost`/`[::1]`,
since what it serves is installed unasked; trailing `/` stripped; default
`https://max-morris.github.io/Cactup`) and
`mdb-url` (git URL whose `mdb` branch is synced; default
`https://github.com/max-morris/Cactup.git`) and `cactarium-url` (the
registry's base URL, `http(s)://`, no query or fragment, trailing `/`
stripped; default `https://cactarium.cct.lsu.edu`; `CACTARIUM_URL`
outranks it, §8.10). Their `KnobSpec` has
`snapshot = false`: they configure the cactup installation, not a job, so
`knob_snapshot()` never freezes them into restart/build/test metadata.

The path knobs, one per `[paths]` key (`install-home`, `simulation-home`,
`test-home`, `scratch-home`, `build-cache-home`, `inputs-home`; §4.2), are maintenance knobs
too: an absolute path each (validated; read leniently, so a value that is not
one is no value), winning over the machine's value of that key for the user
who sets it. Where a job needs one, it is frozen like the machine's would be.

And maintenance knobs for the build cache (D15, §18): `build-cache`
(`serve`, the default since decision 34, `off`, `record` or `audit`; read
leniently — garbage, or a database that cannot be read, means `off`), `build-cache-relocate` (`yes`, the default, or `no`: §18.8),
`build-cache-preserve-exact-warnings` (`false`, the default, or `true`:
§18.5, decision 31) and `build-cache-size` (§18.9); the store's root is the path knob
`build-cache-home` (below, §18.7). They are not in the snapshot either, but a build does
depend on them, on a compute node included: `prepare` resolves them and
freezes the result into the build attempt (§18.2). `KnobSpec::maintenance` is for exactly that kind of knob: one
that configures cactup rather than a value a job's templates read.

**Storage:** knobs live in the **global database** (`~/.cactup/database.json`)
as a single flat map — a `~/.cactup` lives on exactly one machine, so there is
nothing to key them by. This is consistent with D4 (the global DB holds global
cactup state).

```jsonc
// database.json (excerpt) — standard and custom knobs side by side
"knobs": { "allocation": "hpc_xxx", "mail": "me@lsu.edu", "mail-type": "all", "queue": "checkpt",
           "kadath-initial-data": "/work/me/ID/BHNS.info" }
```

### 5.1 Value precedence

For any value that can come from several places (mirrors `simfactory-docs.txt`
§6.2, adapted):

1. Explicit CLI flag (e.g. `-q/--queue`) — highest.
2. `-K name=value` overlay (this command only). `-a/--allocation ACCOUNT` is
   shorthand for `-K allocation=ACCOUNT`, `-m/--mail` for `-K mail=` and
   `-M/--mail-type` for `-K mail-type=`, not flags of their own: each joins
   the overlay (`Args::knob_overlay`). The two spellings are equally explicit, so one command
   giving both with different values is refused before anything runs, naming
   both; the same value both ways is fine. `cactup import`'s `--allocation`
   (long only: its `-a` is `--alias`) joins the overlay the same way, for the
   `sim submit`/`sim run` it starts. `resolve_topology` refuses an
   `--allocation` that did not reach the overlay rather than drop it.
3. Knob.
4. Machine `meta.toml` value / default.
5. Built-in default.

**The `-K` overlay** is process-wide state installed by `main` from the parsed
globals (`database::set_knob_overrides`) and applied by `Db::read()` to every
snapshot it hands out — so *every* knob reader (topology resolution, identity,
the build path's own `Db::open()`, wisdom) sees it without threading a
parameter through — and never by `Db::update()`, which re-reads the disk
state inside the lock, so an override can never be persisted. Values are
validated at parse time exactly like `cactup knob` would (a standard knob's
`validate`, a custom knob's name rule); a `-K` may name a custom knob that
was never created, since nothing is stored. `cactup knob` marks overlaid
values as "(-K override, not stored)".

**The knob snapshot.** `Database::knob_snapshot()` is the effective knob map
as `@KNOB(name)@` sees it (§6.1): every standard knob that has a stored or
derived value, in *display* form (`wisdom-frequency` reads `normal`, not `2`),
plus every custom knob, overlay included. It is attached to the variable set
(`VarSet::set_knobs`) wherever one is assembled for submit/run/build/test,
and **frozen** into the corresponding metadata — `restart.toml`, `build.toml`,
`test.toml` `[knobs]` tables (§9.3) — so the compute node resolves
`@KNOB(…)@` from disk and never opens the DB (D11).

**A simulation's own knobs.** `simulation.toml` may carry a `[knobs]` table:
values that belong to that simulation rather than to the user — what
`cactup import` sets for the inputs a `.sim`'s parfile needs (§8.9), such as
`kadath-initial-data`. A restart of the simulation freezes the global snapshot
with these laid over it, and the `-K` overlay over both (a knob `-K` names
keeps its `-K` value): `-K` (and `-a`) > the simulation's knobs > the global
knobs. Which knobs the overlay set travels with the snapshot
(`Database::is_overlaid`), not a process global. `@KNOB(allocation)@`
reads this effective map (a simulation's own included), so it follows
command line > simulation > global. Import
never changes a global knob. When a stored global value contradicts the
simulation's, submit and run warn, naming the `-K` that would choose
otherwise. `sim show` lists them.

### 5.2 No `defs.ini` / `defs.local.ini`

simfactory's two-file config DB and its merge/layering engine
(`simfactory-docs.txt` §10) are **removed**. Their responsibilities are
redistributed:

- `email` / `allocation` / `queue` defaults → **knobs** (§5), `email` as
  `mail`; `user` → the login name of whoever runs cactup (`@USER@`);
  build jobs take theirs from a separate `build-queue` knob (§7.9).
- `sync-sources` / `sync-parfiles` → gone (no sync, D1).
- `default-configuration-name` → cactup's **active config** per installation
  (§7).
- Per-machine overrides → edit `meta.toml` directly (the machine repo is local
  and editable) or set knobs.
- `enabled/disabled-thorns` → machine `meta.toml` (§7.5).

---

## 6. Templating / variable substitution

A token reads from one of three namespaces, told apart by who sets the value
and how long it lasts:

- **Variable** (`@NAME@`, `@VAR-OR-DROP-LINE(NAME)@`): a fact of this one
  invocation (a submit, a run, a build, a test), worked out by cactup for
  it: topology, walltimes, this simulation's paths, the restart, the job to
  chain to, who runs it (`USER`) and where (`MACHINE`, `HOSTNAME`). A closed
  list (§6.3); an unknown name is an error. Frozen with the invocation's
  record (§9.3).
- **Knob** (`@KNOB(name)@` and its forms): the user's choice, kept across
  invocations (§5): stored with `cactup knob`, overridden for one command
  with `-K` (or a flag that is shorthand for it). Open-ended (custom knobs).
  Frozen as the snapshot (§5.1).
- **Environment variable** (`@ENV(NAME)@` and its forms): the process
  environment of whoever renders the text, read at that moment and never
  frozen: the login node for a queued job's scripts, its run script
  included (rendered at submit, §8.3.1), the compute node for its parfile.

The line between the first two is kept sharp: a value chosen by the user is
never also a variable (generation 6 removed `ALLOCATION`, `EMAIL`, `MAIL`
and `MAIL_TYPE`, which copied knobs), and a fact of the invocation is never a
knob (`user` was retired for `@USER@`).

Per D7, cactup implements **literal `@NAME@` replacement plus three computed
token families**: `ENV` and `KNOB`, each in four forms, and `VAR`, in its
drop-line form only:

| Token | Value |
|---|---|
| `@VAR-OR-DROP-LINE(NAME)@` | the variable `NAME`, as `@NAME@`; an empty string, `0` or false removes the whole line holding the token |
| `@ENV(NAME)@` | environment variable `NAME`; unset or **empty** is a hard error, never an empty splice |
| `@ENV-OPTIONAL(NAME)@` | `NAME`, or the empty string when unset/empty |
| `@ENV-OPTIONAL(NAME, default)@` | `NAME`, or `default` when unset/empty |
| `@KNOB(name)@` | the knob `name` from the set's knob snapshot (§5.1); unset or empty is a hard error |
| `@KNOB-OPTIONAL(name)@` | the knob, or the empty string |
| `@KNOB-OPTIONAL(name, default)@` | the knob, or `default` |
| `@ENV-OR-DROP-LINE(NAME)@` | `NAME`; unset or empty removes the whole line holding the token |
| `@KNOB-OR-DROP-LINE(name)@` | the knob; unset or empty removes the whole line holding the token |

`ENV` and `VAR` arguments are `UPPER_SNAKE`, `KNOB` arguments are kebab-case knob
identifiers (§5); blanks around the argument and default are tolerated; the
required and drop-line forms reject a default (it would defeat them); the
suffixes are `-OPTIONAL` and `-OR-DROP-LINE`. The **default** is `"double-quoted"`, `'single-quoted'` — quotes
dropped, `\"`/`\'`/`\\` escape the quote or backslash, any other backslash is
literal — or a **bare** run of ASCII letters and digits; a bare default
containing anything else (a space, `/`, `_`, `.`) is an error that names the
offending character and says to quote it, and an empty default is spelled
`""`. `ENV` is read at substitution time — which always happens on the
machine in question (login node for a submit script or optionlist, compute
node for a run script or parfile). `KNOB` reads the snapshot attached to the
variable set; a set without one (MDB `[paths]`, ad-hoc sets) rejects every
`KNOB` token, optional or not, as "not available in this context" rather than
reading as unset. The required `@KNOB(allocation)@` refusal names `-a` as well
as `-K`, since `-a ACCOUNT` is shorthand for `-K allocation=ACCOUNT` (§8.5).

**Drop-line forms** (MDB generation 5; the variable form, generation 6). An
`-OR-DROP-LINE` token whose value is set and non-empty is replaced exactly as
the required form would be; unset or empty, the whole source line holding it
is removed, newline included — for a directive that must not go out with an
empty value (`#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@`: a bare
`#SBATCH -A ` makes sbatch read the next directive as the account). A
variable's form, `@VAR-OR-DROP-LINE(NAME)@`, is replaced as `@NAME@` is, and
drops its line for an empty string, the number `0` or false
(`VarValue::is_empty`):
`#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@` goes when there is
nothing to chain to,
`#SBATCH --gpus-per-task=@VAR-OR-DROP-LINE(GPUS_PER_TASK)@` when the job uses no
GPU; and the knob form
`#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@`
takes both mail options with it when no address is set. An unknown `NAME` is an error, as for `@NAME@`. `VAR` has no
other form: `@NAME@` is already the required one, and a variable is always
set, so an `-OPTIONAL` form would mean nothing. Rules, for every drop-line
form:
- A line with several drop tokens goes if any of them is empty.
- Every other token on a dropped line is still substituted, and still fails
  (an unknown `@NAME@`, say); its output goes with the line.
- A comment is opaque (§6.1), so a drop token in one does nothing.
- They are allowed only in texts made of lines: `.sh` scripts, the rendered
  optionlist, `.par` parfiles. They are an error in `Plain` text (a `[paths]`
  value, a `wrapper-argv` word) and in a single command template (`[scheduler]`
  commands, `[build].make`, a universe `wrapper`: `Syntax::ShellLine`, shell
  comments but no lines), where dropping the line would leave no command.
- They are an error, set or not, on a line that runs on into the next or on
  the line that continues one, since dropping half of it breaks what is left.
  What runs on depends on the syntax. In shell: a backslash-newline (outside
  single quotes; in a heredoc body only when the delimiter is unquoted), a
  line that ends inside a `'…'` or `"…"` string, a line ending in `|`, `&&`
  or `||` outside a comment, and a line holding a heredoc opener (its body
  follows). A heredoc body line is data and may go; a scheduler directive is
  a comment to the shell, so a trailing backslash on one continues nothing.
  In an optionlist: a backslash-newline outside a comment. In a parfile: a
  `"…"` string spanning lines.
  A mid-line value inside a quoted command (the qbc/db1 runscripts' `srun -A`)
  is not a line to drop; those keep a shell `${alloc:+-A …}` instead.
- `.py` scripts take no tokens: `knob(name, "")` (or the variable) and an
  `if` do the same.
- `VarSet::check`, which is lenient about an unset `@ENV(…)@`, keeps such a
  line rather than dropping it.

`@ENV()@` is the mechanism for machine paths only the machine's environment
knows (TACC/LRZ-style hashed storage roots in `[paths]`, §4.2); because of
it, `[paths]` values are resolved at **use time** (`Meta::resolved_paths`),
not at MDB load, so entries for other machines still load and validate
everywhere. There is no expression evaluation and no ternary sugar.
simfactory's commonest conditional,
`@("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@`, is a
drop-line token (`-d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@` on a line of its
own); any MDB script that needs more (arithmetic, a choice between values, a
refusal) is rewritten as a Python `.py` script.

**Submit-time check (`VarSet::check`).** `sim submit`/`sim run` dry-run a
`.par` parfile against the assembled variable set *before* creating the
restart directory: every substitution error — stray `@`, unknown variable,
malformed token, required `KNOB` unset — fails the submit on the spot with
nothing left behind, instead of a queued job dying hours later. The one
exemption is an unset required `@ENV(…)@`, which only the run-time
environment can judge. `.py` parfiles are not checked.

### 6.1 The two template kinds

1. **`.sh` shell templates** (submitscripts, runscripts) and **TOML values**
   (`meta.toml`, optionlists): cactup replaces every `@NAME@` token with the
   string value of `NAME` from the active variable set (§6.3). Unknown `@NAME@`
   tokens are an error (caught at substitution time) rather than silently
   leaking — this fixes the simfactory `@QEUEUE@` class of bug
   (`simfactory-docs.txt` §11). **Escape:** `@@` is the literal-`@`
   escape — the substitution engine collapses every `@@` to a single `@` and
   never scans the result for a token, so a parfile or script needing a literal
   `@` writes `@@`. This is applied in the same single left-to-right pass as token
   replacement (so `@@NAME@@` yields the literal `@NAME@`, not a substitution).
   A lone `@` that is neither part of `@@` nor a well-formed `@NAME@` token is an
   error, so accidental stray `@`s are still caught rather than passed through.

   **Comments are opaque.** A comment is copied through byte for byte: no
   token expands in it, `@@` there stays `@@`, and a lone `@` (an email
   address, a `@NAME@` mentioned in prose) is not an error. What a comment
   *is* depends on what will read the substituted text, so every caller
   names the file kind (`template::Syntax`) — the engine does not guess:
   - **Shell** (`.sh` submit/run/build-submit scripts; and, as
     `ShellLine`, which differs only in refusing drop-line tokens, the
     `[scheduler]` and `[build].make` command lines and a universe `wrapper`
     string): a `#` that
     begins a word — at the start of the text or after whitespace, `;`,
     `&`, `|` or `(` — outside `'…'`/`"…"` quotes and heredoc bodies, to the
     end of the line. A **scheduler directive is not a comment**: a line
     whose first non-blank character is a `#` glued straight to a word
     (`#SBATCH`, `#PBS`, `#$`) is substituted like code. A commented-out
     command (`#module load @X@`) has that same shape and is scanned too;
     the stray-`@` error on such a line says to write `# ` with a space.
     Backticks and `$(…)` are not modeled — a `#` after whitespace inside
     them is a comment to the shell as well, and a `#` inside double quotes
     is scanned as code, which errs toward substituting.
   - **Parfile** (`.par`, per the flesh's `par.peg`): a `#` outside a `"…"`
     string, to the end of the line. Inside a string, a `#` on any line
     after the string's first also starts a comment (the grammar's
     `stringcomment` — how `ActiveThorns` lists are annotated), ending at
     the end of the line or the closing quote, whichever comes first;
     backslash escapes the next character inside a string.
   - **Optionlist** (the rendered native `NAME = value` file): a `#`
     anywhere, to the end of the line — `setup_configuration.pl` strips
     `#.*` before it even splits the line, and there is no quoting to hide
     behind.
   - **Plain** (`[paths]` values, universe `wrapper-argv` words): no comment
     syntax; every byte is scanned.
   The newline ending a comment is code, so line counting is unaffected;
   substitution errors name the **line**, not a byte offset. The bundled
   MDB comments that had doubled their `@` to survive the old rule were
   un-doubled when this landed.
2. **`.py` scripts**: the escape hatch for conditional/computed logic.
   **Calling convention (interface contract for MDB authors):** cactup invokes
   `python3 <script>.py` once, passing the entire variable set as a single JSON
   object on **stdin**. cactup prepends a small fixed preamble that reads stdin
   and binds every variable as a module global, so the author's code sees plain
   globals (`NODES`, `QUEUE`, `CHAINED_JOB_ID`, …). The script writes the final
   shell script to **stdout**; a non-zero exit aborts submit/run with the
   script's stderr surfaced. **Types:** every value is provided in two forms —
   the canonical string (e.g. `NODES == "4"`, matching `.sh` semantics) and, for
   numeric/boolean variables, a typed companion under a `typed` dict
   (`typed["NODES"] == 4`) so authors needn't re-parse. **Knobs:** the knob
   snapshot (§5.1) arrives as the `knobs` dict, and the preamble defines
   `knob(name)` / `knob(name, default)` mirroring `@KNOB(name)@` /
   `@KNOB-OPTIONAL(name, default)@` — the no-default form raises `CactupError`
   for an unset or empty knob, with the same message the token would produce.
   The JSON-on-stdin choice keeps values out of the process table and argv
   length limits.

   **Refusing the run.** A `.py` script may `raise CactupError("…")` (the class
   is provided by the preamble) to reject the request outright: cactup prints the
   message as its own error and stops, so nothing is submitted and no restart
   directory is left behind. This is for a request the machine genuinely cannot
   serve — a scheduler rule the topology violates, a combination of variables the
   site rejects — which cactup cannot check itself because the rule lives in the
   script's own arithmetic. Any **other** exception is treated as a bug in the
   script and reported with its full Python traceback, so a typo stays
   debuggable instead of masquerading as a site policy. Multi-line messages are
   preserved; say what to change, not just what is wrong.

**`env-setup` handling — the effective block and where it is injected.** For any
given phase (build/submit/run), the **effective env-setup** is the concatenation
of the machine's `env-setup` and that phase's optional `<phase>-env-setup`
(`build-env-setup` / `submit-env-setup` / `run-env-setup`, §4.2), in that order,
joined by a newline (an unset companion contributes nothing). The phase's
**provisioning steps** (§4.2) follow it: `provision`, then `<phase>-provision`,
each unset one contributing nothing, each written as

```sh
# build-provision, in a subshell: what it sets stays there; a failure stops this script
(
set -e
<the key's text>
:
)
case $? in 0) ;; *) exit $? ;; esac
```

so what it exports is lost when it ends, it runs under `set -e` wherever it is
(not `( … ) || exit`, which would turn that off inside), and its failure ends
the script with its status (under the build script's own `set -e` the
subshell's failure already does). The `:` after the text makes the step's
status exactly what `set -e` makes of it: a command that fails stops the step
(and the script), `exit N` gives `N`, and a false `a && b` as the text's last
line, which `set -e` passes over, is no failure (without the `:` the step's
status would be that last command's, stricter than the same lines in a
setup). A setup may name what provisioning creates (`PATH` and other
exports of directories it makes) but must not source or run it: the setup
runs first, and on a host where the thing does not exist yet `. file` of a
missing file is fatal in `sh`, so the script would die before provisioning
could make it. Write the exports instead (rostam's `arm-conda` does). For a
queued job, `provision` runs twice, as `env-setup` does: in the submit
script (the job's script, where the scheduler starts it) and again in the
run or build script that job runs. The `ENV_SETUP` variable (§6.3) always holds
the **already-combined** block for the current phase, the effective setup and
then the provisioning steps, so scripts and `.py` authors never see the split
and a `.py` that emits `ENV_SETUP` provisions with no change. Injection then
depends on the artifact:

- **Build (`cactup build`, §7.2):** the build has no submit/run *script* — cactup
  drives `make` directly. cactup sources the effective build env-setup
  (`env-setup` + `build-env-setup`) in the shell it spawns for the `make
  <config>-config` / `make <config>` / `make <config>-utils` invocations, so the
  compiler/MPI modules are loaded exactly as they will be at run time. (This is
  new relative to simfactory, which never applied `env-setup` to builds.) The
  build script is `set -e`, `cd` to the Cactus root, the setup, the
  provisioning steps (`provision`, `build-provision`), then the `make` steps.
  The attempt freezes the two apart (`BuildMeta::build_env`,
  `BuildMeta::build_provisioning`, D11): the setup alone is what the build
  cache digests (§18.5) and `cache doctor` runs (§18.12), and the realclean
  step `execute` adds when the flesh has moved since `prepare` runs the setup
  alone.
- **The scheduler's own commands** (`submit`, `blocking-submit`, `get-status`,
  `get-status-many`, `stop`, `exec-host`, §10) get the effective submit
  env-setup prepended, the setup alone: `submit` and `blocking-submit` the
  submit universe's (its keys over the machine's), the others the machine's
  own `[environment]` (`env-setup` + `submit-env-setup`). They run on the
  login node, the queries over and over (`sim list`), where provisioning
  would cost every time and is never what they need.
- **`.sh` run templates:** cactup **auto-prepends** the effective run env-setup
  (`env-setup` + `run-env-setup`, then `provision` and `run-provision`) to the
  generated script **right after the
  shebang line**, exactly as simfactory did for the base `env-setup`
  (`simfactory-docs.txt` §6.4, §18 `ExecuteCommand`) — a runscript carries no
  scheduler directive block, so there is nothing ahead of the shebang that
  insertion could disturb.
- **`.sh` submit templates:** cactup **auto-prepends** the effective submit
  env-setup (`env-setup` + `submit-env-setup`, then `provision` and
  `submit-provision`), but **not** necessarily right
  after the shebang. The insertion point is **after the leading run of
  `#`-comment and/or blank/whitespace-only lines** — i.e. immediately before
  the first substantive (non-comment, non-blank) line — rather than
  immediately after the shebang. That leading run is exactly the shebang plus
  any `#SBATCH`/`#PBS`/… scheduler directive block, so this keeps the
  directive block **intact and first in the file**: splicing an executable
  env-setup block in front of or inside it would make the scheduler silently
  ignore every directive after the split (schedulers require their directives
  to be an unbroken run at the top of the script). A blank line **inside** the
  directive block does not end the "header" — the header is the *longest*
  leading run of comment-or-blank lines — so a directive block with a blank
  line in the middle is not split by this rule. A script that is
  comment/blank all the way through (no substantive line at all) gets the
  env-setup block appended at the end instead. A scheduler-less submitscript
  (no directive lines at all — `generic`, mel5) reduces to "right after the
  shebang," identical to the runscript rule above.
- **`.py` submit/run scripts:** cactup does **not** auto-prepend — the `.py`
  author has full control over the emitted script and is responsible for placing
  env-setup where they want it. cactup makes the combined value available as the
  global **`ENV_SETUP`** (string) — and, like every variable, as a literal
  `@ENV_SETUP@` token — so the author typically emits `print(ENV_SETUP)` near the
  top of the generated script. (This is the deliberate consequence of the `.py`
  form being the "cactup gets out of the way" escape hatch.)

### 6.2 Substituted artifacts

- Optionlist (selected flavor) → substituted and written into the config's
  build inputs (§7).
- SubmitScript (queue-routed script) → substituted at submit time, written
  into the restart metadata, and handed to the scheduler.
- RunScript (queue-routed script) → substituted at run time.
- Parfile → resolved at **run** time (when the topology and restart are known),
  in one of the two template kinds above — exactly like submit/run scripts, and
  chosen by the parfile's extension (§8.2):
  - A **`.par`** parfile is `@NAME@`-substituted with the full §6.3 variable set
    — `@ENV(…)@` read from the compute node's environment, `@KNOB(…)@` from the
    snapshot frozen in `restart.toml` at submit time (§5.1) — and written as
    the ready-to-run `<basename>.par`. (Literal `@` in a `.par` *value* is
    written `@@`, which the run-time substitution collapses to a single `@`;
    inside a `#` comment nothing is scanned, so a bare `@` there is fine —
    §6.1.)
    The parfile is also dry-run at submit time (`VarSet::check`, §6), so a
    required knob it names must be set — or overlaid with `-K` — for the
    submit to succeed.
  - A **`.py`** parfile is the escape hatch for computed/conditional parfiles
    (replacing simfactory's executable-`.rpar` mechanism, §8.4). It is invoked
    per the §6.1 `.py` calling convention — cactup runs `python3 <parfile>.py`
    once, passing the full §6.3 variable set as a single JSON object on stdin,
    with the fixed preamble binding every variable as a module global. Its stdout
    is written as `<basename>.par` and used **as-is**: cactup does **not**
    post-substitute it (the author already has every variable as a global —
    including the typed companions — and interpolates in Python). Unlike
    submit/run `.py` scripts there is no `env-setup` to place; `ENV_SETUP` is a
    submit/run-script concern only.

### 6.3 The canonical variable set

cactup defines one variable namespace, used for both `.sh`/TOML `@NAME@` tokens
and `.py` globals. The **topology variables are named to match the §8.5 CLI
flags exactly** — this is the primary divergence from simfactory's names.

> **Breaking change from simfactory (intentional, accepted).** simfactory's
> proc-layout variable names are **removed and renamed**, not aliased. Existing
> run/submit scripts that referenced the old names must be updated when ported.
> Porter's map:
> `@NUM_PROCS@`→`@TASKS@`, `@NODE_PROCS@`→`@TASKS_PER_NODE@`,
> `@NUM_THREADS@`→`@CPUS_PER_TASK@`, `@PROCS@`→`@CPUS@` and `@PPN_USED@`→
> `@CPUS_PER_NODE@` (generation 7; removed before), `@PROCS_REQUESTED@`→
> removed (compute from `@NODES@`/`@MAX_CPUS_PER_NODE@` if needed),
> `@PPN@`→`@MAX_CPUS_PER_NODE@`, `@NUM_THREADS@` (machine default) →
> `default-cpus-per-task`, `@NUM_SMT@`→`@THREADS_PER_CPU@`,
> `@CPUFREQ@`→removed (no script used it), `@SIMFACTORY@`→`@CACTUP@`.

**Topology (canonical — one variable per §8.5 flag):**
`NODES` (`-n`), `TASKS` (`-T`, total MPI ranks), `TASKS_PER_NODE` (`-t`/tpn),
`CPUS_PER_TASK` (`-c`/cpus), `GPU` (`-g`; `1`/`0`),
`GPUS_PER_TASK` (`-G`/gpus-per-task; always `0` when `GPU` is `0`),
`QUEUE` (`-q`; the scheduler-facing name — the selected queue's `name` override
when set, else its `[queues.<q>]` key — §4.2),
`JOB_NAME` (`-J` — not `-j`; see below),
`WALLTIME` (`-w`; the scheduler wall for **this job**, canonical),
`STDOUT_FILE` (`-o`), `STDERR_FILE` (`-e`).

**Topology products** (generation 7): `CPUS` (`TASKS × CPUS_PER_TASK`),
`CPUS_PER_NODE` (`TASKS_PER_NODE × CPUS_PER_TASK`), `GPUS`
(`TASKS × GPUS_PER_TASK`) and `GPUS_PER_NODE` (`TASKS_PER_NODE ×
GPUS_PER_TASK`); the GPU pair is 0 on a CPU run, so
`@VAR-OR-DROP-LINE(GPUS_PER_NODE)@` drops a GPU directive. When an explicit
`TASKS` does not divide evenly over `NODES`, `TASKS_PER_NODE` is the count on
the busiest node (§8.5), so the `_PER_NODE` pair describes that node and
`NODES × CPUS_PER_NODE` can exceed `CPUS`: the whole job's count is `CPUS` or
`GPUS`, never a product of `NODES`. The same holds whenever `TASKS` is not
`NODES × TASKS_PER_NODE`: tasks short of an explicit `--tpn` (`-n 2 --tpn 4
-T 4`), and more tasks than slots on one host or in an allocation, where
every per-node value counts too few. On such a layout every login-side render
(sim submit and run, test submit and run, build submit) warns once, naming
each file that reads `TASKS_PER_NODE`, `CPUS_PER_NODE` or a non-zero
`GPUS_PER_NODE`: the tokens of a template, the names spelled in a `.py`
script's code outside comment lines (a script gets every variable, so its
source is the only record). `MAX_*_PER_NODE` describe the hardware and do
not count. A scheduler
directive is read by the scheduler, never by a shell, and the engine has no
arithmetic (D7), so without them a `--gres=gpu:N` per node or a task per core
forced a `.py` script. They are facts of the invocation, worked out by
cactup, as every variable is (§6). A product with a scheduler-specific
meaning (simfactory's `PROCS_REQUESTED`, whole nodes' worth of cores) stays
out: what a scheduler counts differs by site. Arithmetic in a run script
belongs to the job's shell (`$(( … ))`), which runs it.

cactup exposes **two distinct walltimes** for a parfile to consume, so an author
can wire the *hard scheduler wall* and the *when-to-checkpoint hint* to different
Cactus parameters:

- **Hard wall** — the walltime cactup reserves with the scheduler. `WALLTIME`
  (canonical, `HH:MM:SS` or `DD-HH:MM:SS`), plus the components `WALLTIME_HH`, `WALLTIME_MM`,
  `WALLTIME_SS`, `WALLTIME_SECONDS`, `WALLTIME_MINUTES`, `WALLTIME_HOURS`.
- **Checkpoint hint** — the hard wall minus the checkpoint buffer (§8.8), i.e. a
  suggested "it's time to checkpoint and wrap up" deadline. `CHECKPOINT_WALLTIME`
  (canonical form), plus `CHECKPOINT_WALLTIME_SECONDS`, `CHECKPOINT_WALLTIME_HOURS`.

Both are **exposed as substitution variables only**. cactup computes the numbers
but neither reads nor injects any Cactus termination parameter itself; the author
decides which variable feeds which parameter (§8.8). (These names are literal
`@NAME@` tokens — there is no `*`/wildcard form, per D7; where this doc writes
`WALLTIME_*` in prose it just means "that family of names.")

**Identity / paths:**
`SIMULATION_NAME`, `SHORT_SIMULATION_NAME`, `SIMULATION_ID`, `RESTART_ID`,
`RUNDIR` (the active restart dir), `SOURCEDIR` (Cactus root),
`EXECUTABLE` (absolute path to the simulation's frozen binary — its
`.cactup/exe` hard link, §8.1, **not** the live `<Cactus root>/exe/...`),
`PARFILE`, `SCRIPTFILE`, `CONFIGURATION`,
`SIM_HOME` (the per-alias simulation home, §8.1),
`SIMULATION_DIR` (absolute path to this simulation's dir — passed to the
compute-node re-invocation as `--sim-dir`, §8.3.1), `SCRATCH_HOME`,
`ALIAS` (installation alias — needed by the compute-node re-invocation, §8.3),
`CACTUP` (absolute path to the cactup binary, used by the submit template to
re-invoke `@CACTUP@ sim run …`; renamed from simfactory's `@SIMFACTORY@`).
For a dist build this is the **frozen** versioned copy
`~/.cactup/bin/cactup-<build>` (`freeze::frozen_cactup()`, created next to a
plain-file `bin/cactup` if missing), never the `bin/cactup` symlink, so a
queued job runs the exact build it was submitted with across a self-update
(D14, §17.2); a dev build uses `current_exe()`.

**Identity / machine:**
`MACHINE`, `HOSTNAME`, `USER` (the login name of whoever runs cactup,
`mdb::whoami`, as `[paths]` substitutes it), `EXECHOST`, `JOB_ID`,
`CHAINED_JOB_ID`.

**Not variables:** `-a`, `-m` and `-M` are knob shorthands (§5.1), so a
script reads `@KNOB(allocation)@`, `@KNOB(mail)@` and `@KNOB(mail-type)@`.
Generation 6 removed `ALLOCATION`, `EMAIL`, `MAIL` and `MAIL_TYPE`, which only
copied those knobs.

**Machine-derived** (read from `meta.toml` — the **queue-effective** hardware
values for the job's queue (§4.2), available to scripts but not topology
flags): `MAX_CPUS_PER_NODE` (CPUs/cores available per node — an availability
fact, **not** MPI ranks; from `max-cpus-per-node`),
`MAX_GPUS_PER_NODE` (GPUs available per node; from `max-gpus-per-node`, and
**`0`** when undeclared — unlike CPUs, an absent GPU count means none/unknown
rather than one),
`MEMORY` (per-node MB), `THREADS_PER_CPU` (from `threads-per-cpu`, default 1;
§8.5 assumption), `ENV_SETUP` (the **effective** env-setup
block for the current phase — `env-setup` plus the phase's `<phase>-env-setup`,
already combined, followed by the phase's provisioning steps, each in its
subshell (generation 3); auto-prepended for `.sh`, author-emitted for `.py` —
§6.1).

**Build-time only** (optionlists/build): `MAKEJOBS`, `DEBUGGER`, `RUNDEBUG`.

**Build-submit-only** (§7.9; present only for build-submit scripts and
the frozen var set a build attempt carries — never leaked into normal
sim/config substitution): `CONFIG_DIR` (the config's absolute on-disk
directory, `<Cactus root>/configs/<name>` — passed to the compute-node
re-invocation as `--config-dir`, the build analog of `SIMULATION_DIR`) and
`ATTEMPT_ID` (this build attempt's `%04d` id under `CONFIG_DIR/.cactup-builds/`
— passed as `--attempt-id`, the build analog of `RESTART_ID`). A queued
build otherwise reuses the **existing** §6.3 set rather than inventing
parallel names: the whole TOPOLOGY block (`QUEUE`, `WALLTIME`, `NODES`,
`TASKS`, `CPUS_PER_TASK`, `GPUS_PER_TASK`,
`JOB_NAME`, `STDOUT_FILE`, `STDERR_FILE`, and the knob snapshot) and the identity/machine block
(`MACHINE`, `HOSTNAME`, `USER`, `ALIAS`, `CACTUP`, `SOURCEDIR`,
`CONFIGURATION`, `SCRIPTFILE`, `JOB_ID`, `EXECHOST`, `MAX_CPUS_PER_NODE`,
`ENV_SETUP`, …) now reach a `buildsubmitscript` exactly as they reach a
`submitscript` — a submitted build is a scheduler job like any other, so it
gets the same job-shape and identity variables, just no `CHAINED_JOB_ID`
(builds never chain — §7.9) and none of the simulation-only names: no
`SIMULATION_NAME`/`SIMULATION_ID`/`SIMULATION_DIR`/`RUNDIR`/`RESTART_ID`/
`PARFILE`/`SIM_HOME`, and none of the testsuite-only group below either. This
mirrors the no-leak rule §11.9 states for test runs: each phase's variable set
is exactly what that phase's scripts can legitimately consume. A
build-submit script's `ENV_SETUP` is the submit phase's block (§6.1) in the
**submit** universe (the route's `universe`, else the declared `host`), the
very block a `.sh` build-submit script gets prepended, so `.sh` and `.py`
agree; never the build universe's, which is where `make` runs, not the batch
script. (Until generation 3 a `.py` build-submit script got the build
universe's setup there.)

**Testsuite-only** (present only for `cactup test run`/`test submit` scripts and
test runs — never leaked into normal sim/config substitution;
§11.9): `TEST_HOME`, `TEST_DIR`, `TEST_NAME`, `RESULTS_ID`,
`TESTSUITE_RESULTS_DIR`, `TESTSUITE_SELECT`. (`CONFIGURATION` and `TASKS` are the
existing §6.3 variables a test runscript uses for `make @CONFIGURATION@-testsuite`
and `CCTK_TESTSUITE_RUN_PROCESSORS`.)

Dropped (no longer produced): the simfactory proc-layout names above, the bare
`SUBMITSCRIPT` machine key (queue-routed scripts replace it), and every remote/archive
variable.

---

## 7. Config subsystem

Local to the active installation. Replaces `sim-build` (`simfactory-docs.txt`
§16).

### 7.1 Commands

```
cactup build <name> [-f] [--thornlist P] [--flavor F] [--universe U | --no-universe] [flags…]
                                    # foreground or queued, auto-selected — §7.9
cactup config show [<name>]
cactup config use <name>
cactup config delete <name>
cactup config delta [<name>]       # divergence from the last build (§3.3)
```

- `build`: builds (or rebuilds with `-f`) config `<name>` in the active
  installation, in the foreground or on the queue depending on the machine's
  MDB entry (§7.9); `build run`/`build submit` force either, and
  `build list`/`show`/`log`/`stop`/`prune` manage the resulting attempts. There
  is no `config build` — `build` is the whole command family, not a `config`
  subcommand. `--thornlist` defaults to the thornlist the config was last
  built from (§7.5), falling back to
  `<Cactus root>/thornlists/installation-default.th` for a fresh config.
  `--flavor` selects the flavor (required iff the machine has >1
  flavor and none is marked default — §4.4).
  `--universe <U>` runs the build inside a declared universe (e.g. an Apptainer
  image), `--no-universe` forces the host context; both override the
  optionlist/machine defaults (§4.8).
  Build flags (`--debug`, `--optimize`, `--unsafe`, `--profile`, `--reconfig`,
  `--clean`, `--make-jobs`, …) carry over from simfactory's `GetConfigValue`
  precedence (`simfactory-docs.txt` §6.3, §16); their effective precedence is
  CLI > stored config metadata > default. The four that a config stores
  (`[flags]`) have an opposite, `--no-debug`, `--no-optimize`, `--no-unsafe`, and
  `--no-profile`: hidden, but named by the help of the flag. The last one given
  counts. One given that differs from the stored value makes a full build, one
  that agrees changes nothing (§7.8). `cactup import` takes the same flags
  (`BuildFlagArgs`, shared), but for `--thornlist`, and passes them to its
  build; its `--universe` is the simulation's, the build's is
  `--build-universe` / `--no-build-universe`.
- `show` (no arg): list configs with `[built <date>]` / `[incomplete]` status
  (port of `list-configurations`).
- `show <name>`: print stored metadata (flavor, where the binary runs,
  thornlist, flags, build/config IDs, optionlist).
- `use <name>`: set the installation's active config.
- `delete <name>`: remove the config build and its metadata, and GC any now-orphaned
  `CACHE/exe/<build-id>` (§8.1). If `<name>` is the active config, the installation
  drops to the **null-config state** (below). If any simulations were built from
  `<name>`, cactup **warns** and lists them, then refuses unless `-f` is given
  (those sims keep working — they hold their own frozen `.cactup/exe` — but their
  `simulation.toml` `config-id` will point at a config that no longer has metadata;
  `-f` accepts that).

**Null-config state.** An installation has an **active config** only once one
has been built and selected. Before the first successful `cactup build`, or after
the last config is deleted, the installation is in the **null-config state**: its
`installation.toml` records no active config. Any command that needs a config
(`sim create`, and the implicit-create path of `sim submit`/`sim run` when
`--config` is omitted) fails fast in this state with guidance to build or select
one. `build` and `config show` remain available (that is how you leave the
state); the first build automatically becomes active — including a build that
went through the queue (§7.9), reconciled once the compute-node attempt
succeeds. The null-config state is
**only** reachable with zero configs — cactup never leaves an installation that
still has configs without an active one: deleting the active config while others
remain re-points the active config to the **most-recently-built** remaining config
(deterministic, no prompt) and reports the switch. Only when the last config is
deleted does the installation fall to null-config.

### 7.2 On-disk build layout (unchanged from simfactory)

Cactus's own build system is untouched: configs live under
`<Cactus root>/configs/<name>/` with `bindings/ build/ config-data/ lib/
scratch/`, `config-data/cctk_Config.h` (presence ⇒ complete), and the
`make <config>` / `make <config>-config` flow exactly as `simfactory-docs.txt`
§16. cactup drives `make` the same way (`echo yes | make <config>-config
options=<OptionList>`, then `make <config>`, `make <config>-utils`; a `VERSION:`
line change in the optionlist forces a full rebuild). Each `make` runs in a shell
that has first sourced the effective **build** env-setup (`env-setup` +
`build-env-setup`, §4.2/§6.1), so the build sees the same compiler/MPI modules
the run will. When a **universe** is resolved for the build (§4.8), that whole
env-setup-plus-`make` shell snippet is what cactup wraps — i.e. the build runs
inside the universe (container, chroot, …), with env-setup applied inside it.

**Build output lives per attempt, not per config.** There is no
`configs/<name>/cactup-build.log`: every `make` invocation — foreground or
queued — runs under a **build attempt** directory,
`configs/<name>/.cactup-builds/%04d/` (§7.9), and its stdout/stderr land at
that attempt's `build.out`/`build.err`. `cactup build show`/`build log` (§7.9)
locate the right attempt automatically; there is nothing to `tail` by hand.

### 7.3 What changed in build

- **Submit/Run scripts are no longer baked into the config** at build time.
  simfactory copied a `SubmitScript`/`RunScript` into `configs/<name>/`; cactup
  routes the correct *script* at submit/run time based on the chosen queue
  (§4.4). The config only owns the **flavor** (which genuinely
  affects the binary). This removes `remove-submitscript` and the
  `--no-submitscript` dance.
- The flavor is chosen via `--flavor` and recorded in metadata.

### 7.4 Config metadata (per-installation on-disk TOML — D6)

Stored next to the build, **not** in the global DB:

```
<Cactus root>/configs/<name>/cactup-config.toml
```

```toml
schema = 2
name = "sim-gpu"
flavor = "gpu"                  # which optionlist this config is built from: EXACTLY ONE of
# optionlist = "/home/me/my.cfg"  # `flavor` (one of the machine's flavors) or `optionlist`
                                 # (the file a --optionlist build came from), never both and
                                 # never neither, and the one a bare rebuild uses (§7.8)
thornlist = "thornlists/installation-default.th"
universe = "et-sif"             # resolved build universe; omitted when built bare/in host —
                                 # treated as "host" wherever a build universe is consulted
                                 # (script `build-universes` filtering, §4.4; run coercion, §4.8)
coerce-run-universe = true      # snapshotted from optionlist [cactup]; default true (§4.8, §7.8)
config-id = "…"                 # replaces CONFIG-ID
build-id = "…"                  # replaces BUILD-ID
[flags]
debug = false
optimize = true
unsafe = false
profile = false
[runs-on]                       # where the binary may run, copied from the flavor's header (D12)
queues = ["gpu"]
gpu = true
# default-queue = "gpu"         # present only when the flavor names one (§4.4)
```

`[runs-on]` is snapshotted from the chosen flavor's `[cactup.runs-on]` at build
time (§7.8) so that `sim submit` can enforce queue compatibility (§4.4) without
re-reading the MDB. It constrains the config's simulations and test runs only,
never the queue a build of it is submitted to (§7.9).

**Schema 2, and the first read-side upgrade.** Schema 2 renamed `variant` to
`flavor` and grouped the flat `gpu`/`compatible-queues` keys as `[runs-on]`
(`queues`/`gpu`). A schema-1 record — or one predating the `schema` key — is
upgraded in memory on every read, in one place (`build::CONFIG`'s chain), for
every copy on disk (`cactup-config.toml`, the record embedded in each
build attempt's `build.toml`, and the sim's frozen `cfg/cactup-config.toml`). The upgrade is kept indefinitely, since a build
queued by an older cactup writes a schema-1 record when it finishes. This
bump predates down-steps (`down_floor` 2), so an older binary cannot read a
schema-2 record: a build queued by an older cactup that finds the config
record stored by a newer one fails to parse it at `execute`. The newer binary
stores a record only when it builds the config (which `build` refuses while an
attempt of it is queued or running, unless forced with `-f`) or in the
one-time legacy thornlist retarget, so the window is narrow and accepted. The
general rules are §2.5. The machine the
config was built on is recorded too (`machine = "<name>"`; a build is not
portable across machines) and **enforced**: `build` of an existing config,
`sim create`/`submit`/`run` and `test run`/`submit` refuse a config whose
recorded machine is not the resolved one (`config "sim" was built for machine
"mike" but this is machine "qbd"`), and `sim submit`/`run` likewise refuse a
simulation whose own `machine` (§9.3) is not. `--ignore-machine` — implied by
each command's `-f` — turns the refusal into a note and proceeds at the user's
own risk; for `build` that means a forced full rebuild whose metadata then
names the current machine. The resolved build **`universe`** (§4.8) is recorded
so `config show` reports it, the rebuild decision (below) can detect a universe
change, and — unless the optionlist opted out — `sim run`/`sim submit` can coerce
simulations of this config into the same universe (§4.8 precedence step 2); it is
omitted when the build ran in the host context. **`coerce-run-universe`** is
snapshotted from the optionlist `[cactup]` header (§7.8; default `true`) and
governs that coercion. Only the universe **name** is inherited for the run — the
run-time wrapper is re-resolved and re-expanded from the current MDB (§4.8).

**Rebuild-decision snapshot.** At build time cactup also copies the chosen
**source optionlist TOML** verbatim to `configs/<name>/cactup-optionlist.toml`,
and the chosen **source thornlist** verbatim to
`configs/<name>/cactup-thornlist.src.th` (§7.5).
The rebuild decision (§7.8 rule 5) compares the freshly-selected optionlist
against this stored copy **as what reaches the build**: both are reduced to
their rendered native options, with the `[cactup]` header dropped, and any
difference triggers a full realclean + reconfigure + rebuild. A comment,
layout or header edit therefore rebuilds nothing — the header's universe and
thorn toggles have their own checks (below, §7.5), and the rest of it
(`runs-on`, `coerce-run-universe`, `default`, `description`) describes the
binary or the flavor, not the compile. (An earlier revision diffed the
verbatim text; the generation-2 migration, which rewrote every shipped
optionlist's header, would have cost every existing config a from-scratch
rebuild.) A stored copy that no longer parses counts as changed. Because a
header edit no longer reaches the record through a rebuild, every `cactup
build` — an up-to-date one included — refreshes the record's header snapshot
(`runs-on`, `coerce-run-universe`), the optionlist it is on record as built
from, and this stored copy. The recorded **`universe`** is compared the same way (its value
can come from CLI/machine default, not just the optionlist TOML, so it is checked
separately): a resolved universe that differs from the stored one also forces a
full realclean + rebuild, since a host build and an in-container build are not
interchangeable (§4.8).

**Source-tree tracking.** Each build also records an optional **`sources`**
map: repo name → a compact *state string* for the tree that repo checked out,
covering its HEAD commit plus a summary of the tracked files that differ from
it (`<n>mod@<newest-mtime-nanos>`, mtime-based exactly like the `make` that
consumes those files, so a second edit is distinguishable from the first).
Untracked files are excluded deliberately: the test harness leaves output
inside the source tree, and that must not read as a source change. Only repos
the config's own processed thornlist names appear, so a config built from a
narrow list is not invalidated by a repo it does not compile.

This is a **live reading** of the tree at build time, not a replay of
`fetch-state.toml` (§3.2): editing a thorn in place and rebuilding is an
ordinary workflow, and so is a `git checkout` inside a repo, and neither moves
anything the fetch recorded. It is what lets the rebuild decision (§7.8 rule 5)
notice that sources moved under a config — without it a refetch that
fast-forwards 81 repos leaves every config reading up-to-date and silently
never gets compiled.

Comparing the stored map against a fresh reading is **asymmetric, in both
directions deliberately**:

- A repo in the fresh reading that the **stored map** does not know about is
  *not* a change. The first build after source tracking landed, and any config
  whose thornlist just gained a thorn, would otherwise report every repo as
  new — and a thornlist that gained or dropped a thorn is already caught by the
  processed-thornlist diff, so nothing is lost.
- A repo the **stored map knows about** that the live tree can no longer
  produce a state string for **is** a change, ranking with a moved commit
  (and earning a realclean when it is the flesh). Two ways to get there: the
  repo directory is gone, or it is no longer a git repo — the hand-built
  variant swapped in for a checkout again. There is no state string to compare
  precisely *because* the source stopped being identifiable, which is the
  strongest possible reason to rebuild, not a reason to skip the repo. A
  reading in which not one repo is readable stays "no information" as below,
  since recording an empty map as a config's baseline would make every later
  comparison find nothing to compare and read as unchanged forever.

**Per-thorn build-state tracking.** Two more optional maps are recorded each
build, both reading absence as "no information", never as "unchanged" — same
convention as `sources` above, and absent for a config built before each map
landed:

- **`thorn-providers`** — thorn name → providing directory, from the
  processed thornlist. Cactus keys `configs/<name>/build/<Thorn>/` and
  `libthorn_<Thorn>.a` by thorn **name** only, never by arrangement, so
  swapping which arrangement provides a name (disabling
  `EinsteinAnalysis/Foo`, enabling `SpacetimeX/Foo`) would otherwise silently
  reuse build state compiled from the other source tree.
- **`thorn-shapes`** — thorn name → a fingerprint hash. Covers the providing
  directory; the symlink target it resolves to and the backing repo's
  normalized `origin` URL (so re-pointing a repo at a fork invalidates that
  repo's thorns, while a mere URL-spelling change does not); the sorted list
  of file paths in the thorn (top-level plus everything under `src/`); and
  the contents of its `*.ccl` files and `make.code.defn` /
  `make.configuration.defn` / `make.code.deps`. It deliberately excludes the
  contents of ordinary source files: `make`'s own `.d` dependency tracking
  already gets body-code edits right, and hashing bodies would discard a
  thorn's whole build directory on every such edit — the opposite of what
  this tracking is for.
- **`thorn-stamps`** — thorn name → a hash of the path, mtime and size of
  every file `thorn-shapes` lists, mtime-based like the `make` that consumes
  them. It is what sees a body edit to a thorn git does not track — one
  generated into a checkout without being committed, or one in no repo at
  all — which `sources` cannot: its worktree summary counts tracked files
  only. A config rebuilt off regenerated kernels in such a thorn otherwise
  read as up to date and never recompiled them.

A thorn whose recorded provider or shape has moved since the last build has
its `build/<Thorn>/` and `libthorn_<Thorn>.a` deleted before the reconfigure
(§7.8) — these stored maps are what `cactup build` diffs to find it.

The installation's **active config** is recorded per-installation in
`<installation home>/.cactup/installation.toml` (§8.1), not the global DB —
consistent with D6. (The global DB tracks *which installation* is active; the
installation tracks *which config* is active, and its sim-home — §8.1.)

### 7.5 Thornlist & machine thorn toggles (D8)

Port of `GetThornListContents` (`simfactory-docs.txt` §16). The thornlist file
is processed at build time: each thorn named in the machine's
`disabled-thorns` gets a `#DISABLED ` prefix; `enabled-thorns` removes such a
prefix. The machine arrays come from `meta.toml` (§4.2). This lets a cluster
that can't build a given thorn opt it out without editing the shared thornlist.

**The override is announced.** When the source thornlist *actively enables* a
thorn (an uncommented thorn line — a line the list already carries as
`#DISABLED` is not a conflict) that a `disabled-thorns` array then switches
back off, `build prepare` prints a loud yellow warning naming each such thorn,
the `disabled-thorns` entry that matched it, and which layer that entry came
from: the machine (§7.5) or the selected flavor (§7.8). Without it
the drop is completely silent — the user asked for the thorn, the processed
list quietly omits it, and the absence only surfaces much later as a missing
thorn at runtime. The warning is informational; it never fails the build.

**Two artifacts per config.** The processed text is written to
`configs/<name>/cactup-thornlist.th` and handed to Cactus as `THORNLIST=`, which
Cactus copies to its own `configs/<name>/ThornList` — the file its make rules
actually consume. Both are *derived*: they are rewritten on every build, so the
file to edit is always the **source** thornlist. Alongside the processed copy,
the source is snapshotted verbatim to `configs/<name>/cactup-thornlist.src.th`.

**Source resolution**, in order:

1. `--thornlist PATH` — explicit; unreadable is a hard error.
2. the path recorded in the config's metadata (`thornlist`), when still readable.
3. that config's `cactup-thornlist.src.th` snapshot, when the recorded path has
   moved or been deleted — with a warning, and the original path stays recorded.
4. `<Cactus root>/thornlists/installation-default.th`, for a fresh config only.

Step 2 means `--thornlist` does not have to be repeated on every rebuild: a
config built from a custom thornlist never silently reverts to the stock
Einstein Toolkit list. It prefers the live file over the snapshot deliberately —
editing the thornlist in place is the normal way to add a thorn, and that edit
must be picked up. Step 3 makes the snapshot the safety net rather than a
second source of truth. If both are gone, the build refuses to guess and says
to pass `--thornlist`.

**Interaction with `installation refetch` (§3.2).** A refetch updates *source
trees*, which the rebuild decision (§7.8 rule 5) never inspects — it diffs only
optionlist text, universe, and processed-thornlist text. So a refetch alone
leaves every config `UpToDate` and a plain `cactup build` runs no `make`.
Refetch therefore warns per existing config, naming `cactup build <name> -f` as
the follow-up (after `--release`, `-f` outright — a release bump likely stales
`config-data/`, and §7.4 reserves realclean for optionlist/universe changes).
Configs recorded against a custom `--thornlist` path additionally keep building
their own list — refetch never touches that file; the warning says so. The
refetch post-pass records per-repo fetched HEADs in
`<installation home>/.cactup/fetch-state.toml`; wiring those into the rebuild
decision is a planned follow-up (TODO in `_impl_fetch.md`), which will
retire the warning.

**The closure check.** A thornlist must build every thorn together with what
it cannot compile or link without. `cactup build` checks it once the rebuild
decision says a build will run, before `make` and before any queue, and `sim
export` and `sim pack -I` check the list a `.sim` is written from; each
refuses, naming every thorn, what it needs and which fetched thorn would meet
it, so a missing thorn costs seconds, not a queue wait, and never leaves the
machine in a `.sim` (the Cactarium refuses such a `.sim` or stack release
too). What a thorn needs is the shared crate's rule (`ccl::needs_of`, the one
the Cactarium and `--trim` read): the implementations it `INHERITS` or
befriends, the capabilities, thorns and functions it `REQUIRES`, and the
`USES INCLUDE` headers its sources `#include` outside any preprocessor
conditional (an include guard is none). Cactus compiles a used header from
every provider in the configuration and from none as an empty file, so such
a header fails to compile without its provider: EinsteinInitialData/
TwoPuncturesX includes TwoPunctures' `TP_Guts.h` and is the case this exists
for. A header counts only where a thorn cactup knows of provides it
(`ccl::counts`): the thorns of every repo the installation fetched, read
whole from `repos/`, not only those linked into `arrangements/`. One nothing
provides is a hook others may fill (ADMMacros' `CalcTmunu.inc`) or reaches
the thorn through a capability's include directory, and is no need. Sources
are read only where they can matter (a thorn's, when a known thorn the list
does not build provides one of its `USES INCLUDE` headers), so a closed list
reads no source file. A built thorn whose `interface.ccl` cannot be read
turns the check off: Cactus reports that one, and nothing is guessed about
what it provides. Checked against every config built in an ET 2026_05 tree,
the rule flags nothing.

### 7.6 Build precedence & flags

Carried over verbatim from `simfactory-docs.txt` §6.3 / §16, substituting
"stored config metadata TOML" for "configs/<name>/properties.ini" and "machine
`meta.toml`" for "machine ini". `MAKEJOBS` = `--make-jobs` > machine `make-jobs` >
1; parallelism flows only through `@MAKEJOBS@` in the machine `make` command.
When a machine omits `[build].make`, the default is `make -j@MAKEJOBS@` (not a
bare `make`), so `make-jobs` is honored as the default `-j` without every
machine having to hand-write the token. `--make-jobs max` (`-j max`) sets
`@MAKEJOBS@` to a shell `$(nproc 2>/dev/null || echo 1)`, evaluated by the build
shell inside the resolved universe — so it uses every thread available in that
build context (an srun/singularity allocation, a container's cpuset, or the
local host), not the login node's; the `|| echo 1` keeps a missing `nproc` from
degenerating into a bare `make -j` (unbounded parallelism). It only takes effect
where `@MAKEJOBS@` is referenced (the default make command and any machine that
templates it).

### 7.7 Virtual / prebuilt executables

**ASSUMPTION:** keep `--virtual`/`--virtual-executable` (copy a prebuilt
`cactus_<config>` into place, skip configure/make) — it is cheap and used for
benchmarking. Flag if you'd rather drop it.

### 7.8 Optionlist TOML format & render step (D9)

simfactory optionlists are native Cactus `NAME = value` files (`#`-comments,
first line a `VERSION` date), consumed directly by
`make <config>-config options=<file>`. cactup authors optionlists as **TOML**
and **renders** them to that native format before invoking make.

**TOML schema** (`mdb/<m>/optionlists/<flavor>.toml`). The machine's flavors
are exactly the `*.toml` files in `optionlists/`, named by file stem; nothing
in `meta.toml` lists them (the former `[variants.optionlist]` table is gone).

```toml
[cactup]                         # cactup-only metadata; NOT emitted to the native file
description = "CUDA build"       # optional: shown by `machine show --flavors`
default = false                  # optional, default false: marks the implicit choice when the
                                 # machine has several flavors (§4.4)
universe = "et-sif"              # optional: build this flavor inside this universe (§4.8)
coerce-run-universe = true       # optional, default true: sims of this config run in `universe` too (§4.8);
                                 # set false to opt out (run resolves normally, no build-universe inheritance)
# enabled-thorns / disabled-thorns = [...]   # optional per-flavor thorn toggles (§7.5)

[cactup.runs-on]                 # optional: where the BUILT BINARY may run (D12)
queues = ["gpu"]                 # which queues; empty/omitted = any queue
gpu = true                       # binary needs a GPU context; default false
default-queue = "gpu"            # optional: a sim/test's queue when neither -q nor the
                                 # `queue` knob names one; one of `queues` (§4.4, §8.5)

[options]                        # rendered to native NAME = value lines
VERSION = "2024-06-01"           # first emitted line; a change forces full rebuild
CPP = "cpp"
CC  = "gcc"
CFLAGS = "-O2 -g @SOME_TEMPLATED_VALUE@"
# … one key per native option …
```

**The header is closed.** `[cactup]` and `[cactup.runs-on]` reject keys they
do not model, exactly like `meta.toml` (§4.2): a typo'd or leftover key (a flat
`gpu` or `compatible-queues` from before `runs-on` existed, say) is a load-time
error naming it, never a silently skipped check. `runs-on` describes the
binary, so it is consulted by `sim submit`/`sim run` and `test run`/`test
submit` only (escapable with `--force-queue`, §4.4) — never by `build submit`,
whose job queue is only where `make` runs (§7.9).

**Render rules (deterministic; the rendered options are what Cactus is fed,
and also what the rebuild decision compares, §7.4):**

1. Only the `[options]` table is rendered. `[cactup]` is stripped
   (`[cactup.runs-on]` and `coerce-run-universe` snapshotted verbatim into the
   config metadata, §7.4; `[cactup].universe` feeds universe resolution —
   precedence in §4.8 — and the *resolved* value is what lands in the metadata).
2. Emit `VERSION` first, then the remaining keys in **TOML document order**
   (`toml` preserves order). Each key → `KEY = value`.
3. **Scalar → native value mapping, applied to every `[options]` value:**
   - **string** → its inner text, unquoted (the common case; e.g. `"yes"` →
     `yes`). Whitespace/`#` inside a quoted string is preserved verbatim.
   - **boolean** → `true` renders `yes`, `false` renders `no` (Cactus's
     convention — this is why the mel5 port keeps yes/no as strings *or* may use
     bools interchangeably).
   - **integer** → its plain decimal text.
   - **float** → **rejected at load** with an error (Cactus options are never
     floats; a float almost always means a mis-typed version/flag, and float
     formatting is not reliably round-trippable). Authors needing a dotted value
     quote it as a string.
4. `@NAME@` templating (§6) is applied to values **after** render, before make,
   so build-context variables (`@MAKEJOBS@`, `@USER@`, build flags) resolve.
5. The DEBUG/OPTIMISE/UNSAFE/PROFILE build-flag injection
   (`simfactory-docs.txt` §16: `AddReplacement` + substitution) is applied to the
   rendered native text exactly as simfactory did. **Spelling note:** cactup's
   CLI flag (`--optimize`) and config-metadata key (`optimize`) use American
   spelling, but the Cactus optionlist key they drive is `OPTIMISE` (likewise
   `VECTORISE`, `*_OPTIMISE_FLAGS`). Those are external Cactus build-system
   identifiers and are emitted **verbatim** — cactup maps `optimize` → `OPTIMISE`
   at render. Never Americanize keys inside `[options]`.

**User-supplied optionlists (`cactup build --optionlist PATH`).** A build may be
made from a file outside the MDB entirely. The porting loop (edit a `.cfg`,
rebuild, read the error, repeat) and the one-off experiment both want an
optionlist that does not yet deserve to be a machine flavor, and requiring one
to be installed into `mdb/<m>/optionlists/` first turns a two-minute iteration
into an MDB edit. `--optionlist` displaces flavor selection completely and is
therefore mutually exclusive with `--flavor`. Three spellings are accepted,
auto-detected, and never intermixed within one file:

1. **The MDB shape above** — a `[cactup]` table plus an `[options]` table. The
   `[cactup]` keys are honored exactly as if the file sat in the MDB:
   `[cactup.runs-on]` feeds the D12 queue cross-check (§4.4), `universe` feeds
   §4.8 resolution, and `enabled-thorns`/`disabled-thorns` apply on top of the
   machine's. (`default` is meaningless here — the file was named explicitly —
   and is ignored.)
2. **The `[options]` table alone**, with or without its header line. There is no
   `[cactup]` table, so the header defaults apply: no `gpu` claim, and empty
   `runs-on` queues, i.e. no queue restriction at all.
3. **A native Cactus `.cfg`** — `NAME = value` lines with `#` comments, the
   format simfactory consumed directly and the format every existing optionlist
   in the wild is already written in. Header defaults as in (2). Every value is
   taken as text and rendered back verbatim, so `DEBUG = no` stays `no` rather
   than round-tripping through a TOML boolean; duplicate keys — which real
   `.cfg` files carry and TOML forbids — resolve last-wins at the key's first
   position.

**Detection.** Forms 1 and 2 are TOML and form 3 is not, and the discriminator
is quoting: a TOML string value is quoted, a `.cfg`'s is bare. Each
`NAME = value` line is classified by its right-hand side — quoted, a bracketed
array, or a bare `true`/`false` (TOML's boolean literals; Cactus spells these
`yes`/`no`, so they can only mean TOML) ⇒ TOML; a bare integer ⇒ neutral, since
it means and renders the same in either family and so discriminates nothing;
anything else, an empty value included ⇒ `.cfg`. A file carrying both a TOML
value and a `.cfg` value is **rejected**, naming both offending lines:
intermixing is an authoring mistake, and guessing which half was meant would
silently build the wrong binary. A `[cactup]` table decides form 1; an
`[options]` header, or any quoted value, decides form 2; any other table header
is an error, as is a file that declares no options at all.

The config metadata (§7.4) records **which optionlist, of one kind or the
other** — a `flavor = "cuda"` naming an MDB flavor, or an `optionlist =
"/abs/path"` naming a user file, never both and never neither. The two are
alternatives, not a fallback chain, because the flags that set them are mutually
exclusive; the metadata is modeled as a sum so a config that is somehow both
cannot be written down. The recorded path is canonicalized, so `config show`
names the file the build came from wherever a later rebuild runs. The rebuild
trigger's first input — the source snapshot — is the user's file text verbatim,
exactly as it is for an MDB flavor, so editing that file's options forces the
same full rebuild an MDB optionlist edit does.

**Stickiness.** A later bare `cactup build` rebuilds from whichever the config
records — the flag does not have to be repeated, exactly as `--thornlist` does
not (§7.5). This is true of `--flavor` too: **all three** of the flags that say
what a config is made of are remembered, so there is no rule to learn about
which ones are. The resolution order is:

1. `--optionlist PATH` — explicit; a hard error if unreadable.
2. `--flavor NAME` — explicit; how a config is deliberately moved onto, or
   between, the machine's own flavors.
3. whichever of the two the config already records, since it records exactly
   one:
   - a **flavor**, when the machine still has it. When the machine has since
     renamed or dropped it, this is a **hard error** naming the missing flavor
     and listing what the machine now offers ("config \"c\" was built with
     flavor \"X\", which machine \"m\" no longer has (it now offers:
     …) — pass --flavor to pick one of those, or --optionlist to build from a
     file") — there is nothing to fall back on, because a snapshot records the
     text one build used, not a standing definition of a flavor.
   - the **`--optionlist` path**, falling back to that config's verbatim
     snapshot when the path has since moved or been deleted, so the config stays
     rebuildable and the file going away cannot quietly change what gets built.
     Preferring the live file is deliberate: editing an optionlist in place and
     rebuilding is the whole point of naming one.
4. the machine's own flavor selection (§4.4).

Steps 1 and 2 are alternatives, and so are the two halves of step 3. Supplying
either flag **displaces** what the config was on record as being — `--flavor`
on a config built from a file moves it onto the MDB, `--optionlist` on a config
built from a flavor moves it off. Whichever flag was passed most recently is
what sticks, in both directions; neither ever falls back to the other.

This replaces an earlier guard that refused a bare rebuild whenever the flavor
a config recorded differed from what the machine would now resolve to. The guard
was there to stop a bare rebuild silently building a different flavor; step 3
stops that by construction instead, by rebuilding what the config actually
records, which is what the user meant both times.

**Rebuild trigger.** The decision to rebuild diffs five inputs against what the
config was last built with:

1. the freshly-selected **source optionlist TOML** against the copy stored at
   build time (`configs/<name>/cactup-optionlist.toml`, §7.4);
2. the resolved build **universe** against the recorded one (§7.4);
3. the **processed thornlist** against the stored
   `configs/<name>/cactup-thornlist.th` (§7.5);
4. each thorn's recorded **provider**, **shape** and **stamp** (§7.4) against
   the stored `thorn-providers`/`thorn-shapes`/`thorn-stamps` maps — independent of the thornlist-text
   diff above, since a thornlist can be byte-for-byte unchanged while what a
   name resolves to underneath it, or what that thorn contains, is not;
5. the live **source-tree state** against the stored `sources` map (§7.4) — a
   refetch, a manual `git checkout` inside a repo, a hand-edited thorn, or a
   repo that stopped being identifiable at all. None of the text diffs above
   can see any of it: every one of them leaves the thornlist byte-identical.

An optionlist or universe difference — a changed flag, a new key, a bumped
`VERSION` — triggers a full `make <config>-realclean` + reconfigure + rebuild.
(So a `VERSION` bump forces a rebuild only *because* it is a diff; there is no
separate VERSION-only path.) The rendered native file plays no part in the
optionlist comparison and its comments — which TOML drops on parse — are
irrelevant, since nothing diffs it. This collapses simfactory's finer "VERSION →
realclean vs. other change → reconfigure-only" distinction into "any change →
full rebuild": simpler and always safe, at the cost of a from-scratch rebuild on
every optionlist edit. So does a difference between the effective build flags
(`--debug` and the like, §7.6) and the recorded ones.

**Leftovers of an unfinished build.** All of these compare with the record of
the last build that *finished*. A build that failed or was stopped records
nothing in the config, yet leaves objects that `make` takes for up to date: a
`cuda` build stopped part way, then a `cpu` one, linked both. So the newest
attempt whose configure step succeeded (its `configured` stamp) is looked at
too. When it did not finish, and its optionlist, build flags, universe or
build environment differ from this build's, the build is a full one
(`leftovers_differ`). When they agree, the build goes on from the objects. A
full build of a config that is not configured (its configure step was stopped)
has no `make` rules to run realclean with, and removes the same files itself.

A thornlist difference triggers a **reconfigure + `make`, without the
realclean**. Unlike an optionlist edit it does not invalidate already-compiled
objects — it changes *which* thorns are in the build, not how the code compiles —
and Cactus regenerates the bindings itself from the `configs/<name>/ThornList`
the reconfigure step copies into place. Adding a thorn is routine, so charging a
from-scratch rebuild for it would be a poor trade; `-f` still forces one.
Diffing the *processed* text (not the source) makes this one comparison cover a
source-thornlist edit, a switch to a different thornlist file, and a change to
the machine's or flavor's `enabled-thorns`/`disabled-thorns` — none of which the
optionlist diff can see.

A thorn whose provider or shape differs also triggers a reconfigure + `make`
without the realclean, but scoped to that thorn alone: `build/<Thorn>/` and
`libthorn_<Thorn>.a` are deleted before make runs, not the whole config. A
provider change means the name now resolves to a different arrangement
entirely; a shape change means a file was added or removed, or one of the
thorn's `.ccl`/`make.code.defn`/`make.configuration.defn`/`make.code.deps`
was edited — either way, make's own dependency tracking cannot be trusted to
notice on its own (a stale `.d` can still name a bindings header Cactus's
configure step has since deleted, and `ar` updates `libthorn_*.a` in place,
so a removed source's orphaned `.o` keeps linking in). Ordinary edits to a
thorn's existing source-file bodies do **not** appear in either map and so
never trigger this: `make` recompiles what such an edit affects on its own,
the same trust extended to an edited flesh above.

A thorn whose **stamp** alone differs — files rewritten, nothing added or
removed — triggers a reconfigure + `make` and deletes nothing, the same
response as an edited worktree below. It is the weakest of the source-derived
reasons and only ever replaces "up to date": for a thorn in a tracked repo the
worktree summary sees the same edit first. A thorn missing from the fresh
stamps is not a stamp change; its shape entry already reports it.

A **source-tree** difference is graded by what moved. A repo on a different
commit, or one that can no longer be read at all, triggers a reconfigure +
`make`; the same for the **flesh** triggers a full realclean + rebuild, since
the flesh is the make system and everything `config-data/cctk_Config.h` is
generated from, so every existing object is suspect. A repo whose *worktree*
alone differs — sources edited in place — never escalates past a reconfigure,
the flesh included: `make`'s own dependency tracking decides what such an edit
costs, and charging a from-scratch rebuild to anyone iterating on flesh code
would be hostile.

Only when all five inputs match does a complete config short-circuit as up to
date. The baseline for all five is recorded on **every** build, including under
`-f`: a config that always rebuilds with `-f` could otherwise never acquire one
to diff a later plain rebuild against.

The processed thornlist may be a CRL list or a plain Cactus `ThornList`. A
plain list is resolved through the tree: each `arrangements/<A>/<T>` that links
into `repos/<repo>/…` counts as that repo, and the flesh is whatever repo the
root `Makefile` links into. A thorn that is no such link keeps its provider and
shape entries but has no source state. Its stamp still sees its files edited,
but nothing sees the flesh's (when the `Makefile` is not a link) nor a thorn's
without a stamp, so neither the up-to-date line nor `config delta` may then
claim "same sources" without naming them. Resolving reads the tree rather than the
installation's CRL list, because the links are what the build compiles from.

A source tree cactup cannot read at all yields no reading. That happens when the
processed thornlist is neither kind of list, a CRL list names no git repo, no
thorn of a plain list is a link into `repos/`, none of the repos is on disk, or
none of them opens. No reading means no baseline and no source diff: the
config behaves as it did before source tracking. That is never silent. Every
build of such a config says why there is no reading, the up-to-date line does
not claim "same sources", and `config delta` names the cause rather than
advising a rebuild that cannot record a baseline either.

Two flags override the short-circuit. `-f` forces `Full` (realclean +
reconfigure + build). `--reconfig` forces `Incremental` (reconfigure + `make`,
no realclean), but only in place of `UpToDate`: any decision the diffs reached
on their own stands. `--reconfig` is the only incremental rebuild available
for a config whose sources cactup cannot track.

---

### 7.9 Queued builds

Some clusters forbid `make` on a login node — the flesh has to be compiled on a
compute node, exactly like a simulation. Before this section, cactup's answer
was to abuse a **universe** (§4.8) for it: wrap the whole build-env-setup-plus-
`make` snippet in a shell fragment that `sbatch`'d itself, `tail -f`'d its own
log, and scraped `sacct`/`scontrol` for a truthful exit status because the
site's `sbatch` wrapper returned 0 even when the job died. That is the wrong
tool for the job, and the shape of the wrongness is worth stating precisely: **a
universe describes *where* a command executes** — a container, a chroot, a
module-loaded shell — **while a scheduler describes *how* work reaches a
machine** — queued, given a job id, polled for status, eventually run somewhere
the caller doesn't control the timing of. Conflating them is what forced the old
wrapper to hand-roll job-id parsing, log tailing, and exit-status classification
in `sh`, all of which `Scheduler` (§10) and `src/tail/` already do correctly for
every other job cactup submits. Once building is a first-class job like any
other, none of that reimplementation is needed: the compute-node process *is*
cactup, so it runs `make`, checks completeness itself, and records the outcome
directly — nothing has to trust a wrapper's relayed exit code or scrape a
second command to find out what really happened.

**Command surface.** `cactup build [<name>]` auto-selects between running in
the foreground and submitting to the queue; `cactup build run` and `cactup
build submit` force either explicitly. `build list`, `build show`, `build log`,
`build stop`, and `build prune` monitor and manage the resulting **build
attempts** the same way their `sim` equivalents (§8.6, §8.7) monitor a
simulation — full command shapes are in §3. `<name>` defaults to the active
config everywhere, matching `config show`/`config delta` (§3.3). A submit
refused before its job is queued, by the build-submit script or by the
scheduler's submit command (an account it does not take), removes the
attempt that it staged, as `sim submit` removes its restart: it neither
shows in `build list` nor takes the id, and the next submit goes ahead. An
attempt for which a job may be queued stays: a submit whose output yields no
job id (`scheduler::UnparsedJobId`), and a blocking submit that ends without
an outcome (interrupted, or failing: `sbatch --wait` may hold the job id
back until the job is over).

**Blocking submission (`--block`).** `cactup build submit --block` (and a bare
`cactup build` that auto-selects submit) waits for the queued build to finish
instead of returning the moment the job is queued. There are two routes. When
the machine declares the optional `[scheduler].blocking-submit` key (§4.2,
§10) — the exact analog of `submit`, but expressed so the command returns
only once the job has *finished* (`sbatch --wait @SCRIPTFILE@` where `submit`
is plain `sbatch @SCRIPTFILE@`; `qsub -W block=true @SCRIPTFILE@` on PBS Pro;
on the generic/workstation machines whose `submit` backgrounds the script and
echoes `$!`, the same thing plus `wait $pid`) — `--block` runs that instead.
Its output is scanned with the same `submit-pattern` line by line as it
arrives, rather than once at the end, so the job id is recorded while the job
is still running: a blocking submit can sit there for hours, and a Ctrl-C or a
crash must not leave a real queued job with nothing on disk naming it. How
early the id actually appears is the submit command's own business — one that
prints it and only then blocks holds it in its stdio buffer until it exits
unless it flushes (piped stdout is block-buffered, and `sbatch --wait` does
not flush), in which case the id simply arrives at the end; both orders work,
only the recoverability window differs. The command's exit status is
deliberately **not** the build's verdict: `sbatch --wait` relays the job's own
exit code, but what the build actually did is whatever the cactup running on
the compute node recorded in the attempt's `build.toml`, read back once the
wait returns — a non-zero exit matters only when no job id ever appeared, in
which case it is the *submission* that failed, not the build. Nothing about
the attempt is stored after the blocking command returns, either: by then the
compute node's own cactup has already written the outcome into the very
`build.toml` a store here would overwrite with a stale copy.

A machine with no `blocking-submit` key gets the ordinary `submit`, followed
by polling the attempt until it reports an outcome — reusing the exact loop
`--follow` already builds on `tail::LogTail` and `tail::PollBackoff` for, just
without the output streaming. Neither route is silent (§2.4): from the moment
it is known the build is queued, one progress line names the job, the state
the scheduler last gave and the time waited (`--follow` draws it until the
output starts), and the native route says before it submits that the command
holds until the job ends, since `sbatch --wait` may report the job id only at
the end. Ctrl-C detaches without
touching the queued job, exactly as `--follow` does. Both routes derive the
verdict identically, from the attempt's own recorded outcome and never a
relayed exit code, so the only difference a user sees between them is that the
native route has no polling.

`--block` is an error when the submit path is not taken at all: on `cactup
build run`; and on a bare `cactup build` that resolves to the foreground
because `[build].default-action = "run"`, because the machine cannot submit
builds (no `[buildsubmitscripts]` route and/or no
`[scheduler].submit`), or because `--virtual-executable` was given (which is
never queued regardless of what the machine would otherwise pick). The error
names *which* of those decided it, since the fix differs in each case — drop
the flag, drop `--virtual-executable`, say `build submit` explicitly, or fix
the machine. (`cactup build submit` on a machine that cannot submit builds
already errored before `--block` existed, and still does, for the same
reason.)

`--block` and `--follow` are mutually exclusive, rejected by clap rather than
composed: on a machine declaring `blocking-submit` the submit command holds
the terminal for the whole build, so there is nothing left to stream
alongside it, and a flag pair whose combinability depends on the MDB entry is
worse than one that simply never combines. `--follow` already waits for the
build; `--block` is what you use when you want the wait without the output.

**Auto-selection.** Submitting a build is *possible* on a machine iff it
declares at least one `[buildsubmitscripts]` route **and**
`[scheduler].submit` (§4.2) — both are required, since a buildsubmitscript with
nothing to hand it to is as useless as a submit command with nothing to run.
`[build].default-action` then decides what an unqualified `cactup build` does:

| `[build].default-action` | submitting possible | result |
|---|---|---|
| unset | yes | **submit** |
| unset | no | **run** (the foreground fallback — nothing declared, nothing forced) |
| `"run"` | either | **run** (forces the foreground path even where submitting would work) |
| `"submit"` | yes | **submit** |
| `"submit"` | no | hard error, naming which of the two prerequisites is missing |

`build run` always works (it is exactly what `cactup build` did before this
section existed); `build submit` on a machine where submitting is impossible is
a hard error for the same reason, rather than a silent fallback to the
foreground — a user who explicitly asked to submit should not be surprised by
a login-node compile.

**The build job's queue is not the binary's.** A build job runs `make`, not
the binary it produces, so nothing that describes where a *binary* may run
constrains it: the flavor's `[cactup.runs-on]` `queues` and `gpu` (D12), and a
queue's `build-universes` list (§4.4), are checked by `sim` and `test` jobs
only. A CPU-only optionlist may be compiled on a GPU partition and a CUDA one
on a CPU partition; the build queue is `-q`, else the `build-queue` knob,
else `[build].queue`, else the machine's default queue, checked against the
machine alone. `build-queue` is the build-job counterpart of the `queue` knob
(which build jobs never read) and follows the same rule: the user's standing
choice outranks the MDB's `[build].queue`, but a knob naming a queue this
machine cannot queue a build on — no such queue, or no build-submit script
serves it — is passed over with a one-line note. (That check cannot see the
scripts' `build-universes` lists: the config's build universe is resolved
later, in `prepare`. A knob naming a queue served only by another universe's
build-submit script is therefore kept, and stops at routing with the usual
"no build-submit script serves queue" error rather than being passed over.) The
buildsubmitscript is then routed by that queue exactly as a submitscript is —
filtered by its `build-universes` list against the config's build universe,
which here is the universe the job's own `make` runs in — and by nothing
else: `--flavor` names the optionlist being built, never the script that
queues it.

**The prepare/execute split, and what is frozen at submit time.** A build's
work splits into two phases with different privileges (D11):

- **`prepare`** — everything that needs the MDB, the installation's git repos,
  or the knobs: resolving the flavor and universe, resolving the
  thornlist and its machine/flavor thorn toggles, making the rebuild decision
  (§7.8), and staging the rendered optionlist, processed thornlist, and
  assembled `make` step list. This runs **only on the login node**, whether the
  build that follows is a foreground `build run` or a queued `build submit`.
  Prepare allocates the attempt directory and stages every artifact *into it*
  — never into the live `configs/<name>/` — so an abandoned or still-queued
  submit can never poison the config's rebuild-decision baseline or clobber a
  concurrent build's staged files.
- **`execute`** — takes the per-config build lock, runs the frozen build
  script, completeness-checks the result, and — only on success — installs the
  thornlist/optionlist snapshot into the live config directory and stamps
  `ConfigMeta`. This is the phase a submitted job's compute node actually runs,
  via the re-invocation in §7.9.1; for a foreground build it runs immediately
  after `prepare`, on the same node, with no queue wait between them.

Because `execute` may run on a different node, hours after `prepare`, on a
machine `prepare` never touches, everything it needs is **frozen into the
attempt's `build.toml`** rather than re-derived: the resolved `make` invocation
and effective build-phase `env-setup`, the frozen `UniverseSpec` (not just a
universe *name* — the executing node must be able to re-wrap the build command
without reading the MDB), the full variable set (§6.3) including things only a
login node can produce (the allocation knob, `@ENV(NAME)@` resolutions, `USER`,
`CACTUP` from the running binary's own path), and a fully-formed `ConfigMeta` to
store on success. `install_root` is frozen **separately** from `cactus_root`
because it cannot be derived from it — the thornlist's own recorded root need
not match the Cactus tree's `!DEFINE ROOT`. Nothing about the *decision* to
build is re-litigated on the compute node: prepare's rebuild decision, and the
optionlist/thornlist resolution behind it, are MDB-derived and correctly
frozen. What execute *does* re-check is the source tree, covered next.

**Re-probing staleness at execute time.** A build queued for hours can outlive
the source tree it was prepared against — a refetch, a manual `git checkout`,
or a hand-edit can land during the wait. If `execute` simply trusted the
sources/providers/shapes snapshot `prepare` recorded, that snapshot would
become a **lie**: the next plain `cactup build` would diff stored-against-live,
find them equal (because the frozen record already matches whatever the queued
build compiled *against*, not what it actually compiled), and print "up to
date" forever — a silently wrong binary, permanently. So `execute` re-probes
sources, providers, and shapes itself, right before compiling, and:

1. Records what it actually finds — not what `prepare` found — as this
   attempt's baseline.
2. Runs the `remove_stale` per-thorn cleanup (§7.4) against *that* baseline,
   not prepare's.
3. Upgrades an `Incremental` decision to `Full` if the re-probe shows the flesh
   itself moved since prepare — but never re-runs the optionlist/thornlist half
   of the decision, which is genuinely MDB-derived and does not need re-asking.
4. Refuses outright if the config directory or the attempt directory has
   vanished (a `config delete` landed while this was queued) — a queued build
   must never resurrect a deleted config.
5. Proceeds, and says so, if some *other* build of the same config succeeded
   in the meantime — the user asked for this build, and a compute-node job
   silently no-op'ing because someone else won a race would be more surprising
   than just doing the work again.

**The attempt's own record is the authority on the outcome — never the
scheduler's exit status.** This is the structural payoff of running cactup
itself on the compute node rather than wrapping `make` in a job: there is no
"did the wrapper actually run `make`, and did `make` actually finish" gap to
paper over with `sacct` scraping. The compute-node `execute` call runs the
build, applies the same completeness check a foreground build does
(§7.4/§7.8), and writes the verdict into `build.toml`'s `[outcome]` table
itself. `build show`/`build log`/`build list` (and the login-node reconcile
step below) read *that* record, never the scheduler's own accounting of
whether the job "succeeded" — a scheduler's success/failure classification
answers "did the job exit", not "did the build finish", and those are exactly
the two things the old universe-based wrapper conflated.

**Every build gets an attempt — foreground or queued, one per invocation.**
`configs/<name>/.cactup-builds/%04d/` holds `build.toml` (the frozen metadata
above, including the `[vars]`/`[knobs]` tables that let `execute` and a build
submit script resolve `@NAME@`/`@KNOB(…)@` without the DB — §5.1, §9.3), the
frozen `build-script` (and a `submit-script` too, for a queued
build), `build.out`/`build.err`, and a `running.lock`/`heartbeat` pair with the
same liveness semantics as a simulation restart's (§9.3). There is
deliberately **no `-active` symlink**: unlike a simulation's `output-NNNN`
directories, a build attempt's whole directory is already cactup's own — never
a user-visible workspace — a config has at most one build in flight at a time
(enforced at submit, next), and there is no simfactory `output-NNNN-active`
contract to preserve here the way §9.2 requires for restarts. The
**highest-numbered attempt is always the subject**: the live one if a build is
in flight, the most recent result otherwise. A pointer would only be a third
source of truth free to go stale, so there isn't one; `build prune --keep N`
(never automatic — surprising deletion is worse than disk use) simply removes
the oldest attempt directories.

**Builds never chain.** `sim submit`'s auto-chaining (§8.8) exists because a
simulation's requested walltime can legitimately exceed one job's ceiling and
still make sense as a sequence of checkpoint-and-resume jobs. A build has
nothing to resume from — a half-finished `make` is not a checkpoint — so a
requested `[build].walltime` (or `-w`) above the queue's ceiling is simply an
error, not a split. Two queued builds of the same config are also never
wanted: submitting refuses (unless `-f`) whenever an attempt is already live,
using the same liveness protocol §8.3 uses to decide whether a restart is
really dead — the per-config lock (below) held, or the attempt's
`running.lock`/heartbeat still fresh, or its scheduler status still live.
The scheduler is asked only about a submitted attempt: a foreground
attempt's `job-id` is the pid of the cactup that ran it, which `running.lock`
alone vouches for; once that cactup is gone the pid can be any other
process's, and `-f` would stop it. `build list`, `show` and `prune` ask only
about one that has recorded no outcome (a finished history costs no
scheduler round-trip). The guard before a new attempt and `build stop` also
ask, on a batch scheduler, about the latest attempt's job after its outcome
was recorded, within the requeue window (14 days after its `finished`,
§10): a scheduler that requeues it (preemption, `scontrol requeue`)
lists it, and it is then a live attempt, though `list` and `show` show its
recorded outcome until it runs. After the outcome a job listed in a state
the machine's patterns read (queued, held, running) is "still listed"
(§10; one in a state no pattern reads, as Torque's completed `C` or
Slurm's `CD`, is the ended job): queued again, or leaving the queue, which cactup
cannot tell apart; the guard refuses a new attempt beside it without `-f`
(wait until it leaves, or `build stop` it; `-f` stops it), and `build stop`
asks the scheduler to stop it, saying it is still listed (queued again, or
leaving the queue), the outcome standing. Only an attempt made for the
machine cactup runs on is asked about after its outcome (§10). A status
query that fails after the outcome takes the safe reading for what each
does: the guard refuses a new attempt without `-f`, printing the failed
query (the job may have been queued again) and naming `build stop`; `-f`
stops it and builds. `build stop` asks the scheduler to stop it, saying it
could not ask; where the scheduler takes the stop, or refuses it saying
(by `unknown-job-pattern`) that it does not know the job, the job is
settled: `job-stopped` is recorded in the attempt's `[timestamps]` (under
its `record.lock`), and it is not asked about again (§10). Any other
failure of the stop command (the controller not reached) is an error,
for `build stop` and `-f` alike, and nothing is recorded; so is any
failure to stop a job the scheduler has just listed. Where the scheduler answers
that the job is gone or over, `build stop` says which, and nothing to
stop. A requeued attempt that runs
again clears its outcome and `finished` as `execute` starts and records new
ones at its end. Where job ids are pids (§10), a recorded outcome is the
end, and a submitted attempt's job is asked about and stopped only on its
recorded host with its process start time; one recorded on another host is
left while the attempt's `running.lock` is live (`build stop` says to stop
it there and records nothing), and taken as ended once it is not. `build
list` and `show` print `UNKNOWN` for an attempt with no outcome whose status
query failed (unless its lock says it runs), and `build prune` keeps such an
attempt. The submitter holds the attempt's `record.lock` while it submits
and records the job; `execute`'s writes take it and keep the job fields the
submitter recorded, so a job that starts at once never writes back a copy
without them.

**Locking across submit → queue → execute.** `LinkLock::acquire` (§2.3) fails
fast and never blocks, so it cannot span a queue wait — a build's lock
discipline has to work around that rather than through it:

- `prepare` takes the per-config build lock (`.cactup-build.lock`, §2.3 item 4)
  only for its staging writes and attempt-id allocation, then **releases** it
  before returning — whether or not what follows is a queue wait.
- `execute` takes the same lock for the duration of the `make` invocation,
  held with a heartbeat, regardless of which node runs it. If a compute-node
  job happens to start while a foreground build still holds the lock, it fails
  loudly and is recorded as a failed attempt — a correct outcome, not
  corruption, since the alternative would be two `make` invocations racing the
  same `configs/<name>/`.
- The real guard against that ever happening in practice is the submit-time
  liveness refusal above, not the lock: the lock is the last line of defense,
  the refusal is the one that actually prevents the collision.

**Login-node-only steps stay login-node-only (D11).** Two things a successful
build does — pointing a null active config at its first successful build
(§7.1), and best-effort `CACHE/exe` garbage collection (§8.1) — need the
per-installation lock or the registry, so they cannot run inside `execute` on
a compute node. They run as a login-node **reconcile** step instead, triggered
by `build list`/`build show`/the next `cactup build` noticing a newly-finished
attempt, keyed on the attempt's outcome having recorded a completed build. The
active-config pointer is set only there — never at submit time — so a build
that is later found to have failed never leaves the installation pointing at a
config with no `cactup-config.toml`.

#### 7.9.1 Compute-node re-invocation

A generated buildsubmitscript re-invokes cactup to do the actual build, the
same pattern §8.3.1 uses for a submitted simulation:

```
@CACTUP@ build run @CONFIGURATION@ \
    --installation=@ALIAS@ --config-dir=@CONFIG_DIR@ --machine=@MACHINE@ \
    --attempt-id=@ATTEMPT_ID@
```

`--config-dir` (the config's absolute directory) + `--attempt-id` fully locate
the attempt (`@CONFIG_DIR@/.cactup-builds/<ATTEMPT_ID>`) with no registry
lookup, exactly as `--sim-dir`/`--restart-id` locate a restart. `--installation`
and `--machine` supply the alias and machine name without touching the global
DB. `cactup build run --config-dir --attempt-id` reads everything else —
flavor, universe, the resolved `make` invocation, the full frozen variable
set — from that attempt's on-disk `build.toml` (§7.9), satisfying the same D11
rule §8.3.1 states for a compute-node `sim run`: the path a generated script
takes never touches the global DB, the installation registry, the MDB, or
knobs. `--config-dir` and `--attempt-id` are mutually required — like
`--sim-dir`/`--restart-id`, this pair is all-or-nothing, since the
compute-node branch is the only path that reads either.

Scheduler stdout/stderr for the *submission* job itself go to `@STDOUT_FILE@`/
`@STDERR_FILE@` as usual; the `make` invocation's own output — what a user
watches with `build log` — is teed to the attempt's `build.out`/`build.err`
directly by `execute`, not left to the scheduler's redirection.

---

## 8. Simulation subsystem

Local to the active installation. Replaces `sim-manage` + `simrestart`
(`simfactory-docs.txt` §14).

### 8.1 Where simulations live (D5)

```
<sim-home>/<config>/<SimName>/...
```

**Sim-home resolution (fixed at install time).** Each installation has one
**sim-home**, computed when the release is installed and recorded in
`<installation home>/.cactup/installation.toml`:

- sim-home = `<machine simulation-home>/<alias>`, where `simulation-home` is the
  optional machine `meta.toml` key (§4.2), `@USER@`-substituted and made absolute.
- If the machine omits `simulation-home`, sim-home falls back to
  `~/.cactup/simulations/<alias>`.

This is the port of simfactory's `GetBaseDir` (`simfactory-docs.txt` §13.1),
except (a) the root comes from the renamed `simulation-home` key with a home-dir
fallback, and (b) it is resolved once at install rather than per-command, so
`sim` subcommands never re-derive it. There is **no `--basedir` flag**.

**`root-dir` resolution (same discipline as sim-home).** `installation.toml`
also records `root-dir` — the thornlist's `!DEFINE ROOT` directory name
(§3.2) — resolved **once, at install time**, and never re-derived. A missing
key (an installation from before root tracking landed) means the historical
default, `Cactus`. `Installation::cactus_root()` resolves
`<installation home>/<root-dir>` from this one recorded value, and every
path that needs the source tree — build, sim, test, config, refetch,
delta — goes through it rather than assuming a literal `Cactus`. An
`installation.toml` that cannot be read is an error there, never the
default: the user gets the read error, not a missing tree under a guessed
root. One a newer cactup wrote (§2.5) is refused up front, by every command
that resolves the installation, with the upgrade message. Any other
unreadable file (a typo in a hand edit) fails only the commands that need
the tree or the record, where they read it: `sim stop`/`list`/`show`/`log`,
`test list`/`show`/`log`/`stop` and the like never read `installation.toml`
and keep working, and the thornlist-name migration (§3.2) is skipped until
the file can be read.

**Per-simulation directory & the registry.** A simulation's directory defaults to
`<sim-home>/<config>/<SimName>` (grouping simulations by the config that produced
them). It may be overridden **only at create time** with `sim create --sim-dir
<path>` (§8.2); it cannot move afterward. Because a sim may live at a custom
path, cactup keeps a per-installation **registry** at
`<installation home>/.cactup/simulations.toml` mapping `<SimName>` → its absolute
directory (plus config and creation time). All later `sim` subcommands (`submit`,
`run`, `stop`, `clean`, `delete`, `show`, `log`, `output-dir`) locate a
simulation by name through this registry — this is why no path flag is needed
after create. `sim show` lists the active installation's registry; `sim show
--all` unions every installation's registry (§8.1 is the only place cross-install
enumeration happens). The registry is a *location index*, not per-sim state (which
still lives in the sim's own `.cactup/`, D4); a `sim` command that finds a
registry entry whose directory is gone reports it as missing and offers to prune
the stale entry (the same reconcile discipline as the stale-restart reaper, §8.3).

`CACHE/` and `TRASH/` siblings live at `<sim-home>/` level (one cache / trash per
installation). The executable hard-link cache (`CopyFileWithCaching`) stores
**one physical copy per `build-id`** under `<sim-home>/CACHE/exe/<build-id>`,
**keyed by `build-id`, not a content hash** — cactup does not hash the
hundreds-of-MB binary on every `sim create`; it trusts the `build-id` recorded in
the config metadata (§7.4) to identify the binary. A simulation's frozen binary
lives at its own `.cactup/exe`, a **hard link** into the cache entry (a plain copy
only when the link would cross filesystems — the Cactus tree
`~/.cactup/cacti/<alias>` and the sim-home, often `/work` or `/scratch`, are
frequently on different filesystems; simfactory does the same). Restarts do not
each re-link the binary; they exec the simulation-level `.cactup/exe` (the value
of `@EXECUTABLE@`, §6.3). This buys two things simfactory relied on: (1) N
simulations from one build share one physical binary instead of N full copies,
and (2) the linked copy is frozen at create time, so **rebuilding the config never
disturbs an in-flight run**.

**One build per config; orphan cleanup.** A config *is* a build: at most
one `build-id` for a config exists at a time. When `cactup build` produces a new
`build-id` for an existing config, the previous `CACHE/exe/<old-build-id>` entry
is an orphan the moment nothing links it. cactup **garbage-collects** the cache:
a `CACHE/exe/<build-id>` entry is removed once its on-disk link count shows no
simulation still references it (a hard-linked file whose only remaining link is
the cache entry itself). GC runs opportunistically when a config is rebuilt and,
authoritatively, on **`sim delete`** (§8.7): deleting the last simulation that
referenced a `build-id` drops the link count so the cache entry can be reaped.
Because trashing a simulation (`sim delete` → `TRASH/`, §8.7) *keeps* the sim's
`.cactup/exe` link, the cache entry survives until the trash is emptied — GC
therefore also considers `TRASH/` links live and only reaps a `build-id` when no
live sim *and* no trashed sim references it.

### 8.2 `sim create`

```
cactup sim create [-f] [--overwrite] [--no-sim-check] [--ignore-machine] <sim> <parfile> [--config C] [--sim-dir P]
```

Port of `create()` (`simfactory-docs.txt` §14.1):
1. Resolve config = `--config` or the installation's active config; locate
   `<Cactus root>/exe/cactus_<config>` (fatal if missing). The config must
   have been built for the resolved machine (§7.4); `--ignore-machine`/`-f`
   overrides.
2. **Validate `<parfile>`'s name (collision guard).** The parfile must end
   in `.par` (literal `@NAME@` substitution) or `.py` (Python form —
   §6.1/§6.2). cactup strips that one extension to derive the working-directory
   name (so intra-name dots are fine — `q1.5.par` → working dir `q1.5/`,
   `q1.5.py` → `q1.5/`). Create is rejected only if the extension-stripped
   basename equals a **reserved name**: `.cactup`, `exe`, `cfg`, or `par` (the
   metadata dir and its master-copy entries, §9.3). This is the *only* naming
   restriction.
3. Determine the simulation directory: `--sim-dir <path>` if given, else
   `<sim-home>/<config>/<SimName>` (§8.1). Register it in the per-installation
   `simulations.toml` registry (§8.1).
4. Create the simulation skeleton (§9). `--overwrite` (or `-f`) replaces a
   pre-existing simulation of the same name, or a directory standing where the
   new one goes (simfactory fataled instead; cactup overwrites per
   `cactup-simfactory-design.txt`). Only `-f` proceeds while a build of the
   config is running.
5. Write the cactup simulation metadata (§9.3), and hard-link the executable from
   `<sim-home>/CACHE/exe/<build-id>` into the sim's `.cactup/exe` (populating the
   cache entry for this `build-id` first if it isn't cached yet, and
   opportunistically GC-ing orphaned `build-id` entries — port of
   `CopyFileWithCaching`, §8.1).
6. Copy the parfile into `.cactup/par`, and the config's build provenance into
   `.cactup/cfg`: the optionlist pair (`cactup-optionlist.cfg` rendered +
   `cactup-optionlist.toml` source) and the thornlist pair
   (`cactup-thornlist.th` processed + `cactup-thornlist.src.th` source, §7.5).
   The processed thornlist is what records *which thorns the frozen binary
   contains*, so a simulation stays self-describing after its config is
   rebuilt or deleted. The config record itself (`cactup-config.toml`, §7.4)
   is frozen alongside, serialized from the record whose `build-id` the
   simulation names: its `sources` map is the per-repo commit set the binary
   was compiled from, with the build flags and flavor, all of which the
   config's next build overwrites. It is what `sim export` reads; a
   simulation created before it was frozen has none. `simulation.toml`'s `optionlist`/`thornlist` keys name
   the fed-to-Cactus copy of each pair; both are empty strings when the config
   was built by a cactup old enough not to have written the artifact.

No restart is created yet (matches simfactory).

### 8.3 `sim submit`

```
cactup sim submit [-f] [--overwrite] [--force-queue] [--ignore-machine] [--universe U | --no-universe] [<sim>] <TOPOLOGY…>
cactup sim submit [-f] [--overwrite] [--no-sim-check] [--force-queue] [--ignore-machine] [--universe U | --no-universe] <sim> <parfile> [--config C] <TOPOLOGY…>   # implicit create
```

Port of `submit()` (`simfactory-docs.txt` §14.2):
- Without `<sim>` (and so without a parfile), the one simulation of the
  installation's active config is started (`sim run` too); with none, or
  several, the command stops and says which.
- **A `.sim` in place of the parfile** (here, in `sim run` and in `sim
  create`): the config's binary must have been built from the file's code:
  every thorn that the file builds in the config's thornlist snapshot, from
  the same repository, and every repo pinned by the file at that commit,
  clean, in the config record's `sources` (a config built before cactup
  kept either is compared with the installation as it is now, as `import -I`
  compares it; a snapshot that cannot be read or parsed is an error, never
  that fallback).
  An installation made from the file (its `simfile` provenance) passes only
  while it still matches; any other that matches passes too. A mismatch
  makes nothing and points at `cactup import`; `--no-sim-check` (or `-f`,
  which implies it) turns it into a note. It does not replace an existing
  simulation: that is `--overwrite`'s, which in turn does not accept a
  mismatch.
  The inputs are settled as §8.9's import settles them, without `--input`
  (a missing value points at the knob), and the file's run hints fill in the
  TOPOLOGY flags that are not given: all of it before anything is made or
  taken up, so the same command again checks the file again. The parfile is
  written to `<installation>/imports/` as import writes it, and the inputs
  become the simulation's own knobs (set again when it is taken up).
- If `<sim>` doesn't exist and a parfile is given, create it first (the
  `create-submit` fusion). If `<sim>` **does** exist and a parfile is *also*
  given, that is an **error** unless `--overwrite`/`-f` is passed — cactup
  will not silently ignore a parfile that contradicts an existing sim.
- **The create stands.** A simulation created by the fusion is kept at
  once, whatever its submit does next: a submit (or run) refused by cactup
  or by the scheduler leaves it, and says so; while it has no restart, the
  error ends saying to run the same command again. The same command again
  uses it, rather than asking for `--overwrite`, when it has no restart and
  was made from the same parfile (name and bytes) for the same config, at
  the build that is current now (`build-id`: a rebuild since would leave it
  with the old executable). Otherwise the command stops naming which of
  these differs. `--overwrite`/`-f` first runs the checks that need no
  simulation (the config, the queue and the topology, and for a submit the
  scripts serving the queue), so a request refused there leaves the old
  simulation as it was; past them it replaces the old simulation when the
  new one is made, whatever the start does next. The old one is set aside
  only for the create itself, so a create that fails part way puts it back
  (`sim::Provisional`). A job refused by the
  scheduler takes its restart back (its `-active` link and its directory),
  so no active restart without a job is left to refuse the next submit;
  restarts already queued by the same command (a chain) stay. A job that the
  scheduler queued although its `submit` command failed is not detected: its
  directory is gone, so its run fails at start, unless a later submit has
  made that restart again. (A provisional create, undone by a failed
  submit, was tried and dropped: a simulation that vanished after an error
  confused more than one left behind.)
- Validate the built config's `runs-on` queues and `gpu` flag against the
  chosen queue (§4.4 / D12); error on mismatch unless `--force-queue`/`-f`. Before that,
  the config and the simulation must both have been built for the resolved
  machine (§7.4); error on mismatch unless `--ignore-machine`/`-f`.
- **Reap a stale active restart (port of simfactory `initRestart`).** Before
  allocating a new restart, if an `output-NNNN-active` symlink exists cactup
  decides whether its run is truly dead using the **liveness protocol**, not
  scheduler status alone: a restart is reaped (auto-`clean`ed — deactivate +
  finish, §8.6) **only if all of** (a) its live job status is `U` (gone from the
  queue), (b) its per-restart liveness marker (`.cactup/running.lock`, §9.3) is
  not held, and (c) its heartbeat file (`.cactup/heartbeat`, touched periodically
  by a live `sim run`, §9.3) is older than a staleness threshold. This prevents
  reaping a compute job that is briefly invisible to `get-status` during a
  scheduler hiccup (a transient `U`). A restart that is still running/queued —
  or whose marker/heartbeat says it is alive — instead triggers chaining (below),
  never reaping. Without reaping, the lingering `-active` symlink would make
  `makeActive` refuse (§9.2).
- Allocate the next restart id, create `output-NNNN/` + its `.cactup/` dir.
- Compute the topology variable set (§8.5), route the submit/run scripts
  for the chosen queue (§4.4), substitute, and write the substituted
  SubmitScript into the restart metadata.
- **Resolve universes (§4.8).** Resolve the **run** universe (following the §4.8
  precedence: `--universe` → the config's coerced build universe unless the
  optionlist opted out → routed runscript's `universe` → none) and record
  it in `restart.toml` so the compute-node `sim run` applies it (§8.3.1); resolve the
  **submit** universe and, if any, wrap the `submit` command below in it. The
  run-universe resolution happens here, on the login node, because the compute
  node deliberately does not touch the MDB/knobs/CLI (D11).
- `makeActive()` — create the `output-NNNN-active` symlink (§9.2) **only for the
  restart that will run first**; chained pre-submissions (below) are created
  un-activated.
- Run the machine `submit` command (wrapped in the submit universe if one was
  resolved, §4.8); parse the job id with `submit-pattern`; store it in the restart
  metadata (`job-id`; `-1` ⇒ failed/unknown).
- **Auto-chaining** (the simplified model — §8.8): if requested walltime > the
  effective walltime ceiling (§4.2), cactup transparently pre-submits
  `ceil(walltime / ceiling)` chained restarts, each scheduler-dependent on the
  prior job id. There is no user-facing chaining command; the dependency flag is
  emitted by the submit script (a `.py` script, since this is
  conditional — §6). Each segment continues from the prior one only insofar as
  its **parfile** recovers the newest checkpoint — cactup does not arrange that
  and takes no position on it (§8.8).

#### 8.3.1 Compute-node re-invocation

The generated SubmitScript re-invokes cactup to do the actual run, as
simfactory's template re-invoked `sim run` (`simfactory-docs.txt` §12.3). But in
cactup a bare `sim run <name>` is **not** a unique locator — with no `--basedir`
flag it would resolve `<name>` against the login node's *active installation* and
its registry, which may be unset or different on the compute node. The template
therefore passes the **simulation directory explicitly** and does **not** rely on
global DB state:

```
@CACTUP@ sim run @SIMULATION_NAME@ \
    --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ \
    --restart-id=@RESTART_ID@
```

`--sim-dir` (the absolute simulation directory) + `--restart-id` fully identify
the restart (`@SIMULATION_DIR@/output-<RESTART_ID>`) with no registry lookup;
`--installation` and `--machine` supply the alias and machine name without
touching the global DB. `cactup sim run --restart-id` reads everything else
(config, executable path, topology, **and the run universe**)
from that restart's on-disk `.cactup/` metadata (§9.3) — satisfying the D11 rule
that the compute-node path does not touch the global DB or the registry. The run
universe was resolved and frozen into `restart.toml` at submit time (§8.3, §4.8),
so the compute node simply wraps the runscript in it without re-consulting the
MDB. Scheduler stdout/stderr filenames
come from the template via `@STDOUT_FILE@` / `@STDERR_FILE@`, not from cactup
code (preserving simfactory's design point).

#### 8.3.2 Active-symlink handoff across a chain

The exactly-one-active invariant (§9.2) is maintained across a pre-submitted
chain as follows. At submit time, only the first restart of the chain is made
active; restarts `K>first` are created with full metadata (including
`chained-job-id`) but **no** `-active` symlink. When
a chained job actually starts on its compute node, its `cactup sim run
--restart-id=K` performs the handoff atomically:

1. If `output-(K-1)-active` exists, unlink it.
2. Create `output-K` under a unique temporary symlink name, then **atomically
   `rename()`** it onto `output-K-active`.

**Why this ordering, and the correctness argument.** Because the active
symlink's *name* encodes the restart id (`output-NNNN-active`, a preserved
contract — §9.2), the predecessor and successor are two differently-named links,
so there is no single syscall that swaps one for the other. The two steps are
therefore performed **under the per-simulation lock** (§2.3), so no other cactup
process observes the intermediate state. Ordering is unlink-old **then**
create-new: the only observable transient (to a non-locking external reader) is a
brief *zero*-active window, which the reader (§9.2) treats benignly as
"inactive" — never a *two*-active window, which simfactory's reader treats as
fatal. Step 2 uses `symlink`-to-temp + `rename()` so a reader never catches a
half-created link. Only one job in a dependency chain runs at a time, so
successors never race each other here. A crash — between the two steps, before a
job starts, or mid-run — leaves at most one stale symlink, which the next
`submit`'s reaper clears.

### 8.4 `sim run`

```
cactup sim run [-f] [--overwrite] [--force-queue] [--ignore-machine] [--universe U | --no-universe] <sim> <TOPOLOGY…> [--debug]
cactup sim run [-f] [--overwrite] [--no-sim-check] [--force-queue] [--ignore-machine] [--universe U | --no-universe] <sim> <parfile> [--config C] <TOPOLOGY…>
```

Port of `run()` / `userRun` / `submitRun` (`simfactory-docs.txt` §14.3): runs
interactively, bypassing the queue. With `--restart-id` it runs that restart —
this is the **compute-node path** the submit script takes (§8.3.1), and in that
mode it accepts `--installation`/`--sim-dir`/`--machine` to locate the
simulation without the global DB or the registry, and performs the chain handoff
(§8.3.2). Throughout its run it holds the
per-restart liveness marker and periodically touches the heartbeat file (§9.3)
so the reaper (§8.3) never mistakes it for dead. Without `--restart-id`, it
builds a fresh restart, makes it active, forks, and tees child stdout/stderr to
`<SimName>.out` / `<SimName>.err` while echoing to the terminal. `--debug`
launches under the debugger (`@RUNDEBUG@`/`@DEBUGGER@`).

**Run universe (§4.8).** cactup executes the substituted runscript wrapped in the
resolved **run** universe, if any. In the compute-node path the universe is read
from `restart.toml` (frozen at submit time, §8.3.1); in the interactive path
(`--restart-id` absent) it is resolved on the spot per the §4.8 precedence:
`--universe` → the config's coerced build universe (unless the optionlist opted
out) → routed runscript's `universe` → none. `--no-universe` forces the
host context. The whole runscript — mpirun/`srun` line included — runs inside the
universe (the per-rank-container boundary of §4.8 applies).

Computed parfiles use the **`.py` form** (§6.2), replacing simfactory's
executable `.rpar`: the `.py` parfile's master copy (§8.2) is invoked per the
§6.1 calling convention (the full §6.3 variable set as JSON on stdin, bound as
globals), and its stdout is written into the restart as the ready-to-run
`<basename>.par` and used **as-is** — no post-substitution, since the author
interpolates the variables directly in Python. A plain `.par` is `@NAME@`-
substituted as before.

### 8.5 TOPOLOGY → process layout

cactup's topology flags (`cactup-simfactory-design.txt` §3) replace simfactory's
proc-distribution math. Flags (those passed through to submit scripts marked *):

| Flag | Meaning | Default |
|------|---------|---------|
| `-a/--allocation` * | account; shorthand for `-K allocation=` (§5.1) | knob (a simulation's own, else the global one) |
| `-q/--queue` * | scheduler queue | `queue` knob (passed over when the binary may not run there) → the flavor's `runs-on.default-queue` → machine default queue (§4.4). A build job: `build-queue` knob → `[build].queue` → machine default (§7.9) |
| `-m/--mail` * | notify address | knob |
| `-M/--mail-type` * | notify type | knob, else the script's |
| `-n/--nodes` * | node count | derived: `ceil(TASKS / TASKS_PER_NODE)` for a scheduled job; inside an allocation, its own node count where known; 1 on a single host (see below) |
| `-T/--tasks` | total tasks (MPI ranks) | inferred: `nodes * tpn` |
| `-t/--tpn` * | tasks per node | full node (see below) |
| `-c/--cpus` * | CPUs (threads) per task | 1 |
| `-g/--gpu` | use GPUs | inferred from the queue's `gpu` flag |
| `-G/--gpus-per-task` * | GPUs per task (GPU runs only) | machine `default-gpus-per-task`, else 1 |
| `-J/--job-name` * | job name | `<SimName>` |
| `-w/--wall-time` * | total walltime, canonical format below. Limits nothing in `test run` | machine/queue default |
| `-o/--out` * | stdout filename of a simulation's or a test run's job; a build ignores it (its `build.out`, §7.9) | template default |
| `-e/--err` * | stderr filename, likewise (`build.err`) | template default |

**Without a queue.** A build in the foreground (`build run`, or a bare `build`
that runs here) reads none of these flags but the knobs' shorthands, and warns
about the ones given (`TopologyFlags::build_warnings`). `-o` and `-e` name the
files of a job's output; a build ignores them on the queue too, with a warning
of its own, since it writes the `build.out` and `build.err` of its attempt
wherever it runs. A `sim run` or `test run` in the foreground drops them before
the variables are frozen (`TopologyFlags::run_here`) and says so in one line,
`Warning: ignored in the foreground: --out, --err`. It keeps `-J`, since a
parfile or a run script may read `@JOB_NAME@`. Its output goes to the terminal
and to the default files, the ones that `STDOUT_FILE`/`STDERR_FILE` in the
record then name, so `sim log` and `test log` find it; for a foreground run
recorded by an older cactup they read the default files too, whatever the record
names. The compute-node forms (§8.3.1, §11.6) never get there.

**`-J`, not `-j` (breaking change from earlier drafts of this spec).** This whole
TOPOLOGY flag set is flattened into `cactup build`/`build submit` unchanged
(§7.9), so it can no longer claim `-j` — `cactup build` already spends `-j` on
`--make-jobs` (§7.6), matching `make -j`. `--job-name`'s short moves to `-J`
(SLURM's own spelling) everywhere this flag set is used — `sim submit`/`sim
run`, `test run`/`test submit`, and `build`/`build submit` alike — rather than
carving out a build-only exception, so the flag means the same thing on every
command line a user types.

**Canonical walltime format.** Every walltime cactup accepts or emits —
`--wall-time`, `[queues.<q>].max-walltime`, machine `max-walltime` — uses the
single grammar **`[D-]H:M:S`**, written so in the help, the errors, and the docs;
what cactup emits is padded (`DD-HH:MM:SS`). The day prefix is optional and elided
when zero (`00-1:00:00` ≡ `1:00:00`); when it is absent, `H` may exceed 23
(so `72:00:00` = 72 hours is valid). Each field is parsed to an integer count and
reduced to a total number of **seconds**, which is cactup's one internal
representation — all comparisons (queue ceiling checks) and the chaining division
(§8.8) operate on seconds, independent of how the value was spelled. The
`@WALLTIME@` variable and its `WALLTIME_*` components (§6.3) are derived from the
per-job seconds value. `--wall-time` is the **total** wall the user wants for the
whole simulation; cactup splits it into per-job segments during chaining (§8.8).

Derivation (produces the canonical §6.3 names directly — no legacy aliases).
This is the availability→request bridge (§1.1): the `max-`/`default-` hardware
facts fill any topology the user left unset.
- `CPUS_PER_TASK` = `--cpus` if given, else the queue-effective
  `default-cpus-per-task` (simfactory's `num-threads`), else 1. This is the
  request-side default — e.g. Deep Bayou sets it to 24 so a no-`--cpus` job
  fills its 48-CPU nodes as 2 tasks × 24 CPUs.
- **A node's room.** `floor(MAX_CPUS_PER_NODE / CPUS_PER_TASK)`, min 1 (fill
  the node — divide the node's available CPUs among ranks), using the
  queue-effective `max-cpus-per-node` (§4.2); on a GPU run whose queue declares
  `max-gpus-per-node`, additionally bounded by the node's GPU budget:
  `min(that, max(1, floor(MAX_GPUS_PER_NODE / GPUS_PER_TASK)))`. With GPUs
  indivisible and one per rank, a node holding fewer devices than the CPU split
  implies cannot run that many ranks — deriving them anyway only produces a
  layout the ceiling refuses. Bounding the room is what lets a GPU machine
  declare a *polite* `default-cpus-per-task` (omnia: a rank wanting 8 of its 72
  cores for the host side of a single-MI210 job) without the CPU rule inferring
  9 ranks for one device. This costs the fill-the-node guarantee on such
  machines — CPUs may sit idle, which is the machine's stated intent — and does
  not make GPUs *build* a layout: the count comes from CPUs, GPUs only cap it.
- **Placement** decides what a missing `--nodes` means. A job handed to a batch
  system (`sim submit`, `test submit`, `build submit` on a machine whose job ids
  come from a scheduler) is *scheduled*: the scheduler allocates the nodes it
  asks for. A foreground run (`sim run`, `test run`) inside one of the
  machine's job allocations (`[scheduler].allocation-env` set) may span that
  allocation's nodes. Anything else runs on a *single host*: a login node, or a
  machine with `job-ids = "pids"`, whose "submit" backgrounds the script on the
  submitting host.
- `NODES` = `--nodes` if given. Else, for a scheduled job: `ceil(TASKS /
  per-node)` when `--tasks` is given, where per-node is `--tpn` if given (which
  needs no node size), else the node's room — `--tasks 256 --cpus 1` on qbd's
  64-core nodes is 4 nodes, `--tasks 100` 2, `--tasks 64 --cpus 2` 2, and on
  qbd's 2-GPU `gpu2` nodes `--tasks 100` is 50. Dividing ranks rather than CPUs
  (`ceil(TASKS × CPUS_PER_TASK / MAX_CPUS_PER_NODE)`) matters when the CPUs do
  not split evenly: a rank's threads cannot straddle two nodes, so 64 ranks of 3
  CPUs need 4 such nodes, not 3. Inside an allocation whose environment gives
  its node count (`SLURM_JOB_NUM_NODES`/`SLURM_NNODES` beside a Slurm
  `allocation-env` variable; `PBS_NUM_NODES`, or for PBS Pro the distinct hosts
  of `$PBS_NODEFILE`, beside a PBS one), `NODES` is that count — all of it with
  no `--tasks`; with `--tasks`, never more nodes than the ranks need by the rule
  above where the room is declared, since the queue's node size is not
  necessarily the allocation's (a one-node `salloc` of a big node stays one
  node). An explicit `--tpn` is the exception: the nodes follow from it, past
  the allocation's size if need be, so `TASKS` never exceeds `NODES ×
  TASKS_PER_NODE`. An allocation of unknown size derives like a scheduled job.
  Otherwise 1.
  Nodes are derived from the room only where `max-cpus-per-node` is
  **declared**: by a queue, in either MDB layer, or at the top level of a
  system-MDB machine. A value filled from the OS at load (§4.6) is the login
  node's, and so, in practice, is the top-level value of a user overlay:
  `machine create` long wrote this host's cores there for every clone (and still
  does for a machine whose jobs run on this host), so an overlay made on a login
  node holds a login node's count.
  Both count as **detected**: they still size the fill-the-node default, but
  with them `NODES` stays 1 (an allocation's own count and `--tpn` aside) and
  nothing below is refused on their strength. An overlay that wants node counts
  derived declares `max-cpus-per-node` per queue. Whenever a derived `NODES` is
  above 1, cactup says so in one line before submitting or running, naming the
  count and what decided it (`Asking for 50 nodes: at most 2 tasks per node (the
  queue's 2 GPUs per node at 1 GPU per task) for 100 tasks; pass -n to choose`).
- `TASKS_PER_NODE` = `--tpn` if given. Else, with no `--tasks`, the node's room
  (fill the node). With `--tasks` and a derived `NODES`, the ranks spread
  evenly over the nodes, `ceil(TASKS / NODES)`. With `--tasks` and a `NODES`
  that was not derived — an explicit `--nodes` in any placement, or a single
  host — the same, but capped at the CPU rule's room (not the GPU-bounded one).
  That cap is deliberate: an explicit `--tasks` is then a requested rank count
  for the nodes given, so quietly shrinking `TASKS_PER_NODE` under it would bless
  a layout the nodes cannot run; it meets the GPU ceiling below, or for a
  scheduled job the refusal below, instead. An explicit `--tpn` is
  authoritative and never capped (`--tasks=1` with no `--tpn` is 1 rank on 1
  node, not `TASKS = 1, TASKS_PER_NODE = 2`).
- `TASKS` = `--tasks` if given, else `NODES * TASKS_PER_NODE`.
- **A scheduled layout that cannot fit is refused** before anything is
  submitted: when `TASKS > NODES × TASKS_PER_NODE` — an explicit `--nodes`
  with more ranks than its nodes' CPUs have room for, or an explicit `--tpn`
  that cannot hold them — cactup names the `--nodes` that would fit (or says to
  leave it out) rather than hand the scheduler a job it refuses with
  "Requested node configuration is not available". The count it names comes
  from the GPU-bounded room, so it is one the GPU ceiling also accepts (qbd
  `gpu2`, `-n 1 -T 128 -c 1`: `-n 64`, not the 2 the CPUs alone allow); and the
  GPU ceiling, refusing an explicit `--nodes` whose ranks fit its CPUs but not
  its GPUs, gives the same advice. A run inside an allocation or on a single
  host is never refused on the CPU ground: what fits an allocation cactup does
  not know, and oversubscribing one host's CPUs is a choice. It is warned
  about instead, as is any layout whose busiest node runs more CPUs of work
  than `MAX_CPUS_PER_NODE` (an explicit `--tpn` or `-c` past the node, or a
  testsuite's 2 tasks on a node with room for 1). A count detected on a login
  node never counts for a job that runs elsewhere. A task asking for
  more GPUs than a node has is refused first, as that: no node count helps it.
  Counts of zero are refused by the parser; a zero from the MDB counts as 1.
- **Script-route default tasks (§4.2).** When *no* process-layout flag
  (`-n`/`-T`/`-t`) was given, the routed script's optional `tasks = N`
  setting replaces the fill-the-node `TASKS`, and is treated as a `--tasks`
  would be: `NODES` follows from it where nodes are derived, and
  `TASKS_PER_NODE` is capped to keep the layout self-consistent. For a submit
  the submitscript entry is consulted first, then the runscript entry.
  Testsuite runs additionally fall back to `TASKS = 2` when no route sets it
  (§11.6); that fallback is no rank count to derive nodes from, so it stays on
  one node (`TASKS_PER_NODE` capped to it), as it always has.
- `GPU` = `1` if `--gpu` or the chosen queue's `gpu = true`, else `0` — checked
  **one-directionally** against the built binary's `runs-on.gpu` flag (§4.4 / D12):
  refused (absent `--force-queue`/`-f`) only when the binary's `gpu` flag is
  set and this computed `GPU` is `0`; a non-GPU binary with `GPU = 1` is
  allowed (advisory note only when a non-GPU queue exists on the machine).
- `GPUS_PER_TASK` = `0` whenever `GPU` is `0` — a run with no GPUs asks for
  none, and a script can branch on this variable alone. On a GPU run:
  `--gpus-per-task` if given, else the queue-effective `default-gpus-per-task`,
  else **`1`**. Passing `--gpus-per-task` when the run resolves to `GPU = 0` is
  refused rather than ignored.

  **One GPU per rank is the default everywhere**, deliberately *unlike* the CPU
  chain's fill-the-node rule. A GPU is not divisible the way a core is: one
  device per rank is the overwhelmingly common shape, and it is the only default
  that stays correct when the layout changes for unrelated reasons. Dividing the
  node's GPUs among its ranks instead would silently hand extra devices to a job
  that merely shrank its rank count, and would fight any machine whose scheduler
  *reserves* GPUs on a different axis than it *binds* them (qbd: `--gres` is
  per-node and CPU-derived, `--gpus-per-task` is per-rank). A partition that
  genuinely wants otherwise says so with `default-gpus-per-task`.

  Consequently GPUs never *build* a `TASKS_PER_NODE`: CPUs alone drive the
  process layout, and GPUs only ever bound a node's room downward (see the
  node's-room bullet; on a scheduled job that spreads the ranks over more
  nodes) or refuse an explicitly requested layout (below).
- **GPUs are not oversubscribable.** `max-gpus-per-node` is therefore a
  **ceiling, never a target**: it does not set `GPUS_PER_TASK`, it bounds it.
  A layout needing more GPUs per node than the queue has — `GPUS_PER_TASK ×
  TASKS_PER_NODE > MAX_GPUS_PER_NODE`, whether from an explicit
  `--gpus-per-task` or from too many ranks on a node — is a hard error, raised
  before anything is submitted. This is the one place the GPU chain is stricter
  than the CPU chain: CPU oversubscription merely time-slices, while a job
  asking for GPUs a partition does not have either never schedules or lands with
  ranks fighting over one device. Machines whose GPU count is undeclared cannot
  be checked and are therefore never refused on this ground.

  qbd is the worked example, and shows what a machine has to declare for a
  no-flag job to fill its node — which the GPU bound on a derived
  `TASKS_PER_NODE` makes a way to *fill* a node, no longer the only way to get a
  schedulable layout out of one. Its `gpu2` and `gpu4` partitions share a 64-CPU
  node but hold 2 and 4 GPUs. With one GPU per rank fixed, the rank count is
  what has to move — so each partition sets `default-cpus-per-task` to its own
  `64 / GPUs`: 32 on `gpu2` (2 ranks) and 16 on `gpu4` (4 ranks). Both land on
  one rank per GPU with the cores split evenly and nothing idle. Had `gpu4`
  simply inherited `gpu2`'s 32, it would run 2 ranks on a 4-GPU node and waste
  half of it — a reminder that `max-gpus-per-node` bounds a layout but never
  builds one.
- "Total cores" and "cores used on each node" are the variables `CPUS` and
  `CPUS_PER_NODE` (generation 7; §6.3), with `GPUS` and `GPUS_PER_NODE` for
  GPUs. "Cores requested" (simfactory's `PROCS_REQUESTED`) is not derived: a
  script computes it from `NODES` and `MAX_CPUS_PER_NODE`, in its shell where
  it can.

**ASSUMPTION:** SMT (`THREADS_PER_CPU`) defaults to the machine (or queue)
`threads-per-cpu` (1) and is not a topology flag in v1; expose later if needed.

### 8.6 `stop` / `clean`

Ports of `simfactory-docs.txt` §14.8 / §14.5:
- `cactup sim stop <sim>`: if `TERMINATE` exists and not `-f`, write `1` into it
  (graceful termination trigger created by the running Cactus job), then finish.
  Otherwise run the machine `stop` command (forced) and finish.
  - **DEVIATION (graceful stop is verified, not assumed).** `TERMINATE:=1` is a
    request: Cactus acts on it at its next termination check, and only if the
    parfile actually enables the file trigger. So the graceful path polls the
    run — queue status, or the `running.lock` liveness marker for a foreground
    run — for up to 30 s. Only a run that really left is finished; while it is
    still there, cactup says so and leaves the restart **active**, because
    deactivating it hides the live job from `stop -f` (whose `active_id` guard
    would then report "nothing to stop") and from the live-job guard in
    `delete` (§8.7). Corollary, enforced in `sim/start.rs`: cactup must never
    create `TERMINATE` itself — its existence is the *evidence* that the run is
    watching it, which a file we minted would destroy.
  - **The job, as §10 has it.** Where job ids are pids (`job-ids = "pids"`)
    the forced stop runs `stop` only for the recorded host and process
    start time, and only for a process that leads its own process group; a
    pid whose process is not the job's any more is reported as ended, with
    nothing run; a job recorded on another host is said to run there, to be
    stopped there, with nothing recorded, while the restart's `running.lock`
    is live (another host's lock goes stale by its mtime, §2.3), and taken
    as ended once it is not; a restart recorded by an older cactup (no
    `job-host`) whose pid has a process here, or whose process does not lead
    its group, is refused, not stopped. A foreground `cactup sim run` typed
    at an interactive shell's prompt leads its own process group (the shell
    gives each job one), so `sim stop -f` from another terminal stops it,
    as before; one started from a script (no job control), or not the first
    command of a pipeline, shares another process's group and is refused. The graceful path's queue polling fails, and `stop` with
    it, on a status query that failed (where the machine sets
    `unknown-job-pattern`) for a restart that has not recorded its end,
    rather than reading it as a run that left; it watches the lock instead
    of the queue for a job recorded on another host. The forced stop of a
    batch job asks the scheduler nothing.
- `cactup sim clean <sim>`: deactivate the active restart (remove the
  `-active` symlink), tighten `TERMINATE` perms, and run the Formaline tarball
  **hard-link dedup** across prior restarts. Dedup semantics are preserved verbatim from simfactory
  (`simfactory-docs.txt` §14.5): for each `*.tar.gz` ≥ 1000 bytes, scan prior
  `output-%04d` dirs (descending) for a file **of the same name whose contents
  are byte-identical** (`filecmp`-style full comparison — *not* name-only), and if
  found replace this copy with a hard link to it via a `.tmp` rename. Because the
  match requires identical content, dedup can never alias two different tarballs.
  All of this is preserved because it shapes on-disk output (§9).

  **`clean` never deletes checkpoints** (a deliberate divergence from
  simfactory's `cleanup`, which unlinked `*.chkpt.tmp.it_*.*`). Checkpoints may
  be any format — HDF5 files, ADIOS2/BP5 *directories*, whatever a future driver
  writes — in any location the parfile chose, very likely outside the restart dir
  entirely (§8.8). cactup therefore cannot reliably tell a half-written
  checkpoint from a finished one, or from an unrelated file, and a wrong guess
  deletes real data. Reaping partial checkpoints belongs to whoever owns the
  checkpoint dir: the parfile author and the driver.

Job status is queried **live** (not stored): run machine `get-status`, match
against the machine `*-pattern` regexes → `R`/`Q`/`H`/`U`/`E`
(`simfactory-docs.txt` §14.7). cactup may *cache* the last observed status in the
restart metadata for display, but the symlink + live query remain the source of
truth (per D4's "state inferred, not stored" principle — `simfactory-docs.txt`
§24). The simulation's newest ended restart (the newest whose run
recorded its end; restarts chained behind its job have not run), if its run recorded its end
(`terminated`), is still asked about on a batch scheduler, which may
requeue its job, for 14 days after its `finished` (the requeue window,
§10); an older terminated restart, one past the window, or one with no
`finished`, is taken as ended without a query, since its job id may by now
name an unrelated job (ids wrap around, a cluster is reinstalled) that
would refuse a `delete` or be stopped by its `-f`, and so is a simulation
made for another machine (its `machine`; two clusters that share a home do
not share job ids) (a requeued job that
runs again clears `terminated` and `finished` as it starts, and records
them again when it is over); after the end a job listed in a state the
patterns read (queued, held, running) is still listed (§10: queued again,
or leaving the queue), and one listed in a state no pattern reads (the
ended job: Torque's `C`, Slurm's `CD`) is taken as ended, as is, for
`sim list`/`show` and `delete`, one whose status query failed (the other
commands take the safe reading below);
where job ids are pids, it is not asked about again (§10): `sim
list`/`show`, the reaper (§8.3) and `delete` (§8.7) take it as gone. A
restart that has not recorded its end and whose status query failed is
shown `UNKNOWN` (never a state the query did not give). A foreground `sim
run` records its own pid as `job-id` and `foreground = true` in
`restart.toml` (absent: a submitted restart, as older records are): on a
batch scheduler's machine that pid is never asked about or stopped
(`RestartMeta::scheduler_job`), its `running.lock` alone saying whether it
runs: `sim stop -f` says to interrupt it where it runs and records
nothing while the lock is live, `delete` refuses, `-f` too, and `sim
list`/`show` ask nothing for it. On a `job-ids = "pids"` machine its pid
is asked of `ps` like a submitted job's (§10). `sim show` asks one batch
for the header and every row (one job, one state); `sim list` and `sim
show` ask under a progress line and fail with "interrupted" on Ctrl-C.

Display-state derivation for `cactup sim show`:
- **PRESUBMITTED** = a restart that has a `job-id` and a `chained-job-id` (it was
  pre-submitted as part of a chain, §8.3.2) but is **not yet active** (no
  `-active` symlink) and whose job is still `Q`/`H` behind its dependency. It is
  distinguished from a plain QUEUED restart precisely by being a non-active,
  dependency-gated member of a chain.
- RUNNING/QUEUED/HOLDING follow `R`/`Q`/`H` of the *active* restart; FINISHED =
  active restart whose job is `U` and that has reached termination; ERROR = `E`;
  INACTIVE = no active restart; UNKNOWN = a restart that has not reached
  termination whose status query failed (§10); QUEUED AGAIN and STILL
  LISTED (`sim list`, `sim show`) = a restart, active or not, that has
  reached termination and whose job the scheduler still lists (asked about
  only for the newest ended restart within the requeue window): queued or held
  (QUEUED AGAIN), or running (STILL LISTED: leaving the queue, or starting
  again; `sim show`'s row adds "listed running after the restart ended",
the patterns' reading, since the scheduler's own word for the state is
not kept: Slurm's `CG`, `TO` and `R` all read as running).

After a restart's end its job, still listed in a state the patterns read,
is either leaving the queue or starting again (a requeued Slurm job goes
`PD`, `CF` while a node boots, `R`, before its cactup clears the end; an
ended one lingers as `CG`, `TO`), and each command takes the safe reading
for what it does, the same reading where the status query failed (the job
may have been queued again). `sim stop` (with or without `-f`) acts on the active
restart first while it has not recorded its end (gracefully or forced, as
below: at a chain's handover the restart before it has ended, its job
still listed while it leaves, and the active one is the run). Only when
there is no active restart, or the active one has recorded its end, does
it look at the newest ended restart: if, within the requeue window, its
job is still listed, or the scheduler could not be asked about it, `sim
stop` asks the scheduler to stop that job directly (stopping a job that is
leaving, or gone, is harmless), says which ("still listed after the
restart ended, queued again, or leaving the queue"; "could not ask the
scheduler about job N ... asked it to stop the job in case it was queued
again"), and records nothing else on the restart (its end stands) but,
for a job it could not ask about, `job-stopped` where the scheduler took
the stop or refused it saying (by `unknown-job-pattern`) that it does not
know the job, which is said and taken as ended (§10: settled, not asked
about again). Any other failure of the stop command is an error, with
nothing recorded and nothing deactivated: a job the scheduler just
listed, or may have queued again, stands. There is no graceful path for it: a restart that has recorded its end has no
Cactus reading its `TERMINATE` (a requeued job's own run recreates the
file and runs in full). Where the scheduler answered that the job is
gone or over, or nothing was asked (job ids that are pids, past the
requeue window, another machine's simulation, a foreground run on a batch
scheduler's machine), `sim stop` runs no stop command (Torque's `qdel`
refuses a completed job) and says only what it knows: the scheduler does
not know job N, or lists it as over, or the restart has recorded its end;
nothing to stop. An active restart that has recorded its end is then
deactivated, as a stop finishes it (not where the scheduler took a stop
of a job it listed: a requeued job's run hands it over). Whatever it
did, `sim stop` names the restarts after the one it acted on that were
submitted chained (pre-submitted, §8.3.2) and have not run, but only
where the job is verified to be waiting: on a batch scheduler, one the
scheduler lists queued or held (a failed query: said to be that, and no
"runs after it"); where job ids are pids, one whose pid passes the pid
checks in a group of its own (§10). Each is named with the job it is
chained behind (it runs after that job) and the scheduler's command that
stops it exactly (`Scheduler::stop_command`); one canceled, killed, over
or another process now is passed over; cactup never stops them unasked.
`sim submit` chains the new submission behind a still-listed job
(`CHAINED_JOB_ID`: behind a job that is just leaving, a moment's wait),
active restart or not, saying so, and the reaper (§8.3) never reaps a
restart whose job is still listed. Beside a job the scheduler could not
be asked about it refuses (chaining behind a job the scheduler has
forgotten fails: Slurm's "Job dependency problem"), printing the failed
query and naming `sim stop`; `-f` stops the job and submits unchained.
Where the reaper left an ended active restart under its throttles, `sim
submit` asks the scheduler before saying so: still listed, chained;
unanswered, as above; its run still holding its lock, chained; else it
cleans the restart, as the reaper would, saying what it learned (the
scheduler does not know the job, or lists it as over, or, where nothing
was asked, that the restart had recorded its end), and the new
submission runs on its own. `sim run` refuses to start beside an active
restart that has not recorded its end (its own refusal, first: `sim stop`
acts on that one), then beside a still-listed job (wait until it leaves,
or `sim stop` it, which then acts on that job) or one the scheduler could
not be asked about (the failed query printed; `sim stop` resolves it,
`-f` stops it and runs). `sim run` does not look at a later restart
chained behind a job and queued (as master did not). `sim submit` also
refuses while the active restart is a foreground run on a batch scheduler's
machine (whose pid no scheduler could chain a job behind): wait for it, or
interrupt it. What this costs where the job is only leaving: a new `sim
run`, test run or build waits until the scheduler lets it go (seconds for
Slurm's `CG`, minutes for `TO`), and `delete` refuses until then or until
it is stopped.

`--long` additionally prints the build provenance snapshotted into
`.cactup/cfg/` at create time (§8.2) — the paths of the simulation's optionlist
and thornlist — so "what was this binary compiled from?" is answerable from the
simulation alone, after the config has been rebuilt or deleted. Either reads
`(not recorded)` for a simulation created before cactup snapshotted that
artifact.

### 8.7 `sim delete`

Port of `purge`/`trash()` (`simfactory-docs.txt` §14.10): **fatal if any restart
has a queued/holding/running job, unless `-f`** — as the "bypass all nagging"
umbrella (§3), `-f` overrides the live-job guard (cactup first `stop`s the
running/queued jobs, §8.6, then deletes), the trash/purge default, *and* the
`--purge` prompt. Without `-f` on a live simulation, cactup refuses with
advice that works: `sim stop` stops one job, the one it acts on (§8.6):
the active restart's while it has not recorded its end, else the newest
ended restart's still-listed job (named so: leaving the queue, or
starting again; waiting until it leaves works too); `-f` stops the rest (a
pre-submitted chain's, an ended restart's behind a running one). A pid that
does not lead its own process group, like an older record's, is never
stopped: the refusal says to stop it by hand (§10). Which restarts' jobs are asked about, and how,
is §8.6's and §10's: on a batch scheduler every restart with a job that has
not recorded its end, and the newest ended restart within the requeue window
after its end (live then while listed in a state the patterns read), where job
ids are pids
only those that have not recorded their end, each only on its recorded host
with its process start time. They are asked in one batch (the machine's
`get-status-many` listing, else the bounded pool of per-job queries) under a
progress line, Ctrl-C stopping it. A status query that failed (where the
machine sets `unknown-job-pattern`) refuses the delete for a restart that
has not recorded its end, and is taken as the job ended for one that has; a
job recorded on another host (pids) refuses it, `-f` too, while its
restart's `running.lock` is live, and so does a foreground run on a batch
scheduler's machine (§8.6); a restart recorded by an older cactup whose pid
has a process here refuses it, `-f` too, saying to stop that pid by hand
if it is the job (cactup cannot tell it from another process); `-f`
refuses a restart whose process does not lead its own group rather than
stop it. Deletion otherwise does a `shutil.move`-equivalent
of the whole simulation dir into `<sim-home>/TRASH/<simulation-id>/`, removes the
simulation's entry from the per-installation registry (§8.1), and then **runs
executable-cache GC** — if this was the last live-or-trashed sim referencing its
`build-id`, the `CACHE/exe/<build-id>` entry is reaped (§8.1). Nothing is
deleted outright by default; `TRASH/` is not auto-emptied. **ASSUMPTION:** `cactup
sim delete --purge` (also implied by `-f`) permanently removes instead of trashing
(and its links no longer count as live for cache GC, so purging can reclaim the
`build-id` immediately); default is the safe move-to-trash. (If the sim was
created with a `--sim-dir` on a different filesystem than `<sim-home>`, the move
degrades to copy-then-delete.)

### 8.8 Checkpoint recovery, walltime & the simplified restart CLI (D4)

**Checkpoint recovery is out of cactup's scope (scope decision).** cactup does
**not** choose, locate, copy, link, or otherwise steer which checkpoint a run
recovers from. Recovery is driven entirely by the **parfile and the Cactus
driver**: the parfile author points Cactus at a checkpoint/recovery directory and
Cactus automatically loads the newest checkpoint it finds there. That directory
is typically **shared across restarts and lives outside any `output-%04d`** — a
parfile saying `IO::recover_dir = ../checkpoints_standing` resolves it against
the run's cwd (the restart's working dir, per the runscript's `cd @RUNDIR@-active`),
naming a single `<SimName>/checkpoints_standing` for the whole simulation. cactup
never reads that directory, never parses checkpoint filenames, and sets no Cactus
recovery parameter. Consequently there is **no recovery-source selection, no
`from-restart-id`, and no on-disk checkpoint shuffling** anywhere in cactup.

**What this replaces, and why.** Earlier drafts of this spec ported Carpet's
`PrepareCheckpointing` (`simfactory-docs.txt` §14.6): cactup scanned restarts
backward for `*chkpt.it_*` files, picked a "recovery source", prompted the user
when the history looked divergent, hard-linked that restart's checkpoints into
the new restart, and recorded `from-restart-id` / `checkpointing` in
`restart.toml`. **This genuinely worked in simfactory**, and the reason cactup
drops it is *not* that it was always broken — the honest reasons are narrower:

1. **cactup cannot know where the checkpoints are.** The location is
   `IO::checkpoint_dir`, set **inside the parfile** in Cactus's own config
   language: resolved against the run's cwd, subject to Cactus's `$parfile`
   substitution, and — for a `.py` parfile (§6.1) — not even existing as text
   until the script is *executed at run time*. There is nothing cactup can
   reliably parse. Every scan cactup could write is a guess about someone else's
   configuration language.
2. **A `*chkpt.it_*` glob is a guess that already lost.** It matches Carpet's
   `standing.chkpt.it_100.file_0.h5` but not CarpetX/openPMD's
   `checkpoint.chkpt.it00001888.bp5`. Widening the pattern only moves the guess;
   the next driver names them something else again. (Note the file **format** was
   never the obstacle: a BP5 checkpoint is a *directory*, but recursive
   hard-linking — `cp -al` semantics — handles that fine. Format is a red
   herring; **location** is the blocker.)
3. **When the parfile is written sensibly, there is nothing to do.** A shared
   checkpoint dir outside the restarts plus `IO::recover = "autoprobe"` — e.g.
   `IO::checkpoint_dir = "../checkpoints_$parfile"`, which resolves one level
   above the restart dir to a single `<SimName>/checkpoints_<par>/` — gives
   continuity across restarts for free: Cactus finds the newest checkpoint
   itself, with no copying, no per-restart duplication, and no scan. This is
   strictly better than linking N generations forward, and it is what the
   reference parfile does.

The `--resume-from` and `--no-recover` flags go with it: neither could reach
`IO::recover`, so neither did what its name promised.

**Consequences accepted — including one real loss.** The convention simfactory
served — a parfile that leaves checkpoints **inside** the restart (no `../`, so
they land in `output-%04d/…`) — needs *somebody* to carry them forward, and
cactup no longer will. Such a parfile **silently cold-starts** on resubmit where
simfactory would have continued. The fix is one line in the parfile: point
`checkpoint_dir`/`recover_dir` at a shared directory outside the restarts (item 3
above). This is a deliberate trade: cactup declines to support the inferior
pattern rather than guess at parfile semantics to prop it up. Beyond that, cactup
cannot distinguish a cold start from a continuation and does not try;
`restart.toml` records no recovery lineage and `sim show` displays none; a chain
whose parfile fails to checkpoint before the wall loses that segment's tail
(already the parfile author's responsibility — see the walltime paragraph below).

If cactup ever needs to participate in recovery, the shape is **templating, not
file-moving**: expose a `@CHECKPOINT_DIR@`/`@RECOVER_DIR@` variable that the
parfile consumes, so cactup *owns* the location instead of guessing it — and the
parfile stays the single source of truth. That, not a smarter scan, is the door
left open.

**Walltime is a scheduler reservation only — cactup does not manage Cactus
termination.** cactup's sole walltime responsibility is *reserving* wall with the
scheduler (the `@WALLTIME@` value it puts in the scheduler directive, and, when
chaining, the per-segment wall). It does **not** target, inject, inspect, or
otherwise consider any Cactus runtime termination parameter — `TerminationTrigger`
is out of cactup's model entirely. Ensuring a job **checkpoints before its
scheduler wall** (so a chained successor has something to recover from) is the
**parfile author's responsibility**: their parfile configures whatever
termination/checkpoint-on-terminate behavior they want. A parfile that runs to
the wall with no checkpoint will simply lose that segment's tail — cactup does
not, and by design cannot, prevent that.

**Two walltimes, one buffer (a computed convenience, still exposed).** cactup
gives the parfile author two values to work with (§6.3): the **hard wall**
`@WALLTIME@` (what the scheduler will kill at) and a **checkpoint hint**
`@CHECKPOINT_WALLTIME@` = hard wall − buffer (a suggested moment to checkpoint
and wind down with margin to spare). A typical parfile ties the hard wall to a
safety termination and the checkpoint hint to its walltime-based
checkpoint/termination trigger, so it checkpoints comfortably before the kill.
Both are just numbers cactup hands to the substitution engine; **cactup still
sets no Cactus parameter itself**, and an author may ignore either variable. The
**buffer** defaults to `max(reserved-walltime / 24, 10 minutes)` — so a 24-hour
reservation yields ~1 h of margin and a 2-hour reservation the 10-minute floor —
and is overridable per invocation with `--checkpt-buffer <walltime>` (canonical
format, §8.5). The chosen buffer is recorded in `restart.toml` (§9.3). Note this
changes nothing about what cactup reserves: the scheduler always gets the full
hard wall; the buffer only shifts the *hint* variable.

The key cactup divergence from simfactory is the **CLI**: simfactory exposed a
thicket of manual knobs (`--recover`, `--restart-id`, `--from-restart-id`,
explicit pre-submit chaining). cactup hides all of that behind sensible
defaults. The user thinks in terms of "submit this simulation" / "submit it
again to extend it", not restart bookkeeping.

**Default behavior (no restart flags):**

1. **Next restart on resubmit.** `cactup sim submit <sim>` (or `sim run`) on a
   simulation that already has restarts allocates the next `output-%04d` and runs
   it; the first submit of a fresh simulation starts from `output-0000`. Whether
   that run continues from a checkpoint or starts from scratch is decided by the
   parfile + Cactus (above), never by cactup — so there is no "is this a fresh run
   or a continuation?" decision for the user to make on the cactup CLI, because
   cactup is not the one making it.
2. **Automatic walltime chaining.** If the requested total `--wall-time` (in
   seconds, §8.5) exceeds the effective per-job walltime ceiling (§4.2), cactup
   transparently pre-submits `ceil(total-walltime / ceiling)` chained restarts,
   each scheduler-dependent on the previous job and each *reserving* the ceiling
   as its scheduler wall (§8.3). The user asks for "100 hours" on a 24-hour-max
   queue; cactup figures out it needs 5 chained jobs. No manual chaining command
   exists. Continuity across segments is the **parfile's** doing, not cactup's:
   each segment picks up the newest checkpoint in the shared recovery dir because
   its parfile says so (above). Whether a segment actually checkpoints before its
   wall so the next has something to continue from is likewise the parfile
   author's responsibility — cactup only reserves the wall.

   **No-op tail jobs after early completion (accepted).** The chain is a fixed
   set of dependency-gated jobs sized from `--wall-time`. If the simulation reaches
   its termination condition partway through (say segment 2 of 5), the remaining
   pre-submitted segments still launch when their scheduler dependency clears; each
   starts Cactus, which recovers the final checkpoint, sees the run already
   terminated, and exits quickly. cactup does **not** cancel the tail — doing so would require it to
   inspect Cactus termination state, which it deliberately does not model
   (see the walltime paragraph above). These tail jobs are harmless (no data
   change) but do consume a queue slot and startup each. **Sizing the chain
   sensibly by passing a reasonable `--wall-time` is the simulation runner's
   responsibility**; over-requesting simply yields a few no-op tail jobs.

**Minimal manual knobs (escape hatches only):**

| Flag | On | Effect |
|------|-----|--------|
| `--restart-id N` | run (with `--sim-dir`) | **Locator, not a recovery knob.** Load and run exactly this `output-%04d`. This is the submit-script's own re-invocation on the compute node (§8.3.1) and nothing else: it is meaningless without `--sim-dir` and the two are required together. |
| `--checkpt-buffer W` | submit, run | Override the checkpoint buffer (default `max(reserved-walltime/24, 10 min)`) that sets the `@CHECKPOINT_WALLTIME@` hint = hard wall − buffer (§8.8 above). Affects only the exposed hint variables; cactup still reserves the full hard wall and injects nothing into Cactus. |

That's the entire manual surface — two flags, neither of which touches recovery.
simfactory's `--recover`, `--from-restart-id`, and cactup's own short-lived
`--resume-from` all have **no** equivalent: recovery is not cactup's decision to
make (above), so there is no knob to expose. There is no user-facing chaining
flag either; internally cactup still tracks `chained-job-id` in `restart.toml`
(§9.3) to wire up scheduler dependencies — computed, not asked for.

### 8.9 `sim export`: `.sim` files

```
cactup sim export <sim> [file] [-f] [-y] [--name N] [--summary S] [--description D]
                  [--author A]… [--license SPDX] [--local]
```

Writes a simulation as a `.sim` file (default `<sim>.sim`): the Cactup
ecosystem's portable record of a parfile plus the exact sources and build it
ran on, the unit the Cactarium registry stores and `cactup import` consumes.
The format belongs to the shared `cactup-ecosystem-common` crate
(`sim::SimFile`): TOML, strict, generation-versioned (`format`), with the
thornlist and the parfile carried **verbatim** and the pins in a per-repo
table beside them.

Everything comes from what the simulation froze at create (§8.2 step 6), never
from the installation as it is now: the **source** thornlist snapshot (which
must be a CRL list; its `!INCLUDE`s are spliced in by the parser's own
splicer, `crl::splice_includes`, resolved against the directory of the list the
config recorded — and `sim pack` against the given list's — so a `.sim`
carries the whole list), and the config record,
whose `sources` map gives each git repo's pin — the commit the binary was
built from. A simulation created before the record was frozen falls back to
the config's own record only while that still describes the same `build-id`.

- **Pins.** One `[[repo]]` per repo the list names (keyed by the derived repo
  name, not per section), `ref` = `!REPO_BRANCH` as a label. A download that
  is the only file of its repo gets a `sha256`: the list's
  `!CHECKSUM_SHA256`, else the hash the build froze. Every download's hash is
  recorded in `fetch-state.toml` when it is fetched (`downloads`, by its path
  under the installation), and `prepare` copies the hashes of the list's
  single-file downloads into the config record (`downloads`, beside
  `sources`), so a later refetch cannot change what a simulation of that
  build records. A config built before hashes were recorded has none to
  give: export leaves such a download unpinned, rather than hash a file the
  binary may not have been built from, and refuses it unless `--local`
  ("rebuild config X to pin it"): there is nothing Cactarium could review.
  Any other component is listed unpinned.
- **`--local`** is the one way past every refusal below (decision 3 of the
  dependency plan, November 2026; `--allow-dirty` and `--allow-unpushed`
  were removed with no shim). It needs no marker in the file: Cactarium
  refuses exactly the files that needed it. Without it, every refusal of
  every kind is collected into one error, a line each with its own fix,
  ending "Pass --local to export for use here only."
- **Dirty sources** (a state string with `+Nmod`, §7.4) are refused —
  no commit reproduces that binary ("commit them and rebuild") — and with
  `--local` marked `dirty`.
- **Unpublished commits** are refused ("push it, then run `cactup inst
  refetch`", which updates the remote-tracking refs): a pin passes
  when cactup's fetch record shows it fetched that very commit, or when it is
  the tip or in the history of a remote-tracking branch or tag in the
  installation's repo — read locally, so a commit pushed since the last fetch,
  or below a shallow boundary, reads as unpublished and errs toward asking.
- **Repos nothing pins** are refused (Max's decision 5, artifacts fully
  specified): a git repo with no commit (`export::unpinned_git`: "the
  build recorded no commit; rebuild config X", or for `pack -I` "not
  fetched by the installation; run `cactup inst refetch`", and for a repo
  the installation's own list lacks, which a plain refetch would not
  fetch, "fetch it with `cactup inst refetch <the packed list>`"), an svn, cvs,
  hg or darcs component, a section downloading several files.
- **Downloads on a private address** (and inputs' URLs) are refused:
  `fetch::anonymous::private_download` resolves the host and refuses when
  any address fails `probe::is_public_address`, as the git probe does; a
  host that does not resolve here passes to Cactarium. Tests' loopback
  servers are listed in `PUBLIC_IN_TESTS`.
- **One line per refused repo, and nothing refused sent.** A repo whose URL
  is refused (offline or by its probe) gets no "unpinned", "no hash" or
  "cannot be pinned" line besides; a download refused offline (its form, a
  private address) is left out of the lookup, as a refused git URL is.
- **`ignore` components** (`!TYPE = ignore`: on this machine only) are
  refused, as the crate's parser lists them (`crl::Thornlist::ignored`,
  crate PR #11; they are never in `components()`).
- **Registered packages and reviewed downloads** (`sim::registered`). One
  `POST /lookup` (crate `api::LookupRequest`, chunked at
  `MAX_LOOKUP_PINS` pins plus downloads, each request validated before it
  is sent) asks about every git pin at a full commit and every download pin
  (by URL and sha256), never about a URL refused offline (it may carry a
  credential); a git remote probed is asked about as the URL it will be
  published as. It runs at the same time as the probes, under one renderer,
  with a line of its own, through the watcher (Ctrl-C fails at once). A git
  pin whose `package` is null is refused ("push it and register it with
  `cactup package init <repo> --publish`, or fork a registered package"),
  unless its probe already refused its URL. A download passes only when its
  `review` is `approved`; null (never submitted) names
  `cactup download submit <url>`, `pending` says it awaits verification and
  review, `rejected` says so; and `verification` refines a pending one
  (crate PR #11): `failed` says "Cactarium could not verify <url>:
  <reason>" with "resubmit it with `cactup download submit <url>`" (a
  resubmission retries the fetch), `fetching` says it is being verified,
  `ok`/`vouched` that it awaits review. No `verification` (an older server)
  keeps the wording above. An `[[input]]` with a `url` and `sha256` goes
  through the same review: its sha256 is known only once `finish` has
  downloaded it, after the questions, so inputs are asked about in a second
  lookup there. A lookup that fails is one line among the refusals
  (`registered::lookup_failed`: the first line of why, the client's own
  "Cannot ask Cactarium …" not wrapped twice), so nothing else refused is
  lost; Ctrl-C in flight is "Interrupted" alone. For `sim pack` without an
  installation (whose `!REPO_COMMIT`s no local check can place), a pin of a
  registered package whose `commit-known` is false is refused.
  `commit-known = false` is not refused (the local published check decides).
- **Pin labels.** Each git pin of a registered package gets
  `RepoPin.cactarium` from the lookup: `owner/pkg@<version>` (a track's
  `@track:X.Y.Z` too) when a version froze the commit, else a bare
  `owner/pkg`; never a `#` stamp (the pin's `commit` names it), never on a
  download, never with `--local` (nothing is asked). The labels are valid
  at format 1, so `SimFile::required_format` (which looks only at the
  `[sim]` stamp and the inputs) is unchanged: a labeled file still writes
  the oldest format that holds it. Export still pins from what was built;
  the lookup only labels and refuses.
- **Shareable URLs** (`sim::shareable`; export and pack alike). A `.sim`
  leaves the machine, so every repo URL in it must be one anybody can fetch
  and nothing in it may carry credentials. The shared crate decides
  (`url`, `probe`), the same code that Cactarium runs, so the two refuse
  exactly the same URLs.
  - *Every component's URL* is judged, once per URL string, not once per
    repo name (two sections may share one). A quoted URL is refused for its
    quotes (the parser keeps them, and gix will not fetch such a URL;
    `url::unquote` only shows it cleanly).
  - *Every git remote* goes through `probe::start`: refused by its form
    (`url::shareability`: credentials or a query string, a local path,
    `git://`, which can't be probed and has no encryption, an ssh URL with
    no https equivalent, anything else), or probed with a candidate to
    publish: an https or http remote itself, an ssh remote's https
    equivalent. The probe (`fetch::anonymous`) is a bare GET of
    `probe::probe_url` with reqwest, not gix (gix consults credential
    helpers even with prompts off): no auth, cookies, netrc or referer, a
    `git/cactup-<version>` user agent, no redirect followed. The host is
    resolved once and every address must pass `probe::is_public_address`
    (else `url::private_address_refusal`); the
    connection is pinned to those addresses (`resolve_to_addrs`), so DNS
    cannot swap one in between (an environment proxy connects on its own,
    and then the pin cannot hold). A host that does not resolve here at all
    is not refused for that: a proxy-only login node resolves nothing
    itself. The check is skipped and the host pinned to no address
    (`resolve_to_addrs(host, &[])`), so reqwest never resolves it
    unchecked: a direct connection fails, said as "dns lookup failed", and
    a proxied one is unaffected (reqwest resolves only the proxy).
    Cactarium vets addresses server-side for what is published there, so
    this side may be lenient. `probe::outcome` turns the response into an
    `Outcome` (Answer, Redirect, Busy, Other), and
    `probe::next_step` decides: publish the candidate, ask once more at a
    redirect to the same repo (GitLab's `.git` form; the candidate is still
    what is published), or refuse (`moved_refusal` for a move on the same
    host, `busy_refusal` for a busy or failing host, 408, 429 or 5xx,
    which says to try again later, else `unanswered_refusal`, in https or
    ssh wording), cactup appending what the probe saw ("answered 401
    Unauthorized") but to a busy refusal, which says its status. A probe
    that got no HTTP response at all (a failed connection, a silence) is
    `url::unreachable_refusal`, its detail built from the error's kind
    ("connection refused", "dns lookup failed", "no answer within N s",
    the probe's own wait), never reqwest's words, which quote the URL:
    nothing was asked, so the repo is not blamed. A refusal names the repo
    without quotes or `.git`, cut at its first `?` or `#` (the parser names
    a repo after its URL's last segment, query and all; `shown_repo`, used
    by every message that shows a repo name, `sim pack`'s tip failures
    with `--local` included), and with its `!URL`'s line when another
    section gives another URL the same name. One request per remote, all
    at once (`ask_all_at`, up to `anonymous::PROBES_AT_ONCE` = 128: a
    silent host holds its worker for the whole window, so a narrower
    fan-out left the remotes behind a few unasked) within one 30 s window,
    each connecting within what is left of it, a progress line each,
    through the watcher (§2.4: Ctrl-C fails at once, "Interrupted"). A
    remote published as another URL (an ssh one) is rewritten in the
    thornlist's `!URL` lines (an import fetches what the thornlist names,
    and the pins are built from it; a `$1`/`$2` template is rewritten as
    one, unless its host is a variable, which the crate's https equivalent
    would lowercase), said on one line ("published as … (was …)"); the
    result is parsed back and must give the same components but for the
    URLs rewritten, so one that no `!URL` line spells out (built from a
    `!DEFINE`) is refused. Tests reach their local servers only through
    `cfg(test)` routes and resolvers (`ROUTES`, `RESOLVES`, `WIRES`,
    `SWAPS`, `fetch::git::ASK_ROUTES`), never a runtime knob or the real
    network.
  - *A non-git component's URL* (a download, svn) is not probed:
    `url::download_shareability` judges it, so a query is fine unless a key
    looks like a credential (`url::is_credential_key`), and ssh-based
    schemes (`svn+ssh`), local paths and schemes other than https, http and
    ftp are refused. A cvs root (no URL) is refused only for a password
    (`:pserver:anonymous@…` is anonymous access): the main one, a CVSNT
    option whose key holds `pass` (`;password=`), or a `;proxy=u:p@host`
    userinfo. The crate percent-decodes a query key before it judges it
    (`%74oken`), and a refusal hides a fragment, which the crate's `Redacted` shows. A
    `!AUTH_URL` is held to
    its type's rule where it is fetched (svn, cvs), and for git, which
    never fetches it, only to carrying no credentials.
  - *The whole thornlist text* that goes into the `.sim`, comments, unused
    `!DEFINE`s and overridden lines included, is searched for credentials:
    a `scheme://` URL that `download_shareability` finds carrying them (the
    userinfo may hold quotes and backticks), an scp-like token that
    `shareability` does, a cvs root with a password. One in what is
    fetched is refused above. One where nothing fetches it is hidden, not
    refused (Max's decision: export reads the frozen
    `cfg/cactup-thornlist.src.th`, which nobody edits, so a refusal could
    not be fixed): its secret becomes `***` in the `.sim`'s copy, one
    yellow line quoting each line as it now reads (a number would be of
    the spliced text, not the user's file). The hidden text is parsed
    back and must give the same components, or the export fails.
    `!ANON_USER`/`!ANON_PASS` hold bare anonymous logins, never a URL, and
    are never refused.
  - *An input's URL* (`--input-url`, or one typed at the prompt) is judged
    as a download's.
  - The whole check, probes, lookup and rewrite included, runs before any
    question is asked. Offline first (URL forms, dirty, unpublished,
    `ignore`, unhashed downloads), then the probes and the lookup at once.
    `sim pack` without an installation, when a repo is unpinned, checks the
    URLs (and the offline content refusals) first, alone, and then asks its
    tips of the rewritten https URLs (never of an ssh URL, with the user's
    keys): a URL refused fails with no tip asked. The lookup follows the
    tips. With every repo pinned, no tip is asked, and it checks everything
    at once like export. Messages show URLs redacted (`url::Redacted`, also behind
    `fetch::git::redacted`; `scrub` hides a URL's userinfo, password and
    query in a lower layer's words, as given, percent-decoded, and as
    `reqwest::Url` re-encodes them). `--local` writes every URL as it is,
    hides nothing and probes nothing.
- **Inputs.** Every required `@KNOB(name)@` in a `.par` that is not a
  standard knob (§5) becomes an `[[input]]`: something the simulation needs
  from outside the source tree. `vars` lists the `@VAR@`s used. Both come
  from the shared crate's parfile lexer (`par::references`), which lexes as
  substitution does — comments (`par::comment_spans`) and `@@` skipped — and
  which Cactarium's review uses too, so the registry flags exactly what
  export declares. A `.py` parfile has neither. An input can be given where
  its file is downloaded (`--input-url KNOB=URL`, else asked on a terminal):
  the file is downloaded once into the inputs directory and its `sha256`
  recorded. An archive is recorded `unpack = true`, unpacked in a scratch
  directory there: `path` is the member the knob's value here ends with
  (else `--input-path KNOB=MEMBER`, else asked), the knob's value minus that
  path is the author's unpack directory, and each text member (up to
  16 MiB) whose copy there differs only on lines naming that directory
  gives whole-line fixups, the directory written `{dir}` (asked about on a
  terminal); any other difference is reported and not recorded. A plain
  file's download is compared with the author's copy and a difference
  said. The absolute-path warning
  looks only outside comments, likewise.
- **Run hints** (`tasks`, `cpus-per-task`, `gpus-per-task`, `walltime`) come
  from the latest restart; machine-shaped settings stay out.
- **Provenance**: exporter version and time, machine, flavor or optionlist,
  build universe, flags, and `machine-disabled` (thorns disabled in the list
  Cactus was handed but not in the source list). The installation's claim
  overrides (`cactup claims`) go into `extra["claims-overrides"]`, their
  canonical keys joined by `; ` (export and `pack -I`): informational, since
  an import never resolves dependencies.
- **Descriptive fields** default to the simulation's name, the parfile's
  leading comment block (its first line as the summary), the git `user.name`,
  and the `default-license` knob; on a terminal each one a flag did not give
  is asked for, prefilled (`-y` takes them all). Absolute paths in parfile
  values are warned about, suggesting a knob input instead.

A file with every repo pinned and nothing dirty or untracked is **fully
specified**; only such a file can be published, and export says so when its
output is not.

`cactup sim pack <file.th> <file.par> [file]` makes a `.sim` for whoever has
only a thornlist and a parfile, with the same descriptive fields and checks.
With `-I <installation>`, each repo is pinned to what that installation has
checked out (its live HEAD and source state, checked like an export's; a
checkout of a different repo than the list names is left unpinned, with a
note), and each single download by the hash its fetch record keeps, or,
fetched before hashes were recorded, by hashing the installed file (pack
pins the installation as it is now).
Without, each is pinned to the commit its branch or tag names on the
remote today (`git ls-remote`, no fetch), and the output says so; a remote
that cannot be asked fails the whole pack, and a repo the list already pins
keeps its pin. Either way a download the list gives a `!CHECKSUM_SHA256`
keeps it, and without `-I` that is the only way one is pinned. A packed file has no run hints and no build provenance.

**`--trim`** (export, and pack with `-I`) cuts the thornlist down to what the
parfile needs: the thorns its `ActiveThorns` statements name (every statement,
the key case-insensitive, names compared case-insensitively), closed under
their `.ccl` facts as the shared crate's CCL scanner reads them from the
installed tree (only **built** thorns take part: a checkout-only thorn —
written on its `!CHECKOUT` line, the Einstein Toolkit's idiom for "fetch, do
not build", since Cactus's ThornList reader skips `!` lines; the parser's
`Component::fetch_only` — can neither be activated nor meet a requirement,
and a trim leaves it exactly as it is) — every provider of a `REQUIRES`d capability (which one a build
settles on is not ours to guess), `REQUIRES THORNS`, and the implementers of
an `INHERITS`/`FRIEND` implementation or providers of a `REQUIRES FUNCTION`
only when no kept thorn already offers it, and every provider of a header a
kept thorn includes outside any conditional (§7.5's closure check; sources are
read only for a thorn using a header some listed thorn provides). The trimmed
list then passes the closure check like any other. The flesh and every component that
is not an arrangement thorn stay, as does a thorn whose `interface.ccl` cannot
be read (missing, not a regular file, or over the crate's size limit). Bytes
that are no UTF-8 (a Latin-1 comment) do not make a file unreadable: they are
replaced, as the crate reads them, so such a thorn's requirements are followed
and, if nothing needs it, it is trimmed (before November 2026 it was kept). A trimmed thorn is not deleted: it moves out of its `!CHECKOUT` into
a `#DISABLED Arrangement/Thorn` line, so it is neither fetched nor built but
stays one edit from coming back. Every kept checkout keeps its place — inline
on the `!CHECKOUT` line (checkout-only) or on a line of its own (built) — and
the result is parsed back and must name exactly the kept checkouts, each still
built or checkout-only as it was, and the pins follow the trimmed list. A thorn the
parfile activates that the list lacks is an error; a `.py` parfile cannot be
trimmed.

`cactup install --simfile <file.sim>` makes an installation of exactly the
sources a `.sim` records: its live and pristine thornlists (§3.2) are the
file's thornlist pinned by `!REPO_COMMIT` to every commit it records and by
`!CHECKSUM_SHA256` to every download hash, so the ordinary fetch checks each
repo out at its pin, refuses a download that is not the recorded file, and a
later refetch never moves either. The file's `root` must match the list's `!DEFINE ROOT`; the alias defaults
to the file's name. It says which repos the file leaves unpinned (they follow
their branch), which were dirty at export (their edits are not in the file),
and which downloads it cannot check (a recorded hash for a repo the list
downloads several files from names none of them), and it names the knob
inputs the parfile needs. A Cactarium stack release is pinned the same way. The DB records the file as a third
kind of install-time provenance, `simfile`, beside `release` and `thornlist`;
`show`, `list` and `config show` name it.

`cactup import <file.sim>` reproduces a `.sim` in one step: `install
--simfile` under the file's name (or `--alias`), `cactup build` of a config of
that name — in the foreground, or, on a machine that queues builds, submitted
with the plain `submit` and followed (`build submit --follow`, §7.9), with
`--flavor` and `-j`/`--make-jobs` passed to it: the job is named at once, a
line shows its state and the time waited until the build's output starts,
and the output then streams as a foreground build's does. Never through
`blocking-submit`, which can hold back even the job id until the job ends,
leaving an import silent for the whole queue wait. Ctrl-C detaches, leaving
the job running, and the import fails "interrupted"; running the same
command again once the build is over finishes it —
then `sim create` from the file's parfile, and with
`--submit`/`--run` the simulation started. `import` takes every flag of the
groups `sim submit` and `sim run` start with — the TOPOLOGY flags (§8.5), the
universe flags (§4.8) and the start flags `--force-queue`, `--ignore-machine`,
`--checkpt-buffer` — by flattening those same groups, so the two cannot drift,
and passes them through to the command it starts; the file's run hints fill
in tasks, CPUs and GPUs per task and wall time where those flags give none.
`-a` is `--alias` in `import`, as in `install`, so there the allocation is
`--allocation` only. A `.sim` suggests no node count (nodes are machine
shaped): `-n` passes one through, and without it the started command derives
it from the tasks (§8.5). Without either flag it prints the submit command,
with the same flags. The parfile's knob inputs are settled **first**, before anything
long runs: `--input KNOB=VALUE`, else a download of the input's URL into
`<inputs>/<sha256>/<file name>` (shared by every simulation needing
the same bytes; checked against the recorded hash, and said so when there is
none), else a prompt offering the user's global value. `<inputs>` is the
`inputs-home` path (§4.2: the knob, else the machine's `[paths]` value, else
`~/.cactup/inputs`).

An **archive input** (`.sim` format 2: `unpack = true`, with `url` and the
archive's `sha256` required, an optional `path` and `[[input.fixup]]`s; the
shared crate validates all of it, so Cactarium and cactup agree) is
unpacked into `<inputs>/unpacked/<key>/`, `<key>` a digest of the archive's
hash and its fixups in order, so two files that edit the same archive
differently never share a tree. The archive is downloaded beside it,
verified before the first byte is unpacked, unpacked into a `.unpacking-*`
directory, its fixups applied (each `replace`, literal, must occur at least
once; `{dir}` in `with` is the tree's final absolute path), `path` checked to
exist, and the whole renamed into place, the download then removed: an
interrupted import leaves no tree a later one would trust, and a finished
tree is reused at once. The knob gets `<tree>/<path>`, or the tree itself.
Kinds go by the URL's extension: `.tar`, `.tar.gz`/`.tgz`, `.tar.xz`/`.txz`,
`.zip` (deflate), every decoder pure Rust (D13). Unpacking refuses an entry
with an absolute or `..` path or a backslash, a hard link to anything but a
regular file already unpacked, a device or FIFO, and any write through a
non-directory an earlier entry made; file modes keep only their permission
bits. Symlinks are made **last**, after every file and directory, so nothing
is ever written through one; each is then checked where it really resolves,
through any link before it, to stay inside the tree (a dangling one through
its deepest existing ancestor, with no `..` past it) — a lexical check alone
is fooled by a chain of links (`x -> .`, `y -> x/x/../..`). A fixup's file,
the `path` and a hard link's source are reached through no link at all, and
a fixup writes a new file renamed over the old (so a read-only member can be
edited, its mode kept). It stops past 1,000,000 entries or
`max(4 GiB, 32 × the archive)` bytes, a 4 KiB link target, or an `.xz`
stream asking for over 1 GiB of memory, and polls the interrupt flag per
entry and per MiB. A finished tree carries a marker; one without it, or
without its `path` (a scratch purge removes files, not directories), is
unpacked again. A download the server says is over 1 GiB (HEAD,
`Content-Length`) is asked about on a terminal, taken with `-y`, and refused
otherwise. The error names `-y`, or on `sim create`, `sim run`, and `sim submit`,
which have none, a terminal. The GET then stops past what was announced, or past
1 GiB when the server would not say (unless `-y`). The archive's hash is computed
with progress. `cactup cache inputs` lists the inputs directory, what an
interrupted import left included (`--clear` empties it). The values become the
simulation's own knobs (§5.1) — a global knob is never changed — and an input
left to an existing global knob records nothing. An input with no value at all
fails the import before the install. The chained steps are parsed from
ordinary command lines, so each gets exactly the defaults the typed command
would; all network I/O happens here, never on a compute node (D11).

An installation that already has the file's code is used instead of a second
copy of the same tree: no install, straight to the build. "Has the code"
means every thorn the file's thornlist builds is in the installation's live
thornlist, built, from the same repository (normalized URL), and every repo
the file pins is checked out at that commit with no uncommitted changes;
extra thorns do not matter, since the parfile activates none of them. With
`-I` that installation must match, or the import stops naming each
difference; without, cactup looks for one: first each installation's last
fetch record (`fetch-state.toml`) must name every pinned commit, and only
those are probed on disk, the active installation first. `--new-installation`
skips the search.

`--in-place` imports into an existing installation instead: the one named by
`-I`, else the active one. One that has the file's code is used as it is;
any other is refetched (§3.2) from the file's thornlist, pinned as `install
--simfile` pins it and written to `<installation>/imports/<thornlist name>`,
with `--replace-thornlist` (a hand-edited live list is kept in a snapshot, as
a refetch keeps it) but never over local changes: the packages that `cactup
add` put on it are composed onto the new base as usual, a repo with
uncommitted changes is skipped, and the import then stops, naming each
difference that remains and the refetch with `--overwrite-modified` that
would remove it (a checkout from elsewhere is a package added with `cactup
add` standing in for one of the file's repos: the message names `cactup
remove` instead). The DB's `current_thornlist` names the written list and
`current_release` is cleared; the install-time provenance is untouched. The
live list becomes the file's thornlist plus the added packages, so every
other config built from it loses the thorns that the file does not name at
its next build: the live list is replaced, not merged, because thorns the
file never had could change the simulation's own config. The user docs and
the help say so. It conflicts with `--new-installation`, `--alias`,
`--install-prefix` and `--no-symlink`. The "already exists" refusal for the
default alias names `-I <alias> --in-place`, since `--in-place` alone takes
the active installation.

**The summary.** Whatever happens, `import` ends with what it changed, one
line per step done: the installation (installed at its path, refetched to
the commits pinned by the file, or used as it was; an install or a refetch
that stopped part way, or a refetch that left differences, is listed as
such, since it may have changed the tree), the config (built, or already
built: its `build-id` unchanged), the simulation (created at its directory,
or used as it was), the start (each restart made, with its job, or run in
the foreground, or not started), and the knobs set during the import (the
install's questions). A finished import ends with the submit command when
nothing was started. A failed one says at which step it stopped and lists
what it did before that ("Nothing was changed." when nothing). Its error
follows, and ends with the way on: the submit or run command again when
the start failed; `--sim` or `--config` when the simulation or the config
of that name cannot be used; else, when it stopped while fetching the
sources, building or creating the simulation after something was done, the
import again once the cause is fixed: the same command, or with `-I <alias>`
when the same command would not find the installation that it made
(`--new-installation`, or a file with no commit pins).

**The config is checked.** After the build, the config must have the
file's code (`config_differences`, as for a `.sim` given to `sim submit`):
a config of that name built earlier from a thornlist of its own is rebuilt
from that list, which may lack the file's thorns. A mismatch stops the
import before the simulation is made.

**Run again.** The same import, run again after one that stopped, goes on
from where that one stopped: it finds the installation that it made (it has
the file's code), builds the config unless it is built already, and uses the
simulation that it created while that has never started (the same parfile,
for the same build of the same config), setting the inputs given now. A
simulation of that name that cannot be used (started, made from another
parfile or for another config, or older than the config's build) stops it,
naming why; `--sim` names a new one.

`cactup sim unpack <file.sim> [--dir D] [-f]` goes the other way, for whoever
works with loose files: it writes the thornlist and the parfile under the
names they carried, the thornlist with every pinned repo pinned by
`!REPO_COMMIT` or `!CHECKSUM_SHA256` (`crl::pin_text` in the shared crate: a section from one repo gains the
directive, replacing any it had; a section spanning repos through `$1`/`$2` in its `!URL` is split
into one copy per repo; everything else stays byte for byte, and the result
is parsed back to prove it names the same checkouts with exactly those pins).
It names the repos left unpinned and the knob inputs the parfile needs.

### 8.10 The Cactarium registry

Cactarium (a registry of thorn packages, stacks and `.sim` files) is
reached over its HTTP API, whose request and response shapes are the shared
crate's `api` module — the structs the server itself serves — so the two
sides cannot drift apart silently. `src/cactarium.rs` is only transport:

- **Where:** `CACTARIUM_URL`, else the `cactarium-url` knob, else
  `https://cactarium.cct.lsu.edu`.
- **Generations:** every request says the API generation cactup speaks; an
  answer from a newer generation is refused with "run `cactup update`".
- **Errors:** an error body's `message` is printed as the server wrote it.
- **Kinds:** every `/resolve` says the kind of entry the command wants
  (`kind=package` from `add`, `stack` from install and refetch, `sim` from
  import), so a registry that knows the parameter refuses another kind
  saying so (`owner/name is a sim, not a package`) before reading the rest of
  the reference. An older one ignores it, and the client still checks
  `Resolved::kind`.
- **Tokens:** `cactup login [--token T]` stores one per registry in
  `~/.cactup/credentials`, written owner-only; `CACTARIUM_TOKEN` overrides.
  Never a knob: knob values are frozen into every restart's metadata (§5.1),
  and a token there would travel with every simulation.

What uses it, all on the login node (D11):

- `cactup install owner/stack[@range|version|head|master]` — a `/` tells a
  stack from a manifest release. A range resolves once (`/resolve`) to an
  exact release; its frozen thornlist is pinned (`crl::pin_text`) and installed
  like `--simfile`, and the DB records the release as `stack` provenance.
  `@head`/`@master` are installed unpinned, and said not to be reproducible.
  A tip of a stack not trusted by Cactarium (`x-cactarium-untrusted:
  true`, or no such header on a tip at all: the check fails closed; the
  server may instead refuse such tips with a 403, whose message is printed
  as is) is code nobody reviewed: cactup says so loudly and takes it only on
  `yes` typed at the terminal (stdin and stderr both terminals; the prompt
  reads on a thread of its own, so the first Ctrl-C stops it), or with the
  global `--risky-allow-untrusted-artifacts`, which still prints the
  warning; without the flag, and with no terminal or under `--yes` or
  `--no-prompt`, it refuses. Install and
  `refetch --release` reach stack tips through
  `cactarium::stack_release_text`, `add` reaches package tips through the
  same `confirm_untrusted`. A release is frozen, so nothing is resolved;
  after a stack install (after its symlink and `cactup use` lines), and
  after a refetch to a stack that wrote its list with no fetch failure (its
  last output), `claims::warn_problems` runs `claims check`'s check over the
  result and prints each problem as a yellow warning ending in its way past
  (`cactup add --upgrade <pkg>`, a `cactup claims override …`), plus what it
  could not check. It is bounded: each request 15 s (`with_timeout`), the
  whole check 20 s of wall clock (it runs on a thread; at the deadline or a
  Ctrl-C a stop flag, `Client::stopped_by`, ends its requests at once, and
  it says "did not answer in time" or "interrupted"), and base packages at
  commits no version froze are not read (`PresentOptions::no_unreleased_reads`;
  they go on the "Not checked" line). Neither problems nor a check that did
  not run fail the command, each said in one line. A Ctrl-C that arrives
  while it runs ends the check only: it records that it took the interrupt
  (`claims::interrupt_taken_by_warnings`), and `main` then does not turn the
  finished command's Ok into "Interrupted". The flag itself stays set, and
  a Ctrl-C from before the check began is not taken.
- `cactup import owner/name[/sim][@range|=X.Y.Z]` downloads the published sim
  (versions are semver, like packages and stacks; the newest matching, or
  the newest at all) to `~/.cactup/simfiles/<owner>/<name>/<X.Y.Z>.sim`,
  checked against the registry's `x-sha256`, then imports it as a file. It is
  downloaded whenever the registry answers, a cached copy of the version
  notwithstanding: an admin's reread of a moved tag changes a version's file,
  and a copy kept by version alone would be imported stale for good. A copy
  that changed is said (yellow); the cached copy stands in only when the
  registry or the download cannot be reached. An
  entry holding several sims (`[sim.files]`, manifest format 2) names each:
  `owner/name/sim` goes to `/resolve` as is, which answers with the newest
  version in range that has the sim (and `newer-without-sim` when a newer one
  in range dropped it: cactup warns and goes on); the download takes
  `?sim=<sim>`; the copy is cached at
  `simfiles/<owner>/<name>/<sim>/<X.Y.Z>.sim` (`import::simfile_cache_path`;
  a sim name starts with a letter, so it never meets a version's file); and
  the file's stamp (`owner/name/sim@X.Y.Z`, `.sim` format 4) must name that
  sim, checked with the hash before anything is written to the cache. Only
  one version written out in full (`@=X.Y.Z` or `@X.Y.Z`; `TrackedReq::is_exact`)
  is exact; `@^X.Y.Z` and the like are ranges. Cache paths are made only of
  parsed versions, in their canonical form. A bare `owner/name` of such an entry is refused by the server, listing
  its sims, and that message is printed. A registry from before multi-sim
  entries (it reads the third segment as a thorn: it refuses a sim name that
  is no thorn name, or answers without `sim`) is refused, saying so. It
  resolves even an exact version, which is how a yank is told; an exact
  version already downloaded still imports when the registry cannot be
  reached, its yank status unknown. A sim published by Cactarium from its
  repository (`cactarium-sim.toml`) may have `repo-file` inputs (`.sim`
  format 3): files of that repository, fetched at the version's commit (by
  id, at depth 1) from the URL and commit `/resolve` gives for the file's
  `cactarium` stamp, kept at `<inputs>/repo/<commit>/<path>` or unpacked like
  a download (the tree keyed by `repo:<commit>:<path>` and the fixups).
- **Yanked versions.** A range never chooses a yanked version, so one cactup
  gets was asked for exactly: `add`, stack installs and refetches, and sim
  imports warn with the reason and go on (yanked is "not by default", not
  "gone"). `inst show` asks whether the installation's stack release (the
  one a refetch last took it to, else the installed one, never after a
  refetch elsewhere) or any added package version is yanked now, in
  parallel, with progress and a 5 s limit per request, and only when there
  is something to ask about; a registry it cannot reach gets one dim note.
- `cactup sim publish <file.sim> <owner/name> [--version X.Y.Z]` uploads a
  fully specified file (anything else is refused locally, naming what is
  unspecified) as that version, else the next major version. Before the
  upload it runs export's checks (§8.9, `sim::registered::check_publish`):
  offline first, sharing export's code (`classify` on the file's thornlist,
  each pin's URL by `probe::start` or the download rule,
  `export::content_problems` and `unpinned_git`, private input downloads,
  dirty pins, untracked thorns), and nothing is sent while any is refused;
  then the token (`token_for`, so a user without one is not kept waiting);
  then one lookup of every git pin, download pin and input download. Every
  problem is a line of one error, with nothing uploaded. The registry
  says whether it is public or pending review. A pending release (new releases of a public entry wait for an
  admin unless the entry, its owner or the publisher is trusted) is not
  served, listed or resolved until approved, and cactup says so.
- `cactup download submit <url> [--note TEXT]` (`commands::download`)
  submits a download for review (`POST /downloads`, bearer token, crate
  `api::DownloadSubmission`): the URL is refused first if it carries
  credentials or is no download URL (`url::download_shareability`), the
  token is looked up before anything is downloaded, then the file is
  streamed through a sha256 (`fetch::download::download_to` into a hashing
  writer, nothing written to disk) on a thread of its own with a line of
  progress in bytes, so Ctrl-C ends the wait at once even on a silent
  server. The answer is printed in terse lines: "Submitted it to … for
  review." or, for a 409 (`api::DownloadConflict`, no error), "Already
  submitted."; then where the download stands, from one lookup of it
  (`DownloadInfo::verification`, `reason`; `registered::download_status`):
  being verified, verified and awaiting review, approved, rejected, or "could
  not verify it: <reason>" with "Submitting it again retries the check." A
  server that says nothing of its check (no `verification`) gets the old
  lines: the review, and the 409's message when it says more than "already
  submitted". A server without the route is an older Cactarium.
- In a shared `.sim` (§8.9), a repo of another kind than git that nothing
  pins (svn, cvs, hg, darcs; one section downloading several files) is
  refused too, since artifacts must be fully specified (Max's decision 5).
- `cactup stack publish <cactarium-stack.toml> <owner/name> --version V
  [--thornlist F]` cuts a release from a stack definition (a recipe, or a flat
  list with `--thornlist`); the registry resolves and freezes it, and refuses
  a version that exists — releases never change.
- **Unreviewed releases** (`--risky-allow-untrusted-artifacts`, second meaning,
  §8.12). Under the flag every request of `add`, `remove`, `claims`, `import`,
  `install` and `inst refetch` (all through `Client::for_command`, which
  `Client::exchange` honors in the one place a request leaves) carries
  `x-cactarium-include-unreviewed: true` and, unless the request has an
  `Authorization` of its own, the stored token (`CACTARIUM_TOKEN`, else
  `cactup login`'s), whether or not the user is an admin; the server decides
  what the header gets (an admin's token: releases awaiting review, and entries
  awaiting their first review; anyone else: releases awaiting review of public
  entries when the site's untrusted-tips setting is `allow`). An answer that
  serves anything unreviewed has `x-cactarium-unreviewed: true`, and cactup
  warns once per release (`warn_unreviewed`; the flag is the confirmation). A
  release with `review = pending` is printed in red by a plan. Without the
  flag no request carries the header or the token, a client drops pending
  releases from version lists and batch reads, treats a pending single read as
  absent, and refuses a `/resolve` or stack answer that awaits review. Export,
  publish, `download submit`, `login`, `refresh` and `inst show` never send the
  header, so a shared `.sim` rests on reviewed releases. A sim awaiting review
  downloads to `<v>.unreviewed.sim` (`import::simfile_cache_path`), which the
  offline fallback never reads, and a failed download of one fails instead of
  falling back to an older copy; `download_sim` fails when the download says
  unreviewed where `/resolve` did not. Nothing reads an `.unreviewed.sim` after
  the import that downloaded it, so it is kept exactly while an installation's
  provenance (`simfile` in the database) names it: every sim download that
  works sweeps the cache (`import::sweep_unreviewed`) and deletes each one named
  by no installation, other than the one just downloaded, once it is older than
  7 days by the fileserver's clock (an import between its download and the
  installation that records it keeps its copy). Silent and best effort.
- The dependency endpoints (`/lookup`, `/providers`, `POST /packages/read`,
  `/whoami`, `POST /repos`) and what `add`, `remove`, `claims`, `package init`
  and `stack init` do with them are §8.12.
- `cactup refresh <owner/name>` has the registry check a package's (or a
  repo-kept stack's) repository for new release tags now, instead of at its
  next poll, and says how many versions it found and how many of the entry's
  versions await review (`Refreshed::awaiting_review`; those are not served
  yet).
- `cactup inst refetch --release owner/stack` with no version, on an
  installation of a release of that stack from a track, means the newest
  release **on that track** (`owner/stack@track`), never a jump to the default
  track; the track is read from the release a refetch last moved it to, else
  the installed one.

A 401 adds "run `cactup login`" to the server's message. Every artifact has a
**contact** (where to go for help: an `https://` URL or `mailto:`, the repo
when none is declared). `sim export`/`pack` take `--contact` (default: the
`default-contact` knob); `add` records a package's resolved contact, `inst
show` prints it beside each added package, and the base stack's (the
`x-cactarium-contact` header of the release served, recorded in the DB as
`stack-contact` at install and on every refetch, cleared when a refetch moves
off a stack), and after a failed build whose
error lines name an added thorn (its `…/Arrangement/Thorn/` source path or
`…/build/Thorn/` directory, in the last 64 KiB of the attempt's output),
cactup says which package the thorn came from and where to report it.

### 8.11 `cactup add`: Cactarium packages on top of a base

`cactup add owner/name[/Thorn][@version|@track:range]… [--replace] [-f]
[--upgrade] [--upgrade-all] [--no-deps] [--ignore-claim C]… [-y] [--dry-run]`
(the last five are §8.12) puts
packages' thorns into the active installation at the commit the registry froze
for each resolved version (a tag is only a label; a moved tag never moves an
install). `owner/name/Thorn` adds one thorn, and several specs of one package
(`owner/pkg/A owner/pkg/B`) add those thorns in one go; naming the package
whole anywhere adds all of them, and two specs resolving to different versions
of one package are refused. A later add of the same package updates it,
adding named thorns to those already enabled. All the packages are fetched in
one pass and recorded together.

**At a commit.** `owner/name[/Thorn]#<sha>` names only a commit: a full id or
an abbreviation of at least 7 lowercase hex digits, which the registry
resolves against the repository's history (an ambiguous or unknown prefix is
its error). `owner/name@<x>` is read as a version, range or track first, and
as a commit only when it names none of those. When a published version was
frozen at that commit, the registry answers with that version
(`owner/name@X.Y.Z`) and the add is an ordinary one. Otherwise it answers
with the package read at that commit, `owner/name#<full id>`: no tag, and the
registry's trust verdict, which cactup applies as for a branch tip (an
untrusted package is refused or asked about,
`--risky-allow-untrusted-artifacts`). cactup records it at the full id,
pinned by `!REPO_COMMIT` with no `!REPO_BRANCH`; `inst show` and `add` name
it `owner/name at commit <first 12 digits>`, and the yank check skips it (no
version to yank). An answer whose commit does not start with what was asked
for is refused.

**The model.** (§8.12.4 adds `added-for` and `claim-overrides` to this record.)
`installation.toml` records each added package under
`[[added]]` (package, exact version, tag, commit, URL, repo name, the
checkouts with their directories in the repo, and the base repos it
`replaces`). The pristine thornlist (§3.2) stays the **base** — what was
installed, a stack release say — and the live thornlist is always
`compose(base, added)`: the base byte for byte, then one cactup-managed block
(opened by a `# Added by \`cactup add\`` line) of generated sections, each
pinned by `!REPO_COMMIT` with one checkout per line (Cactus reads the list as
its ThornList and skips `!` lines, §7.5). So:

- refetch's hand-edit guard compares the live list against that composition,
  not against the bare base, and an add never reads as a hand edit; `add`
  itself refuses to overwrite real hand edits unless `-f`;
- an explicit refetch source is a new base: the added packages are composed
  onto it before it is planned, fetched and written live — which is how
  `cactup inst refetch --release owner/stack@range` upgrades a stack
  installation and keeps everything added to it;
- only the added repo is fetched by `add`; nothing else in the installation
  moves.

`cactup remove owner/name… [-f] [--no-deps] [-y] [--dry-run]` undoes an add:
the record goes, the live list is recomposed without it, and only the base
repos it replaced are fetched again — back to the base's pins. The package's own
repo stays on disk, unlisted, for `inst refetch --prune` to remove. Which other
packages go with it, and when it is refused, is §8.12: dependents block it,
and packages brought in only for the ones named are swept in the same command.

**Flesh packages.** A package marked `flesh` by Cactarium takes the place
of the base's flesh, keyed on the flesh (every base repo with a component
that checks `Makefile`, `lib` or `src` into the root), whatever its name or
URL. Its `[[added]]` entry records `flesh`, the base flesh's items at the
root when the package was added (`Makefile`, `lib`, `src`, …), and
`replaces` names the base's flesh repos. `compose` drops every component of
those repos and writes one `$ROOT` section checking those items out of the
package's clone (`repos/<its name>`, pinned at its commit), so the root's
links into `repos/` move to that clone. A flesh package needs a clone name
of its own: one named like the base's flesh clone is refused. A plan has at
most one flesh: two named or brought in at once are refused, and a flesh
coming in takes the place of a flesh package already added (its entry goes),
unless a package staying needs the flesh it would displace (`--no-deps` gets
past). `remove` points the links back into the base's flesh clone (fetched
again if it was pruned); a base with no flesh gets the links removed. The
command's last line says every config needs a rebuild, and so does the plan
when it is shown. The flesh used by a build is where the root's `Makefile`
links into `repos/`, and a build whose flesh now comes from a repo absent
from its last build's record rebuilds from scratch (§7.4). A record with a
flesh package is written as schema 4 (§2.5).

**Libraries.** A package can build against a library package (`[package]
library = true` in the registry: no thorns, e.g. et/fuka, which KadathThorn
builds from source), declaring where its checkout goes relative to the
package's own repo root (`into = "src/fuka"`; `ClaimInfo.into` in the API).
`add` resolves every such dependency of the version it adds (its range or
commit, as any spec; a commit no version names gets the same trust check),
checks the target really is a library, and follows the library's own
`into`-dependencies down the chain (a cycle is refused). Each is recorded
under the package (`[[added.libraries]]`: package, version, tag, commit, URL,
the clone it goes `inside`, and `into`; `installation.toml` is written as
schema 2 once some package has libraries, since an older writer would drop
them, and stays schema 2 thereafter (versions are sticky); one that never had
libraries stays schema 1: §2.5) and composed as one whole-repo
section, pinned, with `!CHECKOUT = .` on the `!` line (never a thorn):

```
!TARGET      = Cactus/repos/KadathThorn/src
!TYPE        = git
!URL         = https://bitbucket.org/fukaws/fuka
!REPO_BRANCH = <tag>
!REPO_COMMIT = <commit>
!NAME        = fuka
!CHECKOUT    = .
```

So the library is cloned as any repo, at `repos/<last part of into>`
(fetched, pinned, recorded, refetched and pruned like every other), and
`repos/KadathThorn/src/fuka` is one relative link to it: the arrangement the
Einstein Toolkit's own list makes for FUKA (its `!TARGET` reaches into
`repos/KadathThorn/src/fuka`), with nothing cloned inside another working
tree. The fetch planner recognizes such a section (a `.` checkout whose
target is inside `repos/<clone>`) as a placement and makes it in the link
phase, after the worker pool has joined, a library inside another library
after it. Placing checks, before its first write: `into` is a plain
relative path (no `..`, no root, no `.git`, no part starting with `-`); the
dependent is really checked out (a directory, not a link; its `origin` and
pin), and so is the library's clone; no symlink or non-directory on the way;
nothing the dependent tracks at the path or under it, and no proper prefix of
it tracked as anything but a directory (a submodule's gitlink, a file), in
its index (which must exist) or HEAD's tree; `.git` a plain directory (not a
link, not a `gitdir:` file); nothing at the path but the link itself. The way
is walked by descriptor (`openat` with `O_NOFOLLOW`), and the missing folders
and the link are made relative to those descriptors (`mkdirat`,
`symlinkat`), so the write lands where the checks looked. It then appends
`/<into>` to the dependent's `.git/info/exclude` (`O_APPEND|O_NOFOLLOW`,
never rewritten), so the link is not an untracked file there; if that fails,
the link and the folders it made are taken back. It never overwrites, moves
or deletes anything else. When a list stops placing a library (the package
is removed, its `into` changes, or the base takes the library over), `add`,
`remove` and `refetch` take that placement away after every refusal, just
before fetching: the link, only if it is a symlink whose text is exactly the
one placing writes, and the exclude's comment and path pair (handled as
bytes, rewritten through a temporary in `.git/info` unique to the process
(a dead process's is unlinked first, never followed) and one rename; every
other line kept). A failure
to rewrite the exclude after the link went is a note, never an error that
hides the link's removal. Whatever else is at the path (the dependent's own tracked files, a
folder on the way that became a link) is left, with a note; removing
nothing is always safe. Until a command commits (writes the list that
drops them; it commits as soon as the list is written, before pruning or
the metadata), any way out (an error, a late `?`, an interrupt, a list not
adopted) undoes it: the placements this run created (by its fetch report,
never a link it found there) go, and what it dropped comes back; what cannot be put back is printed with how, moving
aside whatever sits at the path first. Prune counts files at any path still excluded by such a pair as
untracked, so an orphan holding the user's work there is kept, or backed up
under -f. Independently, the link pass refuses any `!TARGET` that resolves
physically outside the installation, its Cactus root, `repos/` and
`arrangements/` (each of which may be a symlink out, to scratch space, when
the user made it: a link whose chain passes through `repos/`, a hop's own
directory included, is a repo's content and is not trusted), and it never makes a link at the Cactus root,
its `arrangements/` or its `repos/` themselves (compared without case). A library whose
repository the base already checks out stays where the base puts it (a
stack's or sim's own list places its libraries). Refused when composing,
names compared without case (a case-insensitive filesystem): two libraries
at one path, or in one directory of a clone (two `.` checkouts at one
`!TARGET` read as one path), and a library clone name another source uses.
`add` also refuses a library clone name already on disk that is not a clone
cactup fetched from that repository (by its fetch record), and the planner
refuses two repos whose names differ only in case. `cactup add
owner/library` on its own is refused with what a library is. A flesh package
named directly is added like any other (above, §8.12).

**Collisions.** A package whose repository the base already has (same derived
name or same normalized URL), or that checks out a thorn the base already
checks out, is refused unless `--replace`, which records the base repos it
stands in for (a plan's `replace` step does the same for a dependency, §8.12). Composition then drops those repos' checkouts of the claimed
thorns from the base by parsed component (the same rewrite `--trim` uses,
without the `#DISABLED` lines), and the composed list must still parse, so two
sources can never silently claim one checkout.

### 8.12 Dependencies

Packages declare **claims** about each other (a dependency, an
incompatibility, a fork), and `cactup add` and `cactup remove` act on them.
This section describes the system as built (decisions 1-10 of the dependency
plan, November 2026); §8.11 is the base under it (`[[added]]`, `compose`,
libraries, flesh), §8.9 the sharing checks, which use the same lookup, §8.10
the registry transport, §2.5 the record formats. Code: `src/deps/` (the
resolver, pure), `src/commands/{add,resolution,claims,package,stack}.rs`
(the commands and the registry reads), `src/sim/registered.rs` (the lookup
refusals of §8.9).

**What Cactarium serves.** Per package, `GET /packages/{o}/{n}/versions`
gives every approved version with its thorns (each with its CCL facts), its
claims and whether it is the flesh. A claim is a `ClaimInfo`: `kind`
(`dependency`, `incompatible-with`, `fork-of`), `target`, `range` or `sha`,
`needs` (thorns of the target), `needed-by` (thorns of the package that need
it; empty means the package as a whole), `alternatives` (an any-of) and
`into` (a library, §8.11). `GET /versions/{commit|head|master}` serves a
package read at a snapshot; a snapshot is no release, and the dependency check
of publication never ran on it. `POST /lookup` maps pins (URL and commit) and
downloads (URL and SHA-256) to packages and review states, `POST
/packages/read` reads many packages at commits in one request (200 items),
`GET /providers` lists the thorns that meet a CCL requirement, and `GET
/whoami`, `POST /repos` and `POST /downloads` serve `package init` and
`download submit`. A 404 or 405 from `/lookup`, `/providers` or the batch route
means an older server only when the answer carries `api-generation`; an
answer without it is not Cactarium's, and the error names the `cactarium-url`
knob. Requests that resolve dependencies (`Client::patient`) wait up to 120 s
for an answer's head; every client request gives way to Ctrl-C within 50 ms.

**The unreviewed flag.** `--risky-allow-untrusted-artifacts` has a second
meaning, described in §8.10 (the header, the token, and which commands follow
the flag). Here it matters in one way: a release with `review = pending` may be
chosen only under it.

#### 8.12.1 The model

The resolver (`deps::resolve`) knows the registry only through the `Facts`
trait (version lists, snapshots at a commit or tip, providers of a
requirement); the commands implement it in parallel, with progress, and print
or confirm what comes back.

- A **package** is `owner/name`, or `local:<name>` for a repo of the base
  thornlist that no registered package is known to be: a pseudo-package, so
  its thorns take part in clashes. The base is mapped to packages by one
  `/lookup` of every repo's URL and commit.
- A **release** is a package at a version, a branch tip or a commit, with its
  thorns, claims, `flesh` and `pending` flags. A **present** package is a
  release plus the thorns enabled and where it comes from: the base, an
  `[[added]]` entry, or the plan. A base repo at a commit that no version froze is
  a **stand-in**: its thorns are read from the clone, its claims from an exact
  read at that commit (`versions/{commit}`), made before the search, in
  batches. What cannot be read stays unknown, and only the decisions that need
  it fail (§8.12.2).
- A **need** is a dependency of a chosen release: target, range or commit,
  thorns, the dependent that wants it. A single-target dependency is a need; an
  any-of is a decision. A library dependency (`into`) is placement, never a
  need (§8.11), and its version constraint still enters the search.
- **Overrides** (§8.12.7) and `--ignore-claim`s are applied to every release as
  it is loaded, before anything else sees its claims.

#### 8.12.2 The resolver

`resolve(specs, present, rules, options, facts)` returns a `Plan` or a typed
`Refusal`. The search is deterministic backtracking with conflict-directed
backjumping over an assignment of a release to each package decided and an
alternative to each any-of decided; everything else (which packages are in
play, needs, takers, enabled thorns, constraints) is derived from the
assignment at each node, so nothing stale survives a change of mind. Every map
is ordered, so the same inputs give the same plan whatever order the server
listed them in.

- **Order of decisions:** present packages something touched, then the
  packages that the plan brings in (named first, each group by id), then any-of
  dependencies (by dependent, then declaration order).
- **Candidates.** A present package that may stay tries its present release
  first; otherwise newest first, approved before awaiting review, never
  `invalid` or `upstream-missing`, yanked only for an exact constraint (an
  installed release is never pushed out for being yanked), and a candidate
  older than the present release after all others. Such a candidate stays a
  candidate, so any constraint that excludes the newer releases (a named `@^1`,
  a dependency's range under `--upgrade`) gives a `downgrade` step. A named spec for an added
  package targets the newest release that fits (a named base package stays put
  unless `--upgrade`, `--upgrade-all` or `--replace`); an unnamed present package is
  fixed unless `--upgrade` (only what the plan touches) or `--upgrade-all`
  (every package starts as a need for its newest fitting release). A named
  spec never moves a base package without `--upgrade`, `--upgrade-all` or
  `--replace`. An upgrade, a replacement or a fork standing in carries the
  present enabled thorns plus the new needs, never the needs alone.
- **Taking a need.** A need is taken by its target when present or named; by a
  package that an override says satisfies it (no version check); by a fork in play
  whose `fork-of` stands in for it (`ForkOf::stands_in_for`: the declared range
  or `#sha` against the upstream's published versions); else the target is
  decided. A `#sha` need goes through the snapshot read; `At::Unknown` (a
  stand-in) satisfies a range with a note.
- **Transitive needs.** Enabling a thorn pushes the dependencies whose
  `needed-by` contains it, and those with an empty `needed-by` when the package
  first enters. `--no-deps` pushes nothing beyond the named specs (libraries
  excepted), and the dependency claims of installed packages stop binding: the
  plan notes each one left unmet ("--no-deps leaves it unmet"). Clashes,
  incompatibilities, forks beside their upstream and the CCL check still
  refuse.
- **Any-of.** An alternative present at a release that fits, else one already
  in play, else the first listed that conflicts with nothing ("conflicts with
  nothing" being "the rest of the search succeeds"). The choice and its rule
  are printed and recorded (`ChoiceRule`: already installed, already in the
  plan, the first listed, the first listed that conflicts with nothing). No
  "fewest packages" rule.
- **Conflicts**, pruned as soon as the packages involved are settled: two
  enabled thorns of one name (case-insensitive) from different packages,
  pseudo-packages included; a fork and its upstream both present (always); a
  chosen release's `incompatible-with` matching another (both directions); two
  fleshes, or a flesh dependency unmet by the installed or planned flesh (or a
  fork standing in); two packages placing one library at incompatible versions
  or paths.
- **CCL check on the delta.** Every hard requirement (`ccl::needs_of`) of every
  newly enabled thorn must be met by the final set, with the registry's facts
  for planned thorns and a local scan for present ones. This covers what
  publication does not: `--no-deps`, ignores, snapshots, base and local thorns.
  An unmet requirement always refuses, whatever the number of providers
  (artifacts are fully specified: decision 5): the refusal names the thorn, the
  requirement and the package that leaves it undeclared, and lists what `GET
  /providers` returns as `cactup add` lines (or says no registered package
  provides it). Cactup never plans an undeclared provider.
- **Flesh.** A flesh dependency unmet is first a need like any other: the
  newest fitting flesh release is planned as a `Replace` of the base's `$ROOT`
  component. A flesh coming in never displaces a present flesh (added or the
  base's) that a staying package needs (`FleshHasDependents`).
- **Pending releases** (§8.10): an approved release is preferred; a pending
  one is taken only when named exactly or when none approved fits, and the
  plan lists each in red ("awaits review").
- **Loading and reads.** Everything that could come into play is loaded before
  the search: every version of every package reachable through any claim from
  the named specs (and from every present package under `--upgrade` and
  `--upgrade-all`), in waves on `par::parallel_map` under one headline, then the
  snapshots those versions name, then the reads a stand-in needs (batches of
  200, waiting out 429s, ending at a 5-minute batch deadline or 30 rounds; what
  is left is read singly). A read during the search is a debug assertion. The
  resolver collects the snapshots of untrusted packages (`#sha` or a tip) that
  the plan chose or placed in `Plan::untrusted`; `add` asks about them (§8.10's
  `confirm_untrusted`) after the plan is confirmed and the yank warnings print,
  before the lock and the fetch.
- **Unread stand-ins.** A branch fails for want of a stand-in's claims only
  when deciding needs them: enabling a thorn of it that is not enabled, a
  dependency naming no thorns that would enable more, or bringing in a package
  that shares a thorn name with it, where being a fork would make it stand in.
  Notes are worked out from the plan and the facts, never from the branches the
  search explored (naming each release not considered and what it needed and Cactarium did not
  read), and a plan with such a note is always shown and
  confirmed. No plan, and a branch failed that way: `Refusal::Unreadable`.
- **Bounds.** A step budget (1,000,000 divided by the present packages plus the named specs plus one, at
  least 2,000 steps) binds before a 30 s wall-time net,
  so the result never depends on the machine. Past either, the refusal is the
  most specific one found, else "no consistent set" listing the live
  constraints with their sources. The search reports every 64 steps, so a long
  one shows progress. Ctrl-C is polled each step.
- **Ways past are checked, never guessed.** A refusal suggests `--upgrade`,
  `--replace` or `--no-deps` only when a search with it, on the facts already
  read, finds a plan (at most three such searches). `--ignore-claim` ways are
  not searched; naming an older version is never suggested. Every message ends
  with its way past (or says which claim to ignore, or the `cactup claims
  override` for good).

#### 8.12.3 Showing and confirming a plan

A plan is one line per step (`add`, `re-add`, `upgrade`, `downgrade`,
`replace`, `keep`) with why: `named`, `needed by max/z4c@1.2.0 (Z4c), ^2026.5`,
`--upgrade-all`, or an any-of choice with its rule (`max/z4c@1.2.0: any of et/carpet,
et/cactuspugh (the first listed)`); then the pending releases,
the flesh-rebuild line, and notes. It is shown and confirmed only when it goes
beyond the packages named (or passed over releases that it could not check); on a
terminal `Proceed? [Y/n]`, without one a refusal naming `--yes` and `--dry-run`.
`--dry-run` shows the plan and changes nothing; `--yes` skips the question.
The plan's steps turn into the `Wanted` entries of §8.11's machinery
(`replaces` for `Replace`), so fetch, compose, links and rollback are as
there, and a refetch, which never looks at claims, keeps what a plan added.

#### 8.12.4 What `installation.toml` records

Beside `[[added]]` (§8.11), `INSTALLATION` (§2.5) carries two top-level maps,
so an older binary's rewrite puts them back (put-back never enters arrays):

```toml
[added-for."et/carpet"]         # one per [[added]] package
requested = false               # named on a command line, or brought in
by = ["max/z4c@1.2.0"]          # dependents that brought it in (informational)
for-commit = "<the [[added]] commit that this entry was written for>"
[[added-for."et/carpet".choices]]   # one per any-of it was chosen for
dependent = "max/z4c"
alternatives = ["et/carpet", "et/cactuspugh"]

[claim-overrides."drop max/foo:incompatible-with:et/bar"]
kind = "drop"                   # drop | add | needs | satisfies
note = "why"                    # drop only, optional
```

- **`added-for`** is additive: it came while the format was at 2, with no
  version of its own, so a record holding only it is written at schema 1. An entry is believed only
  beside an `[[added]]` entry at its `for-commit`: one that is missing (every
  installation written before this work), or whose `for-commit` differs (an
  older binary re-added or upgraded the package), reads as `requested = true`,
  so no orphan sweep ever removes a package that the user may have named. An entry
  without an `[[added]]` entry (an older binary's `remove`) is dropped on the
  next write, and never inherited by a later add. `by` is informational (dependents
  and orphans are always computed from current claims). A choice is keyed by
  the dependent and its alternatives' ids, so it stops matching when the
  dependent's author edits the alternatives; `remove` then takes the first
  present alternative as the holder, which is safe. `add` replaces only the
  entries it writes for a new commit (`format::write_replacing_keys`), and
  `remove` deletes the entries of the packages it removes; every
  other write keeps keys a newer binary put inside an entry. Known gap: an
  older binary that removes a brought-in package and re-adds it by name at the
  same commit leaves an entry that still reads `requested = false`.
- **`claim-overrides`** is keyed by the override's canonical text
  (`Override::key`), which is all there is to it; `kind` repeats the key's first
  word, for a reader. A record that does not read, or whose kind disagrees with
  its key, fails every command that reads the overrides, naming the record (running
  without an override would change what resolution does). It needs a schema of its own: an older binary
  would resolve without overrides, and `remove` could sweep a package that only
  an added dependency holds.
- **Schemas.** 2 `[[added.libraries]]`, 3 `linked-to`, 4 `flesh`, 5
  `claim-overrides`; the matrix and the down-step rules are §2.5's. The shape
  pins are `fixtures/formats/installation/` (`v1`, `v1-noschema`, `v2`, `v2-1`,
  `v3`, `v3-1`, `v4`, `v5`, `current`).
- **`[[added]]` fields of this work.** `flesh`: the base flesh's items at the
  root when the package was added (`Makefile`, `lib`, `src`, …; frozen at that
  time, so a refetch to a base with more items does not pick them up);
  empty means no flesh package. `replaces` names the base's flesh repos too.
  `pending = true` (written only when true): the release awaited review when it
  was added, under `--risky-allow-untrusted-artifacts`. Without the flag
  Cactarium hides that release, so the package goes unread; its reason then
  says it was added from a release awaiting review, served only under the flag,
  and `inst show` marks it "awaited review when added". Additive, no bump: an
  older writer drops it (put-back never enters arrays), losing only that
  explanation.
- **Base extensions.** An `[[added]]` entry that only gives a base clone more
  thorns (it replaces nothing, and the base has that clone under the same name
  from the same repository: `add::base_clone_of`) lives in that clone, at the
  commit at which the base has it: `compose` writes its sections with the
  base's URL, branch and pin, `add` only links its thorns, and a refetch that
  moves the base moves them. In the resolver it merges into the base package;
  in `remove` it is a node of its own, held only by dependencies that need one
  of its thorns, so removing it takes those thorns away and leaves the base.

#### 8.12.5 `cactup remove`

`cactup remove owner/name… [-f] [--no-deps] [-y] [--dry-run]` plans with
`deps::plan_remove` over the current claims of every present package (one
`versions` wave and the base lookup, with progress; never the stored `by`),
with overrides and any-of choices applied.

- **Dependents.** Removal is refused while an added or base package that stays
  depends on one named, naming each dependent and its claim. `--no-deps` gets
  past it: it removes exactly what was named, with no dependents check and no
  sweep, and needs no Cactarium. Without `--no-deps` and without Cactarium,
  `remove` refuses and names `--no-deps`.
- **Orphan sweep.** Packages that were brought in (`requested = false`), never
  named, with no remaining dependent, join the plan as `remove` steps, each with
  its reason ("brought in by max/z4c@1.2.0, no longer needed"), to a fixpoint,
  cycles included. A package that nothing reached before (left by an earlier
  `--no-deps`) counts as named and is never swept. The plan is shown and
  confirmed as in §8.12.3.
- **Returning bases.** A removed package (or orphan) that replaced base repos
  brings them back, and a returning base package holds a claim only if its
  release fits the range or sha and has the needed thorns enabled; what it
  meets is no dependent after the removal, what it does not still refuses
  ("(the base's, after the removal)"). The returning bases are read where the
  base has them (the pin, or the tip of the branch that the restore will put the
  clone on, asked of the remote in one listing; upstream moving between that
  read and the restore is an accepted race). Only the bases of the targets and
  of every added package that the user did not name are read (`deps::may_bring_back`):
  a returning base can take a dependency over, leaving more to sweep, whose
  bases come back in turn, so the sweep repeats until the set going settles. A
  base that cannot be read is said on a "Not checked" line, and every orphan's
  line then says "unless a returning base repo needs it".
- **What cannot be read.** An added package whose release Cactarium cannot give
  hides what it depends on: `remove` refuses beside one (`--no-deps` gets
  past). Base packages with unknown dependencies are normal: one short line.
- **Restoring clones.** A base clone that cactup detached for a replacement goes
  back on a branch, never kept as a user's detached checkout
  (`fetch::branch_to_follow`: the thornlist's `!REPO_BRANCH`, the recorded
  branch if the last fetch was not pinned, the clone's default branch, the
  remote's default asked of the remote, and only then the pinned label). When
  only the remote can tell the branch and it cannot be asked (silent,
  unreachable), `remove` refuses before its prompt and changes nothing: the
  fetch would not go to the label after the confirmation (a silent remote) or
  could not fetch it, and the package would stay added either way. The
  refusal names the repo and the remote's error, says which packages are
  still added, and says to run the command again once the remote answers. A
  refetch still falls back to the label and says so on the clone's line.
  Flesh packages go as §8.11 says; the last line says every config needs a
  rebuild.

#### 8.12.6 `cactup add`

`cactup add` gains `--upgrade`, `--upgrade-all`, `--no-deps`,
`--ignore-claim OWNER/PKG[:KIND:TARGET]` (repeatable), `-y`/`--yes` and
`--dry-run` beside §8.11's `--replace` and `-f`. In order: `/resolve` per spec
and the version lists; the base lookup; where HEAD is in each clone cactup
fetched (once, in parallel); batch reads of base packages at unfrozen commits
and of added packages at a commit or tip; `deps::resolve`; the plan, shown and
confirmed; then §8.11's execution. The command records `added-for` for every
package of the plan (`requested` true for the named, false for a brought-in
one, `by`, `choices`) in the same write as `[[added]]`, and re-checks the
installation under its lock before writing (`Start::recheck`, which compares
the overrides too), so a change made while a prompt waited refuses the add.
`--no-deps` reads no base package's release. An older server without `/lookup`
refuses, naming `--no-deps`. A flesh package is added like any other (§8.11);
a named library is still refused.

#### 8.12.7 `cactup claims`

An override changes a claim for this installation and applies to every `add`,
`remove`, `list` and `check` in it. Forms, with their canonical keys:

| Command | Key |
|---|---|
| `claims override drop OWNER/PKG:KIND:TARGET [--note T]` | `drop OWNER/PKG:KIND:TARGET`; KIND is `dependency`, `incompatible-with` or `fork-of`; dropped from every version |
| `claims override add OWNER/PKG --dependency TARGET[@RANGE] --needs A,B [--needed-by T,U]` | `add OWNER/PKG dependency TARGET[@RANGE] needs A,B[ needed-by T]` |
| `claims override needs OWNER/PKG:dependency:TARGET THORN…` | `needs OWNER/PKG:dependency:TARGET A,B` |
| `claims override satisfies X Y` | `satisfies X Y`; X (`OWNER/PKG` or `local:NAME`) takes every need for Y with no version check |

Thorn lists are sorted case-insensitively and deduplicated, so one override has
one key whatever order it was typed in. `claims override --remove KEY` takes the
key as `claims list` prints it. **Validation** is read-only and asks Cactarium
before anything is written: the package is served; `drop` and `needs` name a
claim that some served version makes; `needs` and `add` name thorns that some
version of the target (and, for `--needed-by`, of the package) has; `add`
refuses a dependency that the package already declares (`needs` is the way);
`satisfies X Y` needs Y served and X served or a `local:NAME` for a base repo no
registered package stands for. Setting an override twice says so and keeps one.
`claims list` prints the overrides and the any-of choices (with the package
chosen), and fails after printing when an override does not read; `inst show` prints the overrides too. The overrides go into an
exported `.sim` as `provenance.extra["claims-overrides"]`, informational (§8.9).

`claims check` (`deps::check`, not `resolve`: the resolver looks only at what a
command changes and stops at the first conflict) reads the installation as
`add` does, with overrides applied, and prints one line per problem, each with
its way past, in a fixed order: forks installed beside their upstream;
incompatibilities (either direction); a thorn name enabled by two packages;
unmet CCL requirements of enabled thorns (with providers from `GET
/providers`), the `USES INCLUDE` headers that Cactarium found in their sources
among them; dependency claims of installed packages not met by what is
installed (a release outside the range, needed thorns not enabled, an any-of
with no alternative met; a fork standing in meets one); and `satisfies`
overrides naming a `local:` repo that is not installed. What was left
unchecked goes on "Not checked" lines: base packages at commits that Cactarium
cannot read, added packages that Cactarium cannot give (their dependencies are
unknown), and a base with no fetch record (no repo is mapped to a package).
Problems and those lines go to stdout, then the command fails with "1 problem."
or "N problems." (the one command that reports findings by exit status). With
no problem it prints "No problems.", or "No problems in what was checked." when
something was left unchecked.

A header counts as the closure check counts it (§7.5, `ccl::counts`): only
where a known thorn provides it and no provider is optional to the thorn that
includes it. The known thorns are every thorn of the installed releases,
enabled or not, and each registered provider, read from the versions of its
package (one more wave, only for a header that nothing enabled provides). A
provider whose thorn cannot be read there leaves the header unreported, since
it may be optional. The tree is read for its CCL alone, so an installed
release keeps the header needs that Cactarium found in its sources, those of
headers still named by the thorn's `USES INCLUDE`; a repo of no registered
release has none, and the closure check of a build stays the one that covers
it. A Cactarium from before header providers answers the query with a 400,
taken as one that cannot list providers. The same count applies when
`--replace` takes away a header provider from an installed thorn: one optional
to the thorn is no need.

#### 8.12.8 Checks at stack install and refetch

A stack release is frozen, so installing or refetching to one resolves
nothing. After the command's own output, `claims::warn_problems` runs
`claims check`'s check over the result, each problem a yellow warning ending in
its way past (`cactup add --upgrade <pkg>`, a `cactup claims override …`), and
never fails the command. It is bounded (15 s a request, 20 s in all, no reads at
unreleased commits, which go on the "Not checked" line) and a Ctrl-C ends it
alone (§8.10). The base mapping comes from the lookup, since the server leaves
`RepoPin.cactarium` empty in a frozen stack.

#### 8.12.9 `cactup package init` and `cactup stack init`

Both render a file from a template and refuse to write unless
`Manifest::from_repo_file` reads it back (stack init also parses its
thornlist); they write through `format::write_atomic` (`write_atomic_all` for
two files), check Ctrl-C right before, and never write a heuristic as a claim:
everything that cactup cannot decide is a `# TODO:` comment, and every value written
into a comment has its control characters replaced, so a newline from a server
can never start a claim.

**`package init [REPO] [--name N] [--owner O] [--exact] [-f] [--publish]`**
writes `cactarium.toml` at the root of a repo of the active installation. The
active config must be built: its `ThornList` says what is built and its
`sources` give the commit at which each repo was built (a repo with no source is
read at its clone's HEAD). `[package]` has the lowercased repo name, the owners
(whoami; the token's user), and `root`/`arrangement` where the thorns are not
at the default layout. A `[[dependency]]` is written for each `ccl::needs_of`
requirement of a repo thorn that no repo thorn meets, when exactly one
installed thorn meets it (built thorns first), in a package that the lookup maps at
a frozen version; edges are grouped by package and version and by the set of
repo thorns needing them, with `needed-by` always written. Ranges are
`~X.Y.Z` (`track:~X.Y.Z` on a track), floored at the version built with;
`--exact` writes `=X.Y.Z`. Every other case is a TODO: nothing meets it, an
unregistered repo, a commit that no version froze, several thorns of one package,
several packages (a commented `any-of` listing each released candidate), a
requirement met only by another clone of the repo's own package.
- **Forks.** Packages of the lookup that share a thorn name with the repo (flesh
  packages, for a flesh repo) are candidates; every frozen commit of theirs is
  asked of the repo's history in one walk (`fetch::git::is_ancestor`). The newest
  contained version with every thorn present is `[[fork-of]] target =
  "<pkg>@=<version>"` (exact: decision 8); missing thorns make a TODO. cactup's
  clones are depth 1, and a shallow clone cannot show a fork: when there is a
  candidate, `init` fetches the clone's whole history from its `origin`, under
  the installation's lock, on a line of its own (`fetch::git::unshallow`: HEAD's
  commit by its id, else the remote's HEAD). Only objects are added; HEAD, its
  branch and the work tree stay. A later refetch at depth 1 may make the clone
  shallow again. When the fetch fails, a TODO names the candidates, and the
  command prints `git -C <clone> fetch --unshallow` and `cactup package init
  <repo> -f`; Ctrl-C fails the command.
- **Smells (TODOs only):** repo thorns not in the built list (an
  `exclude-thorns` comment); an `#include` that leaves its thorn's directory
  (`..`, resolved lexically in the tree's layout) into another repo's installed
  thorn; a thorn inheriting or befriending `driver` that includes a header in a
  driver thorn's `provides_includes`; a flesh fork in use. The installation's
  claim overrides follow as comments.
- **`--publish`** writes nothing. Cactarium reads a package at its newest
  release tag, so it compares the file on disk with the one at the newest
  release tag that the remote has (`tag-pattern`, else `[track/]vX.Y.Z`; asked of the
  remote, `fetch::git::ask_remote_tags`), and refuses a repo with no release
  tag on the remote, a tag without the file, or a file that differs, printing
  the git commands. A newer tag that is not pushed is said ("Tag … is not on
  the remote."), and the newest pushed one is used. The URL (the live list's, else origin's) passes
  the anonymous probe, so an ssh remote registers as its https form and a local
  path or credential is refused. Then `POST /repos` with `dry-run` previews
  (`only = [<name>]`, `owner`): `existing` is refreshed (as `cactup refresh`),
  `new` is registered with the preview's `expect` (a preview without it
  registers nothing), anything else is refused with the server's note. A server
  from before refresh-by-name answers 400 and is said to be too old, with
  `cactup refresh` as the way past.

**`stack init [DIR] [--name N] [--owner O] [-f] [--publish --version V]`**
writes `cactarium-stack.toml` (and `cactarium-stack.th` when a package needs
one) for the installation. The release is the installation's current stack
release; none, a tip or a `#commit` is refused naming `cactup inst refetch
--release`. Dirty and unpushed repos are refused through export's checks (§8.9),
and so is a thorn in an ignore section: the installation's own with export's way
out, one of the release's named as the release's (Cactarium refuses a stack with
one in its own thornlist or a base's; an empty `!CHECKOUT` is no thorn).
The stack `extends` that release; `[[stack.pin]]` marks each release pin whose
repo the installation has at another commit (replaced repos skipped); a package
that takes the place of every checkout that the release has from the one repo
that it replaces is a `[[stack.override]]` at its exact version (`<pkg>@=<v>`; at a tip
or an unfrozen commit, `url`/`ref` plus a pin at the installed commit);
every other added package is a section of `cactarium-stack.th`, composed onto
the release's own text, pinned at the installed commit when it is a tip, an
unfrozen commit, or has commits on its version. `enable`/`disable` are never
written. The informational `[[dependency]]` entries are the dependency claims
of installed packages whose target is installed (an any-of: an alternative),
one per declaration with `# Declared by <pkg>@<v>.`, never resolved at install
(decision 10; exact pins are always required). `--publish` reads the definition
in DIR and calls `publish_stack` as `<owner>/<name>@V`.

#### 8.12.10 Limits

- An override redirects every checkout of a base repo; `compose` drops only the
  checkouts that a package claims, so `stack init` overrides only when the package
  takes all of them.

### 8.13 Bundles: importing and installing without internet access

`cactup bundle import <what import takes> [-o FILE]` downloads what `cactup
import` of the same argument would and writes one file, `<name>.sim.gz`, which
`cactup import` on another machine reads in place of the network. The command
is the one that cannot run over there with `bundle` before it; a bundle of
another command is another subcommand. `cactup bundle install [release |
owner/stack | --thornlist PATH]` is the same for `cactup install`
(`<name>.th.gz`). cactup makes bundles, not Cactarium: the downloads are
hundreds of megabytes from other hosts, and a local `.sim` needs one too.

**The file** (`src/bundle.rs`) is a gzipped tar archive. `bundle.toml` comes
first and names every other member:

- the `.sim`, unchanged; or the thornlist to install, with the release or the
  stack that it is of (`[install]`);
- each input with a `url`, as the server sends it. An archive stays packed: its
  fixups write the place where it is unpacked into its files;
- each http(s) download of the thornlist, by the URL fetched
  (`download::effective_url`);
- each commit, by its id, as the packs brought by a depth-1 fetch: those of the
  thornlist's repositories, and that of the simulation's own repository when it
  has `repo-file` inputs, with the URL and commit that Cactarium resolved;
- for each repository that the thornlist leaves on a branch, what that branch
  was at (`[[tip]]`: URL, branch, whether it is the remote's default, commit).
  The tips are asked for first and then fetched as pins are, so a bundle holds
  that commit and no other branch's.

**Making it.** The sources are fetched by `fetch::plan` and `fetch::execute`
into a scratch directory beside the output, so what an install refuses is
refused here. A source that is neither git nor http(s) is refused before any
download; `bundle import --no-sources` leaves all sources out. The
repository of `repo-file` inputs is resolved before any download too. An
existing file needs `-f`.

**Using it.** `import` and `install` know a bundle by gzip's magic bytes, not
by its name, and unpack it with the extraction used for archive inputs (§8.9)
into a temporary directory in the inputs directory, removed once the sources
are in place. Every step after that is the ordinary one:

- A bundle replaces a transfer, never a check. `inputs::fetch`,
  `download::download_component` and `git::pin` take the bundle's copy where
  they would have downloaded one, then hash, unpack, check out and record as
  ever. `origin` is the real URL, and the fetch record is the same.
- **A repository on a branch** gets the clone that the remote would have given
  when the bundle was made: on the branch, following it (`git::clone_tip`), and
  recorded without a commit, so a later refetch moves it. One that is there
  already, after an interrupted install, is aligned to the bundle's tip.
- **A bundle is not trusted.** It holds packs without their indexes, and
  `git::take_packs` indexes them on arrival, which computes each object's id from
  its content. So a bundle cannot pass other code off as a pinned commit. The
  shallow boundary is computed too (commits whose parents are absent), not read
  from the bundle. The packs are indexed in a scratch repository, and moved
  into the real one only once the commit's whole tree is known to be there.
- What no recorded hash or commit covers is taken from the bundle as it is: an
  input without `sha256`, the `.sim` itself, and the commit of `repo-file`
  inputs, which an online import asks Cactarium for; the tip of a branch, and
  which release or stack a thornlist is. The user docs say to use only bundles
  from people whom one trusts.
- The whole gzip stream is read, so its checksum covers such files against
  damage in transit.
- `bundle.toml` records the `size` of the other members. Past what an archive may
  unpack to (§8.9), `import` asks, or needs `-y`; past `size`, it stops.
- `[release]` records that Cactarium called the sim unreviewed or yanked when
  the bundle was made, and `import` repeats that warning.
- The `.sim` is kept at `~/.cactup/simfiles/.bundles/<hash>/<name>.sim`, since
  the installation records its path. It never goes where a published sim is
  cached, which an offline import by name reads.
- Anything that the bundle lacks is downloaded.

`sim create`, `submit` and `run`, `install --simfile` and `sim unpack` refuse a
bundle and name `cactup import`.

---

## 9. ON-DISK LAYOUT — the binding compatibility contract

This is the load-bearing interface (`simfactory-docs.txt` §13, §24).

**What the contract actually promises (precise statement).** The thing
external analysis tools depend on is the **layout of Cactus output data** — the
numbered `output-%04d` restart dirs, the per-restart Cactus working directory
(the parfile-basename dir where HDF5/ASCII output, checkpoints, and Formaline
tarballs land), and the `output-NNNN-active` symlink. cactup preserves **that**
exactly (§9.1, §9.2): it never renames, moves, or removes any file or directory
that simfactory placed at or below `<SimName>`, and the Cactus working dir is left
entirely untouched. cactup's own bookkeeping is purely **additive** — it adds
`.cactup/` subdirectories (at sim level and inside each `output-%04d`, §9.3) that
simfactory did not create. So the honest invariant is *"no existing output file
or directory is renamed/removed; cactup only adds `.cactup/` dirs alongside"* —
**not** a literal byte-for-byte-identical tree. Tools that read specific output
files, or the working dir, or the active symlink, are unaffected; a tool that
blindly enumerates a simulation's children will additionally see `.cactup/`.
Scoped divergences beyond the additive `.cactup/` dirs: (1) the path *to*
`<SimName>` differs from simfactory's flat `basedir/<SimName>` (§8.1); (2) the
metadata directory and its TOML format (§9.3), which no external tool reads (D4).

### 9.1 Preserved structure

```
<sim-home>/                                    = <machine simulation-home>/<alias>, or ~/.cactup/simulations/<alias> (§8.1)
  CACHE/exe/<build-id>                         executable cache, one per build-id (§8.1)  [PRESERVED]
  TRASH/<simulation-id>/                       trashed simulations              [PRESERVED]
  <config>/<SimName>/                          (default; overridable at create with --sim-dir)
    log.txt                                    simulation log                   [PRESERVED format]
    output-0000/  output-0001/ … output-NNNN/  numbered restarts ("output-%04d")[PRESERVED]
    output-NNNN-active                         RELATIVE symlink → output-NNNN   [PRESERVED]
    output-%04d/
      <parfile-basename>.par                   ready-to-run parfile (substituted from
                                               `.par`, or emitted by a `.py` parfile — §6.2) [PRESERVED]
      <parfile-name>/                          Cactus working/output dir        [PRESERVED]
                                               (checkpoints, Formaline tarballs,
                                                Cactus output land here)
      <SimName>.out, <SimName>.err             foreground-run stdout/stderr     [PRESERVED]
      TERMINATE                                graceful-termination trigger     [PRESERVED]
      .cactup/                                 restart metadata (ADDED — §9.3)  [cactup-owned]
```

- `output-%04d` naming, ids `0..9999`, discovery regex, and the
  `>9999 ⇒ "maximum number of restarts reached"` rule: preserved
  (`simfactory-docs.txt` §13.5).
- The **active restart symlink** is the single source of truth for "which
  restart is active": a **relative** symlink named `<SimulationDir>/output-NNNN-active`
  whose target is `output-NNNN`. Exactly-one-active invariant preserved
  (`simfactory-docs.txt` §13.4). cactup also reads this symlink (not a stored
  field) to determine the active restart, for compatibility.
- The Cactus working directory is the parfile basename with extension stripped;
  Cactus writes its output, checkpoints, and Formaline tarballs there — untouched
  by cactup.
- `simulation-id` string format preserved
  (`simulation-<name>-<machine>-<hostname>-<user>-<timestamp>-<pid>`,
  `simfactory-docs.txt` §13.8) since it names the `TRASH/` subdir and appears in
  metadata.
- `@SHORT_SIMULATION_NAME@` (the scheduler job name): keep the truncation rules
  (printable-only, whitespace→`_`, ensure leading letter, truncate to 15 chars).
  **ASSUMPTION:** drop simfactory's joke `--hide`/`--hide-boring`/`--hide-dangerous`
  obfuscation word lists; default short name = `<SimName>-<RestartID>` truncated.

### 9.2 The active symlink mechanism — explicit

Preserved exactly (`simfactory-docs.txt` §13.4): `makeActive()` creates
`<SimulationDir>/output-NNNN-active` → `output-NNNN` (relative). Refuses if one
already exists. `clean`/`finish` removes it with `unlink`. Reading: scan for
`output-([0-9]+)-active`; zero ⇒ none, more than one ⇒ fatal.

### 9.3 cactup metadata (the ONLY divergence — D4)

simfactory put per-sim/per-restart bookkeeping in `SIMFACTORY/properties.ini`
(`[properties]` INI). cactup replaces this with its own directory and **TOML**
format. External tools do not read this metadata, so changing it is safe.

```
<SimName>/.cactup/                 simulation-level metadata           [cactup-owned]
  simulation.toml                  (replaces SIMFACTORY/properties.ini at sim level)
  exe                              hard link → CACHE/exe/<build-id> (the frozen
                                   binary for this sim's config; a plain copy only
                                   if CACHE is on a different filesystem — §8.1)
  cfg/  par/                       master copies of the optionlist + thornlist and
                                   the config record (§8.2), and of the parfile
output-%04d/.cactup/               restart-level metadata              [cactup-owned]
  restart.toml                     (replaces restart properties.ini; absorbs the
                                    old timestamp/simulation mark files)
  submit-script  run-script        substituted scripts for this restart
                                   (cactup-owned `.cactup/` files → kebab-case per §4.2;
                                    the CamelCase `SubmitScript`/`RunScript` elsewhere in
                                    this doc name the MDB *script* artifacts, not these)
  running.lock                     per-restart liveness marker held by a live run
  heartbeat                        mtime touched periodically by a live run
```

**Metadata dir name & simulation detection (D10 — greenfield).** cactup uses
`.cactup/`, never `SIMFACTORY/`. A directory is recognized as a **cactup
simulation iff it contains `.cactup/simulation.toml`** (this replaces
simfactory's "has `SIMFACTORY/properties.ini`" test), and cactup only ever looks
at directories its per-installation registry (§8.1) points to. cactup does
**not** read, migrate, list, or otherwise touch pre-existing simfactory
simulations — they are simply invisible to cactup. (Consequence to accept: a
user mid-migrating from simfactory manages old sims with old simfactory and new
sims with cactup; there is no interop. If that proves painful, a one-shot
`cactup sim import` could be added later, but it is explicitly out of scope.)

**Schema versioning.** Every cactup TOML file (`simulation.toml`,
`restart.toml`, `cactup-config.toml`, `installation.toml`, `simulations.toml`)
and the global `database.json` carries a top-level integer **`schema`** as its
first key (every local record; the table in §2.5); the rules for reading,
upgrading and writing it, and which formats a compute node reads, are §2.5.

`simulation.toml` (sim level) carries `schema`, the keys simfactory wrote at
create (`simfactory-docs.txt` §15) — `machine`, `simulation-id`, `sourcedir`,
`configuration`, `config-id`, `build-id`, `executable`, `optionlist`, `parfile`
— plus cactup's `alias`. (No `testsuite`/`select-tests` keys on `simulation.toml`:
a simulation is never a testsuite — testsuite state lives in the `cactup test`
subsystem's own `test.toml` under test-home, §11.8 — D3.) `restart.toml` carries
`schema` plus the submit/run keys
(`nodes`, `tasks`, `tpn`, `cpus`, `queue`, `allocation`, `walltime`,
`checkpt-buffer`, `job-id`, `foreground` (a foreground `sim run`'s own
pid, §8.6; absent for a submitted restart), `chained-job-id`, and where job
ids are pids
the `job-host` and `job-start` recorded with `job-id` (§10; `build.toml` and
`test.toml` carry them too), `job-stopped` (when a stop after the
restart's end settled its job, §10; `build.toml`'s and `test.toml`'s
`[timestamps]` carry it too), the last observed `status`, the resolved **run** `universe` (name + expanded
wrapper, or absent for the host context — §4.8, so the compute-node run applies it
without re-reading the MDB), the frozen `[vars]` table (the §6.3 variable set)
and `[knobs]` table (the effective knob snapshot, §5.1 — both so the compute
node rebuilds its whole substitution context from disk, D11), and the
creation/marking timestamps that simfactory kept in the separate
`timestamp`/`simulation` mark files — folded in here). `build.toml` (§7.9) and
`test.toml` (§11.8) carry the same `[vars]`/`[knobs]` pair for the same reason.
Job id lives in `restart.toml` (`job-id`); there is no `job.ini` (D10 — no legacy
fallback to read).

TOML naturally stores lists, fixing the simfactory "list values weren't stored as
blocks" bug (`simfactory-docs.txt` §15).

**Liveness files.** `running.lock` is a per-restart lock (link-based, §2.3)
acquired by a live `sim run` for the duration of the run; `heartbeat` is a file
whose mtime that run touches periodically. The stale-restart reaper (§8.3)
consults both — plus live job status — before reaping, so a compute job that is
briefly invisible to the scheduler is not mistaken for dead. These are cactup
bookkeeping, not part of the output contract. simfactory's reaper throttles (skip
sims < 60 s old, re-clean every 30 s; `simfactory-docs.txt` §14.4) are **kept**,
since the reaper now runs on every `submit`.

---

## 10. Job submission & scheduler abstraction

Preserved from simfactory (`simfactory-docs.txt` §8 scheduler keys, §14.7). The
machine `meta.toml` carries `submit`, `get-status`, `stop`, `submit-pattern`,
`status-pattern`, `queued-pattern`, `running-pattern`, `holding-pattern`,
`exec-host`/`exec-host-pattern`, `stdout`/`stderr`/`stdout-follow`. cactup:

- Submits via `submit` (with `@SCRIPTFILE@` = the substituted SubmitScript),
  parses the job id via `submit-pattern` (group 1).
- For `cactup build submit --block` (§7.9), submits via the optional
  `blocking-submit` instead, when the machine declares one — the same command
  shape as `submit` except that it does not return until the job is over. The
  same `submit-pattern` still parses the job id, but incrementally, matched
  against the output line by line as it arrives rather than once at the end,
  so the id is captured while the job may still be running for hours. The
  command's exit status is not the build's verdict — only whether a job id
  ever appeared is; the verdict itself comes from the attempt's own record,
  read back after the wait. A machine with no `blocking-submit` still supports
  `--block`: it submits normally via `submit` and polls the attempt for an
  outcome instead of blocking natively.
- Queries status via `get-status` (with `@JOB_ID@`) and classifies via the
  pattern regexes into `R`/`Q`/`H`/`U`/`E`. The query's output is read with
  stdout and stderr together (stdout first), and its exit status is not
  consulted (`ps <pid>` exits 1 for a process that is gone, which is `U`).
- Stops via `stop` (with `@JOB_ID@`).
- The generic "machine" describes a workstation with no batch system (`submit` =
  local `setsid nohup`/exec, `get-status` = `ps`, `stop` = `pkill`) — preserved.

**Two keys for job liveness (generation 3; build cache decision 35).**
`Scheduler` reads both: every status query and stop goes through it, with
the job as recorded (`JobRef`: the id, and where job ids are pids, the host
and start time beside it), so no caller can skip the checks.

- **`job-ids = "scheduler" | "pids"`** (default `"scheduler"`). `"pids"`
  declares that a job id is the pid of a process on the host the job was
  submitted from: the scheduler is that host's own processes (`ps`,
  `kill`/`pkill`), as on `generic`. Every in-repository machine whose
  `get-status` is `ps @JOB_ID@` sets it (athena, et-juphub, generic, hal1,
  hal2, hedges, hopper, mel5, omnia, saturn, spine). A pid means nothing on
  another host and is used again once its process is gone, so on such a
  machine:
  - **Recorded at submit.** `submit` and `blocking-submit` (sim submit,
    test submit, build submit, `--block` included) hand back the job id
    with the submitting host (the host name lock stamps carry, §2.3) and
    the start time of the process with that pid (`/proc/<pid>/stat` field
    22), read the moment the id is parsed: after `submit` returns, or as
    the id's line arrives from a `blocking-submit` still waiting on it. A
    foreground `sim run` records its own pid the same way (it is asked of
    `ps` like a submitted job). They are stored beside the id as
    `job-host` and `job-start` (`restart.toml`, `test.toml`,
    `build.toml`); both are optional, so older records read as before. A
    process already gone when cactup reads it (the job ended at once) is
    recorded as `job-host` without `job-start`.
  - **Asked only there.** `get-status`, the per-job queries behind a
    batched status, and `stop` run for the job only on the recorded host
    and only while `/proc/<pid>` has the recorded start time. A reused pid
    (a live process with another start time), or a process recorded gone,
    is a job gone: status `U` and nothing stopped, with neither `ps` nor
    `pkill` run (`Stopped::Gone`).
  - **Another host's pid** is never asked about or stopped here, and never
    taken for gone on that account (`Scheduler::recorded_elsewhere`,
    `Stopped::Elsewhere`): the run's `running.lock` says whether it runs.
    While the lock is live, `sim stop -f`, `test stop` and `build stop`
    say the job runs on that host (named) and to stop it there, recording
    nothing, and `sim delete`/`test delete` refuse, `-f` too; the graceful
    `sim stop` watches the lock. Once the lock is not live (its holder
    gone; another host's lock goes stale by its mtime, `LOCK_STALE_SECS`,
    §2.3) the job is taken as ended.
  - **Only a job whose process group is its own is stopped.** The stop
    commands kill a process group (`pkill -g`); killing the pid alone
    (`kill`) would leave the run-script's exe and Cactus running orphaned
    (a foreground `sim run`'s interrupt path stops only its direct child),
    and a group that holds other processes takes them with it. A group is
    the job's own when every process in it (by `/proc/*/stat`'s process
    group) is the pid or one of its descendants (by the parent links,
    `lock::proc_group`), whether or not the pid leads it: a job submitted
    without `setsid` from an interactive shell is in the group of the
    cactup that submitted it, which has exited, and the group holds the
    job alone (master's MDB, whose `stop` stopped such a job whole). `stop`
    runs the machine's stop command only there, and otherwise refuses
    (`SharedGroup`): no single command stops the job alone, so the refusal
    names the pid, says to stop it and the processes it started (`pstree -p
    <pid>`), or to interrupt the run where it runs. A foreground `sim run`
    typed at an interactive prompt, alone, has a group of its own and is
    stopped; one started from a script, or with other commands in its
    pipeline, shares its group and is refused. Every in-repository
    `pids` machine's `submit` and `blocking-submit` start the job with
    `setsid` (which keeps the pid: the backgrounded process does not lead
    a group, so `setsid` makes its session in place), and a `pids`
    machine's submit must.
  - **Records made by an older cactup** (no `job-host`): asked about only
    where a process with that pid runs on this host and started no later
    than the record was made (a test run's or build attempt's
    `timestamps.submitted`, else the record's creation, as a restart's
    `created`, which comes a moment before the submit runs; give or
    take a minute, the wall-clock start being the boot time from
    `/proc/stat`'s `btime` plus the start time in clock ticks): else `U`,
    nothing run, so a long-lived unrelated process that took the pid later
    never holds a record up. Never stopped: `stop` refuses
    (`UnverifiedPid`), saying how to stop it by hand if it is the job:
    `kill -- -<pgid>` where its process group is its own (which stops the
    pid and every process it started, and nothing else), else naming the
    pid and its descendants to stop, or the run to interrupt; so `sim stop`, `test stop`, `delete
    -f` and the `-f` of a new run or build refuse rather than stop what may
    be another process. The user stops it by hand if it is the job. This
    is the safe reading of a record that cannot tell its own process from
    a later one.
  - **A run that recorded its end is done.** Nothing on such a machine
    requeues a job, so a test run with `finished`, a restart with
    `terminated` and a build attempt with an outcome are not asked about
    again (`Scheduler::may_requeue` is false; §8.6, §8.7, §11.7, §7.9).
    The pid checks above would make asking safe for new records; the gate
    stays because it costs nothing there and keeps an older record's pid,
    which no start time vouches for, from being read as a live run.

  On a `"scheduler"` machine a job id is the batch system's, asked about
  whatever the run recorded (a batch scheduler may requeue a job after its
  run recorded its end: preemption, `scontrol requeue`, Torque's `qrerun`),
  except where a section says otherwise, for 14 days after the record's
  end (the requeue window, `Scheduler::asks_after_end`: a restart's
  `finished`, a test run's `finished`, a build attempt's `finished`, which
  its outcome is recorded with); later, or with no end time recorded, the
  job is taken as ended without a query, since its id may by now name an
  unrelated job (ids wrap around, a cluster is reinstalled). Only a record
  made for the machine cactup runs on is asked about after its end (its
  `machine` against `Scheduler::for_machine`'s name): two clusters that
  share a home do not share job ids, and another machine's record is
  taken as ended. After a record's end (a restart's
  `terminated`, a test run's `finished`, a build attempt's outcome) a job
  the scheduler lists in a state the machine's patterns read (queued,
  held, running) is "still listed" (`is_live`): the scheduler has not let
  it go, and it is either leaving the queue (Slurm's `CG`, `TO`, both in
  the MDB's running patterns) or starting again (`PD`, then `CF` while a
  node boots and `R` before its cactup clears the record's end: preemption
  with requeue reaches exactly this, the run recording its end on
  SIGTERM), which the patterns cannot tell apart. A job listed in a state
  no pattern reads after the end is the ended job (Torque's completed `C`
  within keep_completed, whose `qdel` refuses it; Slurm's `CD`, `F`,
  `CA`, `OOM`, `NF`): a requeued job always passes through read states
  (Slurm `PD`, `CF`, `R`; Torque `Q`, `R`). The listing paths and the
  single queries agree on a requeued job, but not on every one leaving:
  Slurm's `squeue -u` without `-t` lists only pending, running,
  suspended, completing and configuring jobs, so a job lingering as `TO`
  is absent from the listing (ended, for the displays and `sim delete`)
  while `squeue -j` still lists it (still listed, for the stop commands
  and the guards). Each command takes the safe reading for what it does: those
  that would start new work beside it (`sim run`, `test run`/`test
  submit`, a new build) refuse, saying it is still listed and to wait or
  stop it, and `sim submit` chains behind it; `sim stop`, `test stop` and
  `build stop` ask the scheduler to stop it (harmless for a job that is
  leaving), with no graceful path and nothing else recorded; `sim delete`
  and `test delete` refuse without `-f` and stop it with `-f`; displays
  show QUEUED AGAIN (queued or held) or STILL LISTED (running). Not listed
  (the unknown-job line, or absent from a listing that ran), listed in a
  state no pattern reads, or past the requeue window: ended. A failed
  query after the end is taken as ended only for what reads or removes
  records (the displays, which show the recorded end; `sim delete` and
  `test delete`, with a one-line note); a command takes the safe reading for what it
  does: `sim stop`, `test stop` and `build stop` ask the scheduler to stop
  the job in case it was queued again, saying the scheduler could not be
  asked; the guards before new work (`sim run`, `sim submit`, a new test
  run or build) refuse, printing the failed query as `FailedQuery` has it
  (the query, both patterns, its output, the `unknown-job-pattern` hint)
  and naming `sim stop`/`test stop`/`build stop`; with `-f` they send the
  stop themselves and go ahead (`sim submit` then unchained). `sim submit`
  never chains behind such a job: a job the scheduler has forgotten fails
  the dependency (Slurm's `sbatch --dependency=afterany:<id>` says "Job
  dependency problem"). One rule judges a stop command that fails, on
  every path that might take the failure for the job being over (sims,
  test runs, builds: `Scheduler::stop_judged`, by what cactup knows of
  the job, `StopCase`). A job the scheduler lists in a state its patterns
  read (`StopCase::Listed`: live, or listed after the end): any failure is
  an error ("the stop command for job N failed: …"), nothing recorded,
  deactivated or deleted, and `delete -f` and the guards' `-f` refuse
  with it. A job listed in a state no pattern reads (`StopCase::Unread`),
  or whose status query failed after the end (`StopCase::Unanswered`): a
  stop the scheduler takes settles the job, and so does one it refuses
  with output matching `unknown-job-pattern` (`EndedStop::NotKnown`:
  Torque's `qdel` of a forgotten job, "Unknown Job Id", exit 153), said
  so ("the scheduler does not know job N (its stop command said: …):
  taken as ended"), an ended active restart deactivated; any other
  failure (Slurm's "Socket timed out on send/recv operation", "Unable to
  contact slurm controller", exit 1; Torque's `qdel` of a completed job,
  "Invalid state") is an error that shows the stop's output, after a
  failed query the query's output too (where the unknown-job message
  would be), and gives the `unknown-job-pattern` hint. A machine without `unknown-job-pattern`
  never reaches `Unanswered` (no line for the job is a job gone), so
  nothing is settled there. Ctrl-C is "interrupted" still. A settled job's
  record gets `job-stopped` (its time; `restart.toml`, and `test.toml`'s
  and `build.toml`'s `[timestamps]`), and from then on the job is taken as
  ended without a query (`end_to_ask`), unless a requeued run records a
  later end. The trade-off: a pattern that never matches the scheduler's
  message for a forgotten job settles nothing (the stop's refusal does not
  match it either); the guards refuse until the pattern is fixed, and
  every message on that path names it. Slurm's `scancel` of a job the
  controller does not know (never existed, or aged out) exits 0 and prints
  nothing (verified on Slurm 24.11.7), so on Slurm such a stop is taken and
  the job settled; Torque's `qdel` refuses one ("Unknown Job Id", exit 153;
  not verified on a real Torque), which `unknown-job-pattern` then matches. No message states a scheduler answer cactup did not get:
  "nothing to stop" names what was learned (the scheduler does not know
  the job, lists it as over, or, where nothing was asked, the record's
  end), and so does the reaper's note (where job ids are pids: the process
  is gone or is another process now, or it ran on another host and
  nothing of its run holds its lock). A requeued job that starts clears the record's end itself
  (`execute_restart`, `build::execute`, the test run's compute side), and is
  live by the ordinary rule from then on.
- **`unknown-job-pattern = '<regex>'`** (optional; `@JOB_ID@` substituted as
  in the other patterns, regex-escaped): a line of `get-status`'s output,
  stdout or stderr, that says the scheduler does not know the job. Where it
  is set, output with no line matching `status-pattern` is `U` only if a
  line matches it; otherwise the query failed (the controller unreachable,
  a timeout: Slurm's `slurm_load_jobs error: Socket timed out on send/recv
  operation`), and `Scheduler::get_status` returns an error
  (`FailedQuery`) that prints the query, says its output had neither a line
  matching the machine's `status-pattern` for the job nor one matching its
  `unknown-job-pattern` (both shown), prints the output, and says that if
  the scheduler's message for an unknown job is among those lines, the
  pattern does not match it and is to be fixed in the machine's
  `[scheduler]`. For a record that has not recorded its end, commands that
  act on the answer refuse with it (`sim stop`'s graceful wait, `sim
  delete`, the reaper before `sim submit` and `sim run`, `test stop`, `test
  delete`, the guard before a new test run, `build stop`, the guard before a
  new build; `sim stop -f` asks nothing); `build prune` keeps the attempt;
  display paths (`sim list`/`show`, `test list`/`show`, `build list`/`show`)
  print the state as `UNKNOWN`. After a record's end, asking is the check
  for a requeued job: the display paths show the record's end, and the
  paths that only remove records take a failed query as the job ended
  (`Scheduler::get_status_of`), saying so in one line, so a scheduler that cannot be asked never holds
  up a finished record for good; the commands that act on the answer take
  the safe reading above (`Scheduler::ask_after_end`'s `Unanswered`).
  Where it is not
  set, no line for the job is `U`, as before: a query that failed reads as
  a job no longer in the queue. Stderr needs no change to be seen: the
  output already carries it, and `status-pattern` and the state patterns
  match what they matched before. The batch `get-status-many` listing is
  unchanged: a job it does not list is `U`, since a listing says nothing
  of the jobs it leaves out. A listing that fails (it exits non-zero, as
  Slurm's `squeue -h -u` does on a timeout, printing nothing on stdout),
  or that Ctrl-C cuts short, says nothing of any job: cactup falls back to
  the per-job queries, whose failures are handled as above (a refusal for
  a record with no end, a note after it, `UNKNOWN` on display). An empty
  listing exits 0, and lists no job. Which paths ask through the batch
  (`Scheduler::get_statuses_shown`: the listing where the machine has one,
  else the per-job pool; under a progress line, failing with "interrupted"
  on Ctrl-C): `sim list`/`show`, `test list`/`show`, `build list`/`show`
  and `sim delete`. Every other path asks one job with `get-status`: `sim
  stop`'s graceful wait, the reaper, `test stop`/`delete`, the guards before
  a new test run or build, `build stop`, `build prune`, `--follow`/`--block`.
  So a never-matching `unknown-job-pattern` (one that misses the
  scheduler's real unknown-job message) shows only on the per-job paths,
  where every job the scheduler has forgotten reads as a failed query;
  where a working listing answers, such a job is simply not listed, so
  gone (`sim list`, `sim delete` take it so, and `sim show` with them, its
  header and rows from one answer). The MDB sets the
  key where the real tool's message is known: Slurm's `squeue -j`
  (`slurm_load_jobs error: Invalid job id specified|^ *JOBID `: the
  error, on stderr with nothing on stdout and exit 1, once the job has
  aged out of the controller; before that, within MinJobAge of its end,
  the header line alone and exit 0, since squeue leaves out a job in a
  finished state), Torque's `qstat` (`Unknown Job Id`; qb, smic, thornyflat)
  and PBS Pro's (crux: `Unknown Job Id`, or `Job has finished` with job
  history on). Not set: golub (Slurm's `qstat` compatibility wrapper, whose
  message is not established), sciama (an `squeue -u | awk` filter, which
  says nothing of a job it does not list), the `ps` machines (`ps` says
  nothing; `job-ids = "pids"` covers them) and tianhe1a (no `get-status`).

Both are validated at load: `job-ids` takes only the two values, and
`unknown-job-pattern` must compile as a regular expression with a job id
put in.

`cactup sim show` maps statuses to ACTIVE / RUNNING / QUEUED / PRESUBMITTED /
FINISHED / ERROR / INACTIVE as simfactory's `list-simulations` did, and
UNKNOWN where the status query failed (§8.6).

---

## 11. Test suites (D3)

Cactus ships each thorn with a `test/` directory of reference data, and the
flesh exposes a `make <config>-testsuite` target (`simfactory-docs.txt` §13.7)
that runs those tests and diffs the output against the reference. simfactory
drove this by **overloading** its normal simulation machinery — `sim create
--testsuite` with an empty-parfile sentinel, a `testsuite`/`select-tests`
property on the simulation, a `copyTestsuiteData` step that built a **monster
simulation directory** (`output-NNNN/exe/`, a `copytree` of the whole built
config, an `rsync` of arrangement test data, and a `ln -s . output-0000-active`
self-link special case). cactup **keeps the capability but not the
entanglement**, per the two requirements that motivate this section:

1. **A first-class `cactup test …` command tree**, parallel to but separate from
   `sim`. You run tests with `cactup test run`/`test submit` against any built
   config — there is **no separate test-config kind**.
2. **A separate, configurable output root.** Test output lands under a dedicated
   **test-home** (`tests/`), *not* inside `simulations/` and *not* inside a
   simulation directory. Its location is a machine key with a home-dir fallback,
   exactly like `simulation-home` (§8.1) and `install-home` (§4.2).

The rest of this section defines the model, the `test = true` marking that lets
one machine ship both normal and test run/submitscripts, the CLI, the on-disk
layout, and what is deliberately dropped from simfactory's version.

### 11.1 Model & concepts

A testsuite is just another way to run an already-built config, so there is **no
test-config kind** and **no separate active pointer** — only two concepts:

- **the config under test** — any ordinary config on disk
  (`<Cactus root>/configs/<name>/`, §7). `make <config>-testsuite` runs that
  config's live built binary against the thorns' `test/` reference data, so a
  test run needs nothing a normal `cactup build` doesn't already produce. `test
  run`/`test submit` target `--config C`, defaulting to the installation's
  **active config** (§7.4) — the same config a bare `sim run` would use. There is
  no `test build`, no `test use`, and no `active-test-config`.

  A config built with a DEBUG optionlist (to surface assertion/bounds errors the
  testsuite is meant to catch) is just a config built with `cactup build
  --flavor <debug>` — see §4.4 optionlist selection; the old test-optionlist
  partition is gone.
- **test run** (a.k.a. **test-sim**) — one execution of a config's testsuite
  against a chosen topology and test selection. It is the analog of a
  simulation but **much simpler**: one-shot, no restarts,
  no walltime chaining (§11.6). Test runs live under **test-home** (§11.5) and
  are addressed by name via `cactup test …` (`test delete <name>` in the
  required surface).

### 11.2 Marking test scripts (`test = true`) and resolution

A machine typically needs **different** runscripts and submitscripts for
testsuites than for production (a test runscript drives `make <config>-testsuite`
and exports `CCTK_TESTSUITE_RUN_*`, §11.6, rather than `mpirun`-ing a parfile).
cactup lets one machine ship both, keyed by a single `test = true` marker on the
script's route, and resolves the right one by the rules the requirements specify.
(Flavors are **not** part of this: they are chosen purely by §4.4 — a config
under test uses whatever flavor its `cactup build` selected.)

**Where the marker lives.** Run/submitscripts have no header of their own, so
the marker goes on the script's route in `[runscripts]` / `[submitscripts]`,
using the inline-table form (§4.2):

```toml
[runscripts]
"cpu"      = ["checkpt", "single"]                            # normal: sim run/submit
"test-cpu" = { queues = ["checkpt", "single"], test = true }  # testsuite: test run/submit
```
(`test = true` composes with `universe = "…"` / `build-universes = […]` /
`tasks = N` in the same inline table.)

**Partitioning.** For each script kind (runscript / submitscript) cactup splits
the machine's routes into a **normal** set (no marker) and a **test** set
(`test = true`). Normal commands (`sim run`, `sim submit`) consider **only the
normal set** — a test script is *never* used for a normal run — and test
commands (`test run`, `test submit`) consider **only the test set**: a normal
script is never used for a testsuite either. (An earlier revision let tests
fall back to the normal set when the test set was empty. That never worked:
a testsuite needs a script written for it — a test runscript `cd`s into the
source tree and runs `make <config>-testsuite` with `CCTK_TESTSUITE_RUN_*`
set, while a normal one `mpirun`s a parfile in a run directory — and a test
run deliberately defines none of `RUNDIR`, `PARFILE` or `SIMULATION_NAME`
(§11.9), so a borrowed normal script failed at substitution anyway.)

**Resolution within the test set** (at `test run`/`test submit` time, per the
chosen queue **and** the config's build universe): the test set is first
filtered to routes compatible with the config's build universe — `"host"`
when the config records none — using the same `build-universes` compatibility
list and filtering rule that governs `sim run`/`sim submit` (§4.4, §4.8); then
cactup picks the survivor whose route's `queues` include the chosen queue. A
queue no test script lists is an error naming the queues where this config
*can* run its testsuite — the test scripts' queues narrowed to its
`runs-on.queues`, since suggesting any other would only lead into the runs-on
refusal ("no test run script serves queue \"bigmem\"; config \"sim\" can run
its testsuite on gpu2, gpu4; pick one of those with -q"), or, when that list
is empty, that the machine cannot run this config's testsuite at all.

There is no way to pick a test script by name. Validation allows at most one
test script per queue in each universe context, so a name could only ever
repeat what routing chose, or force a script onto a queue it does not serve
— the GPU-test-script-on-a-CPU-partition mistake the routing rules exist to
prevent. (An earlier revision had a `--script` escape hatch; it was dropped
for that reason, and `test --variant`, the spelling before it, is retired
with a notice saying the queue picks the scripts.) `cactup build`'s
`--flavor` names an optionlist and never reaches script routing.

**Validation at MDB load** checks test routes the way it checks normal ones
— known queues and universes, and no queue served twice within a universe
context — but owes **no coverage**: a machine may offer testsuites on some
partitions only (qbd and saturn run them on their GPU partitions alone), and
the queues it skips surface as the selection-time error above.

### 11.3 CLI surface

Added to §3 (all operate on the **active installation**; the run/submit topology
flags are the §8.5 set):

```
cactup test run    [--config C] [-f] [--overwrite] [--force-queue] [--universe U | --no-universe] <TOPOLOGY…> [<test>…]
cactup test submit [--config C] [-f] [--overwrite] [--force-queue] [--universe U | --no-universe] <TOPOLOGY…> [<test>…]

cactup test list       [--long] [--all]           # list test runs (--all: across installations)
cactup test show       <name>                      # show one test run in detail
cactup test stop       <name> [-f]                # stop a queue-submitted test run
cactup test delete     <name> [-f] [--purge]      # move a test run to test-home TRASH/ (--purge to remove)
```
(A config is built with `cactup build` — there is no `test build`.)

Notes:
- `[<test>…]` is the optional test selection (`test run` / `test submit`). Omitted
  ⇒ run **all** tests (the successor to simfactory's `--select-tests all`
  default). A selector is a test name, a thorn (`Thorn` or `arrangement/Thorn`),
  a `Thorn/test` pair, or an arrangement; a bare name that is both an
  arrangement and a thorn means the arrangement (`arrangement/Thorn` spells the
  thorn). cactup resolves the selection against the config's `ThornList` at
  submit time into the flesh's `CCTK_TESTSUITE_RUN_TESTS` format, which knows
  only `Thorn` and `Thorn/test`, and freezes that into `@TESTSUITE_SELECT@`
  (§11.6, D11). A selector naming nothing with tests is an error before any
  job is queued.
- `--config C` defaults to the **active config** (§7.4); both `test run` and
  `test submit` fail fast in the null-config state with guidance to
  `cactup build`. The config must be a complete build.
- Unlike `sim submit`/`sim run`, there is **no parfile argument and no implicit
  create** — a test run's "parfile" is the thorn test data, chosen by `[<test>…]`.
  (This is where simfactory's empty-parfile `""` sentinel goes away entirely.)
- `-f`/`--overwrite`/`--force-queue`/`--universe`/`--no-universe` carry the same
  meanings as on `sim run`/`sim submit` (§3, §4.4, §4.8).

### 11.4 Building the config under test

There is no `test build`. A testsuite runs the binary that `cactup build`
already produces (`make <config>-testsuite` invokes it), so any complete config
is runnable as-is. Nothing about a build is test-specific: the `configs/<name>/`
layout (§7.2), the make flow, the optionlist render (§7.8), and the metadata
(§7.4) are exactly as §7 describes.

If you want the testsuite to run against a DEBUG binary (assertions / bounds
checking, to surface errors the tests exist to catch), build the config with a
DEBUG flavor: `cactup build <name> --flavor <debug>` (§4.4).
mel5, for example, ships `default` (OPTIMISE, the implicit pick) and `debug`
(DEBUG + OPTIMISE); the latter is just a normal flavor reached with
`--flavor debug`.

Deleting a config that test runs reference: `config delete` (§7.1) warns and
refuses without `-f` when registered test runs point at it — unlike simulations
they hold no frozen exe, so re-running their testsuite needs the config rebuilt —
and GCs the test-home executable cache alongside sim-home's when a build-id
becomes orphaned (§8.1).

### 11.5 Where test runs live (test-home) — the second requirement

**New machine key `test-home`** in `[paths]` (§4.2), alongside `simulation-home`,
`install-home`, `scratch-home`. It behaves **exactly** like `simulation-home`:

- optional, `@USER@`-substituted, made absolute;
- omitted ⇒ falls back to **`~/.cactup/tests`**;
- real clusters point it at fast/large storage (e.g.
  `test-home = "/work/@USER@/tests"`).

Like sim-home, the **effective test-home is resolved once at install time** as
`<machine test-home>/<alias>` (or `~/.cactup/tests/<alias>`) and recorded in
`installation.toml` (§8.1) so `test` subcommands never re-derive it. It is
exposed to scripts as `@TEST_HOME@` (§11.9).

**On-disk layout** (deliberately *not* the simulation layout of §9):

```
<test-home>/                                   = <machine test-home>/<alias>, or ~/.cactup/tests/<alias>
  CACHE/exe/<build-id>                         (shared-semantics executable cache — see below)
  TRASH/<test-run-id>/                         trashed test runs (test delete, §11.7)
  <config>/<TestName>/                         one dir per test run (grouped by the config under test)
    log.txt                                    test-run log (same [LOG:…] format as §12)
    results-%04d/                              numbered result sets (newest is "active")
      <flesh testsuite output>                 pass/fail reports + diffs the harness writes
      summary.log                              flesh testsuite summary (as produced by the target)
    results-NNNN-active                        RELATIVE symlink → results-NNNN
    test.out / test.err                        foreground `test run` stdout/stderr
    submit-script / run-script                 substituted scripts for the latest run
    .cactup/                                   test-run metadata (§11.8)   [cactup-owned]
```

Rationale for the divergences from §9:
- **`results-%04d`, not `output-%04d`.** These are testsuite result sets, not
  Cactus simulation restarts, and no external analysis tool should mistake a
  `tests/` tree for a `simulations/` tree. Keeping a **numbered, newest-active**
  scheme (mirroring the familiar restart convention, and reusing the §9.2 active
  symlink mechanics — one relative `results-NNNN-active` link, exactly-one-active)
  lets you re-run a config's tests and keep prior result sets for comparison,
  without pulling in restart/checkpoint machinery. Each `test run`/`test submit`
  allocates the next `results-%04d` and makes it active; `-f`/`--overwrite`
  overwrites the active one instead of allocating a new set.
- **No `output-NNNN/exe/` copytree, no arrangement `rsync`.** This is the "monster
  directory" cactup drops (§11.10). `make <config>-testsuite` is driven from the
  Cactus source tree (where `configs/<config>/` and the thorns' `test/` data
  already live); cactup only **redirects the harness's result output** into the
  active `results-%04d` under test-home (§11.6), leaving the source tree clean.
- **Executable cache.** A test run does **not** freeze a private copy of the
  binary the way a simulation does (§8.1): a testsuite runs `make
  <config>-testsuite`, which uses the config's live `<Cactus root>/configs/<config>/exe`,
  and a test run is short and one-shot, so the "survive a rebuild in flight"
  guarantee that motivates a frozen `.cactup/exe` (§8.1) does not apply. The
  test-home `CACHE/`/`TRASH/` exist for symmetry and for the cache-GC accounting
  (§11.4 counts test runs as live `build-id` references so `test delete`/`config
  delete` don't reap a binary a queued test still needs), but a test run's
  `.cactup/` holds no `exe` link. (**ASSUMPTION:** using the live built binary is
  the simpler, correct-for-one-shot choice; flag if you'd rather freeze it for
  strict reproducibility under concurrent rebuilds.)

### 11.6 `cactup test run` / `cactup test submit`

The run/submit split mirrors §8.3/§8.4 (submit → queue; run → foreground /
compute-node re-invocation), but the body is the **simplified, one-shot** path:

1. Resolve config = `--config` or the active config (fatal in null-config).
   Locate its built binary in `<Cactus root>/configs/<config>/` (fatal if the
   config is incomplete — no `config-data/cctk_Config.h`, §7.2).
2. Enforce the built config's `runs-on` queues and `gpu` flag against the chosen queue (§4.4 /
   D12) exactly as a sim does; `--force-queue`/`-f` overrides. The config
   must have been built for the resolved machine (§7.4);
   `--ignore-machine`/`-f` overrides.
3. Route the **test** submit/run scripts for the chosen queue (§11.2)
   and the **run universe** (§4.8, same precedence as §8.3), recording the run
   universe in the test-run metadata so a queued run applies it on the compute
   node without touching the MDB (D11).
4. Allocate the next `results-%04d` (or overwrite the active one with
   `--overwrite`/`-f`), make it active (§9.2 mechanics), and compute the topology
   variable set (§8.5).
5. **Drive the testsuite.** The (test) runscript is responsible for exporting
   `CCTK_TESTSUITE_RUN_COMMAND` and `CCTK_TESTSUITE_RUN_PROCESSORS`
   (`simfactory-docs.txt` §6.4) and invoking `make @CONFIGURATION@-testsuite
   PROMPT=no`, with the effective **run** env-setup applied (auto-prepended for
   `.sh`, author-emitted via `@ENV_SETUP@` for `.py` — §6.1). Because thorn
   tests are written for 1–2 MPI ranks, a testsuite run does NOT fill the node:
   with no `-n`/`-T`/`-t` flag, `TASKS` is the routed script's
   `tasks` setting (§4.2, mode-relevant script first), else **2**. cactup
   exposes the values the script needs: `@TASKS@` (→
   `CCTK_TESTSUITE_RUN_PROCESSORS`), the
   run-command pieces (`@EXECUTABLE@` and the machine's launcher, exactly as a
   normal runscript builds its `mpirun`/`srun` line — this is why tests get their
   own runscript), `@TESTSUITE_SELECT@` (the selection, default `all`), and
   `@TESTSUITE_RESULTS_DIR@` (the active `results-%04d`, §11.9).
6. **Redirect results into test-home, keep the source tree clean.** cactup points
   the flesh testsuite target's output at `@TESTSUITE_RESULTS_DIR@`. (**ASSUMPTION
   / implementation detail:** the exact hook depends on the flesh version — prefer
   the target's own output-directory option when present; otherwise cactup makes
   `configs/<config>/TEST/<machine>` a symlink into the results dir before
   running, so the harness writes straight into test-home and only a symlink is
   left in the tree. Either way cactup **never** does simfactory's `copytree` of
   the built config — §11.10.)
7. Parse the harness's pass/fail summary, record it in `test.toml`
   (`[results] passed/failed`, §11.8), print a one-line summary, and **exit
   non-zero if any test failed** (so `test run` is CI-usable). `cactup test
   show <name>` reprints the last run's results.

**No chaining, no restart bookkeeping.** A testsuite is a single
job: §8.8's auto-chaining and the stale-restart reaper **do not apply** (nor does
checkpoint recovery, but that is nobody's business in cactup now — §8.8).
`--wall-time` is a single scheduler
reservation for the one job (no splitting). This is the largest simplification
versus the simulation path and the reason tests get their own, thinner code path
instead of a `--testsuite` flag bolted onto `sim`.

**Compute-node re-invocation (`test submit`).** As with `sim submit` (§8.3.1),
the generated test submitscript re-invokes cactup on the compute node, passing the
run target explicitly so it needs neither the global DB nor the registry:

```
@CACTUP@ test run @TEST_NAME@ \
    --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ \
    --results-id=@RESULTS_ID@
```

`--test-dir` (the absolute test-run directory) + `--results-id` fully identify the
result set; `cactup test run` in this mode reads the config, topology, selection,
and run universe from `.cactup/test.toml` (§11.8) and drives the testsuite as
above. It holds the per-run `running.lock` and touches `heartbeat` (§11.8) for the
same liveness reasons as a sim run, but there is no reaper/chain handoff to
perform. `--no-universe`/`--universe` and the §4.8 run-universe wrapping apply to
the `make …-testsuite` shell exactly as they wrap a normal runscript.

### 11.7 Managing test runs

- **`cactup test list [--long] [--all]`** — lists the active installation's
  test runs from the `tests.toml` registry (§11.8), or unions every
  installation's with `--all` (the §8.1 cross-install discipline). Per-run display
  state is coarser than a sim's (no restart chain): `RUNNING`/`QUEUED`/`HOLDING`
  from the active result set's live job status, `DONE (passed/failed)` once the
  job is `U` and a summary was recorded, `ERROR` on `E` (after the run
  recorded `finished`, a job the scheduler still lists is `QUEUED AGAIN`
  when queued or held, `STILL LISTED` when running: leaving the queue, or
  starting again; listed in a state no pattern reads, it is the ended job),
  and `UNKNOWN` where the status query failed for a
  run that has not recorded `finished` and whose lock does not say it runs. The rules below are shared
  by `list`, `show`, `stop`, `delete` and the guard before a new run
  (`TestRun::pending_job`).
  - **Which job is asked about.** Only a submitted run has a job to ask the
    scheduler about: an interactive run's `job-id` is the pid of the cactup
    that ran it, and once that cactup is gone the pid can be any other
    process's (on the generic machine, `ps` would find it, and `stop` would
    stop its process group). A run that recorded `finished` (its end
    records it, and so does `test stop`) is still asked about on a batch
    scheduler (`job-ids = "scheduler"`, §10), which may requeue its job
    after its run recorded its end (preemption, `scontrol requeue`,
    Torque's `qrerun`), within the requeue window (14 days after
    `finished`, §10), and a requeued job that runs clears `finished` as it
    starts (the compute side, under the test lock). After `finished` a job
    listed in a state the patterns read is still listed (`Job::Listed`:
    queued again, or leaving the queue, §10; one in a state no pattern
    reads is the ended job, `Job::Ended`: nothing to stop, `delete` goes
    ahead): `list` shows it `QUEUED AGAIN` or `STILL
    LISTED`, `stop` asks the scheduler to stop it (recording nothing else;
    one the scheduler will not stop leaves the run's end standing),
    `delete` refuses it without `-f` (wait until it leaves, or `test stop`
    it) and stops it with `-f`, and a new `test run` or `test submit`
    refuses beside it (`-f` stops it). A status query that fails after
    `finished` (`Job::Unanswered`) takes the safe reading for each (§10):
    `list` shows the recorded end, `delete` notes it and goes ahead, `stop`
    asks the scheduler to stop the job in case it was queued again, saying
    it could not ask, and records `job-stopped` in `[timestamps]` (settled,
    not asked about again, §10), and a new `test run` or `test submit`
    refuses without `-f`, printing the failed query and naming `test stop`
    (`-f` stops it). After a failed query, a stop the scheduler refuses
    saying (by `unknown-job-pattern`) it does not know the job is said so
    and taken as the job ended (settled); any other failure of the stop
    command, and any after the scheduler listed the job, is an error with
    nothing recorded. Only a run made for this machine (its `machine`)
    is asked about after `finished`. Where
    job ids are pids (`job-ids = "pids"`: the generic machine and those
    `machine create` makes from it; in the MDB athena, et-juphub, hal1,
    hal2, hedges, hopper, mel5, omnia, saturn and spine; its `submit`
    backgrounds the script), nothing requeues a job and a run with
    `finished` is not asked about again; a submitted run's job is asked
    about and stopped only on the host recorded at submit while its pid's
    process has the start time recorded then (§10). One that ended without
    recording it (killed, the host rebooted) and whose pid is now another
    process's is gone: never asked, never stopped. One recorded on another
    host is never asked about or stopped here either, and never taken for
    gone while the run's `running.lock` is live: `stop` says it runs on that
    host (named) and to stop it there, recording nothing, and `delete`
    refuses, `-f` too; with the lock let go (or stale) it is taken as ended.
    A job whose process does not lead its own process group is never
    stopped (§10). A run recorded by an older cactup (no `job-host`) is
    asked about only where its pid has a process here that started no later
    than the run was submitted, and never stopped: `stop`, `delete -f` and
    the `-f` of a new `test run` or `test submit` refuse.
  - **A run held without a job the scheduler lists.** An interactive run is
    `RUNNING` while its `running.lock` is held; its pid never goes to the
    scheduler (a batch scheduler knows no pid, and the lock may be another
    host's): `stop` says to interrupt it where it runs (Ctrl-C), as `build
    stop` does, or that it ended without letting go of the lock (on another
    host, which a lost host or a hangup leaves until it expires), and
    `delete` refuses, `-f` too; so for a submitted run that recorded its end
    (its job dealt with by `stop`, or over) whose lock lingers and whose job
    the scheduler does not list live (it is ending, or ended without letting
    go). A submitted run that has not recorded its end, whose `running.lock`
    is held though the scheduler here does not list its job, runs where that
    scheduler cannot see it (another host), or it ended without letting go
    of the lock (which expires, §2.3), or, on a batch scheduler that cannot
    tell a failed query from a job it does not know (no
    `unknown-job-pattern`, §10), the query failed: `stop` and `delete` say
    which it may be and leave it, `-f` too.
  - **A job listed in a state no pattern reads,** before the run recorded
    its end, may be suspended (Slurm's `S`), exiting (Torque's `E`) or over
    (Slurm and Torque list an ended job for a while: `CD`, `F`, `CA`, `C`):
    `stop` asks the scheduler to stop it, and records `finished` if it took
    the request (stopped, or ended before: Slurm's `scancel` takes an ended
    job without a word, so `stop` says only that it asked). A stop command
    that fails is judged by the one rule every stop path uses
    (`Scheduler::stop_judged`, §10): it settles the job only where its
    output matches `unknown-job-pattern` (the scheduler saying it does not
    know the job), and then `stop` records `finished` unless the run's
    `running.lock` is held (nothing of the run holds the lock, so it is
    taken as ended); any other failure (a timeout, the controller not
    reached, Torque's `qdel` of a completed job: "Invalid state") is an
    error, nothing recorded, until the scheduler stops listing the job.
    `delete` refuses it without `-f`, and with `-f` stops it, by the same
    rule: a failed stop is an error and nothing is deleted, unless the
    scheduler says it does not know the job and the run's `running.lock`
    is not held. A job listed in a read state after the run's end
    (`Job::Listed`): any failure of the stop command is an error, for
    `stop` and `delete -f` alike. Listed so after the run recorded its end,
    a state no pattern reads is the ended job (above).
  - **What `stop` records.** `finished`, once the scheduler took its stop,
    or refused it saying it does not know the job with nothing of the run
    holding the lock; a status query
    that found no job records no end, though the status cache says `U`. A
    status query that failed (where the machine sets
    `unknown-job-pattern`) for a run that has not recorded `finished` is an
    error: `stop` and `delete` refuse with it, as does the guard before a
    new run; after `finished`, see above (`Job::Unanswered`). A
    status query or a stop command
    Ctrl-C ends is no answer and no refusal: the command stops,
    "interrupted", and nothing is deleted or recorded.
- **`cactup test show <name>`** — one test run in detail.
- **`cactup test stop <name> [-f]`** — the §8.6 `stop` semantics for the
  active result set's job (there is no `clean`: no checkpoints/Formaline tarballs
  to dedup, no chain to deactivate beyond removing the active symlink).
- **`cactup test delete <name> [-f]`** (the required surface) — the §8.7
  `sim delete` semantics against test-home: refuse a live run without `-f`
  (`-f` stops it first), `shutil.move` the run dir into
  `<test-home>/TRASH/<test-run-id>/`, remove its `tests.toml` entry, and run
  executable-cache GC (a test run counts as a live `build-id` reference until
  trashed/purged; `--purge`/`-f` removes outright and drops the reference
  immediately). `test-run-id` reuses the §9.1 `simulation-id` string format
  (`test-<name>-<machine>-<hostname>-<user>-<timestamp>-<pid>`) so it names the
  `TRASH/` subdir unambiguously.
- To delete the config a test run used, `cactup config delete <name>` (§7.1);
  it warns when registered test runs still reference it.

### 11.8 Metadata files

Following D6/§9.3 (per-thing on-disk TOML, `schema`-versioned, backward-compatible
reads), the test subsystem adds:

- **`installation.toml` gains one key** (§8.1): `test-home` (the resolved
  per-alias test output root, resolved at install like `sim-home`). There is no
  separate active-config pointer — test runs use `active-config` (§7.4).
- **Per-installation test-run registry** `<installation home>/.cactup/tests.toml`
  — the test analog of `simulations.toml` (§8.1): `<TestName>` → `{ dir,
  config, created }`. The `test` management subcommands locate a run by name through it;
  mutations go under the per-installation lock (§2.3, item 5), which now also
  guards `tests.toml`.
- **Per-test-run metadata** `<TestName>/.cactup/test.toml`:
  ```toml
  schema = 1
  name = "et-tests"
  config = "et-cpu"                 # the config under test
  config-id = "…"
  build-id  = "…"
  machine = "mel5"
  alias = "et-dev"
  test-run-id = "test-et-tests-mel5-…-…"
  select = "all"                    # or the resolved selector list
  # topology + scheduler, as a restart records them (§9.3), for the single job:
  queue = "local"
  nodes = 1
  tasks = 4
  tpn = 4
  cpus = 1
  walltime = "1:00:00"
  allocation = "…"
  job-id = "…"
  job-host = "…"                    # job-ids = "pids" only: where the pid ran (§10)
  job-start = 123456                # …and its process start time (§10)
  status = "U"                      # last observed live status (cached; §8.6)
  universe = { name = "et-sif", wrapper = "…" }   # resolved run universe, or absent
  [vars]                            # frozen §6.3 variable set (D11)
  TASKS = 4
  [knobs]                           # frozen knob snapshot for @KNOB(…)@ (§5.1, D11)
  allocation = "hpc_xxx"
  [results]                         # written when a run completes (§11.6)
  passed = 42
  failed = 3
  results-id = 0                    # the results-%04d this summary belongs to
  [timestamps]
  created = "…"
  submitted = "…"
  finished = "…"
  job-stopped = "…"                 # a stop after the end settled the job (§10)
  ```
  Plus the liveness files under the same `.cactup/`: `running.lock` and
  `heartbeat` (§9.3 semantics; consulted by `test stop`/`show`, not by any
  reaper). There is **no** `exe` link (§11.5) and no `restart.toml` (a test run
  has result sets, not restarts).

### 11.9 Variables added

The §6.3 canonical variable set gains a small **test-only** group, available to
test runscripts/submitscripts (and their `.py` forms) — never leaked into
normal sim/config substitution:

- `TEST_HOME` — the per-alias test output root (§11.5), the test analog of
  `SIM_HOME`.
- `TEST_DIR` — absolute path to this test run's directory (passed to the
  compute-node re-invocation as `--test-dir`, §11.6), the analog of
  `SIMULATION_DIR`.
- `TEST_NAME` — the test-run name (analog of `SIMULATION_NAME`).
- `RESULTS_ID` — the active `results-%04d` id (analog of `RESTART_ID`).
- `TESTSUITE_RESULTS_DIR` — absolute path to the active `results-%04d`, where the
  harness must write (§11.6, step 6).
- `TESTSUITE_SELECT` — the test selection (`all` or the resolved selector list,
  §11.3), the successor to simfactory's `select-tests`.

`CONFIGURATION` (§6.3) is the config name for `make @CONFIGURATION@-testsuite`;
`TASKS` (§6.3) feeds `CCTK_TESTSUITE_RUN_PROCESSORS`; `EXECUTABLE`, `SOURCEDIR`,
`ENV_SETUP`, and the topology/scheduler variables are the existing §6.3 ones. No
new *build-time* variables are needed — the config is built by ordinary
`cactup build` (§7.8).

### 11.10 Deliberately not ported from simfactory's testsuite

- **The monster simulation directory.** No `output-NNNN/exe/` dir, no `copytree`
  of the built config into the run dir, no `rsync` of arrangement test data
  (`copyTestsuiteData`, `simfactory-docs.txt` §13.7). cactup runs the testsuite
  from the source tree and redirects only its *results* into test-home (§11.5,
  §11.6).
- **The `output-0000-active → .` self-link special case.** cactup uses the normal
  §9.2 active-symlink mechanics against `results-%04d`; there is no self-link hack.
- **The empty-parfile `""` sentinel** and the `--testsuite`/`--select-tests` flags
  bolted onto `sim create`/`sim submit`. Test selection is the positional
  `[<test>…]` on `test run`/`test submit` (default all), and there is no parfile.
- **Overloading simulation state.** No `testsuite`/`select-tests` keys on
  `simulation.toml` (§9.3 already notes their absence); testsuite state lives only
  in `test.toml` (§11.8), and testsuite output lives only under test-home — the
  two requirements this section exists to satisfy.

---

## 12. Logging & errors

Port of `simfactory-docs.txt` §22, adapted to Rust (`anyhow`, existing style):
- `log.txt` per simulation, append mode, preserved line format
  (`[LOG:<ts>] <a>::<b>`) so any tooling that reads it keeps working.
- User-facing errors via the existing `anyhow` + `colored` conventions in
  `src/main.rs`. cactup does not adopt simfactory's single global `log/` file.
- Exit codes: `0` success, non-zero on error (cactup may use distinct codes per
  failure class — an improvement over simfactory's uniform `1`).

---

## 13. Data-format summary

| Artifact | simfactory | cactup |
|----------|-----------|--------|
| Global state | n/a (per-tree) | `~/.cactup/database.json` (JSON) — installs, active install, knobs |
| Machine def | `mdb/machines/<m>.ini` | `mdb/<m>/meta.toml` (TOML) |
| Machine discovery | `aliaspattern` regex | `mdb/<m>/hostname.regexp` (Rust regex), then `mdb/<m>/discover.py` |
| Config DB / defs | `etc/defs.ini` + `etc/defs.local.ini` | **removed**; → knobs + machine meta |
| OptionList | `mdb/optionlists/<m>.cfg` | `mdb/<m>/optionlists/<flavor>.toml` (rendered to native `.cfg` before make — §7.8) |
| SubmitScript | `mdb/submitscripts/<m>.sub` | `mdb/<m>/submitscripts/<script>.{sh,py}`, routed by `[submitscripts]` |
| RunScript | `mdb/runscripts/<m>.run` | `mdb/<m>/runscripts/<script>.{sh,py}`, routed by `[runscripts]` |
| BuildSubmitScript | n/a (`cactup build` always ran on the login node) | `mdb/<m>/buildsubmitscripts/<script>.{sh,py}`, routed by `[buildsubmitscripts]` — optional; only on machines that hand builds to the scheduler (§7.9) |
| Parfile | user-supplied `.par` / executable `.rpar` | user-supplied `.par` (literal `@NAME@`) / `.py` form (JSON-on-stdin, emits `.par` to stdout — §6.1/§6.2) |
| Config metadata | `configs/<name>/properties.ini` | `configs/<name>/cactup-config.toml` |
| Build attempt | n/a (build output went to `cactup-build.log` in the config dir) | `configs/<name>/.cactup-builds/%04d/build.toml` + frozen `build-script` (and `submit-script` when queued) + `build.out`/`build.err` — one per build, foreground or queued (§7.9) |
| Sim metadata | `SIMFACTORY/properties.ini` | `.cactup/simulation.toml`, `.cactup/restart.toml` (schema-versioned) |
| Sim detection | dir has `SIMFACTORY/properties.ini` | dir has `.cactup/simulation.toml` (greenfield — D10) |
| Sim output dirs | `output-%04d/…` | **identical (preserved)** |
| Active restart | `output-NNNN-active` symlink | **identical (preserved)** |
| Substitution | `@NAME@` + `@(expr)@` + `@ENV()@` | **`@NAME@` + `@ENV(NAME)@`** (unset/empty env = hard error); `.py` for logic (JSON-on-stdin convention, §6.1) |
| cactup binary var | `@SIMFACTORY@` | `@CACTUP@` |
| Machine detection | `aliaspattern` regex on hostname | `hostname.regexp` first, `discover.py` second (all scripts in one `python3`); result cached in DB as one `detected` record stamped with hostname + login session, re-verified when either changes (§4.3) |
| Per-installation state | n/a | `<installation home>/.cactup/installation.toml` (active config, sim-home, test-home, root-dir) + `simulations.toml` (name→dir registry) + `fetch-state.toml` (per-repo URL/branch/HEAD from the last fetch — §3.2) + `<installation home>/installation-source.th` (pristine as-fetched thornlist, the hand-edit guard baseline — §3.2) |
| Sim root key | machine `basedir` | machine `simulation-home` (optional; falls back to `~/.cactup/simulations`) — §8.1 |
| Test-suite command | `sim create --testsuite` (overloads `sim`) | `cactup test run`/`submit` against any built config (own command tree — §11) |
| Test output root | inside a simulation dir (`output-NNNN/exe/…`) | machine `test-home` (optional; falls back to `~/.cactup/tests`) — §11.5 |
| Config under test | n/a (a `testsuite` property on a sim) | any built config; `--config C` defaults to the active config (no separate test-config kind) — §11.1 |
| Test run metadata | sim `properties.ini` + `output-NNNN/exe/` copytree | `<test-home>/…/<name>/.cactup/test.toml` + `tests.toml` registry (§11.8); no copytree (§11.10) |
| Test-script marking | separate faked machine defs | `test = true` on the script's route in `[runscripts]`/`[submitscripts]` (§11.2) |
| Install root key | machine `sourcebasedir` (source base; also sync/disambiguation) | machine `install-home` (optional default install prefix; falls back to `~/.cactup/cacti`; `--install-prefix` overrides) — §4.2 |
| Locking | none (per-tree) | `link()`-based (NFS-safe) global-DB lock + per-sim lock + per-config build lock + per-installation lock + per-installation fetch lock (heartbeat) (D11, §2.3) |
| Execution universe | faked via separate machine defs (e.g. `db-sing-*`) | `[universes.*]` command-wrapper in `meta.toml`; wired for `cactup build`, `sim run`, and `sim submit` (§4.8) |
| Queue-submitted build | faked via a `[universes.*]` wrapper around `make` (the qbd hack this design retires — §7.9) | first-class: `[build].default-action`/`queue`/`walltime`/… + `[buildsubmitscripts]` (§4.2); `build submit` goes through the same `Scheduler` abstraction as `sim submit` (§10) |

---

## 14. Open items / assumptions to confirm

Each is marked **ASSUMPTION** inline above; collected here:

1. MDB source: git clone into `~/.cactup/mdb` (prod) vs hard-coded dev path; a
   `--mdb-path` override (§2.2, §4). **Resolved by D14 (§17):** dist builds
   sync the `mdb` branch into `~/.cactup/mdb/{repo,<sha>,gen-<N>}`; dev builds
   read the repo's `mdb/`.
2. Python runtime: shell out to `python3` for `discover.py` (one process for
   all of them) and `.py` scripts rather than embedding CPython (§4.3).
3. `interactive` command dropped for v1 (§3.1).
4. `--virtual` prebuilt-executable build kept (§7.7).
5. `sim delete` moves to `TRASH/` by default; permanent removal behind an
   explicit flag (§8.7).
6. Short job-name obfuscation word lists dropped; truncation rules kept (§9.1).
7. SMT not exposed as a topology flag in v1 (§8.5).
8. `mail` auto-derived from the git identity (like simfactory `setup`) and
   overridable as a knob; `user` is the login name, not a knob (§5).
9. `.py` script calling convention is JSON-on-stdin with a fixed preamble
   binding globals (§6.1) — flag if you'd prefer env vars or a generated
   assignment preamble instead.
10. Checkpoint buffer defaults to `max(reserved-walltime/24, 10 min)`, overridable
    with `--checkpt-buffer`; it only sets the *exposed* `@CHECKPOINT_WALLTIME@`
    hint variables (hard wall − buffer). cactup reserves the full hard wall and
    does not inject or consider any Cactus termination parameter (§8.8).
11. Test-suite support is a first-class `cactup test …` tree with its own
    configurable **test-home** output root; it runs against any built config
    (default the active config), with no separate test-config kind (D3, §11).
    Softer choices inside §11 to confirm:
    (a) a testsuite runs the config's normal binary; a DEBUG run is just `config
        build --flavor <debug>` (§4.4, §11.4);
    (b) a test run uses the config's **live** built binary rather than freezing a
        private copy, since it is one-shot (§11.5);
    (c) results are redirected into test-home via the flesh testsuite target's
        output-directory option when available, else a `configs/<config>/TEST/…`
        symlink — the exact hook depends on the target Cactus flesh version
        (§11.6). None of these change the two hard requirements (separate command
        tree, separate configurable output root).
12. Schema/version handling: versioned formats read old, refuse newer, keep
    unknown keys, and are upgraded in memory on read (never rewritten on read)
    (§2.5).
13. Universes (§4.8): generic command-wrapper (`wrapper-argv` prefix form default,
    `wrapper`/`@COMMAND@` template power-form), wired for all three seams —
    `cactup build`, `sim run`, and `sim submit` — via one `[universes.*]` registry
    and a uniform resolution rule. The **run** universe is the load-bearing one
    (containerized simulations); the **submit** universe is included for
    generality but is rarely useful (it wraps `sbatch`, not the job — see §4.8).
    A config built in a universe **coerces** its simulations into that same
    universe at run time by default (§4.8 precedence step 2), overridable per-CLI
    or opted out via the optionlist `[cactup].coerce-run-universe = false`.
    Flag if you'd prefer a different representation or want the temp-script-file
    (`@COMMAND_FILE@`) power-form instead of the `@COMMAND@` template.
14. `max-gpus-per-node` filled from the login host at load (§4.6) is trusted
    like a declared one: it bounds a GPU run's room per node (§8.5), and so
    the node counts derived from it. Unlike `max-cpus-per-node` it is not
    marked detected, because marking it would change existing defaults.

---

## 15. Mapping checklist (every simfactory subsystem accounted for)

| simfactory subsystem (`simfactory-docs.txt` §) | cactup disposition |
|---|---|
| 2–3 bootstrap/dispatch | Rust binary + clap (§3) |
| 4 commands | mapped (§3.1) |
| 5–6 option system/precedence | clap + knob precedence (§5.1) |
| 7 INI parser | TOML (serde) |
| 8 machine DB keys | `meta.toml` (§4.2), remote/archive keys dropped |
| 9 machine detection | `hostname.regexp` / `discover.py` (§4.3) |
| 10 defs layering | removed; → knobs/meta (§5.2) |
| 11 `@VAR@` engine | literal `@NAME@` + `.py` escape hatch (§6) |
| 12 optionlists/run/submit | flavors and queue-routed scripts (§4.4, §6.2); test-marked scripts (§11.2) |
| 13 on-disk layout | **preserved** (§9) |
| 13.7 testsuite layout / `copyTestsuiteData` | `cactup test` subsystem: test-home output root + `test.toml`; monster `output-NNNN/exe/` copytree **not** ported (§11) |
| 14 lifecycle | §8 |
| 15 properties.ini | `.cactup/*.toml` (§9.3) |
| 16 build | §7 |
| 17 sync | **dropped** (D1) |
| 18 remote/SSH | **dropped** (D1) |
| 19 archive | **dropped** (D2) |
| 20 setup decision trees | `cactup machine create` + `generic` fallback + autodetect (§4.6, §4.7); knobs (§5) |
| 21 distribute/bench tools | out of scope (external test harnesses) |
| 22 logging/errors | §12 |
| 23 bugs/quirks | fixed where noted (§6.1, §9.3) or N/A |
| 24 recommendations | honored (§9 contract, inferred state) |
```

---

## 16. Wisdom

`cactup wisdom` prints one random message from a corpus compiled into the
binary — a mix of **feature tips** (a concise description of a useful or
obscure cactup feature with a copy-pasteable call to action) and **zen
entries** (mature, practically applicable words of wisdom; direct quotes
carry visible `— Name` attribution as part of the printed text).

**Corpus** — `resources/wisdom.txt`, embedded via `include_str!`
(the file never ships to users; edits are compile-time only):

- Entries are separated by lines containing only `%`. Leading, trailing,
  and doubled separators are harmless (empty entries are dropped).
- Lines whose first non-whitespace character is `#` are comments — used to
  record the source of anything pulled from the internet (attribution in
  the file is required for such entries). Never printed.
- An entry whose first line is exactly `!zen` is a zen entry; the marker is
  stripped from display. Anything unmarked is a feature tip.
- The corpus is parsed and validated at **build time**: `build.rs` (sharing
  the parser in `src/wisdom_parse.rs` via `include!`) checks it (non-empty,
  both kinds present, no tabs, ≤ 100 columns, every zen entry attributed)
  and generates static `TIPS`/`ZENS` slices into `OUT_DIR`, so a malformed
  edit fails `cargo build` itself and the binary does zero parsing at run
  time.

**Random post-command wisdom** — after any *successful* command, cactup may
print one entry to **stderr**, each line dimmed, preceded by a blank line,
so it reads as decoration rather than output. Controls:

- `wisdom-frequency` knob (§5): `off` (never), `rare` (1/15), `normal`
  (1/8, the default), `chatty` (1/4), `always` (1/1).
- `wisdom-kind` knob (§5): `relevant` = feature tips only; `all` (default)
  = tips mixed with zen entries. When `all`, a zen entry is chosen 25% of
  the time (a dev-time constant in `commands/wisdom.rs`, not a knob).
- Suppressed when stderr is not a terminal (pipes, scripts, job logs), on
  the compute-node path (`sim run --sim-dir …` — D11 hermeticity: no DB,
  no decoration in scheduler logs), after the log-follow views (`sim log` /
  `test log` with `-f`/`-o`/`-e`, which end via Ctrl-C), after `cactup
  wisdom` itself, and after any failed command. Decoration must never fail
  a command: any problem in the hook (unreadable DB, empty corpus) is a
  silent no-op.

---

## 17. Distribution, self-update & MDB generations (D14)

### 17.1 What CI publishes

One workflow (`.github/workflows/ci.yml`; jobs `stamp`, `test`, `mdb-compat`,
`build`, `docs`, `site`, `publish-mdb`, `deploy`) runs on every push and PR;
only `master` publishes. The GitHub Pages root (`update-url`, default
`https://max-morris.github.io/Cactup`) holds:

```
index.html, users/…, authors/…, …    # the docs site (cactupdocs) at the root
cactup-init.sh                       # the installer
latest.json                          # the version manifest below
<target>/cactup                      # stable alias, for manual downloads
<target>/cactup-<build>              # immutable, what latest.json points at
<target>/cactup.sha256               # "<sha256>  cactup-<build>"; the installer
                                     # reads it first, then fetches that file
cactup-offline.tar.gz                # the installer for a host without network
```

for `<target>` ∈ {`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`}.

```json
{ "build": "a1b2c3d", "date": "2026-09-24T12:00:00-05:00", "mdb_generation": 2,
  "targets": { "x86_64-unknown-linux-musl":
               { "path": "x86_64-unknown-linux-musl/cactup-a1b2c3d",
                 "sha256": "…", "size": 11534336 }, … } }
```

**The offline archive.** `cactup-offline.tar.gz` unpacks to `cactup-offline/`:
`install.sh`, `cactup-init.sh`, `<target>/{cactup-<build>,cactup.sha256}` for
both targets, and `mdb.git`, a bare repository whose `mdb` branch is the
commit that `publish-mdb` pushes. It is one file under a stable name: nothing
in it can come from two releases, however the CDN caches it. `install.sh` runs
`cactup-init.sh` with `CACTUP_UPDATE_ROOT` set to its own directory. Given a
directory, the installer copies where it would download, and then has the build
just installed run the hidden `cactup update --mdb-from <dir>/mdb.git` (§17.4),
before `bin/cactup` points at that build. All else (detection, checksum,
layout, `PATH`) is the same code. CI installs the archive in a network
namespace without interfaces and lists the machines.

Readers are lenient (unknown fields ignored); `build` must match
`^[0-9a-f]{7,40}$` and `path` must be relative without `..`.

**Build id = the last commit that touched a build input** (`src build.rs
Cargo.toml Cargo.lock resources mdb/GENERATION mdb/generic`), abbreviated to
7 hex; `date` is that commit's committer date (`%cI`). A docs- or MDB-only
push therefore has the same id, and CI republishes the live binaries (fetched
from the current site and verified against `latest.json`) instead of
rebuilding. `--version` prints `0.1.0 (a1b2c3d 2026-09-24, mdb generation 2)`,
or `0.1.0 (dev build, mdb generation 2)` for an unstamped build.

**Ordering and caching.** `publish-mdb` (push `git subtree split --prefix=mdb`
to `refs/heads/mdb`) runs before `deploy`, so a binary of a new generation is
never live before an MDB commit of that generation exists. The reverse window
(an old binary sees the new generation before the new binary is live, up to
the ~10 min Pages CDN TTL) yields only the generation warning, whose text
says a release may still be propagating. The CDN caches each file
independently, so `latest.json` names the immutable `cactup-<build>` path, and
a 404 or checksum mismatch means "retry later", never an error. Runs are
serialized per ref (no cancellation on `master`), so two pushes cannot deploy
out of order.

### 17.2 Versioned binaries and self-update

Dist builds install as `~/.cactup/bin/cactup-<build>` with `bin/cactup` a
symlink to the current one. `@CACTUP@` is the versioned path (§6.3), so a job
keeps its exact build. An update: `LinkLock` on `bin/.update.lock`; download
into a temp file in `bin/`; check size and SHA-256 **before** executing
anything; run `<tmp> --version` (≤ 10 s, must print the build id); persist as
`cactup-<build>`; atomically replace `bin/cactup` with a symlink to it (safe
while the old binary runs); stamp the previous target `cactup-<old>.retired`.
Nothing is deleted automatically: a restart chain re-submits itself under
the build it started with, and every submit script it writes names that
file, so an automatic prune would break long chains. `cactup update --prune`
removes builds that are neither the link target nor the running executable
and whose `.retired` stamp is over 30 days old (fileserver clock, §2.3),
listing each one; a job whose build was pruned must be submitted again.

### 17.3 The update check and `cactup update`

Before dispatch, an interactive (stderr is a tty) dist build not on a
compute-node path (D11), not running `cactup knob` (the user is configuring
it) or `cactup update`, and not already re-executed (`CACTUP_UPDATED`) fetches
`latest.json` at most once per 24 h (`~/.cactup/update-check`, stamped on
success and on failure, but not when an automatic install finds the release
still propagating — missing, or not matching `latest.json` — so the next
command retries; connect 5 s, total 10 s; failures silent). Builds are
ordered by date (RFC 3339, compared as instants): a strictly later published
date is newer; an equal or unparseable date with the same build (one id a
prefix of the other) is up to date; anything else is the server being older,
never installed. Then per
`autoupdate`: `notify` prints one line (``cactup <b> is available (you have
<a>); run `cactup update` ``); `auto` installs (§17.2) when the running binary
is in `bin/` and named `cactup` or `cactup-<hex>`, then `exec`s the new
binary with the same argv and `CACTUP_UPDATED=1`; `off` does nothing.
`cactup update` does the same unconditionally (binary first, re-exec as the
new binary, then a forced MDB sync unless `--mdb-path`); `--check` only
reports. Dev builds refuse `cactup update`.

### 17.4 MDB sync

Dist builds resolve the system MDB through `mdb::sync` (dev builds read the
repo's `mdb/`; `--mdb-path` bypasses both). Layout under `~/.cactup/mdb/`:
`repo/` (bare, fetch-only clone of the `mdb` branch into `refs/mdb/head`),
`<sha>/` (exported trees), `gen-<N>` (relative symlink → `<sha>`, swapped
atomically), `.synced-<N>` (throttle stamp: `tip_generation`, `tip`,
`commit`), `.lock` (`LinkLock`). A sync is skipped when `gen-<N>` exists and
the stamp is younger than 6 h; otherwise, under the lock, after a 5 s TCP
preflight (skipped behind a proxy: an `*_proxy` variable, or git config's
`http.proxy`, `https.proxy` or `http.<url>.proxy`), cactup fetches the branch
(anonymous remote at `mdb-url`) on a watched helper thread (gix's http
transport has a 20 s connect timeout and reqwest's default 30 s idle timeout
on the headers and each body read; git://, ssh and file transports have no
timeout of their own; and gix checks the interrupt flag only between
phases). The watcher abandons the fetch as a network failure once no
progress has been reported for 30 s (the bound that matters for the
non-http transports), or 5 min have passed in all, so a server that accepts
the connection and never answers cannot hang every sync; on an interrupt it gives the fetch 700 ms to unwind
(dropping gix's lock and pack temp files), then fails "interrupted". It reads
`GENERATION` at the tip, and walks first-parent history back to the newest
commit whose `GENERATION` equals its own N (a missing file = generation 0,
stop). That commit is exported to `<sha>/` (verified to carry `GENERATION ==
N`) and `gen-<N>` is swapped to it. The stamp is written on success **and** on
network failure, so an offline host pays the timeout at most once per
interval; a failure with an existing link keeps it (one yellow line), a
failure with none is a hard error pointing at `cactup update` from a
networked host or `--mdb-path`. Trees no link references are pruned 24 h
after they were retired. A tip generation newer than N produces the loud
warning ("the machine database has moved to generation M; this cactup
(generation N) keeps using the last generation-N revision. Run `cactup
update` (if that reports up to date, a release is still propagating; retry
later)"). Compute-node paths (D11) never open the MDB, so never sync.

`cactup update --mdb-from DIR` syncs from the repository in `DIR` instead,
with no network and no git on the host: it indexes the repository's packs into
`repo/` and moves `refs/mdb/head` to its `mdb` branch, unless that commit is
already in the history of the ref (an older archive never takes a newer copy
back). Then it goes on as a fetch does, stamp included.

### 17.5 MDB generations

`mdb/GENERATION` (an integer, compiled into the binary as `MDB_GENERATION`)
and `mdb/GENERATIONS.md` (one `## Generation N` entry per generation: what
changed, what the automatic overlay migration does, and the hand recipe) version the published MDB. Unlike all
other on-disk state, the published MDB has deployed readers, so it carries a
compatibility promise, and the generation is its only mechanism.

**Bump rule (two directions).** Bump when (a) `mdb/` at the new commit would
fail to load or behave differently in the oldest binary of the current
generation, or (b) an overlay written for the current generation would fail
or behave differently in the new binary. Adding optional `meta.toml` keys
counts (the schema is closed). The `mdb-compat` CI job loads every machine in
both directions against the last commit that raised `mdb/GENERATION` to the
current number (a bump reverted later does not move it); the rest (template
variables, `.py` protocol) needs review. (Optionlist header keys needed
review too while a generation-1 binary silently ignored unknown ones; since
Generation 2 `[cactup]` and `[cactup.runs-on]` are closed, so loading
catches them.) A unit test requires a `GENERATIONS.md` entry for every
generation up to N.

**Generations so far.** *Generation 1* is the first published format.
*Generation 2* is the flavor/script split (§4.2, §4.4, §7.8): the
`[variants.submitscript]`/`[variants.runscript]`/`[variants.buildsubmitscript]`
tables are renamed `[submitscripts]`/`[runscripts]`/`[buildsubmitscripts]`
(same route shape); `[variants.optionlist]` is deleted (flavors are discovered
from `optionlists/*.toml`); the table-level `default-universe` key is removed
(each route that relied on it gets its own `universe`); script routes lose
`default = true` (a script serves exactly the queues it lists, and tests never
borrow normal scripts); each optionlist
header's flat `gpu`/`compatible-queues` move into `[cactup.runs-on]` as
`gpu`/`queues` (alongside a new optional `default-queue`), and the header
rejects unknown keys; overlays set
`[cactup] mdb-generation = 2`. *Generation 3* renames the phase setups
`env-build-setup`/`env-submit-setup`/`env-run-setup` to
`build-env-setup`/`submit-env-setup`/`run-env-setup` (no reader for the old
names: an overlay that keeps them fails to load), adds the provisioning keys
`provision`/`build-provision`/`submit-provision`/`run-provision` (§4.2, §6.1;
rostam's `arm-conda` micromamba block and `x86-modules` Perl stub moved into
`build-provision`), and adds `[scheduler]`'s `job-ids` and
`unknown-job-pattern` (§10); `ENV_SETUP` now carries the provisioning steps
too. Overlays set `[cactup] mdb-generation = 3`. *Generation 4* adds
`[paths].inputs-home`, where `cactup import` keeps a shared simulation's
inputs (§8.9). *Generation 5* adds the drop-line tokens
`@KNOB-OR-DROP-LINE(name)@`/`@ENV-OR-DROP-LINE(NAME)@` (§6), allowed only in
`.sh` scripts, optionlists and parfiles; with `-a` now shorthand for
`-K allocation=` (§5.1), the in-repo machines read the `allocation` knob and
say whether they need it: required ones refuse a submit with none
(`@KNOB(allocation)@`, or a `.py` `CactupError`), optional ones leave the
account line out (`@KNOB-OR-DROP-LINE(allocation)@`, or a `.py` `if`).
*Generation 6* adds a variable's drop-line form `@VAR-OR-DROP-LINE(NAME)@` (§6);
the 41 in-repo `.py` scripts whose only logic was a line written when an
address or `CHAINED_JOB_ID` is set, a refusal without an account (now
`@KNOB(allocation)@`), or none at all, are `.sh` scripts again, and every
in-repo script reads `mail-type` where it hard-coded `ALL` or `abe`. It
removes the variables that only copied a knob (`ALLOCATION`, `EMAIL`, `MAIL`,
`MAIL_TYPE`): scripts read `@KNOB(allocation)@`, `@KNOB(mail)@` and
`@KNOB(mail-type)@`. It retires the `user` and `email` knobs (§5): `@USER@` is
the login name, and `mail` is the one address, defaulting to the git
identity, while `mail-type` loses its built-in `all` (each script names its
scheduler's default). The 5→6 step spells the removed variables in an
overlay's `meta.toml`, optionlists and `.sh` scripts as knob reads (a
universe wrapper renders on the compute node, after the submit that would
have caught them):
`@ALLOCATION@` and `@MAIL_TYPE@` as the reads that render the same, `@EMAIL@`
and `@MAIL@` as `@KNOB-OPTIONAL(mail)@`, as the in-repo machines did, with a
note that `@MAIL@` now falls back to the git identity. In `.py` scripts
it notes a removed variable (it fails loudly where it is rendered, before
anything is queued), and refuses a `.py` read by name
(`globals().get("EMAIL")`, which would come back empty). It refuses a read
of the `email`, `user`, `mail` or `mail-type` knob anywhere (it could
quietly expand to something else).
*Generation 7* adds the topology products `CPUS`, `CPUS_PER_NODE`, `GPUS`
and `GPUS_PER_NODE` (§6.3): db1's, rostam's and wheeler's submit scripts are
`.sh` again, as are expanse's and golub's (each serves one queue, so their
queue tests had one answer), and five run scripts work out their float
ratios in the job's shell. The 6→7 step only raises the number.
`mdb/GENERATIONS.md` carries the step-by-step overlay recipe for each.

**Overlays** (`~/.cactup/machines/<name>/meta.toml`) carry
`[cactup] mdb-generation = N` (written by `machine create`). On load of a
user-layer machine (`Mdb::check_overlay`, before the typed parse): missing →
one warning per process ("assuming generation N", naming the older
generation when its keys give it away), never rewritten; newer → "run
`cactup update`", never downgraded, with the kept copy named when a newer
cactup made one; older → brought forward on disk (below). Hidden directories
are not machines (`Mdb::machines`, `machine_dir`; `machine create` rejects a
name starting with '.'). `machine list` shows an overlay that is refused or
could not be updated annotated instead of failing. A `--mdb-path` directory
whose `GENERATION` differs from the binary's is a hard error (a missing file
is accepted, for fixtures).

**Overlay migration** (`src/mdb/migrate.rs`; plan in
`design/mdb-overlay-migration-plan.md`). The first login command that loads
an older overlay takes a `LinkLock` beside it (`.<name>.migrate.lock`, never
inside the directory; a holder is waited for, up to 60 s, with one line on
stderr), re-reads the stamp, runs `STEPS[N-1..]` in memory over `meta.toml`
and the optionlists (`toml_edit`: comments survive), checks that the result
loads under today's schema, and only then copies the whole overlay into
`<CACTUP_HOME>/machine-backups/<name>/generation-<N>/` (`.2`, `.3`, … when
one is kept already; backups are never pruned) and writes the changed files
atomically, `meta.toml` last, its stamp the commit point. A refusal from the
first step, or from the check, writes nothing, not even the copy. The copy
carries `.committing` before the first write and `.complete` plus a
`NOTES.txt` after the last, so a crashed run is finished by the next load
from the same copy. One line says what was updated and where the old files
are; steps may add `note:` lines, and a step whose generation has optional
changes points at them. A step preserves behavior or refuses (`Stop`): it
does mechanical edits, notes what can only fail loudly later, and stops where
the machine could quietly behave differently; earlier finished steps are kept
and the refusal names the generation reached. Optional recommendations are
never applied, a script is edited only to swap one template token for
another in a `.sh` file (never a `.py` one), and a step never writes a key the target
generation's first binary lacks. Generation 1 is never migrated (the 1→2
step always refuses), 2→3 renames the three phase setups and refuses on an
ambiguous rename or a build-submit script whose `ENV_SETUP` would change, and
3→4 and 4→5 only raise the number. A refusal is short: machine and file,
generation found and wanted, what stopped, then a line of its own pointing at
that generation's section of `GENERATIONS.md` and the stamp to set, and, when
the base still exists, a start-over command that moves the overlay to a hidden
`.<name>.old` (`.<name>.old.2`, … when that is taken) and runs
`machine create`. Transient failures (the lock, I/O)
say nothing needs editing and finish on the next run. Nothing here runs on the
compute path (D11). Enforcement: `every_generation_has_a_migration`,
`every_older_generation_has_snapshots` and `every_snapshot_migrates` (over
`fixtures/mdb-overlays/gen-N/`, taken by `ci/overlay-fixtures.sh`, plus the
`edge/` cases: generation-1 snapshots and the refusal cases must be refused
untouched, the rest must migrate, load, and stay put on the next load), so
every bump ships its step. A step's checks read the files at the step's own
generation, never through today's schema, which later generations may
change.

---

## 18. Build cache (D15)

One cache per cactup instance, shared by every installation and
configuration in it. The goal is that a new installation, or a configuration
rebuilt from scratch after an optionlist edit, compiles only what no build
of this instance has compiled before.

**Status.** Built in stages; the plan and the state of each stage are in
`design/build-cache/`. What exists now is the interposition (§18.2–§18.4)
and the keys (§18.5): with `build-cache = record`, cactup stands in front of
every object compile, works out the key it would be cached under, and logs
it; `cactup cache report` (§18.6) reads the logs. With `build-cache =
serve` it also serves objects from the store (§18.7) and publishes the ones
it compiles (§18.8); `audit` checks every hit by compiling anyway. `cactup
cache stats`, `gc` and `verify` look after the store (§18.9). Fortran is
cached for gfortran (§18.10), and CUDA for `nvcc` (§18.11).

### 18.1 Rules

These hold for every stage, and code in `src/objcache/` is reviewed against
them.

1. **Never a stale object.** A hit must be byte for byte what the compile
   would produce here and now. A false miss is acceptable; a false hit is
   not. Anything the cache does not fully understand is not cached.
2. **Fail open.** The cache must never fail a build, and never change what
   gets compiled, with one exception: a serving cache adds the path map's
   flags to a compile it runs (§18.8), which changes the paths an object
   records and nothing else. The cache sits strictly below `make`: `make` and cactup
   (§7.8) still decide *whether* to compile and *with what*; the cache only
   answers *what the compile would produce*. Every failure inside the
   wrapper or the probe ends in the compile running as `make` asked.
3. **Nothing outside Cactus's object compiles.** No compiler variable and
   no recipe's environment may change, and no build other than Cactus's
   object compiles may behave differently: not an ExternalLibraries build,
   not a configure run, not dependency generation; `config-data` stays as
   configured. That rules out a `make CC=…` override and an optionlist
   rewrite; §18.3 is what is left. (The makes *above* the object sub-makes
   do read the fragment, and it does nothing there: see §18.3.)
4. **Quiet.** A wrapped compile's stdout and stderr are the compiler's own;
   the wrapper adds nothing. (A serving cache passes them on as they come,
   and a hit writes the stored ones, §18.8.) (With `SILENT=no` Cactus echoes its recipes,
   and the echoed compile line then shows the wrapper in front of the
   compiler — that is make's output, and the truth.) The build output says
   in one line that the cache stayed out of a build, or how many compiles
   went through it.
5. **Signals and exit statuses pass through.** The wrapper stands between
   `make` and a compiler: a stop signal must reach the compiler, an ignored
   one must stay ignored, and the wrapper must end the way the compiler
   ended.
6. **Hermetic on the compute node (D11).** The wrapper and the probe read
   the attempt's frozen settings, the configuration directory named in
   them (and `/proc/self/status`), and the store whose root is named in
   them (§18.7). Never the global DB, the registry, the MDB, or knobs:
   `prepare` resolves the store's root from its knob and freezes it.
7. **No eviction without being asked.** Old entries are what make reverting
   a thorn cheap.

### 18.2 What `prepare` freezes

With `build-cache` off, a build attempt and its build script are exactly
what they are without this section. Otherwise `prepare` writes
`<attempt>/cc/config.toml` (`objcache::BuildConf`): the mode, the versioned
cactup binary (`freeze::frozen_cactup`, as for `@CACTUP@`), the configuration
directory and the Cactus root, what keys objects to their platform
(§18.5): the machine, the build universe, and a SHA-256 of the build-phase
environment setup (the setup alone: the provisioning steps, §4.2, run in
subshells and cannot change the environment a compile sees, so they are not
keyed, and what they put on disk that a compile reads, a compiler included,
is keyed where it is read); the store's root (§18.7); and
whether keys use the path map (§18.8, knob `build-cache-relocate`); and
whether warnings are kept exact (§18.5, knob
`build-cache-preserve-exact-warnings`). If that
cannot be written, the build goes on without the cache and says so.

The build script gains one step and changes one (`objcache::Staged`):

```sh
echo yes | make … <name>-config …          # unchanged: real compilers
make … <name>-clean                        # unchanged (only with --clean)
<probe step>                               # may only turn the cache off
<build step>                               # make <name>, reading inject.mk if allowed;
                                           #   then one line: how many compiles it recorded
make … <name>-utils                        # unchanged
```

### 18.3 The probe and the injected fragment

`cactup __cc-probe <attempt>/cc/config.toml` runs inside the build script,
after the configure and clean steps — so where the compiles will run
(compute node, container universe) and after
`config-data/make.config.rules` exists. It declines (exit 3, one line on
stderr, the build goes on uncached, nothing written) when it cannot do its
job there; a container that cannot see the binary at all makes the shell
report 126/127, which the script turns into the same kind of line.

Otherwise it writes `<attempt>/cc/inject.mk`, which `make` reads through the
`MAKEFILES` environment variable for the `make <name>` step alone, and
creates the configuration's `build/` directory if a `realclean` removed it
(the self-test runs there; make would create it moments later). A `build/`
that is a link is named by where it leads, since that is the working
directory make reports. The probe also clears what an earlier run left in
`<attempt>/cc/` (self-test results, the event log). The
fragment redefines Cactus's compile recipes — `COMPILE_C`, `COMPILE_CXX`,
`COMPILE_CU`, `COMPILE_F77`, `COMPILE_F`, `COMPILE_F90` — each copied from
the configuration's own `make.config.rules` with its one compiler reference
replaced:

```make
<attempt>/cc/inject.mk: ;
ifdef CCTK_TARGET
ifneq ($(findstring |<config>/build/,|$(CURDIR)/),)
MAKEFILES := $(filter-out <attempt>/cc/inject.mk,$(MAKEFILES))
ifeq ($(shell <grep -Eq for the stand-down pattern in /dev/null and whichever of $(SRCDIR)/make.code.defn and make.code.deps exist>; echo $$?),1)
define cactup_cc_run
'<cactup>' __cc '<config.toml>' '$(subst ','\'',$1)' '$(subst ','\'',$(SHELL))'
endef
override define COMPILE_C
current_wd=`$(GET_WD)` ; cd $(SCRATCH_BUILD) ; $(call cactup_cc_run,$(CC)) $(CPPFLAGS) $(CFLAGS) …
endef
…
endif
endif
endif
MAKEFILE_LIST := $(filter-out $(lastword $(MAKEFILE_LIST)),$(MAKEFILE_LIST))
```

Why this shape (rule 3):

- **Recipes, not compiler variables.** `$(CC)` is still expanded where it
  always was, per target, so a thorn that sets its own compiler — globally,
  per target, by pattern — gets it, and no recipe's environment changes: an
  ExternalLibraries `build.sh`, which hangs off the objects that need its
  library and reads `$CC`, gets what it always got. Setting `CC` per object
  target instead (a pattern-specific `private` variable) fails on both
  counts: before GNU make 4.4 the target-specific value of an exported
  variable is exported into the recipes of the target's prerequisites,
  `private` or not; and a more specific pattern silently beats a thorn's
  less specific one.
- **Only in Cactus's object sub-makes.** `MAKEFILES` is inherited by every
  make below `make <name>`. The fragment acts only where `CCTK_TARGET` is
  set (`make.thornlib` passes it to the `make.subdir` sub-make) *and* the
  working directory is under this configuration's `build/`. A third-party
  build started below one inherits `CCTK_TARGET` through `MAKEFLAGS` but
  runs in its own tree; and the object sub-make takes the fragment out of
  the `MAKEFILES` it hands on (a user's own entries stay).
- **Inert elsewhere.** Every other make that reads it — Cactus's makes
  above the object sub-makes, and anything they start — gets an empty rule
  for the fragment itself and nothing more. (make tries to remake each
  makefile it reads; without that rule a forwarding makefile's
  match-anything rule would be run for the fragment.) And in every make the
  fragment takes its own name back out of `MAKEFILE_LIST`, so a makefile
  that locates itself with `$(firstword $(MAKEFILE_LIST))` still finds
  itself.
- **A thorn's own recipe wins — as far as the fragment can see it.**
  `override` would silently beat a thorn that redefines `COMPILE_C` in its
  `make.code.deps` (the one place a plain redefinition takes effect, since
  it is read after the rules). The fragment stands down for a source
  directory whose `make.code.defn` or `make.code.deps` mentions the compile
  recipes at all (`COMPILE_` anywhere), or could define one where the
  fragment cannot see it: an `include` directive (`include`, `-include`,
  `sinclude` at the start of a line), a `define` directive (also behind
  `override`, `export`, `private` or `unexport`), a `load` directive (a
  make plugin can define anything), or `$(eval` or `$(guile` (with braces
  too). It matches directives, not words: `INCLUDE_DIRS` or a comment
  saying "include" does not count. make joins a line ending in `\` to the
  next with a space before it reads a directive or a function, so a `\`
  counts as the space after the keyword (`include\` then the file name on
  the next line is an `include`). A line that only continues the one
  before and begins with `include` is matched too (that costs the thorn
  the cache, never a wrong recipe). `grep -E` does the reading, once per
  object sub-make, with its messages discarded (the shell picks the files
  that exist; make's `$(wildcard …)` crashes GNU make 4.2.1 built against a
  current C library), and the fragment wraps only on its "no match" (exit
  1): an unreadable file or no `grep` at all leaves the thorn to plain
  make, and the self-test's wrapped run, which needs the "no match", turns
  the cache off for a build where `grep` cannot run. None of the 348
  thorns of the Einstein Toolkit has any of these (counted 2026-10-02), so
  this costs nothing there. What is left: a thorn that redefines a compile
  recipe under a computed name (`$(RECIPE_NAME) = …`, with `COMPILE_`
  nowhere in its text) is not seen. That needs a makefile written to hide
  the name; it is listed in the contract with the Cactus build work.
- **`config-data` stays pristine**: a `make <name>` run by hand later builds
  with the real compilers, with no cactup involved.

The probe wraps a recipe only if `make.config.rules` defines it exactly
once, plainly (a line `define NAME` with nothing after the name, then
`endef`; no other assignment to it) and outside any conditional — otherwise
the body it reads might not be the one make ends up with — and declines
altogether if the rules file includes other makefiles, which it does not
follow. The body must have exactly one reference to its compiler variable,
as a word of its own in command position: at the start of a recipe line
(not one continuing the line above), or right after `;`, `&&` or `||`, and
outside quotes. (A line ending in `\` goes on in the next: the compiler
may stand at the start of a continuation line if a separator ends the line
before it.) A recipe that runs the compiler behind something else, or only
mentions it, is not a shape cactup stands in front of. The probe
refuses (declines) paths with characters that mean something to make or the
shell — anything but letters, digits and `/ . _ - + @ ~` — rather than
escape them for every context they appear in.

The script then runs the goal `all` of two throwaway makefiles under the
fragment, with the build's own `make` command (`<attempt>/cc/selftest/`,
output in `<attempt>/cc/selftest.log`), three times in all. One run is the
way an object sub-make runs: each wrapped recipe must win over a later
plain definition and, run for real with the compiler `cactup:selftest`,
must reach a cactup that can read its configuration and
`/proc/self/status`. Two runs are the way other makes run — in `build/`
without `CCTK_TARGET`, and with it somewhere else, so that each half of the
fragment's guard is tried on its own — and each must find nothing of the
fragment's defined, itself first in `MAKEFILE_LIST`, and its match-anything
rule not run for the fragment (that rule leaves a file behind if it is).
Every check of a recipe is one `&&` chain ending in a marker file, and a
run writes its `.passed` file only when its checks have all run; the script
takes those three files, not make's exit status alone, as the pass. So a
make that exits 0 having run nothing, or one told to carry on past errors
(`-i`, `-k`), proves nothing. A `make` that fails any of it builds
uncached. A unit test feeds the self-test the fragment broken in each of
the ways it exists to catch. This holds on GNU make 4.2.1, 4.3 and
4.4.1 (tested; real Cactus trees on 4.3 and 4.4.1); for anything else the
self-test is the judge.

### 18.4 The wrapper

`cactup __cc <config.toml> <compiler> <shell> <args…>`. It is dispatched as
the first statement of `main`, before the interrupt handler, clap, the DB
and the update check: it runs once per compile with `make` waiting.

`<compiler>` is what the recipe's compiler variable expanded to, and
`<shell>` is make's `$(SHELL)`, each passed as one quoted argument, so that
the recipe's shell does not interpret the compiler text before the wrapper
has looked at it.

**The recipe's shell is the reference.** Without cactup, that shell decides
what the compiler text means and how to start it. Whatever the wrapper
cannot start itself goes to a shell of the same kind:
`<shell> -c '<compiler> "$@"' <shell> <args…>`.

- **A plain command** is what the cache works with: words the shell would
  pass on unchanged, the first naming a program the shell would take from
  `PATH` or by its path (`gcc`, `nvcc --compiler-bindir /usr/bin/g++`). The
  wrapper starts it directly — where the cache has identified the compiler
  (§18.5), the very file it identified, under the name the recipe gave
  (for `nvcc`, the steps of its dry run, each the file identified,
  §18.11). If
  that fails — a script without a `#!` line,
  a name only the shell's lookup finds — the shell runs it, and its message
  and exit status are the shell's own if it cannot either.
- **A name the shell resolves itself** goes to the shell even when a
  program of that name exists: a reserved word or builtin (`time gcc`,
  `command gcc`, `exec gcc`), a function exported to the shell under that
  name (bash's `export -f`), and a bare name when `PATH` has an entry
  beginning with `~` ahead of the directory the program is in (bash expands
  such an entry as it searches; other shells and the wrapper do not).
- **Anything else** (`LANG=C gcc`, quotes, any shell syntax) means what it
  means only to a shell, and goes to one without being looked at further.
- **A compiler already behind another wrapper** (ccache, sccache, distcc,
  …) is started as it is and left alone: cactup does not stack.

**The shell is asked what the compiler's name means.** Whatever the shell
sets up for itself at startup that changes how it looks a name up — a
function or alias, or a `hash -p` — cannot be seen from outside it. Cactus
runs its recipes with `SHELL = /bin/bash`, and bash reads the file
`BASH_ENV` names before every recipe line (module systems set it); bash and
zsh even run a function named by a path (`function /usr/bin/gcc { … }`)
for the command `/usr/bin/gcc`. So before a compile the wrapper runs
`<shell> -c 'printf "\ncactup-lookup:"; type "$1"' cactup <name>` in the
recipe's environment and working directory (messages in English, as for
the compiler), and starts the compiler itself only when the answer after
the marker is `<name> is <path>` (or bash's `<name> is hashed (<path>)`)
for the very file a `PATH` search finds, or the name names (both resolved
to their physical paths). Any other answer — a function, an alias, a
builtin, another path, nothing, a failure — leaves the compile to the
shell, with the answer in the log. (`type`, not `command -v`: for a
function named by a path, `command -v` prints the path.) The shell's
output goes to a file, and only the shell is waited for: a startup file
that leaves something running in the background with the shell's output
open does not hold up the compile, as it does not hold up the recipe. The
answer is remembered per build attempt (`<attempt>/cc/compilers/`), for
that shell and name, as long as these are what they were: the file a
`PATH` search finds, the shell's file (size, change time, inode), `PATH`,
`BASH_ENV`, `ENV`, `ZDOTDIR`, `HOME`, the files `BASH_ENV` and `ENV` name
and, for zsh, its `.zshenv` files, and the working directory when `PATH`
has a relative entry.

Differences from the recipe's own shell remain, and they are stated
limits. It is a *new* shell, run with `-c`: a compiler text that uses the
recipe's shell variables (`$$current_wd`) does not find them, and flags a
makefile gives its shell in `.SHELLFLAGS` (`-O expand_aliases`, `-l`) are
not given to it. And the answer is remembered: a startup file that answers
differently by the working directory or by a variable not listed above, a
file it reads in turn that is edited during the build attempt, or a
`BASH_ENV` value the shell expands (`$HOME/.env`, watched as the literal
name) can make a later compile of the attempt run differently in the
recipe than in the wrapper. A startup file that defines a function named
`type` or `printf` can make the answer say anything. No makefile or site
setup cactup knows of does any of that.

A started compiler's environment is the recipe's, with one adjustment: a
shell that sets `_` for each command it starts (bash) set it to cactup, and
the compiler is given its own path there instead, as that shell would have.
A `SIGPIPE` the recipe was started ignoring reaches the compiler at its
default (the Rust runtime and `std::process` both touch it); only a build
script run by hand from such a parent can show that.
- **Unreadable configuration, mode `off`, any internal error, a panic:** the
  process becomes the compile, by `exec`: same stdin, signal dispositions
  and jobserver descriptors, nothing of cactup in between.
- **`record`:** the compiler runs as a child with inherited stdio. `SIGHUP`,
  `SIGINT`, `SIGQUIT` and `SIGTERM` are passed on to it (`make` signals the
  recipe, not the recipe's children) — except those the wrapper was started
  ignoring, which stay ignored for the compiler too (a build under `nohup`
  survives the hangup). A terminal's own signal thus reaches the compiler
  twice, once from the terminal and once passed on. The wrapper then ends
  as the compiler ended: same exit code, or killed by the same
  `SIGHUP`/`SIGINT`/`SIGTERM`; any other fatal signal becomes the shell's
  `128 + signal`. One JSON line per compile goes to
  `<attempt>/cc/events.jsonl`, best-effort (`objcache::event::Event`): the
  compiler, the object's name below `build/`, the key and its parts or the
  reason there is none (§18.5), the exit status, and the time keying, the
  compile and the check afterward took. A compile left to the shell (also
  one the wrapper tried to start and could not), or to another wrapper,
  gets a line with the reason and nothing else — the wrapper becomes that
  compile and does not see how it ends. A thorn the fragment stood down for
  is not in the log at all.

Passing a signal on needs `kill(2)`, which std does not offer; the wrapper
uses `rustix` (D13).

### 18.5 Keys

A key is a digest that two compiles share only when they would produce the
same object (rule 1). `objcache::key` builds it from six parts, each a
SHA-256 over length-framed input (`objcache::hash`), kept apart in the log
so that two builds can be compared part by part. The six digests are
combined under a label (`key::KEY_LABEL`, now `key-7`), and **any change
that can make one key stand for another object changes the label**:
something the key now covers that it did not, anything cactup adds to or
changes in a compile it runs, a change in how a part is digested. Several
cactup builds share one store at once (a queued job runs the build it was
submitted with, for months), and the label is what keeps them from
serving each other objects made differently. A unit test pins the key of
fixed parts, so that the key does not change by accident:

- **Preprocessed text.** The output of the same compiler with the same
  arguments and `-E` in place of `-c -o <object>`. It shows what the include
  paths and macro definitions made of the source: which files were found,
  which branches were taken. No header is tracked or guessed at. With `-g3`
  macro definitions are kept (`-dD`), since the object's debug information
  then has them.
- **Files read.** The bytes of every file the preprocessor names in its
  line markers: the source and every header (everything but the compilers'
  own names for what is not a file, `<built-in>` and its like, matched
  exactly). The text alone forgets what
  the compiler does not. Spacing and comments move the columns that debug
  information, `__builtin_COLUMN` and `std::source_location` record; Clang's
  debug information carries a checksum of each file. So an edit to a
  comment, or to text inside `#if 0`, changes the key. One kind of line is
  left out (decisions 26, 29, 30): with GCC (and `nvcc`'s GCC passes),
  without `-g3`, except in the files the preprocessor run's diagnostics
  name (a stray quote in a definition, `/*` in a comment, a name redefined
  are warnings about the very lines left out; a `#warning` in the source
  names the source, which is whole anyway; a diagnostic that names no file
  keeps every file whole), the
  preprocessor is asked which macros the text expands or tests (`-dU`,
  whose definitions then stand in the text), and in each file the text has
  no code of (a header of definitions alone; not the unit's own source) a
  line that defines or undefines any other macro is left out, line breaks
  and all, unless the macro is defined more than once in the unit, is
  given on a command line (the compile's, or one of `nvcc`'s passes'), or
  has a reserved name. A line counts as a definition only where it begins
  in code, not inside a block comment or a raw string. A file with code is
  keyed whole: what the compiler checks line by line reads its raw lines,
  definitions too (`-Wmisleading-indentation` looks at the lines between an
  `if`'s body and what follows). Such a definition changes nothing in the
  object, and Cactus's headers that list every thorn of a configuration
  (`cctk_DefineThorn.h`, `CParameterStructNames.h`) are nothing else: two
  configurations a few thorns apart share their objects. Where what is
  compiled stands is in the text (`-E` keeps its lines where they were,
  and its markers say where each `#include` stands); a definition left out,
  or where a definition stands, can show only in messages that speak of
  macros or suggest a name ("in definition of macro", "did you mean"). An
  entry keeps the digest of its files whole; one whose messages speak so is
  stored under its key with its files whole (`store::whole_key`), so that
  each set of files gets its own, and a hit with such messages must match
  them (`Miss::SaidElsewhere`). Clang, whose debug information checksums
  each file, and `-g3`, whose debug information has every macro, and
  builds with `build-cache-preserve-exact-warnings = true` (decision 31:
  by default a served object's warnings are best effort, and in rare cases
  name a line or a macro of another configuration's headers),
  keep whole files; with that knob the locale is keyed too (decision 5
  leaves it out where the object does not depend on it, but the messages'
  language and quotes do). The names are read
  as the compilers write them, as C strings (Clang writes a tab or a byte
  outside ASCII in octal); a marker whose name cannot be read leaves the
  compile without a key. So does a file the preprocessor *entered* (marker
  flag `1`) that cannot be read afterward, and the source itself. Only a
  name that no marker enters — one a `#line` in the source gave, as
  generated code names its origin — may be of no file, and is then keyed
  as absent: the bytes compiled are those of the file the directive stands
  in, which was entered.
- **What the compile read** (decision 28). A compile run to store its
  result says what it read: GCC and Clang are given `-MD -MF
  <file>` (a short name of the wrapper's own beside the object; or, where
  the compile writes a full dependency file of its own, that one is read;
  with `-MMD`, which leaves out system headers, the compile is not cached),
  and `nvcc`'s preprocessing steps and last step likewise. The key's
  preprocessor runs say what they read the same way, worded by the same
  compiler (Clang lists what `__has_include` found; GCC does not). After the
  compile, the lists must name the same files (for `nvcc`'s last step, no
  file but the passes' and what its identity's trial saw): a compile that could
  not see a file for a moment (a node whose file system stalled: seen on
  qbd) takes another branch of a `__has_include`, makes another object,
  and is not stored, though the key's runs before and after saw the file.
- **What decides a warning or a failure besides the files.** Whether each
  include directory (`-I`, `-isystem`, `-iquote`, `-idirafter`) is there,
  and is a directory (gfortran warns of one that is not there, GCC and
  Clang with `-Wmissing-include-dirs`, GCC always of one that is a file;
  with `-Werror` the compile fails); a unit that reads a `#pragma GCC
  dependency` written as one is not cached (its warning compares
  modification times). And what the key's preprocessor run says of the
  text (its diagnostics; for gfortran its `Warning:` and `Error:` lines),
  mapped as stored messages are, is in the text part: a warning can turn on
  what neither the text nor the files show (`__has_include`'s answer
  deciding a `#warning`, a `#pragma GCC dependency` behind `_Pragma` or a
  macro, a definition the narrowed key leaves out that `#pragma GCC poison`
  names), and the run prints it as the compile does. For gfortran a run that
  printed anything is checked after the compile by running it again. What
  was said is read without the terminal's escape sequences
  (`-fdiagnostics-color=always`), and with the locale's curly quotes as
  plain ones. GCC's C front end acts on some pragmas as it reads on, where
  `-E` ignores them or follows them only in part: `#pragma GCC optimize`
  (and `target` before GCC 14, with `push_options` and the like) redefines
  `__OPTIMIZE__`, `__FAST_MATH__`, `__AVX2__` and their kind for the rest
  of the unit, so
  `-dU` misses a macro the compile uses; `#pragma GCC diagnostic` turns a
  warning on, or into an error, for the compile alone (`-E` ignores it
  before GCC 13, and for an option it does not know, `-Wall`, after). So a C
  unit whose text has a `#pragma GCC` that reaches a file the key may
  narrow is not narrowed: any but those the preprocessor alone handles or
  that change nothing later lines read (`system_header`, `poison`,
  `warning`, `error`, `dependency`, `ivdep`, `unroll`, `novector`,
  `visibility`), except a `diagnostic ignored` between a `push` and its
  `pop` in one file with no other file entered in between. The file such a
  line is in has code (the line) and is keyed whole, and the region reaches
  no other; glibc's `stdlib-bsearch.h`, which every C unit with
  `<stdlib.h>` reads, is so (`objcache::key::FrontEnd`). A `warning` or
  `error` in a region is no such exception: it turns the option on for the
  whole unit, and the `pop` does not undo that. (For C++ the compile and `-E`
  agree on every macro and preprocessor warning after any of them, tried on
  GCC 8.5 to 14.2, and libstdc++'s headers are full of them.) With `build-cache-preserve-exact-warnings = true` the key
  also has how the compiler (for CUDA, its host compiler) words a warning
  in the compile's environment, from a small run of its own: the language
  and quotes follow the locale as the host resolves it.
- **Arguments.** Every argument but `-c`, `-o <object>`, the source file,
  and `-I`/`-D`/`-U` (whose whole effect is in the text and the files), in
  order, plus the language by the source's suffix, and with debug
  information the working directory (and `PWD`, which compilers prefer when
  it names the same place). `objcache::compile` reads GCC and Clang command
  lines from a list of what it knows. A flag that is not on it makes the
  whole command line "not cached"; so does one that names another input
  (plugins, profiles, precompiled headers, LTO, sanitizer lists), another
  output (split DWARF, coverage), another program (`-B`, `-Wa,`),
  whose meaning depends on where it stands (`-x`), or that reads a file the
  preprocessor's output does not name (`-imacros`). Optimization and debug
  levels are listed one by one, since `-g…` also begins flags that record
  the command line or embed the source. One second output is understood: a
  dependency file written while compiling, in the form `-MD` or `-MMD`,
  `-MP`, `-MF <file>` (required: without it the file's place follows from
  `-o`), `-MT`/`-MQ <target>` — the form a Cactus recipe gives when
  dependencies come from the compile itself. These flags change neither
  the object nor the text, so they are not in the key, and they are kept
  from the preprocessor runs that make the key, which would write the file
  too. (A serving cache has to have the file written on a hit; its own
  preprocessor run, given the flags, does that.) Two families are admitted by
  prefix, because their members are too many to list and none of them names
  a file: `-W…` (diagnostics) and `-m…` (machine options; `-mllvm` and
  Clang's `-module…` excepted).
- **Compiler.** `objcache::identity`: the bytes of the file that would run
  (found as `execvp` finds it), the name it is run by (`clang` and `clang++` are one file), for GCC the
  bytes of `cc1`, `cc1plus` and the assembler it names, and of every shared
  library each program loads (as the dynamic loader resolves them), plus
  what the driver says of itself (`--version` without the installation
  directory, and for GCC its built-in specs and target). Not its path and
  not its modification time. The identity is worked out once for a build
  attempt and remembered with what it was computed from: the files (opened,
  where they can be, so that a network filesystem's attribute cache does
  not answer for them; by the names they were found by and by where those
  lead now, physical paths:
  a link on the way turned to another tree of the same files, hard links,
  leaves every file as it was but has a program take its `$ORIGIN`, and
  the driver its prefix, from that tree; tried), and the places searched
  and passed over before each was found, which must go on holding nothing
  (or what they held) for a compile to reuse it. For GCC's programs, the
  places it says it looks (`-print-search-dirs`; none for an assembler it
  was built to run, `--with-as`), then `PATH`'s for a program it leaves to
  `PATH` (the assembler), and the places it looks for a `specs` file (its
  library prefixes, `LIBRARY_PATH`'s entries among them, and its machine's
  directory, which it does not list, both above the directory it is
  installed in and under the library directory it was configured with
  (`--libdir`, else `lib` under `--exec-prefix` or `--prefix`, else
  `/usr/local/lib`, as configure reads its line), which a relocated GCC
  still reads: one that appears there is read; tried); along `PATH`, as `execvp` does, a file the system
  refuses to run (no permission, `noexec`; tried by starting it) is passed
  over, and one that fails to start otherwise rules the compiler out. For
  libraries, the places the loader says it tried (glibc's `LD_DEBUG=libs`,
  read whatever `LD_DEBUG_OUTPUT` says), each entry of its search paths
  that is not there or is no directory (it is not tried again for the next
  library), its cache file, the system's preload list
  (`/etc/ld.so.preload`), and a library preloaded by its path that is not
  there (through a token the loader expands, `$LIB`, `$PLATFORM`,
  `$ORIGIN`, where the program's own loader says it leads:
  `--list-diagnostics`; a loader that does not say rules the compiler
  out). A program whose loader is not glibc's (which says nothing of its
  search) rules the compiler out, and so does a library found by a
  relative name or named by its program with a `/` but not from the root.
  A program the driver runs must say what it is in its own bytes, as the
  driver must (GNU's assembler, C, C++ or Fortran compiler proper): a
  script or a wrapper runs something nothing here follows (tried, both).
  Once the places are looked at, the driver is asked again where its
  programs are and the libraries are listed again; a different answer
  rules the compiler out (something appeared between the search and the
  look). The identity is worked out again at the end of the key (whose
  preprocessor runs use the compiler's programs too, and on whose reading
  a hit is served), right before the compile and after it, before what it
  made is stored, and must hold each time (checked from what the compile
  that identified it keeps, not read again). Across the key, and across
  the compile, the directories that hold the files it watches must look
  the same (compiles do not write there, so one that changed means
  something came or went meanwhile, even if it is gone again; tried, an
  assembler that deletes itself), and so must every entry on the way to
  each watched place, links by their change time and target (`trail`, as
  for the files a key reads: a link turned to another tree and back leaves
  every directory looking the same through it, tried; a directory renamed
  away and the same one renamed back is decision 9's limit here too). A
  place passed over that is not there is looked at by its own name only,
  before and after: its nearest existing ancestor may be a directory
  people and compiles write in all the time (the home directory for a
  missing `~/bin`, the temporary one), so what appears there and is gone
  again within one compile is decision 20's limit. Each compile looks at
  all of this, a hit twice and a miss four times: some 30 files opened and
  a few hundred lookups with dozens of `PATH` and `LD_LIBRARY_PATH`
  entries, about 1–2 ms a hit with a short `PATH` and 4–6 ms with a long
  one on a local disk; on a network filesystem each open is a round trip,
  and so is each lookup of a place that is not there where negative
  lookups are not cached (`lookupcache=positive`). A search for a program the
  driver runs, for a library or for a `specs` file that passes through the
  working directory (an empty or relative entry of `PATH`,
  `LD_LIBRARY_PATH` or `LIBRARY_PATH`, as `export X=/a:$X` leaves when `X`
  was unset, and as `nvcc` itself appends to `LD_LIBRARY_PATH`) is watched
  there by name, from each compile's own directory, before and after, as
  any place that is not there (decision 22): a program, library or `specs`
  file left there has the identity worked out again; one that appears and
  is gone within one compile is decision 20's limit (the compile writes
  that directory, so its change time cannot tell). A program or library
  actually found by a relative name rules the compiler out. What leads the driver elsewhere from one directory to
  the next keeps the compile out of the cache: an entry of
  `COMPILER_PATH` or `GCC_EXEC_PREFIX` that is not an absolute path (an
  empty one is the working directory), a name in one of the search
  variables that is not UTF-8 (the identity could not be remembered), a library
  preloaded by a relative path, `LD_AUDIT`, a flag that selects another of
  a GCC's sets of programs and libraries (`-print-multi-lib`: `-m32`,
  `-mx32`; the driver looks for its programs elsewhere then, tried), a
  compile that converts character sets (its converters and locale data,
  `GCONV_PATH`, `LOCPATH` and the system's modules, are not followed;
  tried, two converters and two locales, each two objects; Cactus asks for
  none); and for Fortran, whose
  dependency run runs in a directory of its own (§18.10), also a compiler
  named by a relative path, and, for one named without a `/`
  (which finds its own prefix along `PATH` from that directory too), such
  an entry of `PATH` before the compiler. The loader's tunables
  (`GLIBC_TUNABLES`) are among the variables a change of which has the
  identity worked out again. All of this guards against accidents
  (upgrades, reinstalls, module loads, links turned to new versions,
  shared stores, leftovers), not against someone with write access to the
  toolchain or the search paths who means to plant a wrong object: a
  program built to change what it emits while saying it is GNU's, timed to
  a compile, is out of reach (decision 19). Left: a flag that selects a multilib under
  another name than `-print-multi-lib` gives (GCC targets with aliases,
  such as some Arm and RISC-V builds); a file passed over on a `noexec`
  filesystem that is remounted to allow it; a wrapper that says in its own
  bytes what the program it runs is. The driver's own bytes must say it is GCC or
  Clang: a wrapper (`mpicc`, a Cray `cc`, a script) passes `--version` on
  to a compiler and is not one, and is not cached. Neither is a compiler
  that takes flags from a file of its own — a GCC with a `specs` file on
  disk, a Clang that says it reads a configuration file: what such a file
  adds never passes the reader of the command line, so nothing that reader
  declines would be declined. **One kind of specs file is accepted**: one
  that changes only how GCC links. Site-built GCCs have such a file to add
  an `-rpath` to their own libraries (seen on qbd: `*link_libgcc:` gains
  `%(link_libgcc_rpath)`, a new section with the `-rpath`), and a `-c`
  compile never links. The file is read against the driver's built-in
  specs (`-dumpspecs`, which ignores the file) and accepted only if it
  defines every built-in section (a GCC that finds a specs file does not
  set up its built-in sections first: one the file leaves out, such as the
  target's `cc1_cpu`, is gone, and an empty file leaves GCC compiling
  nothing), and every section it defines is a built-in one with the same
  text, a built-in one only the link command uses (`link_command`, `linker`, `link`, `lib`,
  `libgcc`, `link_libgcc`, `link_gcc_c_sequence`, `link_ssp`, `link_gomp`,
  `startfile`, `endfile`, `post_link`, `linker_plugin_file`,
  `lto_wrapper`, `lto_gcc`), or a new one that no section outside that
  list refers to (`%(name)`, `%[name]`) except other new ones; and if it
  has nothing else: no `%include`, `%include_noerr` or `%rename`, no
  compiler for a suffix (`.ext:`, `@language:`), no section twice, nothing
  unparsed, no empty section followed by a single blank line (GCC
  skips blank lines after a section's name, so it would read the next
  section's name as this one's text; `-dumpspecs` writes two), and no `#`
  or line-final `\` anywhere (GCC takes a comment, and a backslash with
  its line end, out of the text; `-dumpspecs` prints the text as it is). GCC's own compile steps, which `-dumpspecs` does not show,
  refer to built-in sections only, and to none on that list. The file's
  bytes join the compiler's identity. Which file a driver reads depends on the
  compile (Clang picks a configuration file by target, so `-m32` can bring
  one in), so **every compile is asked**: the preprocessor run is given
  `-v`, and the driver says on stderr whether it read a configuration file
  (Clang) or its built-in specs (GCC); a GCC whose specs file was accepted
  must say it read that file (`Reading specs from`, the same file by its
  physical path) and no other. Each must say a line it always says
  (`InstalledDir:`, `Using built-in specs.` or the accepted file's line): an answer without it is no
  answer, and no key (Clang names a configuration file between
  `InstalledDir:` and the command line of the compiler proper, so it has
  to have printed both). That run is given English messages
  (`LC_MESSAGES=C`, no `LANGUAGE`, and a non-empty `LC_ALL` taken apart
  into `LC_CTYPE`, `LC_COLLATE`, `LC_NUMERIC`, `LC_TIME` and
  `LC_MONETARY`, which thus stay what they were: a compiler may read its
  source by `LC_CTYPE`).
  The compiler as a whole is asked too, once, to spare the compiles the
  asking; and whatever a driver is asked for its identity (`--version`,
  its specs), it is asked in English the same way, so that the identity
  does not depend on the language of the session that asked. gfortran is a
  family of its own (§18.10): its back end is `f951`, and its relocation
  and locale trials compile Fortran. The answer — also "not one the cache
  works with" — is remembered per build attempt (`<attempt>/cc/compilers/`)
  and reused while every file it came from still has the same size, change
  time and inode. The wrapper starts the file that was identified, under
  the name the recipe gave.
- **Platform** (D15). `objcache::platform`: what `prepare` froze — the
  cactup machine, the build universe, the digest of the build-phase
  environment setup — and what the wrapper finds on the host that compiles:
  the architecture, each kind of processor (from `/proc/cpuinfo`: vendor,
  family, model, stepping, feature flags, cache size; and its caches as
  `/sys/devices/system/cpu` describes them; not speed or microcode), and
  `/etc/os-release`. The host half is there because the machine name can be
  wrong or too coarse (detection keeps the last machine when no machine
  claims a host; `generic` covers every unclaimed one; login and compute
  nodes may differ), and it is always in the key, so `-march=native` and
  compilers that tune for the build host unasked need no flag to say so. A
  change of machine keys differently and invalidates nothing; so does a
  change of hardware or of the operating system under one machine.
  Remembered per attempt, host and boot (`<attempt>/cc/hosts/`).
- **Environment.** `objcache::environment`: the variables compilers are
  known to read — locale, `SOURCE_DATE_EPOCH`, the loader's and the
  compiler's search paths, the loaded-modules lists, and the families MPI
  wrappers and vendor toolchains use. A variable that makes a compiler
  write another file (`DEPENDENCIES_OUTPUT`, …), or that rewrites its flags
  behind the command line (`CCC_OVERRIDE_OPTIONS`, `GCC_COMPARE_DEBUG`),
  makes the compile not cached. The whole environment cannot be keyed: Cactus's makefiles export
  well over a hundred variables into every recipe, many of them the
  configuration's own paths.

**Compiles with no one object.** Some compiles the cache declines because
nothing it could key would say what comes out:

- A source whose text makes the assembler read a file (`.incbin`,
  `.include`): the object holds bytes no part of the key covers.
- A precompiled header that would be used unasked. GCC takes
  `<header>.gch` beside a header in place of the header; its `-E` is asked
  to say so (`-fpch-preprocess`), and such a compile is not cached. Clang
  looks for one only beside a file given with `-include`, and its `-E`
  does not say; a Clang compile with `-include` is not cached.
- `-march=native` (or `-mtune=`, `-mcpu=`, with or without extensions
  after `native`) on a host whose processors are not all of one kind (performance and efficiency cores): the compiler
  targets the core it happens to run on. Seen on a hybrid Intel
  workstation: one compile, run twice, gave two objects (GCC resolved three
  different cache sizes across its sixteen cores).

**Paths.** Cactus compiles with absolute paths, and an object records them:
`__FILE__` in every `CCTK_WARN`, file names and the compile directory in
debug information. As it stands an object belongs to one configuration of
one installation. Where it is known to hold, the key is computed as if the
compile ran with the Cactus root mapped to `/cactup-root/` and the
configuration directory to `/cactup-root/configs/@config/`
(`key::PathMap`), which is how a serving cache runs it (§18.8). The names
are absolute (decision 8 in `design/build-cache/DECISIONS.md`): debug
information then names every file by an absolute path, which gdb's
`set substitute-path` turns into the real one (a rule for
`/cactup-root/configs/@config` first, then one for `/cactup-root`), where a
relative name would be taken as relative to the recorded compile
directory.

- The compiler is given `-ffile-prefix-map=<root>/=/cactup-root/` and then
  `-ffile-prefix-map=<config>/=/cactup-root/configs/@config/` for the preprocessor
  run, and maps `__FILE__` where the text uses it. The option and the two
  names (not the directories) are in the arguments part of the key, so a
  cactup that maps another way keys apart. Each directory is given
  with its trailing `/`, in the spelling cactup has for it and in its
  physical one.
- The key maps what the compiler does not map in `-E` output — the file
  names in line markers — and the working directory, by the compiler's own
  rule: a plain string prefix at the start of a name, the most specific
  directory first. `<root>-libs/include` is not under `<root>/`, for the
  compiler and for the key alike.
- Of the keyed arguments, only the values of `-isystem`, `-iquote`,
  `-idirafter` and `-include` are mapped: the compiler uses them to find
  files and keeps them nowhere but in the names of what it finds. Every
  other argument is keyed as written. GCC records its command line in debug
  information, unmapped, so a path of the tree in `-frandom-seed=<path>` is
  part of the object, and two installations do not share such a key.
- Each file's bytes are keyed under its mapped name. Cactus begins a build
  copy with `#line 1 "<absolute path of the original>"` when the option
  list asks for line directives; in a file's *first line* such a name is
  keyed as mapped (the compiler takes a name from that line and nothing
  else). Further down, what looks like a directive may be the inside of a
  comment or a string, and is keyed as the bytes it is.
- **Whether the map holds is tried, per compiler** (`identity::relocates`,
  once per build attempt): a Cactus compile in miniature — a build copy
  with a line directive, a header from the tree, one from the
  configuration, `__FILE__` in each, debug information on — is compiled in
  two trees at different paths with configurations of different names, with
  the flags above, and the two objects must be the same bytes. A compiler
  without the option, one that applies the first matching map and not the
  last (compilers have differed, between versions and between `__FILE__`
  and debug information), or one whose debug information carries the
  unmapped path some other way, fails the trial and keeps the
  installation's paths in its keys.
- Clang with `-fopenmp` keeps them too: its OpenMP source-location strings
  hold the unmapped path.

A key made without the map is sound and of use to later builds of the same
configuration only. The log says for each key whether it is free of the
installation's paths. **Nothing is added to the real compile while the
cache only records**: the objects of a recording build are byte for byte
those of a build without the cache.

**Record mode** does around each compile what a serving cache does around
one it has to run: key it, run it, and compute the text and file digests
again to see whether the key still describes what was compiled (a header
edited during the compile would otherwise leave an object of the new text
under the key of the old). Only the compile has any effect. The two
preprocessor runs and the reading of the files are the cost a build pays
for the cache on a miss, and the log has what each took. For gfortran the
check runs no compiler where it can: it reads the files again and looks
where the compile looks (§18.10, decision 14 and 16 in
`design/build-cache/DECISIONS.md`); the log says how many lookups that took
(`lookups`), or why the dependency run ran again (`checked_by_compiler`). A stop signal that
arrives during the check afterward ends the wrapper on the spot, by that
signal (`make` then discards the object, as it would have with the compiler
still running); the compile is not logged.

**What the key rests on, and where it could be wrong.** Stated so that
nobody has to find out:

- *What the compiler reads that the preprocessor does not name.* The key
  covers the files in `-E`'s line markers. A file read some other way that
  this section does not list is not in it. Known and handled: precompiled
  headers, `#embed` (its bytes are in the text). Known and excluded by the
  flag list: plugins, profiles, sanitizer lists, module maps, `-imacros`.
- *Assembler includes are found by their spelling.* `.incbin` or
  `.include` followed by a quote, in the preprocessed text. A source that
  assembles the directive from pieces (`".inc" "bin \"blob\""`) is not
  noticed, and the file it pulls in is not in the key. Nobody writes that
  by accident.
- *A file changed and changed back* between the key and the check after the
  compile, with the compile reading the changed bytes in between, has its
  keyed bytes again. The check also compares, for each file (not part of
  the key): every entry its name resolves through, directories and
  symlinks (followed as the kernel follows them), by device, inode and
  birth time (where the filesystem keeps one; it tells a new entry from an
  old one when ext4 hands the new one the old inode number at once, and
  does not move when files are created inside a directory), a symlink also
  by its change time and its target; and the file itself as the opened file is
  (device, inode, size, modification and change time; taken after the
  open, which on NFS revalidates what the client knows of it). User space
  cannot set a change time back, and a symlink swapped and swapped back is
  a new symlink, so a file rewritten or reached another way in between
  fails the check. Left: a filesystem whose change times are coarser than
  the edits (a change and a change back within one tick, to a file of the
  same size); and the very same directory renamed away and renamed back
  while the compile reads through it (decision 9 in
  `design/build-cache/DECISIONS.md`: a directory's change time, the only
  trace, also moves whenever anything is created in it, and watching it
  would stop honest compiles from being published); and, on a filesystem
  that keeps no birth times (NFS, typically), a directory removed and
  another made in its place that gets the same inode number. Audit mode
  would catch an object any of these produced.
- *The flag families.* A `-W…` or `-m…` flag that names a file or records
  something outside the key would be admitted. None is known besides the
  two excepted.
- *Flags from behind the command line.* The reader sees the command line.
  Known other sources are ruled out: a response file, a GCC `specs` file
  that does more than change the link, and a Clang configuration file (by
  what the driver says of each compile), the override variables. The
  link-only judgment rests on the list of link sections above being
  right for every GCC: a GCC whose compile steps refer to one of them
  would be keyed without what that section adds. Flags a distribution
  built into its compiler are part of the compiler, and of its identity;
  one that built in a flag the reader would decline is not noticed.
- *The compiler's identity.* Files a compiler reads by rules of its own
  that are named nowhere above — a plugin directory, lists in Clang's
  resource directory, whatever a later version adds — are not hashed. The
  remembered identity watches where programs and libraries are searched
  for (above), the places a GCC looks for a `specs` file among them; a
  Clang configuration file added while a build attempt runs is reported
  by each compile's preprocessor run, and seen there.
- *The path map.* The trial shows the map holds for the trial's compile. A
  flag on the list that makes the compiler put an unmapped path *it worked
  out itself* into the object, where the trial does not look, would give
  two installations one key for two objects (differing in a recorded path,
  not in code). Known and excluded: sanitizers, Clang's OpenMP. (A path
  written in a flag is not such a case: it is keyed as written.) Audit mode (the serving milestone's gate) is
  what tries it on real compiles.
- *The environment.* A variable on no list that changes some compiler's
  output. The environment-setup digest in the platform part and the
  loaded-modules variables narrow that; it is not closed.
- *The host.* Two hosts alike in everything the platform part reads and
  different in something a compiler targets.

**What the key costs in hits.** Keying files by their bytes means that an
edit which changes no token still misses: every source that includes a
header misses when that header's bytes change. Cactus generates headers
that nearly every thorn source includes and that list the configuration's
thorns (`cctk_DefineThorn.h`, `CParameterStructNames.h`), so adding a thorn
to a configuration costs more than the new thorn's compiles (measured:
§18.6's report on a 25-thorn configuration against the same with three
thorns added dropped from 90% served, with the text alone, to 55%).
Narrowing that is a design question for the serving milestone, not a
soundness one.

### 18.6 `cactup cache report`

```
cactup cache report [<config>] [--attempt N]
                    [--against <config>] [--against-installation <alias>] [--against-attempt N] [--long]
```

Reads the event log of a recording build (the newest attempt of the config
that has one, or `--attempt`) and prints how many compiles were keyed, per
language and with the share of compile time; how many of the keys are free
of the installation's paths; why the other compiles were not keyed; how
many keys no longer held after the compile; and what keying and checking
again cost against the compiles themselves.

The log is deliberately unversioned (§2.5): it is kept per build, not across
versions of cactup. Lines the reader cannot parse are counted and the count is
printed; a log with nothing else is an error that says to build again.

With any of the `--against` flags it compares with another recording build
— another config, another installation, or an earlier attempt of the same
one (never the same attempt: naming it is an error) — and says what a cache filled by that build
would have served: a compile is served if the other build has a compile
with the same key that succeeded and whose key still held, under whatever
name. For the rest it finds the same object (by its name below `build/`) in
the other build and names the parts of the key that differ; `--long` lists
them one by one. Both builds are found before anything is printed.
Nothing is read from or written to a cache: both builds only recorded, and
"would be served" stands on §18.5's path mapping, which the per-compiler
trial supports and audit mode has yet to try on real compiles.

### 18.7 The store

One directory tree per instance, shared by every installation,
configuration and host of it, and written by builds running at the same
time on several hosts over NFS or Lustre, where `flock` cannot be trusted
(§2.3). So: no lock, no file written by two processes. Every
write is a new file under a name of its own, and the one shared step is
`link(2)`, atomic on all three (`objcache::store`). (The one index, of
the entries each object has, is made of such files too: below.)

**Where.** `<root>/v4/<machine>/<first two hex digits of the key>/<key>`.
The root is the user's knob `build-cache-home` (an absolute path), else the
machine's `[paths] build-cache-home` (§4.2), else `.cactup-build-cache` in the
install home (the `install-home` knob, else the machine's, else
`~/.cactup/cacti`): beside the installations, whose builds already do their
I/O there. A machine's place that cannot be resolved here is passed over for
the next with a warning (`objcache::store_root`). It is resolved by `prepare`
and frozen into
`<attempt>/cc/config.toml` (§18.2): the wrapper on a compute node reads it
from there (§18.1 rule 6). `v4` is the entry format (`store::FORMAT`). A cactup with another
format writes beside it and never reads it (a cache is a fresh namespace,
§2.5); the old tree is left as it is (`cache stats` names it, and says to
remove it by hand once no older cactup builds with the store). `<machine>` is the cactup
machine the build was prepared for, which the key also covers: the
directory keeps machines apart for `cache stats` and `cache gc`, not for
soundness. A machine name that is not a plain file name keeps the build out
of the store.

**An entry** is one file, written whole once and never changed:

```
cactup build cache entry\n                       magic line
<header> <object> <stdout> <stderr> [<module>…]\n their lengths, decimal
<header, TOML>
<the object>
<what the compiler wrote to stdout>
<what the compiler wrote to stderr>
<each module file the compile wrote, §18.10>
<SHA-256 of every byte above, 64 hex digits>\n
```

The header has the format (`2`), the label the key was made under, the
key and its six parts (§18.5), the names of the module files in the order
they follow the messages (at most 1000; none but for Fortran); and,
for people only, the object's name below `build/`, the compiler as the
recipe named it, whether the key is relocatable, the cactup version and
the host that compiled it. An entry is *whole* when the magic line is
there, the lengths add up to the file's size, and the checksum is right;
it is *valid* when it is whole, its header parses (unknown fields are an
error), its key is the file's name and the digest of its parts, and it
names as many module files as it holds, each a plain module file name
(`<name>.mod` or `<name>.smod`), none twice. A
dependency file is not stored (§18.5: a hit has the key's own preprocessor
run write it).

**Several cactup builds share the store** (a queued job runs the build it
was submitted with), so the lengths are outside the header and the header
is read last: a whole entry whose header this cactup cannot read, or whose
key was made under another label, was written by another cactup, and is
left alone, a miss. Any change to what
an entry holds or how it is read changes the format, which puts the new
entries in a directory of their own; any change to what a key stands for
changes the key's label (§18.5).

**Publishing** an object (what a serving cache does after a compile that
succeeded and whose key still held, §18.5):

1. If `<key>` exists as a file, nothing is written: an entry is the object
   of its key, whoever compiled it first. (Something else there, such as
   a directory, fails the publish.)
2. The two directories above it are created if missing.
3. A temporary file is created beside it, `.tmp-<key>-<random>`, and the
   entry is written into it, the object read once from the compile's
   output and the checksum computed over exactly the bytes written. An
   object whose size or modification time changed while it was copied is
   not published. The file is synced to disk (`sync_all`) and then made
   read-only (`0444`), in that order, so that a server that checks
   permissions when the data reaches it has nothing left to refuse.
4. It is hard-linked to `<key>`. The entry is published if the link
   succeeds, or if it fails and the temporary file's link count is 2 (NFS
   can lose the reply to a link that happened; `lock::LinkLock` does the
   same). If `<key>` exists by now, another build published it first: the
   same object, so nothing is lost. Any other failure (no space, no
   permission, no hard links on that filesystem) leaves the object
   unpublished; the build goes on.
5. The temporary file is removed.

What an interruption at each step leaves: before step 4, a `.tmp-` file no
restore ever opens; between 4 and 5, the same beside a whole entry. `cache
gc` removes `.tmp-` files a day old (by the fileserver's clock). The data
is synced before the link, so a name that exists names a whole entry, also
after a crash. A stop signal during publishing ends the wrapper on the spot,
as during the check after the compile (§18.5), and leaves such a `.tmp-`
file.

**Restoring** an object:

1. `<key>` is looked at, then opened. Not there: a miss. Not a regular
   file: invalid (a FIFO there must not block the open).
2. The magic line and the lengths are read and checked against the file's
   size.
3. A temporary file is created beside the object the compile would write
   (`.<object name>.cactup-<random>`), created as a compiler creates its
   output (`0666`, less the umask, plus what a default ACL of the
   directory adds), and the object's bytes are copied into it while the
   whole entry is digested; the compiler's output is read into memory; each
   module file (§18.10) is copied into a temporary file in the directory it
   goes into (`.module.cactup-<random>`, created as the object's is); the
   checksum is compared. Then the header is read.
4. If the entry is valid, the module files go first: each temporary file
   is renamed onto its module file's name, unless the file there already
   has the same bytes, when it is left alone (with its modification time,
   as gfortran leaves it) and the temporary file removed. Then the object's
   temporary file is renamed onto the object's name: `make` sees the old
   object or none, or the whole new one, never part of one, and an object
   in place stands for its module files in place too. Its modification time
   is the restore's.
5. If it is not whole, or whole and for another key, the temporary file is
   removed, the entry is invalidated, and it is a miss. If it is whole and
   its header is another cactup's, or reading it fails in a way that says
   nothing about its content (an I/O error, a stale NFS handle), it is a
   miss that leaves the entry alone: a passing fault or another build must
   not cost a good entry.

An entry is never linked to the object: the object is the build's, and a
later compile writes into it in place. A restore stopped half way leaves
its `.<object name>.cactup-` file in the configuration's `build/`
directory, where `make` never looks; `cache gc` does not reach it, and a
`realclean` removes it.

**Invalidating** an entry removes it, so that the next compile of its key
can publish a good one. It is removed by name only if that name still
leads to the file that was read (same device and inode): another build may
have removed it already and published anew. The check and the removal are
two steps; a good entry that slips in between is removed, which costs one
miss.

**Two builds at once.** Two publishers of one key: one link wins, the
other finds the name taken, and both entries were the same object. A
reader and a publisher: the reader finds no entry or a whole one. A reader
and an invalidator: the reader keeps reading the file it opened, and
checks it anyway. On NFS the data is on the server before the link, and a
reader on another host revalidates at open (close-to-open consistency); a
host that has not seen a new entry yet misses.

**Trust.** The checksum shows that an entry is what its writer wrote, not
that its writer was honest: whoever can write in the store can put any
object under any key. The store is as trustworthy as its directories'
permissions. Entries are read-only for everyone, directories are created
under the user's umask, and the default root is inside `$CACTUP_HOME`. A
root shared with a group trusts every member with every build that reads
it.

**Last use** is not recorded yet; it comes with `cache gc`. Whatever form it
takes, an entry is never changed after its link.

### 18.8 Serving

With `build-cache = serve`, the wrapper keys every compile it can, as in
record mode, and then either serves it from the store (§18.7) or compiles
it and publishes the result. `build-cache = audit` serves too, but checks
every hit by compiling anyway. `record` stays what it is: a measurement
that changes nothing.

**A hit**: the key's preprocessor run (§18.5) has the store's entry for the
key restored onto the object's name, the compiler's stored messages written
to the wrapper's stdout and stderr, and the wrapper exits 0. No compiler
runs. If the recipe asked for a dependency file (§18.5's `-MD` form), that
same preprocessor run writes it: it is given the compile's dependency flags
with the last `-MF` (the one the compiler writes) pointing at a temporary
file beside the real one, created as the compiler creates its output (`0666`
less the umask, plus a directory's default ACL: make skips a `.d` file it
cannot read, and says nothing), and `-MQ <object>` when the compile names
no target (which is the target GCC
and Clang give a compile with `-o` and no `-MT`/`-MQ`; tried with both,
spaces, `$` and `#` in the name included). On a hit the file is renamed
onto the real name, on a miss it is removed: the compile writes its own.
Tried: the file is byte for byte the compile's, with and without the path
map.

**A miss**: the compile runs, given the path map's flags when the key was
made with the map (§18.5): the stored object must be the object the key
describes. **This is where the cache changes a real compile**, and where a
build with the cache serving stops being byte for byte one without it: the
objects name their sources `/cactup-root/arrangements/…` and the
configuration's files `/cactup-root/configs/@config/…` (in debug
information and in `__FILE__`, so a `CCTK_WARN` shows them too). A
debugger is pointed at them with two gdb rules, the configuration's first
(`set substitute-path /cactup-root/configs/@config
/path/to/Cactus/configs/<name>`, then `set substitute-path /cactup-root
/path/to/Cactus`; gdb uses the first rule that matches, and without line
directives Cactus compiles the copies in the configuration's `build`), or
the knob below turns the map off for a build meant for debugging. (Not
tried with a debugger: the host this was written on has none.) The compiler's stdout and stderr go through the wrapper: one thread
per stream reads it and keeps a copy (up to 4 MiB of each; beyond that the
result is not published), another passes it on as it comes. When the
compiler has ended, the reading waits up to two seconds for the streams to
close (a process the compiler started may keep one open; then the result
is not published either), and the passing on is waited for to the end,
however slow the terminal is, as the compiler's own writes would have
been. If the compile succeeded and the key still holds afterward (§18.5),
the object and the messages are published (§18.7); then the wrapper ends
as the compiler ended.

**Messages are stored as the map would have them.** A compiler's
diagnostics name files by the paths the compile used, which the path map
does not change. In a relocatable entry, the configuration directory and
the Cactus root (each spelling, with its `/`) are stored as
`@CACTUP_CONFIG@/` and `@CACTUP_ROOT@/` wherever a path begins with them
(at the start of the text, after a character that cannot be part of a
path, or after a terminal color sequence), and a hit writes them back as
this build's directories: a warning served from another installation
points into this one. (A path glued to something that can be part of a
path, such as `-I/path/...`, is stored as it is.) The messages are those of the build that
compiled the object — in its language, when the locale is not keyed (below)
— and in the order each stream had, not interleaved as they were.

**The path map can be turned off**: `build-cache-relocate = no` (default
`yes`, frozen with the rest) keys every compile without the map, so the
compiles keep the installation's absolute paths and are shared only with
builds of the same configuration in the same installation.

**The locale leaves the key behind a trial** (decision 5 in
`design/build-cache/DECISIONS.md`). Once per build attempt and compiler,
with the compiler's identity, a source with non-ASCII bytes in a comment, a
string and a wide string (not an identifier: GCC before 10 rejects those)
is compiled with debug information
twice: in the session's locale, and in the C locale (`LC_ALL=C`, `LANG`,
`LANGUAGE` and the other `LC_*` removed). A compiler that makes one object
of both is keyed without `LANG`, `LANGUAGE`, `LC_ALL`, `LC_CTYPE` and
`LC_MESSAGES`; one that does not keeps them. A compile that converts
character sets (`-finput-charset=`, `-fexec-charset=`) is not cached at
all: a conversion follows the locale (GCC's `ASCII//TRANSLIT` gives `cafe`
in a UTF-8 locale and `caf?` in C, from the same text), its data and the
converters loaded, none of which the key follows (§18.5). Each session is compared with
the same reference, so two sessions whose compilers pass are interchangeable
for that source. The remembered identity depends on those variables, so a
session in another locale tries again.

**Audit mode** checks a hit instead of trusting it. The entry is restored
to a temporary file beside the object, the dependency file the hit would
have written is kept aside too, and the compile runs anyway, exactly as on
a miss. Only a compile whose inputs held still (the check after it passed,
§18.5) says anything about the entry; otherwise the verdict is that the
inputs changed. If the two objects are the same bytes and so are the two
dependency files, the hit was right; the same object with another
dependency file is a wrong dependency file. If the objects differ, the
fresh object is moved aside and the compile runs a second time, its
messages not shown again: if its object equals the first and the inputs
still held, the stored entry is wrong (**a wrong hit**: the key failed to
describe the compile), and it is removed and the fresh object published in
its place; if not, the compiler is not deterministic for this compile. A
stop signal that reaches the wrapper during the second compile ends it by
that signal, as it would the compile, with no verdict; a second compile
that ends any other way (killed by the kernel, crashed, failed) leaves the
first compile's object the build's, and the verdict that the second
compile failed. A hit whose compile now fails is
counted as well. Either way the build keeps the fresh object, the event log
records the verdict (`event::Audit`), and the build's closing line counts
it.
Audit mode is the acceptance gate for serving: a full build in two
installations with no wrong hit.

**What a build says.** The build step ends with one line, written by
`cactup __cc-summary` from the event log (§18.12): in a serving build, how
many objects the cache gave of how many, and why the others were compiled;
in audit mode, `A checked against the cache (W wrong, F failing to
compile, D not deterministic, C with inputs that changed), P published`.

**Signals.** A hit runs no compiler: a stop signal during it ends the
wrapper by that signal, which leaves at most the temporary files the store
leaves when a restore is cut short (§18.7), and the key's temporary
dependency file (`.<name>.cactup-…` beside the real one). A signal after
an audited compile can leave the temporary copies audit mode keeps beside
the object, under the same kind of name; for Fortran, a restore cut short
can leave `.module.cactup-…` beside the module files, and a copy cut short
`.copy-…` in `.cactup/`. The Fortran keying's own directory in the
attempt's `cc` (`.fortran-…`) is left too. `make` reads none of them. A miss forwards signals to the
compiler as record mode does; a signal during the check and the publishing
after it ends the wrapper on the spot (§18.5, §18.7).

### 18.9 Living with the store

Nothing is ever removed from the store on its own (§18.1 rule 7): an old
entry is what makes going back to an older version of a thorn cheap. The
store is looked after by three commands, a size notice, and a record of
when each entry was last used.

**Last use.** An entry is never changed after its link (§18.7), so when it
was last used is kept beside it, not in it. After the build step of a
serving or auditing build, `execute` writes one new file into the store,
`<root>/v<N>/<machine>/used/<random>.keys`, listing the keys of the entries
that build found there (for a hit under the key with the files whole,
decision 30, that key), one per line, through a temporary file renamed into place. Its
modification time, set by the write, is the fileserver's clock at the end
of that build (§2.3), and is when every key in it was last used. No two
builds write the same file, and none changes one: nothing is shared but
the directory. The logs, like entries, are readable by everyone who can
read the store (`0666` less the umask): `gc` must be able to read every
log, and a log it cannot read stops it (below). A build that finds nothing
writes nothing; one that cannot write says so in one line and is otherwise
unaffected. An entry's own
modification time is when it was published. `cache gc` folds the logs it
reads into one, `<random>.times`, with a time on each line (`<key>
<seconds>`), and removes the logs it folded, so the information outlives
them and the directory stays small.

**`cactup cache stats`** walks the store under the root a build on this
machine would use (and says which setting named it) and says, per machine: how many entries and how
many bytes, the oldest and the newest publish, how many were used in the
last 7 and 30 days, temporary files; and which directories hold another
entry format (another version of cactup's: not walked, and to be removed
by hand once no older cactup builds with the store). It works on a store
it can only read (ages then by this host's clock, which days do not
mind).

**`cactup cache gc [--unused-for <age>] [--to-size <size>] [--dry-run]`**
(at least one of the two) removes the entries of this cactup's format that
no build has used or published for `<age>` (`30d`, `12w`, `6m` …),
measured in the fileserver's clock; with `--to-size`, further entries,
least recently used first, until the store is no larger than `<size>`
(`200G`). Every directory and every use log of the store must be read
whole, or `gc` stops before removing anything, naming the log: a log it
could not look at or read would leave the entries it records as in use
looking unused. (`stats` says so and goes on; `verify` does not read
logs.) It also removes the
temporary files of publishes cut short (`.tmp-…`) older than a day,
folds the use logs, and removes the unit records (§18.12) of entries that
are gone. Only one `gc` runs at a time per store: it holds
`<root>/gc.lock`, a heartbeat `lock::LinkLock` (§2.3). It never touches
another format's directory. `--dry-run` says what it would remove, and
removes nothing. An entry is removed by name after checking that the name
still leads to the file looked at: the same device, inode, size and
modification time (an entry republished meanwhile can have the old inode
number on ext4, never the old modification time). What `gc`
cannot know and need not: a use being logged while it runs (that entry may
go, which costs one miss), a restore of an entry it removes (the reader
keeps the file it opened).

**`cactup cache verify`** reads every entry as a restore does (§18.7): it
removes the invalid ones, as a restore would, leaves another cactup's
alone, and says how many of each it found (interrupted, how many it had
removed).

All three walk thousands of files on a network filesystem: they fan out
over the entry directories (`par::parallel_map`), show progress, and stop
on the first Ctrl-C with an "interrupted" error, having removed what they
say they removed.

**The size notice.** The knob `build-cache-size` (a size, `200G`; not set
by default) is frozen with the rest (§18.2). At the end of a serving or
auditing build, if it is set and the store is larger, the build says so in
one line and names `cactup cache gc`. A build never walks the store: the
size of the whole store (every machine's entries of this format) is kept
in `<root>/v4/size`, measured by `cache stats` and `cache gc`, and each
serving build adds the bytes it published and keeps the sum. Builds that
add at the same moment can lose each other's additions, so between
measurements it is an estimate, low if anything. Before the first
measurement the size is not known, and the build says that instead, naming
`cache stats`. Nothing is removed.

### 18.10 Fortran

gfortran is cached (`objcache::fortran`); other Fortran compilers are not
identified, and so not cached. Cactus hands gfortran a build copy it has
preprocessed itself (`.f`, `.f90`), compiled from the configuration's
`scratch`, which is where gfortran writes the module files of the modules a
source defines and where, first, it looks for the ones a source uses. A
source gfortran would preprocess itself (`.F`, `.F90`, `-cpp`), a module
directory of the compile's own (`-J`), more module search directories
(`-fintrinsic-modules-path`), a file read before the source
(`-fpre-include`) and a dependency file from the compile are not cached.

**What a compile reads.** Besides the source: module files (`use`, the
intrinsic ones included), included files (`include`), and the header the
driver pre-includes. No preprocessor output shows them, so gfortran is
asked: run on the source with the compile's arguments and `-cpp -undef -M
-fsyntax-only` (the *dependency run*), it prints a rule naming every file
it read, each by the name it was found under, and the module files it
writes as targets. `-fsyntax-only` runs the front end alone, which reads
every file the compile reads, and tells the driver nothing will be linked
(it would read `libgfortran.spec` for a link). A name the rule had to
escape is not read, and the compile is not cached.

That run needs the C preprocessor, which the compile does not run. `-D` and
`-U` do nothing to the compile (the compile gets them, as the recipe gave
them); the runs that preprocess do not. Even so, in
traditional mode with every macro it can drop dropped (`-undef`), the
preprocessor still acts on more than a Fortran source should give it: a
`/*` (which swallows lines up to the next `*/`), a line ending in `\`
(blanks after it too), a lone carriage return, the names it still defines
(`__FILE__`, `_OPENMP` and `_REENTRANT` under `-fopenmp`), trigraphs under
`-trigraphs`. Rather than list them, the preprocessor is run once more with
the same arguments and `-E`, and its output must be the source: every line
but its line markers, in order (lines blank on both sides aside, since it
may stand a marker for a run of them). Otherwise the compile is not
cached. All 594 of the Einstein Toolkit's Fortran build copies come back
from it byte for byte. (A source with CRLF line ends does not, since the
preprocessor drops the carriage returns: it is not cached.) A line beginning with `#` that is not a line marker
is a directive, which leaves no line to compare, and keeps the compile out
too.

The dependency run writes module files, and reads back the ones it wrote
as the compile does, so it runs in an empty directory of its own (where it
writes them, and where it finds them first) with the compile's working
directory first among its `-I` directories. Its search order is still not
the compile's: gfortran looks in the directory of the file it reads before
any `-I` directory, for module files as for included files, so the
compile searches its working directory, then the source's directory, then
its `-I` directories, and the dependency run the source's directory before
the working directory; and the dependency run searches the working
directory for included files, which the compile does not. So each module
file it read must be the first of its name in the compile's order (none of
that name in a directory the compile searches before it), and no included
file may be found under the working directory; otherwise the compile is
not cached. A file named like a module file (`.mod`, `.smod`) is checked
as one whatever its bytes, since gfortran reads module files through
zlib, which takes an uncompressed file as it is; only one that is
gzip-compressed, as gfortran writes them, is surely not an included file,
and any other is checked as an included file too. The rule for included files is the plain
one, not a check of the compile's order: it also turns away a Fortran
`include` of a file an external library installed below `scratch`
(`scratch/external/...`), a lost hit and never a wrong one, since which
name an included file was written by cannot be told from where it was
found. A module file it names in its own directory is its own output,
not an input. Both checks are made again after the compile.

The key's text part (§18.5) is the digest of the text compiled and of the
names of the module files it writes; its files part, of every file the
dependency run read, under its mapped name. Since module files are found
by names relative to the working directory, the working directory is
keyed for every Fortran compile, and so are the `-I` directories (mapped).
After the compile, what each file looked like must not have changed (§18.5),
and nothing may have appeared where the compile looks before the place it
found a file: gfortran looks for an included file, also one included from
an included file, in the directory of the file it compiles, then in its
`-I` directories, then in the intrinsic modules' directory (tried; not in
the including file's directory or the working directory), and treats
anything there as found (a directory there hangs it, tried); no module file
may appear named like a module gfortran has built in (`iso_c_binding`,
`iso_fortran_env`: a `use` that does not say `intrinsic` takes a file of
that name if it finds one, tried) where the compile looks for modules. An
included file named by an absolute path is opened by that name first, and
only where nothing is there searched for under each directory as
`<dir>//<name>` (the dependency run prints the double `/`, tried): found so,
the name itself is a place before it.
So are the places the compile looks for each module file it reads before
the one it reads it from (tried: one put in an earlier `-I` directory right
before the compile, gone after it, was read). These places are looked at
right before the compile (one already taken
fails the check: what appeared there since the key's dependency run may be
gone again before a second one could see it, tried) and again after it. Module files
keep their order check, when the key is made and after the compile, along
the `-I` directories as the compile names them, resolved when looked at (a
directory behind a symlink turned elsewhere leads elsewhere). And the
driver's own searches are repeated after the compile by the driver alone
(`-###`, which runs no compiler): it must read the same `specs` file or
none, and name the same compiler proper, pre-included header
(`-fpre-include=`) and intrinsic modules' directory as when it was asked
right before the compile (so a hit does not pay for it), in the compile's
working directory; and what the key's dependency run's own driver gave its
compiler proper (its `-v` says) must be the same, by absolute names; else
the dependency run reads other files than the compile would, and the check
fails. A hit compares none of this; what could lead the driver elsewhere
from another directory keeps the compile out of the cache when the key is
made (§18.5, Compiler; tried here, a `specs` file and a pre-included header found
through an empty `LIBRARY_PATH` entry). The file compiled is also watched by the name the
compile reads it by (through a symlink, maybe): the way that name leads is
the same when the key is made as before the source is read, and a copy
must hold the text keyed. No compiler runs for any of this.
Where an included file cannot be placed so (one named by an absolute
path and found there), the dependency run runs again after the compile
instead, and what it lists must be the same; but not where the compile
reads a copy (decision 13): the dependency run reads the source and is
blind to the copy's directory, so the check then fails and nothing is
stored. Left, as for a second dependency run: a file that appears and is
gone again between the key's dependency run and the check.

**What a compile writes.** The object and its module files. An entry keeps
all of them (§18.7). A hit puts back each module file whose bytes differ
from the one in the working directory, and leaves alone one that would not
change, as gfortran itself does (it keeps its modification time); audit
mode (§18.8) puts the stored
ones aside and compares them with the compile's, and a wrong module file
is a wrong hit. gfortran's module files are deterministic (gzip without a
time; the source named by its file name alone), so they are the same
across installations.

**Paths** (decision 13). gfortran writes a source's name into the object
for its runtime messages, and no `-f*-prefix-map` reaches it: the name it
was given ("In file '...', around line 7", from runtime checks), and the
name in a line marker, or else the one it was given ("At line 7 of file
..."). So under the path map a compile names its source by its path from
the working directory, `../build/<Thorn>/x.f90`, the same in every tree and
every configuration. A source whose line markers name files (Cactus writes
them with `F_LINE_DIRECTIVES = yes`, naming the original by its absolute
path) is compiled as a copy whose markers name their files by mapped names
(`/cactup-root/...`, as C's `__FILE__` under decision 8): under the
source's own file name (a module file records the name gfortran was
given), in `.cactup/` beside the source, named from the working directory
too (`../build/<Thorn>/.cactup/x.f90`, which is then what "In file"
messages name), with the source's own directory first among the `-I`
directories, right after the copy's own, where Fortran `include` would
have looked first (an included file of a name the copy's directory has
too, a copy of another source or one whose build copy is gone, keeps the
compile out; so does one named with `..`, which from the copy's directory
leads elsewhere than from the source's: the dependency run prints each
included file as it was named, after the directory it was found in). `.cactup/` is cactup's alone, and safe to delete: it is
written again by the next compile that needs it. Only the compile for the store reads the copy, so only a
serving or auditing build writes it, whole (a temporary file renamed into
place); it stays there like the build copy itself, and another compile of
the same source writes the same bytes. Its bytes are the key's text, and
after the compile it is looked at again with the files read: one changed
meanwhile keeps the object out of the store. Objects and module files from
two trees are byte-identical; the debug information names the source
relative to the compile directory, which the path map maps. The
compiler's messages name the source as it was given and the mapped names;
as they pass through, line by line, those are given back their real names
(`key::Rewrite`), so what the user reads, and what an entry keeps (§18.8),
is what the compile without the cache would have said (where the messages
cannot be passed through the wrapper, the recipe's own compile runs).
`relocates`' trial for gfortran compiles a module this way in two trees,
with and without a line marker, with runtime checks on, and compares both
objects and both module files. In record mode, and under
`build-cache-relocate = no`, the compile reads the source as the recipe
gave it.

### 18.11 CUDA

`nvcc` is cached (`objcache::cuda`, decisions 24 and 25; how it was found
out: `design/build-cache/M4-CUDA.md`), with GCC or Clang as its host
compiler; HIP and Cray's compilers are later milestones. `nvcc` is a driver
of its own: for one `-c` it runs the host compiler's preprocessor twice (the
host pass, and the device pass with `__CUDA_ARCH__`), `cudafe++`, `cicc`,
`ptxas`, `fatbinary`, and the host compiler on the code `cudafe++`
generates, in an environment its `nvcc.profile` sets. `nvcc -dryrun` says
all of it without running any of it: the assignments it makes and the
commands it would hand to `sh -c`, one per line.

**What is read.** `compile::parse_cuda` reads the command line as the GCC
reader does: what is not on its lists is not cached. Host compiler flags,
given with `-Xcompiler` or forwarded with
`--forward-unknown-to-host-compiler`, are held to the GCC reader's list and
say what they would say there (`-fopenmp`, `-march=native`, character
sets). `-Xcudafe` may only keep diagnostics quiet, `-Xptxas` only ask for
`-v`. A compile without `--objdir-as-tempdir` is not cached: `nvcc` names
its intermediate files differently each time otherwise, and the names go
into the object. A GPU architecture of `native` is not cached (the key does
not know the GPU), nor is a compile while `NVCC_PREPEND_FLAGS` or
`NVCC_APPEND_FLAGS` add flags no reader sees, nor one with device line
information (`-G`, `-lineinfo`): it records the time each source was last
changed, and Cactus copies each source anew before it compiles it
(tried).

**The identity** (§18.5's Compiler item) is `nvcc`'s file, its
`nvcc.profile`, the programs a dry run of a plain compile says it runs
(each found along the `PATH` the dry run gives, the places passed over
watched, each an ELF file that names itself), its `libdevice` directory,
and what the trial below finds its last step reads. The host compiler is
identified per compile as any compiler is: the one `--compiler-bindir`
names, or the one `nvcc` finds along its `PATH` (the places passed over
watched); its identity goes into the key beside `nvcc`'s.

**The key.** The text part is what the two preprocessor passes print, run
by cactup as the dry run says `nvcc` would run them (in the environment it
gives, printing instead of writing, with `-v` and the path map's flags),
and the files part every file either reads, as for C and C++. The
arguments part has the compile's flags, its working directory and object
name (a CUDA object records where it was compiled, and names made from its
own name, with or without debug information), and every step of the dry
run of the compile as it will run, with the environment it is given but
for `PATH` and `LD_LIBRARY_PATH` (whose programs and libraries the
identities follow), each directory the path map knows mapped. Flags `nvcc`
takes from the environment through its profile (`PTXAS_FLAGS`,
`CUDAFE_FLAGS`) are in those steps; the variables its programs read are in
the environment part (`EDG_…`, `NVVM…`, `OCG_FLAGS` and others).

The last step finds CUDA's headers that only it reads by searching: the
directory of the generated files, then the compile's own `-iquote`, `-I`,
`-isystem` and `-idirafter` directories, before CUDA's. No pass makes
those lookups, so each place searched ahead of the header, under every
name the header has below a directory searched (the CUDA root given with
`-I` names it by a longer one), and a `.gch` beside each, must hold
nothing, at key time and to the end of the compile (`Plan::ahead`): a
thorn's own `math_constants.h` is not served around (tried).

**The compile the cache runs** (decision 25). `cudafe++` names a unit's
module ID, which names its registration, its fat binary and every entity of
internal linkage. Where the unit defines no routine or variable of external
linkage that serves, it makes the ID of the working directory, the time the
source was last changed (as local time) and its process ID: every
configuration, and every copy of a source, would make another object. Not
told to make one (`--gen_module_id_file`), it reads the ID from its file.
So a compile the cache runs, to store its result or to audit one, is not
`nvcc` but `nvcc`'s steps (`cuda::Plan`): the dry run of the compile with
the path map's flags (the host compiler's prefix maps through
`-Xcompiler`, shortest directory first, and the source's mapped name
through `-Xcudafe --orig_src_path_name`), run one step after another in the
environment it gives, each program the file its identities found (run by
the name `nvcc` gives it), without `--gen_module_id_file`, with an ID made
of the key in the shape `cudafe++` gives its own
(`_<hash>_<length>_<name>_<hash>`, `cuda::module_id`). The key differs
wherever the compile does (it names the source and the object, mapped), so
two units of one link never share an ID. Apart from the ID, the object is
the one `nvcc` makes (tried: every section the same, but the order of the
strings in `.debug_str`). The last host compile is also given `-MD` to say
what it read; a compile whose last step read a file the key does not cover
(neither pass's, nor one its identity's trial saw) is not stored.

What `nvcc` itself does around the steps, the plan does as it does: it
says `nvcc`'s own warnings first, stops at the first step that fails and
ends with its exit status, removes the intermediate files `nvcc` removes,
and for a step killed by a signal it did not pass on, says what `nvcc`
says (`nvcc error   : '<program>' died due to signal <n> …`) and exits
with the signal's number. A stop signal is the one exception: it reaches
the step running, no further step starts, and the compile ends as that
step ended (by the signal, or with a status of its own: GCC's `cc1plus`
exits 4 on `SIGINT`), as any compile through the wrapper does (`nvcc`
itself, sent `SIGINT` with its whole process group, reports the step's
death and exits 2; sent `SIGTERM`, says `nvcc: Terminated` and exits 255:
seen). A dry run with more shell than `cuda::shell_words`
follows (a command substitution, an operator, a pattern), or that does not
run `cudafe++` making one ID in a file, or that runs a program neither
identity knows, is not cached. Record mode, which adds nothing to a
compile, runs `nvcc` as the recipe asks.

**The trial.** An `nvcc` is cached only if, given one ID, it compiles a
unit without an external routine to the same object in two trees laid out
as Cactus lays them out (the configuration inside the root, names of other
lengths), with the ID in both objects (`Compiler::takes_module_id`,
`relocates`). The trial uses `nvcc`'s default host compiler. What its last
step read outside the trial's own files (CUDA's `crt/host_runtime.h`,
`fatbinary_section.h` and the like, which no preprocessor pass reads) is
part of `nvcc`'s identity and watched (`Compiler::host_reads`).

**The path map** is not used for an OpenMP compile whose host compiler is
Clang, as for Clang itself.

### 18.12 Why compiles miss: the build's line and `cactup cache doctor`

Max (decision 27, 2026-10-13): "any build where cache is enabled should
print at the end a brief line indicating how many objects were reused from
the cache and some brief info about the kinds of misses (first time an
object was built, source code differed, or a problem `cache doctor` or
`cache report` can diagnose)"; "don't print any miss kind with 0 count";
and the cases where whole files are still keyed are to be identified by
`cache doctor`.

**The line.** A serving build ends its build step with

```
cactup: build cache: 350 of 389 objects reused; 39 compiled: 22 new, 9 with other sources, 5 built otherwise, 3 kept out (see cactup cache doctor)
```

Each compile the build ran through the cache is one of:

- *reused*: served from the store;
- *new*: the store has no record of an entry for this object (by its name
  below `build/`) at all;
- *with other sources*: it has a record of one made with the same compiler,
  flags, environment and platform, from other preprocessed text or other
  files
  (a thorn's source edited, or a header of the configuration that differs);
- *built otherwise*: it has records of entries, none with the same
  compiler, flags, environment and platform;
- *kept out*: it has no key (not cached, §18.5), the store has an entry
  under its key that it could not use (damaged, unreadable, another
  cactup's), or its object could not be stored (the check after the
  compile, a publish that failed);
- *failed*: the compile failed.

A kind with a count of 0 is left out, and so is the part after `;` when
every object was reused. (In audit mode a hit counts as reused, though it
is compiled anyway to compare; audit mode's own line says what the
comparisons found, §18.8.) "See `cactup cache doctor`" follows only when
something was kept out. A compile another build stored first, while this
one compiled, counts by what the store held when this one looked. The
line is the wrapper's events counted by `cactup __cc-summary
<attempt>/cc`, which reads that directory alone (rule 6); if it cannot,
the build says how many compiles went through the cache, as before.

**The unit records.** Whether the store has another entry for an object is
an index beside the entries: for each entry published, one file
`<root>/v<N>/<machine>/units/<ab>/<unit digest>.<key>`, where the unit
digest is a SHA-256 of the object's name below `build/` and `<ab>` its
first two digits (one directory per two digits, not one per object),
written as an entry is (temporary file, `link(2)`, never changed), but not
synced: a record cut short by a crash reads back as none and is passed
over. It holds
what made the key, as JSON: the label the key was made under, the six parts
(§18.5), and each file the key read, by its mapped name, with the first 16
hex digits of its digest as the key took it, whether the key narrowed it and
whether it left a definition out of it (a record is a report, never a key:
what a 64-bit prefix might hide is one line of it). Where one key left
definitions out of a file and the other took it whole, the two digests are
of other bytes: the file is said to be taken so, not to differ. A record of another
label makes a miss *built otherwise* ("the cactup that keyed it"). Two
thorns of one name in two arrangements share an object name, and so their
records. What it says is a function of its key (but for whether a file
was narrowed, which the key does not show), so two builds publishing one key
write records alike, and the second link finds the first. On a miss the wrapper reads the
unit's records (the newest 32, by modification time), and with them the
kind of miss; for the record closest to its own (the fewest parts, then
the fewest files, that differ) it notes in its event which parts or which
files differ (at most 64, with a count of the rest, which `cache doctor`
says), and how its key took each such file (below). Only a miss
pays for this: one listing of its `<ab>` directory, a look at each of its
object's records, and the newest 32 read. Records are compressed (zlib, by
the pure-Rust `zlib-rs` already in the tree) and keep 16 hex digits of each
file's digest: some kilobytes for a C unit, 3% of the entries' bytes on
`smoke`. They are counted in the store's size as `cache stats` and `cache
gc` measure it (`--to-size` counts an entry with its record; between
measurements the size notice's estimate adds objects only). `cache gc` removes the records whose
entry is gone, each only if its entry is still not there when it comes to
it (one published since the walk keeps its record), and `cache stats`
counts them. A
record missing (a publish cut short between the entry and its record, a
record removed by hand) makes a miss look new, and a record outlives an
entry removed otherwise than by `gc` (`verify`, audit mode) until the next
`gc`: the line is a report, not a key.

**How a key takes each file (decision 27).** Decision 26 leaves out of the
files part the definitions a unit never uses, in the files the text has no
code of; every other file is keyed whole, and with it every definition in
it. The event of a compile says, when no file was narrowed, why (Clang;
`-g3`; `build-cache-preserve-exact-warnings`; Fortran; a preprocessor
diagnostic naming no file; a C unit with a `#pragma GCC` its front end
acts on); and a miss with other sources says, for each file that differs,
whether it was keyed whole and why (the unit's source; the text has code
of it; a diagnostic names it; nothing in it was left out) or narrowed, and
either way which definitions the unit does not use it kept all the same
(defined twice in the unit, given on the command line, a reserved name).

**`cactup cache doctor [<config>] [--attempt N]`** reads the event log of
a build that went through the cache (the newest attempt of the config that
has one, or `--attempt`) and says, in this order: the line above; the
compiles kept out, by reason, each with how many and the first few
objects, and what would let them in where cactup knows (a flag, a
setting, a knob); the misses with other sources, by file, the files that
cost the most misses first, with how the key took each (the cases where
whole files stay keyed, which M5b is to take on); the misses built
otherwise, by the part of the key that differed; and the compiles of which
no file was narrowed, by reason. That part reads the log and nothing else:
no store, no compiler.

**The build environment.** Before that, `cache doctor` applies the cache's
rules to the configuration's build environment as its newest build
attempt froze it (its environment setup and option list; a configuration
never built has none to check), without a build (`objcache::doctor`):

- It runs the setup four times (once for the checks, three times for the
  path variables): a slow module system's setup takes that much longer.
- It writes a script as the build script is written (the setup at its top
  level, after `set -e`), which `/bin/sh` reads a command at a time, so
  an alias the setup defines works in the lines after, as in the build;
  it runs it from the Cactus root, stdin `/dev/null`, what the setup
  prints sent to stderr. Once the setup is through, the script marks that
  in a file and starts `cactup __cc-doctor`, with what to check in
  another. The checks run in that process, in the
  build's own environment, with the functions a compile through the wrapper
  runs; the answer comes back as JSON in a third file. Files, not the
  shell's stdin, stdout or stderr: the setup may read, redirect or close
  those (one that closes its stderr runs through). A setup that does not run
  to its end is said so ("not checked"), and the all-clear is given only
  where everything was checked. Ctrl-C stops it. A configuration built in
  a container universe is not checked (said so).
- The compilers and flags are those `make` gives the configuration's
  compile recipes (`CC` with `CPPFLAGS` and `CFLAGS`, `CXX`, `F90`, `F77`,
  `CUCC` with theirs), read through `config-data/make.config.defn` with its
  conditionals (the optimizing flags where optimizing) by `$(info)`. Where
  there is no such configure to ask (the configuration is not configured,
  `make` cannot read it, the newest attempt configures it again from
  another option list than the one installed with the configuration when
  an attempt succeeded, or its last configure failed, `CONFIG-STATUS` in
  Cactus's `config-info`), no compiler or flag is checked, said so: the
  doctor does not emulate configure (decision 33). Flags are split as the
  recipe's shell splits them.
- The checks: the variables that keep every compile out
  (`CCC_OVERRIDE_OPTIONS` and the like); for each language, what the
  wrapper makes of the compiler's text before any key (a command only a
  shell can run, another wrapper such as `ccache` in front, a name the
  recipe's shell gives a meaning of its own), the driver's
  own searches (`COMPILER_PATH`, `GCC_EXEC_PREFIX`, `LD_PRELOAD`,
  `LD_AUDIT`, a Fortran driver's `PATH`), the compiler's identity, the
  compile's words read whole, as the recipe has them (the compiler's own
  after its name, then each variable of flags), and the reader's first
  reason given to each variable that has the word it is about (one about
  the compile as a whole, as nvcc's reader has some, to the language's
  flags; one about a single occurrence, a second input or a second `-o`,
  to the variable at its position): where it is a second input, with the word the reader takes for
  it (asked of the reader, without the probe's source and its `-o`, of
  each longer start of the flags: the first that has an input ends at it,
  so a value the reader takes apart from its flag, `-I /dir`, is never
  named); where it is a second `-o`, with the word the reader reads one
  out of (`-openmp`), each variable with that word; the fix names a
  flag's value too where the reader knows it takes one (`-mllvm x`). The
  place a flag is traced to is asked of make (decision 33): the variables
  of `make.config.defn` with the word in their text whose emptying, on
  make's command line, takes a copy of it out of the variable the compile
  gets (`C_OPTIMISE_FLAGS`, not `C_DEBUG_FLAGS` where debugging is off;
  `F77_OPTIMISE_FLAGS` as configure wrote it), and the variable itself
  where none does, or where copies are left with all those emptied; for
  a word read as a second input, which is one copy, the variable whose
  value, given back to make between two marker words, has that copy's
  place between them (`source_of_copy`); each is said as configure wrote
  it, with whether the option list has it the same. A `make` that cannot
  be started is the setup's (its `PATH`). The compilers and flags are
  checked only where what is configured is provably the newest attempt
  that builds' (not a `--virtual-executable` one) own configure: it wrote
  its `configured` stamp (each build script writes it once its configure
  step succeeds) and `config-data/make.config.defn`, which only a
  configure writes, is not newer than the stamp; or, for an attempt of a
  cactup from before the stamp, it succeeded, its option list is the one
  installed with the configuration, and `make.config.defn` is not newer
  than that. Otherwise "not checked", said by what the record shows: no
  record that the attempt configured it as it is now (it has recorded
  no end, and no configure; it ended without recording that its configure succeeded; its script,
  an older cactup's, records none; its script is not there), or
  configured again since (no guess at whether an attempt that recorded
  no end is queued, running or dead); nothing
  of who configured last, or from what, is reconstructed.
  The stamp step never stops a build (`|| true`). Nothing of Cactus's
  switches or of which variable feeds which is written into the doctor.
  Only the first (decision 32): that what
  comes after it is not checked is said once, to be seen by running the
  doctor again once it is changed; where the configuration's check
  stopped at a reason, a thorn's reason about a word the configuration's
  own compile has too is the configuration's. A variable with
  shell syntax the recipe's shell expands first is "not checked". Where
  the reader has no reason, a whole key of a small probe compile with
  every flag (its preprocessor and the identity's trial compiles run; no
  object of the build is compiled), which also says whether keys are
  relocatable and whether files are narrowed; and what each thorn's compiles get
  beyond the configuration's: for each directory a thorn compiles (its
  `src` and its `SUBDIRS`, as make reads them, links and all, and its
  bindings, `bindings/build/<thorn>`), Cactus's own
  `make.subdir` is run as the build's sub-make there runs it (the
  variables the build passes it and exports to it, `USESTHORNS` and
  `SRCDIR` as `make.thornlib` writes them, its goal), with
  `make -n`, in a directory of its own, and with the compile recipes
  (`COMPILE_C` and the rest, as the fragment redefines them) redefined to
  print each object's compiler and flags: so each object gets what its
  compile would (the thorn's bindings and the capabilities they include,
  the directory's `make.code.defn` and `make.code.deps`,
  `make.configuration.defn`; `SRCS` as the configuration makes it; what is
  set for the goal, for `$(OBJS)`, for one object or a pattern, `$*` its
  stem, `private` too). Nothing is built: Cactus's rules for dependency
  files are canceled, and every line `make -n` would run all the same (a
  `+` line, one with `$(MAKE)`, remaking a file it includes) goes to a
  shell that runs none of them; it runs make's `$(shell …)`, whose output
  make reads through a pipe (a recipe's goes to a file), in the
  configuration's own `SHELL` (bash, where `/bin/sh` may be dash), as a
  build would (a `$(shell …)` inside a recipe of a target the build would
  make runs too). On Ctrl-C, `cache doctor` asks the setup's process group
  to stop (a TERM: the checks, which look for it between languages and
  between their compiles, stop what they run and give no answer), makes
  it 0.5 s later, and removes the checks' temporary directory, which is
  its own (the checks' `TMPDIR`, the compilers' files too), however they
  ended. The `TMPDIR` the setup exports is the build's: the checks read it
  before they take `cache doctor`'s directory for theirs, and make a file
  there, as the wrapper makes its files for a compile (a relative one in
  the directory the compiles run in, `configs/<name>/scratch`: a quoted
  `~/tmp` is no home directory; a
  `TMPDIR` where none can be made keeps every compile out, though the
  compilers fall back on `/tmp`); `cache doctor`'s own files go in `/tmp`
  where the user's `TMPDIR` has no room for them.
  Where an object's compiler or flags differ from the configuration's
  (AMReX's capability can make `CXX` `nvcc`), its language is checked
  again as above, probe key and all, once for each set of values, and
  what that finds beyond the configuration's check is the thorn's: one
  finding for the objects that get it (the directory's, or those named),
  and for the thorns (one capability's flag is the finding of every thorn
  that requires it), traced to the file that has the flag (in a line that
  is no comment),
  with a fix for where that file comes from (the thorn's own, or written
  from its configuration or a capability's). A directory whose
  `make.code.defn` or `make.code.deps` the fragment would stand down for
  (`probe::STAND_DOWN`, or a file there, as `[ -e ]` has it, that `grep`
  cannot read: the fragment wraps only on its "no match") keeps the cache out of its
  compiles, said so with the line. A directory whose make files `make`
  cannot read through is "not checked"; one it cannot read at all compiles
  nothing, in a build too, and is passed over (but a thorn's
  `src/make.code.defn` there and unreadable, at which a build stops). A thorn with a `Makefile`
  of its own (built by it, not by Cactus's) is "not checked" (its bindings
  too). The flesh's own compiles are not checked (its make files set no
  flags of their own); so are the
  capabilities' flags while the configuration's bindings are not written,
  and every thorn's while the configuration is not configured. The thorns and their files are read as they are
  now, not as the attempt froze them (the doctor speaks of the next
  build). On the Einstein Toolkit (334 directories) this costs under two
  seconds; entries of the path variables that are
  not absolute; and the setup itself, run with each path variable but
  `PATH` unset, empty and set, for one it gives an entry that is not
  absolute (`export X=/dir:$X` with `X` unset). It runs as the build script
  runs it: a script file `/bin/sh` reads, the setup at its top level after
  `set -e`, no arguments, in the Cactus tree and
  the user's environment, `PATH` included, but for the other path
  variables (a setup that makes what it needs on its own machine, the
  first time, finds it made: rostam's `arm-conda`), with the module
  system the build gets (where `/bin/sh` is bash, an exported `module`
  function) and a sourced file that is not there as fatal as in the
  build; an entry of `PATH` that the user's own `PATH` has is not the
  setup's. A setup that stops
  before its end (an `exit`, a command that fails) is checked as far as it
  ran (a trap on the shell's exit writes the values to a file of the
  doctor's, named in its environment and taken out of it before the setup
  runs; once the setup is through, a trap of its own on exit runs, as in
  the build), and each way it stopped is said; one that ends the shell its
  own way (a trap of its own, an `exec`), or that the shell cannot read
  (checked first with `-n`), is said not known.
- Each finding says how much it matters (keeps the cache out; costs
  objects shared or time; worth knowing), what, where it comes from, and
  what to change. An environment variable is the user's shell's when it
  had the value before the setup ran and the setup left it so (or kept the
  entries found from a value of the shell's), else the setup's (the
  machine's `[environment]`, or its universe's); a flag is the variable
  of `make.config.defn` make says gives it (above), said with whether the
  option list has that variable the same, or the thorn whose file adds it
  (only that thorn's compiles get it); a compiler likewise.
- The checks are named sets returning findings (`doctor::CheckSet`), so
  that a general `cactup doctor` can run them with others.

**The MDB's setups.** A unit test runs every in-repository machine's
build environment setup, in every universe, as above but in bash without
`set -e` (a sourced file that is not there passed over), in an environment
of nothing but `HOME` (not there), `PATH` (`/usr/bin:/bin`) and the path
variables (the same on every host),
and fails on one that gives a path variable an entry that is not an
absolute path, whose stop is not known, or that stops before its end at
all: CI runs it on every change to the MDB. A setup only describes the
environment, so it runs through anywhere; what makes or fetches what the
build needs on its own machine is provisioning (`build-provision`, §4.2),
which neither this test nor `cache doctor` runs (generation 3 moved
rostam's two such blocks there; until then the test kept a list of setups
allowed to stop). A setup that sources a module system's init file this
host has (a path naming `lmod` or `modules`, such as rostam's `x86-modules`
sourcing Lmod's) would run the real module system here, where the test's
`module` otherwise does nothing, and make the result depend on the host: the
test prints that the setup is not checked on this host and goes on; CI,
which has no such file, checks it, and where the environment variable `CI`
is set (to anything but empty, `0` or `false`, case and surrounding blanks
ignored) such a skip fails the test, so a runner image that gains Lmod or
Environment Modules cannot hide setups from the check. Other sourced files (`/etc/profile`, an
MPI's `vars.sh`) are run as before.

