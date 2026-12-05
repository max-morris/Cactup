# Cactup notebook tutorial — maintainer guide

This directory builds a Docker image that serves a hands-on, notebook-based
Cactup tutorial in JupyterLab, and a JupyterHub deployment that gives every
workshop attendee their own container. It is modeled on the Einstein Toolkit
tutorial server (`einsteintoolkit/jupyter-et`), with one notebook per topic.

Attendees never see this file. Everything below is about how the image works
and how to maintain, rebuild and deploy it.

## Quick start

Everything runs through [`just`](https://github.com/casey/just) (`apt install
just` on Debian 13), from `tutorial/` or any directory under it; `just`
alone lists the recipes. Docker is the only other requirement.

On your own machine:

```sh
just build        # the image (an hour or more the first time; then only what changed)
just lab          # the tutorial in a container, as one attendee: prints the address to open
just lab-stop     # remove it
just test         # the pytest suites (two minutes)
just check        # every notebook, headless (an hour; `just check --only 3` for one)
just check-hub    # a whole hub on this machine, checked end to end and in a browser
just check-all    # all the checks
just pin master   # move the tutorial to a newer cactup (needs cargo; see UPDATING.md)
```

On the server (a checkout of this repository, Docker and `just`; see
Deploying):

```sh
just setup              # once: deploy/.env, Docker access, the token's directory, Apache in front
just ship user@server   # on your machine: copy the image there (or `just build` on the server)
just up                 # start the hub, or bring it up to date
just account ada        # an admin's account (each name in HUB_ADMINS), before showing the token
just token              # the session token, big, for the room
just status             # the hub, Caddy and every attendee's container
```

## Layout

| Path | What it is |
|---|---|
| `notebooks/*.md` | Notebook sources in jupytext MyST format (reviewable diffs). The image converts them to `.ipynb`. |
| `jupyter/` | Python package `cactup_tutorial`: the IPython magics (`%%shell`, `%%file`, `%show`), Pygments lexers, and a prebuilt JupyterLab 4 labextension (TypeScript source in `jupyter/labext/`, npm versions locked in its `package-lock.json`). `constraints.txt` pins every Python package the image installs. |
| `image/` | The image: `Dockerfile`, `build.sh` (orchestrates base image → mirrors → bakes → final image), and `rootfs/` (entrypoint, SLURM config, the `make` shim, the update server, the home skeleton, the catch-up and reset tools). |
| `bake/` | Drives real installs and builds inside a bake container and harvests their results. |
| `mirrors/` | Turns thornlists into local bare git mirrors, a lock file of mirrored commits, and per-repository `insteadOf` rules. |
| `deploy/` | JupyterHub + DockerSpawner + Caddy compose file, the choose-your-own-login authenticator, the session-token tool; see Deploying. |
| `tests/` | pytest suites, the headless notebook runner `run_all.py`, and `hub/`: a hub brought up and checked end to end. `requirements.txt`: what the checks run with on the host. |
| `justfile` | Every build, run, check and deploy command (`just` lists them); see Quick start. |
| `cactup.pin` | The cactup commit the image is built from (binaries, installer, MDB); see `UPDATING.md`. |
| `UPDATING.md` | How to move the pin to a newer cactup (`just pin COMMIT`), and everything in the tutorial that depends on cactup's behavior. |
| `tools/` | `check-cactup-usage.py`: checks every cactup command the tutorial runs against a cactup build. `move-pin.sh` (`just pin`): builds a new cactup, runs that check, and moves the pin. |
| `SIZING.md` | What the machine needs per attendee, as measured, and how to check a provisioned one (`tools/sizing/`). |

The tutorial machine itself is a regular MDB entry, `mdb/cactup-tutorial/`
(discovered on hostname `cactup-tutorial`), like `mdb/et-juphub/` before it.
The image's mirror of Cactup's `mdb` branch is built from the `mdb/` directory
of the pinned commit (`cactup.pin`), not from the checkout or the published
branch, so the image works before the entry is published; the entry still
has to pass `cargo test` and `ci/mdb-generation-guard.sh`. cactup itself and
its installer come from the same commit: a cactup change reaches the tutorial
only when the pin moves (`UPDATING.md`).

## Notebooks

The first six follow the topics as originally specified; the rest were added
after. Each opens with what it teaches, a time budget, and a
**catch-up cell** (below), and ends with links to the matching cactupdocs
pages.

| # | Notebook | Budget |
|---|---|---|
| 1 | Intro and tour: the terminal cells, installing cactup with the documented installer, auto-update, a SimFactory-to-cactup cheat sheet, `releases`, installing `ET_2026_05_v0` as `MyCactus` | 30 min |
| 2 | Build a config, submit a short simulation, look at and plot the results | 30 min |
| 3 | A second install to experiment on; point the flesh and CarpetX at the mixed-precision forks; refetch | 30 min |
| 4a | Multiple installations: the CarpetX-only thornlist `carpetx.th`, `master`, switching, provenance | 15 min |
| 4b | Multiple configs: a GPU flavor and a debug build, config management | 20 min |
| 5 | Topology on submit, a build universe, the delta checker while hacking on a thorn and the flesh | 40 min |
| 6a | MDB overlays, and a first machine entry of your own | 30 min |
| 6b | Complex entries: queues, per-queue scripts, `.py` scripts, knobs, optionlist flavors, universes | 40 min |
| 7 | Monitoring and restarts: logs, the follow view, walltime chaining, checkpoint and recovery | 30 min |
| 8 | Parfile templates, Python-generated parfiles, a small parameter sweep | 25 min |
| 9 | Test suites, and troubleshooting a broken build and a broken run | 30 min |
| 10 | SimFactory migration, in depth | 25 min |

Notebook 1 installs the full `ET_2026_05_v0` release, but the config the
tutorial builds and hacks on, `tutorial`, uses a curated **CarpetX /
Cottonmouth subset** of it (`/opt/cactup-tutorial/thornlists/tutorial.th`,
passed with `--thornlist`): CarpetX and its test thorns, Cottonmouth's Z4c
evolution (`CottonmouthZ4c4m`) with its linear-wave initial data, and the
thorns and ExternalLibraries they need. The release links all of them (it
does not link SpacetimeX's own Z4c). That is what CarpetX users really build, it
teaches `--thornlist`, and it keeps the object tree, the restore and real
incremental rebuilds small enough for a room of attendees on one VM. The file
is read-only: a config records its thornlist's path and keeps using it, so an
edit to it would change every later build's fingerprint and miss every bake.

Notebook 3 works in a **separate install**, a custom one from the subset
thornlist (`cactup install --thornlist /opt/cactup-tutorial/thornlists/tutorial.th
--alias et-mp --symlink-name et-mp --silent`; cactup refuses a release name
together with `--thornlist`, and `inst show` names `tutorial.th` as its
source), so the stock install keeps the build that notebooks 5 and 9 edit and
rebuild incrementally, and the second install is small and quick.

In commands below, `tutorial.th` abbreviates
`/opt/cactup-tutorial/thornlists/tutorial.th`; cells and catch-up spell the
full path out.

Constraints the notebooks must respect (each found by reading the code):

- **Every install after notebook 1's passes `--symlink-name <alias>`.** With
  `--silent`, `cactup install` creates a symlink in `$HOME` named after the
  source tree's root (`~/Cactus`) and silently replaces an existing one, and
  `inst delete` removes only a link at that default place. So `~/Cactus` always means the stock install,
  which notebooks 5 and 9 and catch-up address through it, and each other
  install gets its own link (`~/et-mp`, `~/carpetx`, `~/et-master`,
  `~/et-gpu`). 4a points
  this out, and removes a deleted install's link. Catch-up puts
  `~/Cactus` back if it is missing or points elsewhere.

- **1:** cactup is not preinstalled. The notebook shows the one-line
  installer from the documentation's landing page, says the VM has its own
  update site, and runs the same `cactup-init.sh` against it:
  `curl -sSf http://127.0.0.1:8765/cactup-init.sh |
  CACTUP_UPDATE_ROOT=http://127.0.0.1:8765 sh`, answering the installer's
  confirmation prompt through the cell (the landing page's
  `--proto '=https'` has to go for a plain-http localhost URL). The kernel's
  `PATH` already contains `~/.cactup/bin`, so the next cell finds `cactup`.
  The installer's shell-profile edit is what puts it on the Terminal's
  `PATH` (Debian's `/etc/profile` resets `PATH` for the login shell the
  Terminal runs), which notebook 7's follow view needs. The installer ends by
  printing documentation links on `127.0.0.1:8765`, which is the container,
  not the attendee's laptop; the notebook says so and links the public
  documentation instead. See Auto-update for why this installs the older
  build. The notebook also says openly that the VM serves the Einstein
  Toolkit's repositories from local mirrors (a whole release installs in
  seconds, and plain git shows it: `git remote -v` prints
  `file:///opt/cactup-mirrors/...`), while cactup, `origin` and the
  thornlists all name the upstream repositories, as they would on a cluster
  whose site mirrors GitHub.
- **3:** after installing, the notebook runs `cactup use et-mp` (installing
  makes a new install active only when none is), previewing what 4a teaches.
  Run again, it starts over: catch-up 3 deletes `et-mp` (`inst delete`), removes the
  dangling `~/et-mp` and moves `~/.cactup/simulations/et-mp` to
  `~/tutorial-saved/`, saying so line by line, since running it again on
  what the first run left would show only "already exists" and "up to
  date". It edits only
  `et-mp`'s live thornlist, never
  `tutorial.th`, and et-mp's `tutorial` config is built without `--thornlist`,
  so it follows that live list (and after the refetch cactup's own report
  says to run `cactup build tutorial`, not to pass a thornlist). The forks
  keep their upstream repository names (cactup names a repository's
  directory after its URL's basename), so the flesh stays at the same path
  and cactup sees it move by commit. The refetch skips a repository whose
  origin differs from the thornlist ("remote URL changed") unless forced, so
  after the dry run the cell passes `--overwrite` for the flesh and CarpetX
  repositories, and the output shows cactup's "origin re-pointed" block.
  B2a and B2b are baked exactly this way (`bake/forks.py` makes the
  notebook's thornlist edit). Stock NewRadX compiles against the fork's
  CarpetX, so SpacetimeX stays stock (see `thornlists/NOTES.md`).
- **4b:** flags are sticky but `cactup build EXISTING --debug` on an
  up-to-date config does nothing (the up-to-date check returns before flags
  are recorded), so the debug build is a new config, `tutorial-debug`.
  `--force-queue` is explained, never run. The container has no CUDA toolkit
  (only the bake container for B3 does), so the notebook says openly, as
  notebook 1 does for the mirrors, that the GPU build was prepared ahead of
  time for a GPU node, and the `gpu` optionlist it reads describes the
  toolkit that build used. The `gpu` flavor's header names `gpu` as its
  `default-queue`, so the GPU config's submit without `-q` goes there (not
  `--force-queue`, whatever cactup's refusal of `-q debug` suggests), which
  `sinfo` shows inactive without a GPU: the submit is then refused by SLURM
  ("Required partition not available (inactive or drain)"). Both refusals
  keep the simulation: cactup's own refusal to put the GPU config on a CPU
  queue creates `gpu-try` before it refuses, the SLURM submit names the same
  parameter file and so uses that never-started simulation instead of
  failing with "already exists", and SLURM's refusal takes back only the
  restart. `sim list` then shows `gpu-try` INACTIVE, and the cell deletes
  it, so the notebook runs again as it ran the first time. The release's CarpetX doesn't
  compile with CUDA 13's nvcc (three static_asserts in `boundaries_impl.hxx`
  trip over CUDA's global legacy `all(bool)`/`any(bool)`, and nvcc doesn't
  find Arith's hidden-friend overloads there; CUDA 12.x can't be used
  either, its math headers clash with trixie's glibc 2.41). So the GPU
  config is built in an installation of its own, `et-gpu`, from
  `thornlists/tutorial-gpu.th`: `tutorial.th` with CarpetX on the branch
  `ET_2026_05-cuda13` of github.com/max-morris/CarpetX, the release plus
  one commit stating those three assertions over the template parameters.
  The notebook says so, and `MyCactus` stays the release.
- **5:** its universe example is a separate config, built in a universe,
  `build tutorial-taskset --universe taskset --thornlist tutorial.th` (bake
  B5), whose wrapper is `taskset -c @ENV(CACTUP_TUTORIAL_CPUS)@`: each
  container's cpuset has different CPU numbers, which the entrypoint
  exports. It comes before the hacking section, while
  the stock install's repositories are still clean (its fingerprint includes
  their state, like every bake's). The prose explains that changing an
  existing config's universe forces a full rebuild, and that the universe is
  not sticky (a plain `build` resolves it afresh and calls any difference a
  full rebuild), so `tutorial-taskset` is never rebuilt without `--universe
  taskset`; its simulations run in `taskset`, which the notebook shows. It
  points back to 4b for optionlist flavors rather than baking another.
  `pinned` was its old name; `taskset` says what it runs, and the notebook
  first says what running without a universe means.
- **5 and 9:** their hacking builds only the stock `tutorial`. The other
  configs keep partial trees (no objects), so after a source edit their next
  build would be a real from-scratch one. Notebook 5's edits are all in one
  small thorn, WaveToyX (a hello line in its one source file, then a
  `greeting` parameter in its `param.ccl`), and the flesh edit is a line in
  `src/main/Banner.c`, not a widely included header; each edit shows up in a
  one-second run of WaveToyX's `radiative` test. Before building
  `tutorial-taskset`, notebook 5 runs `cactup-tutorial-sources-clean` (in
  `image/rootfs/usr/local/bin/`). For the repositories and thorns the stock
  `tutorial` config records, it checks what B5's fingerprint covers: each
  repository on the commit the install fetched (`.cactup/fetch-state.toml`)
  with no tracked-file edits, and no extra files (untracked or git-ignored)
  at a thorn's top level or under its `src/` beyond what the ignore files
  exempt. If anything differs, it lists it, says what to do, and fails the
  cell.
  Opening a thorn's files in the editor must not change the thorn: see
  Editor files below.
- **6a/6b:** `machine create` without `--no-discover` claims this host (it
  writes a `hostname.regexp` and caches itself as the detected machine). It
  keeps the original's stated `[hardware]` for a batch machine like this one
  (it would detect it from `/proc` for an entry that leaves it out, which
  reports the VM's cores, not the container's cpuset). So: `machine create mylab --from-existing
  cactup-tutorial --no-discover --silent` (without `--silent` it prompts for
  homes and knobs), `--machine mylab` on the commands that use it, fixing
  `nickname` as the first exercise, and `machine delete mylab` plus
  `machine forget` at the end. `--from-existing` copies the optionlists and
  scripts verbatim but writes `mylab/meta.toml` afresh: without the
  original's comments, with `[paths]` naming the simulation and install
  homes, `[hardware]` the original's, `nickname` set to this host's short name
  (`cactup-tutorial`, which the first exercise fixes), and `[cactup]` recording the MDB generation and the entry
  it was copied from. 6a shows the commented original
  (`~/.cactup/mdb/gen-5/cactup-tutorial/meta.toml`: `gen-5` links to the
  content-addressed commit directory, whose name changes with any edit
  under `mdb/`) next to the attendee's copy, since its comments explain why
  it states `[hardware]`. 6a also shows `meta.toml`'s strictness (a
  misspelled key, put back) and the generation gate (`mdb-generation = 6`,
  put back). A config built for `cactup-tutorial` is refused on `mylab`
  (`check_machine`), so submits there use `--ignore-machine` on the stock
  `tutorial`. 6b builds nothing: its optionlist flavor `small` is shown with
  `machine show --flavors` only (a `--virtual-executable` build would copy
  a 328 MB executable and leave the config `[incomplete]`). Its new queue
  `long` maps onto the `batch` partition, is added to the `default` submit
  and run scripts' queue lists (every queue needs both, since MDB generation
  2), and since the stock config's recorded `runs-on` queues lack it, its `-q
  long` submits pass `--force-queue`. Its
  discovery exercise gives `mylab` a `hostname.regexp`, then a `discover.py`,
  for another host name, and tries them with `--hostname`, so `mylab` never
  claims this host. Every submit uses a fresh simulation name, `--overwrite`,
  or the simulation that a refused submit kept, and `--block`, so a cell
  leaves no job behind for the next one to meet.

  `mylab` lives from the start of 6a to the end of 6b: `machine create`
  refuses an existing name, so catch-up 6a moves a leftover `mylab` to
  `~/tutorial-saved/<time>/mylab` and says so, and that the notebook makes
  it anew in its `machine create` cell. Catch-up 6b creates `mylab` with 6a's
  finished entry if it is missing, and otherwise sets the lines 6a sets
  (`nickname`, `max-cpus-per-node`, `memory`, `mdb-generation`, and 6a's
  misspelled `max-cpu-per-node`) wherever they differ from 6a's finished
  values, after saving the attendee's `meta.toml` to `~/tutorial-saved/`,
  with one line saying so. It touches only those lines, so running it again
  in the middle of 6b keeps 6b's additions. Catch-up's check for user
  entries that claim this host runs a `discover.py` (as cactup does, a
  failing one claiming nothing) rather than assuming it claims.
- **7:** walltime chaining runs on the `short` partition (3 minutes); the
  parfile's checkpoint and recovery path is validated before the notebook is
  written. CarpetX checkpoints only through Silo or openPMD, and `tutorial.th`
  has neither, so notebook 7 builds a config of its own, `tutorial-ckpt` from
  `thornlists/tutorial-ckpt.th` (`tutorial.th` plus HDF5, Silo and
  TerminationTrigger; bake B6), behind the same
  `cactup-tutorial-sources-clean` guard as notebook 5's `tutorial-taskset`. Its
  parfile (a WaveToyX standing wave, 64³ cells, 9600 iterations) stops on
  `Cactus::max_runtime = @CHECKPOINT_WALLTIME_SECONDS@ / 60.0`, checkpoints on
  termination into `@SIMULATION_DIR@/checkpoints`, recovers with `autoprobe`,
  and has TerminationTrigger watch `@RUNDIR@/TERMINATE`, which is the file
  `sim stop` writes to for a graceful stop. The chain is `-T 4 -c 1 -w
  00:24:00 --checkpt-buffer 00:02:00`. One thread per process:
  TerminationTrigger's `CreateFile` runs in local mode (no `OPTIONS:`), which
  CarpetX calls once per box on concurrent OpenMP threads, and it formats its
  path into a static buffer, so with two threads it now and then hands `fopen`
  an empty string and aborts the run (at `-c 2`, about one start in 70 on a
  quiet host and 17 in 256 on a loaded one; at `-c 1`, none in 256). A fix is
  being prepared for upstream; the tutorial keeps the release's thorn, and
  single-threaded processes are faster here anyway. The chain is eight
  pre-submitted jobs, each computing for one minute. With two threads per
  process, measured rates were 37-80 iterations per second on a quiet host and
  22-31 on a loaded one; four single-threaded processes ran 1.6-2 times faster
  side by side (57-63 against 29-39 on the same moderately loaded host). So
  the run takes two or three jobs quiet, and the eight jobs leave room for a
  host far slower than any measured; later jobs recover at 9600 and end at
  once. `sim stop` is shown on a single job, not the chain: it stops only the
  running job of a chain (a quick second stop finds no active restart), and
  the prose says to `scancel` the queued jobs first. The chain passes
  `--checkpt-buffer`: cactup's default buffer (at least ten minutes) is longer
  than a whole `short` job, and cactup doesn't warn about it. The notebook
  also presents what happens to a run when the container stops (the idle
  culler over lunch): its job is requeued and runs its segment again from the
  start (a checkpointing run loses at most that segment), `sim show` shows it
  queued on the same restart, and its log keeps the interrupted attempt; the
  simulation's `log.txt` records the second "compute-node run". Its prose
  keeps the two meanings of "restart" apart: cactup's restarts are
  `output-NNNN` (what `sim list` counts), a requeue reruns the same one (the
  log's "Times SLURM requeued this job").
- **No random tips:** the skeleton turns cactup's after-command tips off
  (`wisdom-frequency off`): every cell is a terminal, so they would appear
  in one cell in eight, some wrong for this machine, and the notebooks'
  output would differ run to run. The bake home does the same. A notebook
  may still show `cactup wisdom` on purpose.
- **No pipes into `head`:** cactup panics on a closed pipe ("failed
  printing to stdout: Broken pipe"), so cells never pipe it into `head` or
  the like.
- **Follow modes** (`sim log -f/-o/-e`, `build log -e`) run until
  interrupted, so any cell using one passes `%%shell --timeout`.
- **8:** sweep points run 1 task × 1 thread so all three share the node at
  once.
- **9:** tests run with `test submit`: a foreground `test run` is refused
  outside an allocation because the machine sets `allocation-env`. The run
  is a small subset (a few CarpetX tests on 1 process), with a target of
  5 minutes, not the full CarpetX and Cottonmouth suites: `WaveToyX TestNorms
  TestOutput` (TestOutput's three openPMD tests fail, as the config has no
  openPMD, which the notebook has the attendee find out). Only a bare thorn
  name or `Thorn/test` selects tests (the flesh's `RunTestUtils.pl`);
  anything else silently selects none, which the notebook says. The broken
  file is `arrangements/CarpetX/TestNorms/src/test.cc` (a semicolon removed;
  catch-up's `EDITED`). If the attendee skipped the
  fix cell, the closing revert is "up to date" with no make (the failed build
  recorded nothing), so the notebook's text doesn't promise a recompile.
  `build log -e` follows the log until interrupted, so its cell uses
  `%%shell --timeout`. The fix for the deliberately broken file differs from
  the original text: a failed
  build records no sources, so restoring the original bytes would make cactup
  call the config up to date and run no make (correct, but not the rebuild
  the cell is there to show). Debugging is taught with `build log -e`,
  `--trace` and `-v`, never by rebuilding `tutorial-debug`.
- **10:** mostly prose, every claim checked against both SimFactory's
  source (the release's `simfactory2`, which every release install checks
  out at `~/Cactus/simfactory`) and cactup's. Its comparison machine is
  QueenBee4 (`qbd`), whose MDB entry people have run on, not Frontera's
  (an unvetted port): the release's `qbd.ini` by line range (`%show
  --lines`, which moving the mirrors can shift), next to `cactup machine
  show qbd` and the entry's `[build]` table (which moving the pin can
  change; the prose describes the entry). Its one live translation submits
  a parameter file with SimFactory's variable names: cactup refuses it at
  submit, but has already made the simulation, so both submits pass
  `--overwrite` (the notebook says why). Notebook 1's short table points
  here. Nothing pipes cactup into `head`: cactup panics on a closed pipe,
  so run_all forbids "panicked at".
- **Every build runs in the foreground:** `mdb/cactup-tutorial` sets `[build]
  default-action = "run"` (with a build-submit script and a
  `[scheduler].submit`, `cactup build` would otherwise go to the queue).
- **Simulations and tests go through SLURM, never in the foreground.** A
  foreground `sim` run records its own pid as its job id, and cactup asks
  the scheduler about it (for the generic machine's `ps`-style status
  command); on this machine `squeue -j <pid>` could match an unrelated job.
  (`cactup build` had the same problem and no longer does.)

### Editor files

A thorn's shape, which cactup fingerprints to notice added and removed files,
counts every file under the thorn's `src/`. Opening a file in JupyterLab's
editor saves a checkpoint of it, by default next to it in
`.ipynb_checkpoints/`, and vim keeps a swap file beside the file it edits.
Either would change the thorn's shape, recompile the whole thorn and, since
the shape is part of the bake fingerprint, turn every later hit into a
from-scratch miss. Two things prevent it:

- The server's checkpoints class (`cactup_tutorial.checkpoints`) keeps
  checkpoints under `~/.local/share/jupyter/checkpoints`, in the server's
  directory layout, so source trees never get an `.ipynb_checkpoints`.
- cactup honors `.cactupignore` files (`.gitignore` syntax, per repository
  and directory, plus a user-global `~/.cactup/cactupignore`) that exempt
  files from the shape. The home skeleton's global file lists
  `.ipynb_checkpoints/`, vim's swap files (`.*.sw?`) and the backups
  JupyterLab leaves when a save fails (`.~*`). The bake home gets the same
  file, so baked shapes and attendees' shapes are computed alike.

`cactup config delta` names a thorn whose shape changed, and so does the
build. The end-to-end test therefore, after notebook 2's build: creates a
checkpoint of a thorn source through the contents API (`POST
/api/contents/<path>/checkpoints`, which is what JupyterLab does on opening a
file) and saves the file unchanged; plants a vim swap file (`src/.x.cc.swp`)
beside it; asserts that the next `cactup build tutorial` is up to date or an
incremental rebuild for "thorn sources were edited" (the save moved the
file's mtime, which cactup's thorn stamps follow as `make` does), never
"thorn contents changed"; asserts that the build after that one is up to
date; and asserts that there is no `.ipynb_checkpoints` anywhere under the
Cactus tree. So the check can't pass
vacuously, it also asserts that the checkpoint request returned 201 and that
the checkpoint is under `~/.local/share/jupyter/checkpoints`. The swap file
stays for the rest of the run, so every later bake hit also shows the global
ignore file at work.

Notebook 5 shows the skeleton's `~/.cactup/cactupignore` and mentions
per-repository `.cactupignore` files while attendees hack on thorns. No
notebook adds a pattern that matches a file the thorns really have: that
would change their shapes and miss every later bake.

### Catch-up and reset

Attendees skip notebooks, restart kernels and arrive late, and the notebooks
depend on state earlier ones created (installs, the active installation,
configs, simulations). So:

- Every notebook's first code cell runs `cactup-tutorial-catch-up N`
  (`image/rootfs/usr/local/bin/`; each notebook's stage adds that
  notebook's steps: notebooks 1 to 10), which
  brings the container to the state notebook N assumes (installing from the
  mirrors and building from the bakes if needed, selecting the right
  installation and config). It is idempotent and prints one line per thing it
  had to do, nothing when there was nothing to do. It also undoes what would
  derail later notebooks: it removes a `~/.hostname` and forgets a cached
  detection of any other machine, and it moves aside (to
  `~/tutorial-saved/`, saying why) a user overlay named `cactup-tutorial`
  (which would replace the tutorial's entry) and any other user machine
  whose `hostname.regexp` matches this host or whose `discover.py`, run as
  cactup runs it, claims it: for example one made without `--no-discover`
  (with two claimants cactup refuses to pick one without a terminal, and
  asks in a cell). Notebook 3 alone is reset rather than caught up: it
  makes its own installation, `et-mp`, and catch-up 3 removes one an
  earlier run left (above), so that running it again runs it from the top.
  Its own
  cactup calls never run on a terminal (so they never trigger the update
  check). For N ≥ 2 it runs the installer if cactup is missing and applies
  the pending update with `cactup update` itself, so an attendee who skipped
  notebook 1 doesn't get the update banner in the middle of notebook 2's
  build. It runs the installer with `-y` (the cell's terminal would otherwise
  get the confirmation prompt) and without `--no-modify-path` (see notebook
  1). If `~/.cactup/bin/cactup` is neither the "previous" nor the "current"
  build (an attendee ran the public one-liner, and containers can reach the
  internet), it reinstalls from the local update site: a foreign build's
  output differs from the notebooks', and a build-record change would miss
  every bake. `cactup-tutorial-catch-up 1` runs no cactup at all; it only
  does the machine cleanups that need none, and, silently, forgets the last
  update check, so that running notebook 1 again (whose installer puts the
  older build back) shows the update again.
- Catch-up only ever needs the stock install (`ET_2026_05_v0` as `MyCactus`) and the stock
  `tutorial` build (B1): notebooks 2, 3 (which compares its own install with
  it, but makes its own active), 4a and 10 need the install, 4b (which ends
  by switching back to `tutorial`) needs the build,
  notebooks 5 to 9 also need `tutorial`, and every other install or config
  (`et-mp`, the `carpetx.th` install, `master`, the flavor configs) is made by the
  notebook that uses it. So a late arrival waits at most for one install from
  the mirrors (within 10 minutes under load, see Sizing) and one restore.
- Notebooks 5 and 9 edit a fixed list of files in the stock install
  (catch-up's `EDITED`: WaveToyX's source and `param.ccl`, the flesh's
  `Banner.c`, notebook 9's `TestNorms/src/test.cc`). For every N ≥ 2, catch-up puts any of them that are modified back to
  their committed state: the partial-tree configs in the stock install
  (4b's `tutorial-debug`, `tutorial-taskset`) have no objects, so building one
  on an edited tree would be a from-scratch real build, and the bakes all
  assume clean repositories. (`tutorial-gpu` lives in `et-gpu`, which no
  notebook edits.) A file put back has a new mtime, which cactup's thorn
  stamps notice as `make` would: the next build of such a config is an
  incremental rebuild for "thorn sources were edited", which the make shim
  turns into a bake restore (the bake fingerprint covers commits, tracked
  edits and shapes, not mtimes), never a real compile. This
  covers restarting the kernel and running all of notebook 5 in the middle of
  its hacking section, skipped revert cells, doing notebook 9 before
  notebook 5, and going back to 4b after either. Before restoring a file,
  catch-up saves the attendee's version outside the Cactus tree (a copy
  beside it would change the thorn's shape) and says where, one line per
  file: `put <file> back to its committed state (notebook 5 edits it); your
  version is at ~/tutorial-saved/<time>/<file>`. Restoring always comes before
  building.
- For 4b and N ≥ 5, catch-up then always runs `cactup build tutorial --thornlist
  tutorial.th` on the stock install, whether or not it restored anything this
  time: the executable may have been built from edits an earlier catch-up
  (say, 4a's after a stopped notebook 5) put back. It is quiet when cactup
  says the config is up to date (seconds). Otherwise (a restore of B1 for a
  late arrival, or a real incremental build of the restored files when the
  executable was built from edits) it first prints one line saying which and
  why, then passes cactup's output through, so a long build never looks like
  a hang and nothing the shim prints is swallowed. So from notebook 5 on, no notebook
  runs an executable built from notebook 5's edits, and cactup never prints
  its "the source tree has moved since config tutorial was built" note on a
  submit. Passing `--thornlist` means a missing config is built from the
  subset, never from the install's full thornlist. The hacking
  sections of notebooks 5 and 9 say up front that later catch-up cells do
  this, and ask attendees to close the edited files' editor tabs when they
  finish (an open tab would offer to overwrite the restored file on its next
  save). Notebook 9 also ends by reverting its file and rebuilding, so it
  leaves the tree clean itself.
- `cactup-tutorial-reset` cancels the attendee's SLURM jobs, waits for them
  to leave the queue, and wipes `/home/cactus` back to the skeleton (asking
  first). It keeps `~/tutorial-saved`, the notebook server's runtime
  directory (`~/.local/share/jupyter/runtime`; without it the server can
  start no kernel), `~/.ipython` (running kernels keep their history
  database open there) and the `~/notebooks` directory itself, which it
  empties and refills (a kernel's shell may be sitting in it). And
  `cactup-tutorial-reset --notebook N` restores one notebook's pristine copy
  from `/opt/cactup-tutorial/notebooks` — which is also how a fix made
  mid-workshop reaches attendees who already started.

The headless end-to-end test runs every notebook both in order and alone in a
fresh container (the "alone" runs in parallel, relying on catch-up), plus
out-of-order cases: notebook 3 run twice (the second pass, through its
catch-up); notebook 5 run again from the top after stopping at the end of its
hacking section (all three files edited and built); and notebook 4b after
stopping there, asserting that cactup's "source tree has moved" note never
appears; notebook 7 after stopping there too; and notebook 9 then notebook 5
in a fresh container. Notebooks 6a and 6b are each run again after stopping
partway. Every
notebook's cells must be safe to run again: the `tutorial-taskset` cell in
notebook 5, for instance, runs `cactup-tutorial-sources-clean` (above) and,
if the sources aren't as fetched, lists what differs and says to run the
notebook's catch-up cell (which restores the
files notebooks 5 and 9 edit, saving the attendee's versions) and to revert
anything else by hand, instead of building (a config with no objects on an
edited tree would be a from-scratch build). In every run the shim's "not
precomputed" line must never appear.

## How the illusions work

The tutorial has to look exactly like real Cactup use on a real cluster, but a
workshop can't wait hours for Einstein Toolkit builds or hammer Bitbucket with
thirty simultaneous clones. Three mechanisms make the slow parts fast without
changing what cactup itself does or reports.

### Git mirrors (installs and refetches)

`mirrors/mirror.py` reads every thornlist the tutorial uses (the `ET_2026_05_v0`
release, `master`, the CarpetX mixed-precision forks, the CarpetX-only
thornlist), plus the ET manifest and Cactup's `mdb` branch, and runs
`git clone --mirror` on each repository into
`/opt/cactup-mirrors/<host>/<path>.git`. It then:

- repacks each mirror (`git repack -ad`); cactup clones shallowly, which
  reachability bitmaps don't speed up, so the concurrent-install target under
  Sizing rests on measurement;
- records every mirrored ref in `tutorial/mirrors/mirrors.lock`, which is
  committed: an image build brings the mirrors to the lock, so rebuilding it
  reproduces the same commits (and the same bakes) until the lock is updated
  on purpose (`build.sh --update-mirrors`);
- writes **one `insteadOf` rule per mirrored repository** to the system
  gitconfig, for every spelling of its URL the thornlists use (with and
  without `.git`, case variants):

  ```ini
  [url "file:///opt/cactup-mirrors/github.com/EinsteinToolkit/CarpetX.git"]
      insteadOf = https://github.com/EinsteinToolkit/CarpetX
      insteadOf = https://github.com/EinsteinToolkit/CarpetX.git
  ```

  A URL nobody mirrored is normally left alone, so an attendee who adds their
  own fork gets a real network fetch (or an honest network error), not a
  confusing missing-mirror one. git and gix match `insteadOf` by plain string
  prefix, though, so a `.git`-less rule for `…/CarpetX` would also capture
  `…/CarpetXFoo.git`; `mirror.py` refuses to write a rule that is a proper
  prefix of any other URL the thornlists use unless a longer rule covers it. A
  test checks that every URL in every tutorial thornlist resolves to a mirror.

cactup's git layer (gix) applies these rewrites when it connects, so `cactup
install`, `cactup inst refetch` and the MDB sync fetch from the mirrors, with
real progress output, while `origin`, `fetch-state.toml` and refetch's
messages still name the upstream URLs. Everything in cactup that compares or
fingerprints a remote URL (refetch's "remote URL changed" check, the build's
thorn-shape fingerprint) uses the configured URL, not the rewritten one, and
the MDB sync's reachability check probes the rewritten one, so a mirror is
never mistaken for a repoint and the container needs no route to GitHub.

Because clones go through `file://`, the image needs a `git` binary for
`git-upload-pack`.

### Build replay (the `make` shim)

cactup's build script (`/bin/sh`, `set -e`, run in the Cactus root) runs the
machine's `[build].make` command — for `cactup-tutorial`, `make -j@MAKEJOBS@`,
a bare `make` found on `PATH` — as these steps:

```sh
make -jN NAME-realclean          # only for a full rebuild of a configured config
echo yes | make -jN NAME-config options=<cfg>/.cactup-builds/NNNN/cactup-optionlist.cfg \
                               THORNLIST=<cfg>/.cactup-builds/NNNN/cactup-thornlist.th
make -jN NAME-clean              # only with --clean
make -jN NAME
make -jN NAME-utils
```

Between the config and build steps, the script runs cactup's build cache
probe, which reads `config-data/make.config.rules` (written by configure),
and a self-test of plain makes; when both pass, the `NAME` step runs with
`MAKEFILES` naming the attempt's `cc/inject.mk`, and after it the script
prints what the cache did, from the attempt's `cc/events.jsonl`.

`image/rootfs/usr/local/bin/make` sits ahead of `/usr/bin/make` on `PATH`. It
is a few lines of `bash`: a recursive make (`MAKELEVEL` set) `exec`s
`/usr/bin/make` at once. Every make runs with `argv[0]` `make`, as typed, so
the `$(MAKE)` Cactus's makefiles print ("Use make NAME to build the
configuration") and run reads `make`; a recursive `$(MAKE)` passes through
those few lines on its way. A top-level make goes on to the Python part
(`/usr/local/lib/cactup-tutorial/make_shim.py`), which ends quietly on a
Ctrl-C until it has decided what to do.
Unless its parent process is the `/bin/sh` running an attempt's
`build-script` (exactly that name) and its goal is one of that build's steps,
it too becomes `/usr/bin/make`, after one piece of bookkeeping: a
`NAME-realclean` or `NAME-clean` goal (the separate `build-script-realclean`
cactup may run, or one typed by hand) removes that config's restore marker,
and a `NAME-config` or plain `NAME` goal for a config whose tree is
*pristine* marks it *built on* (below).

**The fingerprint** is read, not recomputed. The `options=` argument names
the attempt directory, and its `build.toml` already records what decides the
build's product, in cactup's own terms (the key names are `build.toml`'s):

- the config name, the Cactus root and the machine;
- the frozen build-phase environment (`build-env`: machine and universe
  setup, as text);
- the build flags;
- `config-meta.sources`: each repository's HEAD plus whether it has
  tracked-file modifications, exactly as cactup judges them (untracked files,
  such as test output inside source trees, don't count);
- `config-meta.thorn-shapes` and `config-meta.thorn-providers`: each thorn's
  shape (the names of the thorn directory's own files and of everything under
  its `src/`, less what `.cactupignore` exempts, plus the contents of its
  `.ccl` and `make.*` files) and the repository that provides it, so a shape
  change cactup acts on (by dropping that thorn's build state) is also a
  miss;

plus the contents of the option file and a normalized parse of the thornlist
(repository URL, branch and thorn entries; comments and whitespace don't
matter), both with the attempt directory normalized out. A cactup schema
change that moved these fields would make every build miss; the replay check
(`tests/platform/replay.sh`), which builds with the image's real cactup,
fails then, loudly (the build takes ten minutes and prints the "not
precomputed" note). The frozen copy of the global
`.cactupignore` (`global-shape-ignore`) is left out on purpose: the shapes
already reflect what it exempts, and fingerprinting its text would make a
harmless edit to it (a comment) miss every bake.

One known gap: `build.toml` holds the sources and shapes as cactup read them
when it prepared the attempt. A build that then waited more than 30 seconds
for the config's lock reads them again without writing them back, so the shim
could fingerprint the older reading. Nothing in the tutorial holds a config's lock
that long, so this is accepted.

**The restore marker** (`configs/NAME/.make-state`; the shim's files in the
config directory, this one, `.make-session`, `.make-staging-<id>` and
`.make-trash-<id>`, are named for make, not for the tutorial) has four
states:

- *absent*: the tree is whatever real makes left in it, possibly nothing (a
  new config, or one a realclean or clean has emptied);
- *restoring, bake X*: a restore of bake X has started swapping entries in
  and not finished;
- *pristine, bake X*: the tree is exactly bake X's;
- *built on, bake X*: a real make has run on bake X's tree since.

A passed-through `NAME-realclean` or `NAME-clean` removes the marker before it
execs make. A passed-through `NAME-config` or `NAME` turns *pristine* into
*built on* before it execs make. A restore writes *restoring* before its first
swap and *pristine* last.

The shim decides at the config step. An attempt compiles *from scratch* when
its `build.toml` says `full-rebuild`, when the parent's `build-script` (its
path is in the parent's argv) has a `NAME-clean` step still to come, or when
there are no objects under `build/`. Then:

- a hit with the marker *restoring* (any bake): restore, then replay;
- a hit with the marker *pristine* for this bake: when the script cleans
  (`--clean`), replay (the tree is already what the clean and build would
  leave; restore first only if its objects are gone); when cactup decided on
  a full rebuild without a realclean (it found the config incomplete, say
  its executable deleted), pass through, since a real make only relinks
  (restore instead if the objects are gone); otherwise pass through, since
  the tree is already current and the real make reruns CST and configure
  and finds nothing to compile;
- any other hit that compiles from scratch: restore, then replay;
- any other hit: pass through. This is the "edit, rebuild, revert, rebuild"
  case of notebooks 5 and 9: the reverted files carry new mtimes, so only they
  recompile (the whole thorn after a `.ccl` revert, whose shape changes back,
  so cactup drops that thorn's build state again). Correct, and honest: a
  revert shows a small recompile, not a 45-second "full" build;
- a miss: pass through. If the attempt compiles from scratch, the shim first
  prints a short note saying the build was not precomputed and will take a
  long time on this VM, and what differs from the nearest bake of the same
  config. When the build as a whole is another one (a different thornlist,
  say a new config built without `--thornlist`, which takes the
  installation's full thornlist; or another optionlist, other flags or
  another build environment) it says just that. Otherwise it names the
  repositories with edits (`cactup config delta` lists them) and the thorns
  whose shape differs, by name, since `config delta` can't show those (an
  untracked `.orig` or backup file under a thorn's `src/` is enough), and
  says reverting brings the fast build back. With no bake of that config it
  names the configs that have one.

After `-f` or `--reconfig`, the real `NAME-realclean` empties the tree and
removes the marker, and the attempt is full, so the config step's hit
restores the tree again. After a thorn edit the fingerprint misses (the
repository is modified) and the build is real and incremental, on the tree an
earlier restore left.

**The replay** is tied to one build script: the shim keys its decision on the
parent shell's pid and start time (from `/proc/<pid>/stat`, so a reused pid
can't inherit it), so the `NAME-clean`, `NAME` and `NAME-utils` steps of the
same attempt replay too (a replayed `--clean` does not wipe the restored
objects), and nothing leaks into a later attempt.

- The recorded output of each step is replayed in its original order and
  rhythm, compressed so the whole build takes about
  `CACTUP_TUTORIAL_BUILD_SECONDS` (default 45, noticeably longer than a real
  one-file rebuild's 13). Each silence is scaled by a power of its length
  (0.6), not in proportion, so a long compile shrinks far more than the gaps
  between configure's quick checks, and none lasts more than 1.5 s. The
  bake's attempt directory is rewritten to this attempt's in the replayed
  text, since Cactus echoes the `options=`/`THORNLIST=` paths, and so is the
  number in make's jobserver fifo name (the top-level make's pid).
- The config step starts the copy into a staging directory and leaves it
  running. Its standard streams go to a log in the staging directory, never
  to the build's output (cactup notices a process still holding its output
  pipe and says so). It watches the build-script shell's pid and start time
  and, once that shell is gone, stops and removes the staging directory. The
  replay's pacing waits on the copy's progress, so output never stalls into
  an apparent hang, however slow the disk. Only the `NAME` step swaps entries
  in, after the copy has finished.
- Two things go in place before that, because the build script reads them
  between steps, and without them the replay would print what a real build
  does not. A restoring config step ends by putting the bake's `config-data/`
  in place (mtimes mapped as below), so the build cache's probe and
  self-test pass as after a real configure, instead of turning the cache off
  with "cannot read … make.config.rules". The `NAME` step, when `MAKEFILES`
  names the attempt's `cc/inject.mk` (the cache took part), ends by writing
  the bake's record of its compiles (`cc-events.jsonl`, harvested from the
  real build's `cc/events.jsonl`, attempt directory rewritten) to
  `cc/events.jsonl`, so the script's summary is the real build's ("0 of 383
  objects reused; 383 compiled: 383 new"). The cache's store gets none of
  those objects: a later real build compiles what it compiles.
- If the copy fails (most likely a full disk), the replay stops, the step
  exits non-zero with a message naming the cause, and the staging directory is
  removed. Nothing was swapped, so the marker and the tree are as they were;
  cactup reports a failed build and the next attempt starts over.
- Every make the shim passes through or records gets the signal
  dispositions it would have had without Python in between (Python ignores
  SIGPIPE and SIGXFSZ, and an exec keeps them ignored), and a Ctrl-C its
  caller ignores stays ignored.
- A Ctrl-C during a replay stops it at once and exits 130 with make's own
  interrupt message: the bake records it for each step by interrupting a
  real make on the baked tree a moment in (sooner, until it lands, for
  the quick steps; a step that always finishes first gets make's message
  without the makefile's line number), and
  the replay prints the
  top-level make's line of it (the sub-makes' lines name whatever was
  compiling in the bake, not what is on the screen).
- Each replay stages in a directory of its own (`.make-staging-<id>`), and
  the next config step first stops an earlier replay's copier if it is
  still running (a Ctrl-C followed at once by a new build) and removes what
  it left. The replay treats a copier that has exited, or made no progress
  for two minutes, as a failed copy.

**The restore** never corrupts cactup's state:

- It writes only the entries the bake contains, and the harvest never takes a
  dot-entry or a `cactup-*` file, so cactup's own files in `configs/NAME/` are
  never touched: `.cactup-builds/` (the live attempt's `build.toml`,
  `build.out`, `heartbeat`), the per-config build lock `.cactup-build.lock`
  and its siblings, `cactup-config.toml`, and the `cactup-optionlist.*` and
  `cactup-thornlist*.th` snapshots. `cactup build list` shows only real
  attempts.
- A partial bake (B2–B6) keeps no objects: its `build/` and `lib/` are empty
  and its `scratch/` holds only `scratch/external`. Restoring it also empties
  the config's `build/` and `lib/`, so no objects from
  a real build survive beside the restored `config-data`. Otherwise a
  restore after a real build on that config (then `--clean`, or a deleted
  executable, which cactup rebuilds as full without a realclean) would leave
  older objects that the next real build silently recompiles in full.
- It swaps each top-level entry from the staging directory: rename the old
  one aside, rename the new one in, delete the old (a rename cannot replace a
  non-empty directory, and cactup pre-creates `build/`, `lib/`, `scratch/` and
  `config-data/`). An interrupt mid-swap leaves the marker *restoring*, so
  the next hit restores the whole tree again, and a staging directory the
  next run removes.
- `exe/cactus_NAME` (and any utilities under `exe/NAME/`) is staged by the
  copier beside the tree and renamed over the old one, with the tree
  swapped in, just before the replay prints Cactus's "Done creating" line
  (so a Ctrl-C after it finds the build in place, as it would). It is never
  copied over in
  place: simulations hard-link the executable into their cache, and
  overwriting the shared inode would corrupt every earlier simulation's frozen
  executable.
- Restored mtimes keep their relative order: the copier maps those from
  the bake's build (from its start, as cactup recorded it, to its newest
  file) monotonically into the interval from the config step to the planned
  end of the build step's replay, so they also look like the build they
  replay. Every object ends up newer than the freshly fetched sources (and
  everything else the attempt read), without reordering objects and headers,
  so the first real incremental build compiles only what changed. Files
  older than the bake's build (headers an archive unpacked with their own
  dates) keep their mtimes, as a real build leaves them. The executable,
  placed last, is the newest.
- The files in the tree that record the build itself are rewritten as the
  copier copies them, the way this build would have written them:
  `config-info` (configure's date, the attempt directory of the options and
  thornlist it was given, make's jobserver fifo, which matches the replayed
  config step's) and ExternalLibraries' `scratch/done/*` stamps (the date
  each library was built), each date mapped like the mtimes.
- The compile date and time Cactus prints in its banner ("Compiled on ...
  at ..."; `__DATE__` and `__TIME__` in `datestamp.o`, which is linked last)
  are the bake's in the baked executable. The copier rewrites them, in the
  executable and in `datestamp.o`, to the end of this replay's build step:
  the bake records the two strings, and the new ones have the same length.

### Build inventory

Every `cactup build` that any cell or catch-up step runs, what cactup decides,
and what the shim does. The end-to-end test asserts that the shim's "not
precomputed" line never appears. Notebooks 6a and 6b build nothing (their
submits to `mylab` use `--ignore-machine` on the stock `tutorial`).

| Notebook | Command (install) | cactup decides | Shim |
|---|---|---|---|
| 2 | `build tutorial --thornlist tutorial.th` (stock) | new config | hit B1: restore + replay |
| catch-up 4b and N ≥ 5, late arrival | `build tutorial --thornlist tutorial.th` (stock) | new config | hit B1: restore + replay |
| catch-up 4b and N ≥ 5, after restoring edited files | the same | incremental | hit B1, built on: real, the restored files (all of a `.ccl`'s thorn) |
| catch-up 4b and N ≥ 5, otherwise | the same | up to date | no make at all |
| 3 | `build tutorial` (et-mp, before the refetch) | new config | hit B2a: restore + replay |
| 3 | `build tutorial` (et-mp, after the fork refetch) | full rebuild: the flesh moved | realclean real; hit B2b: restore + replay |
| 4b | `-I et-gpu build tutorial-gpu --flavor gpu` (et-gpu) | new config | hit B3 |
| 4b | `build tutorial-debug --debug --thornlist tutorial.th` | new config | hit B4 |
| 5 | `build tutorial-taskset --universe taskset --thornlist tutorial.th`, before the hacking | new config | hit B5: restore + replay |
| 5 | `build tutorial` after a thorn source edit | incremental | miss: real, one thorn |
| 5 | `build tutorial` after a `.ccl` edit in WaveToyX | incremental, thorn shape changed | miss: real, that thorn from scratch |
| 5 | `build tutorial` after a flesh `.c` edit (`Banner.c`) | incremental | miss: real |
| 5 | `build tutorial` after reverting the edits | incremental | hit B1, built on: real, the reverted files (all of the `.ccl`'s thorn) |
| 7 | `build tutorial-ckpt --thornlist tutorial-ckpt.th` | new config | hit B6: restore + replay |
| 9 | `build tutorial` after a deliberate syntax error | incremental | miss: real, fails after CST and configure |
| 9 | `--trace build tutorial`, still broken | incremental | miss: real, fails the same way |
| 9 | `build tutorial` after the fix (not the original text) | incremental | miss: real, one file |
| 9 | `build tutorial` after reverting to the committed file | incremental | hit B1, built on: real, one file |

cactup writes `cactup-config.toml`, the `sources`/`thorn-shapes` tables and the
build attempt records itself, from the real repositories, so nothing cactup
reports is fabricated; only the compiler's work was done ahead of time.
Traces remain for anyone who looks closely: a full build that took 45
seconds (in the cell's output and the build attempt's timestamps), with
configure and the external libraries passing quickly; a Ctrl-C that leaves
an empty tree behind rather than a half-built one; and the shim's dot-files
in the config directory. Notebook 2 says its build was prepared ahead of
time (as 4b, 5 and 7 say of theirs); the notebooks point out none of the
rest.

### Bakes

`image/build.sh` runs the bakes in a **bake container** started from the
tutorial image with `docker run --hostname cactup-tutorial`, as user `cactus`
with `HOME=/home/cactus` and a bake-only home (never the skeleton, so the
skeleton's `database.json` has no ghost installations and no cached machine;
it does get the skeleton's `~/.cactup/cactupignore`).
The bake container is identical to an attendee's at run time — same paths,
hostname, machine, compilers, mirrors — which is what makes restored trees
valid. `bake/bake.py` (run there as root, the builds themselves as `cactus`)
installs from the mirrors and, for each bake, first runs its `cactup build`
with the shim in probe mode: the config step records the fingerprint and
fails the build on purpose, and the config is removed again. If the cache
already has that fingerprint for this toolchain, that's all. Otherwise it
runs the build for real with the shim recording every step's output with its
timings (and cactup's whole transcript beside it; make runs there with
every CPU the bake container has, at most one job per 2 GB of memory, or
`CACTUP_TUTORIAL_BAKE_JOBS` jobs, in place of the machine's `-j4`: neither
the fingerprint nor the output holds the job count, and a replay compresses
the timings anyway), and harvests the result
into `<toolchain>/<fingerprint>/` in the bake cache: the config's tree, the
executable, the recordings, and a manifest the restore copies from. The
cache lives outside Docker (`$CACTUP_TUTORIAL_BAKES`, default
`~/.cache/cactup-tutorial/bakes`, mounted at `/bakes`), so a rebuild only
rebakes what changed; `build.sh` passes the fingerprints this image needs as
its `bakes` build context, and the image's last stage copies them to
`/opt/cactup-bakes/`.

A partial bake keeps everything in the config's tree but the objects:
`build/` and `lib/` empty, and of `scratch/` only `scratch/external`
(`bindings/`, `config-data/`, `piraha/` and the small files are kept, so the
restored config is complete to cactup and Cactus alike).

| ID | Build | Kept |
|---|---|---|
| B1 | stock install (`ET_2026_05_v0` as `MyCactus`), config `tutorial` from `tutorial.th` | the whole tree (notebooks 5 and 9 rebuild incrementally) |
| B2a | install `et-mp` (from `tutorial.th`), config `tutorial` from its live thornlist, before the fork refetch | all but the objects |
| B2b | install `et-mp` after the fork refetch, config `tutorial` | all but the objects |
| B3 | install `et-gpu` (from `tutorial-gpu.th`), config `tutorial-gpu` (`gpu` optionlist flavor) | all but the objects |
| B4 | `tutorial-debug` (`--debug`) | all but the objects |
| B5 | `tutorial-taskset` (`--universe taskset`) | all but the objects |
| B6 | `tutorial-ckpt` (`tutorial-ckpt.th`) | all but the objects |

Every bake also keeps the `NAME-utils` programs under `exe/NAME/`, since the
replayed output says they were built, and records, after harvesting the
tree, what a real `NAME-clean` of it prints (which is what a replayed
`--clean` step prints) and what make prints when interrupted in each step.

B1 to B6 exist, in `bake/bake.py`'s table of bakes. B5's build runs in the
`taskset` universe, so its `taskset` needs `CACTUP_TUTORIAL_CPUS`, which the
entrypoint exports; a bake container doesn't run the entrypoint, so
`bake.py` sets it the same way when it isn't set. A bake can first do to its installation what the notebook does
before that build (`prepare`): for B2b, notebook 3's thornlist edit
(`bake/forks.py`, the same three edits as the notebook's cell; a test checks
they match) and its `--overwrite` refetch. These steps accumulate, so the
bakes run in the order the notebooks build them.

Notebook 4a installs `carpetx.th` (the CarpetX-only thornlist the mirrors
include) and `master` but does not build them. Notebook 3 already installed
from a thornlist file; 4a is about living with several installations:
`list`, `use`, `-I`, provenance with `inst show`, and `inst delete`. It builds
nothing, so those installs have no bakes.

**Bake cache keys** add the toolchain's identity to the fingerprint: a hash
of `dpkg-query -W` (every package and version in the bake container) names
the cache directory, and a GPU bake records the CUDA version it was made
with, so one made with another toolkit is baked again. apt itself is pinned to a `snapshot.debian.org`
date (a build argument), so rebuilding the image months later installs the
same packages and reuses the same bakes; moving the date is a deliberate
rebake. Without this, a point release of HDF5 or OpenMPI would leave objects
compiled against other headers in a tree whose later incremental builds link
them with new ones.

Every bake keeps `scratch/external` because executables link shared libraries
built there. `bake/bake.py` checks with `ldd` that every baked executable
resolves every library, and only inside the image or its own kept tree. `ldd` does not
see what is loaded with `dlopen` (OpenMPI's components, HDF5 and ADIOS2
plugins, `libcuda`), but all of that comes from Debian packages or the GPU
driver, never from a bake.

The toolchain is trixie's: gcc 14 and OpenMPI 5.0. The optionlist uses
Debian's packaged libraries wherever they exist (OpenMPI, HDF5 1.14 with
OpenMPI, FFTW, GSL, hwloc, yaml-cpp, zlib, ADIOS2 2.10, Silo, BLAS/LAPACK), so
`scratch/external` holds only what Debian lacks. For `tutorial.th` that is
AMReX and NSIMD (the optionlist would also build openPMD-api, for
thornlists that use it). That keeps the trees, the image and the
per-attendee disk small; see sizing below.

B3 needs CUDA, which exists only in the bake container used for it: CUDA
13.x from NVIDIA's debian13 repository, which supports gcc 14 as nvcc's host
compiler. The image's `cuda` stage, built on the base image (so the lab
image's rebuilds never download the toolkit again), holds the toolkit in a
volume; `build.sh` keeps a container of it and runs the B3 bake in an
ordinary lab-image bake container with `--volumes-from` that container. The
toolkit's version is part of B3's cache entry, so a new one rebakes it. (Debian's own `nvidia-cuda-toolkit` 12.4 wants g++-13, mixing host
compilers, and NVIDIA's 12.x packages exist only in its debian12 repository,
whose signing key trixie's apt refuses.) The GPU executable links the CUDA
runtime statically (and whatever else AMReX pulls in, such as cuRAND, is
checked the same way), so it runs on a VM that passes an NVIDIA GPU through,
and is never run otherwise (notebook 4b shows how cactup refuses to put it on
a CPU queue, and explains `--force-queue` without running it).

Baked configs embed absolute paths, which is why every container runs as the
same user `cactus` with `HOME=/home/cactus`, whatever the attendee's hub
username is. The notebooks always pass explicit flags (`--silent`, no custom
prefixes) so no prompt answer can move an install away from the baked paths.

### Auto-update

The image builds cactup twice from the pinned commit (`cactup.pin`) as distribution builds: a
"previous" build and a "current" one. The updater orders builds by their
stamped date, so "previous" carries the stamp (id and date) of the commit
before "current"'s: distinct ids, strictly older date.

Both are published in one local update root, served by the update server the
entrypoint starts on `http://127.0.0.1:8765` before Jupyter. The installer and
the updater read different files there: `cactup-init.sh` installs the build
that `<target>/cactup.sha256` names, which is "previous", and cactup's update
check reads `latest.json`, which offers "current". cactup is **not
preinstalled**: attendees run the documented installer in notebook 1 (see its
constraint above), which installs "previous", and the home skeleton points the
`update-url` knob at the same root. The first cactup command after that
performs a genuine auto-update. Notebook 1 says openly that the VM has its own
update site, and pinning both builds this way means an upstream release can't
change the notebooks' output mid-workshop.

A failed update check still stamps `~/.cactup/update-check` for 24 hours, so:
the skeleton never contains the stamp, the entrypoint waits for the update
server's health check before starting Jupyter, and `cactup-tutorial-reset
--update-demo` re-arms the demo (points `bin/cactup` back at "previous" and
removes the stamp).

## The container

- Base image `debian:trixie`. The design spike ran jobs under trixie's Slurm
  24.11 with `CgroupPlugin=disabled` in an unprivileged (rootless Docker)
  container, and could not get Ubuntu 24.04's Slurm 23.11 to start there
  without a cgroup plugin.
- **CPUs.** Docker's `--cpus` is a CFS quota: `nproc`, hwloc, OpenMP and MPI
  would still see every host core, and `-j max` would oversubscribe. So the hub
  gives each container a `cpuset` of 4 cores (assigned round-robin in a
  `pre_spawn_hook`; containers share cores only when the VM has fewer than
  4 × attendees), and everything agrees on 4: the MDB entry's `[hardware]` is
  explicit (no autodetect), slurmd's node is declared `Sockets=1
  CoresPerSocket=4 ThreadsPerCore=1` with `RealMemory` from the memory limit
  (`SlurmdParameters=config_overrides`), and the runscripts bind no threads.
  The entrypoint exports the container's own CPU list (its allowed CPUs,
  from `/proc/self/status`) as `CACTUP_TUTORIAL_CPUS`, since absolute CPU
  numbers differ from container to container.
- **SLURM.** The entrypoint starts `munged`, `slurmctld` and `slurmd` as root
  (`proctrack/linuxproc`, `task/none`, no cgroups, `select/cons_tres` so jobs
  share the node), then drops to `cactus`. `StateSaveLocation` lives in a
  small volume of its own (not the home, which `cactup-tutorial-reset`
  wipes), so job ids keep counting up across container restarts and resets
  and cactup never mistakes a new job for an old one. Partitions:
  - `debug` (default, 30 min)
  - `short` (3 min, for walltime chaining in notebook 7)
  - `batch` (4 h)
  - `gpu` (usable only when the VM passes a GPU through: the entrypoint
    then declares the devices as SLURM GPUs; without one, a job asking for a
    GPU is refused)

  Jobs launch with OpenMPI's `mpirun --bind-to none` inside the allocation
  (OpenMPI binds by default; the container's cpuset already confines it),
  with `pml ob1`, the shared-memory BTL (named `sm` in OpenMPI 5), and a
  shared-memory size set on the container.

  When the container starts again after a stop (the idle culler, a
  re-created container on the same state volume), SLURM restores its queue;
  the entrypoint then takes the node down and up once, so jobs that were
  running when it stopped are requeued, as a cluster does after a node
  reboots, instead of appearing to run and holding the node; it also lifts
  the two-minute hold SLURM puts on requeued jobs, so they don't lose their
  turn to later ones. The simulation submit script appends to a job's output
  (the test one doesn't: every run of a test shares its output files), and
  the runscript prints SLURM's requeue count, so a simulation's log keeps
  the interrupted attempt. A notebook that shows `squeue` explains SLURM's
  alarming pending reason "Nodes required for job are DOWN, DRAINED or
  reserved for jobs in higher priority partitions": here it only means a job
  ahead of it, in another partition, has the node reserved.
- **Hostname** `cactup-tutorial`, set by DockerSpawner or `docker run
  --hostname`, so the MDB entry is discovered like any cluster's. The
  entrypoint refuses to start under any other hostname rather than letting
  cactup quietly create a machine for it and slurmd fail on the node name.
  (cactup also honors a `~/.hostname` file; catch-up removes one if an
  attendee creates it.)

## Sizing

Measured on the development machine (a container limited to 4 CPUs):

| What | Size | Time |
|---|---|---|
| B1, the `tutorial` config from `tutorial.th` | tree 1.5 GB (`build/` 570 MB, `lib/` 550 MB, `scratch/` 340 MB, of which AMReX and NSIMD), executable 340 MB | a real build: about 10 minutes |
| B1 replayed (restore and replay) | | 46 s, longest pause 1.4 s |
| a real incremental build on the restored tree (one Cottonmouth file) | | 13 s |
| the image | 18.5 GB on disk (the lab image without the bakes: 9.4 GB) | |

A full-ET config tree, for comparison, is 6–9 GB with ExternalLibraries built
from source, and an install's sources are about 1.8 GB (83 repositories).

Per attendee, after every notebook: up to five installs' sources (stock and
`master`, about 1.3 and 1.9 GB; `et-mp`, `et-gpu` and the `carpetx.th`
install, much less), the restored trees (B1's whole tree, 1.8 GB; the
partial trees: B3's 1.3 GB with its 770 MB executable, B2b's 1.1 GB, B4's
0.8 GB, B2a's and B5's 0.7 GB each) and simulation output: 9.9 GiB measured.
`SIZING.md` has the measurements per attendee (memory, CPU, disk space and
disk throughput) and the machine they add up to for a given number of
attendees.

Acceptance targets (`tests/platform/replay.sh` checks the first for one
replay, and the incremental builds; the concurrent ones are checked on the
deployment VM):

- a replayed build takes 40–55 s, and its output never pauses for more than
  2 s, with as many restores running at once as the VM is sized for
  attendees (about 30), on the VM's disk class. If plain copies can't meet
  that, the bakes move to a reflink-capable filesystem (XFS with
  `reflink=1`) bind-mounted from the host into the same filesystem as the
  attendees' home volumes, so a restore is a clone. (Bakes inside the image
  can't be cloned into a volume: they sit on a different filesystem.)
- as many concurrent `cactup install ET_2026_05_v0` runs from the mirrors
  finish within 10 minutes each, inside notebook 1's 30; the subset installs
  (notebook 3's `et-mp`, 4a's named thornlist) within 3 minutes, and 4a's
  `master` within 10, inside 4a's 15;
- every "miss: real" build in the inventory (a one-file thorn edit, the small
  thorn's `.ccl` edit, the flesh `.c` edit, the reverts, notebook 9's broken
  and fixed builds, each of which re-runs `NAME-config`, Cactus's CST and
  configure) finishes within 2 minutes on 4 cores, and compiles only what the
  inventory says.

## Building

```sh
tutorial/image/build.sh                  # the image, tagged cactup-tutorial:tutorial
tutorial/image/build.sh --target lab     # without the bakes, tagged cactup-tutorial:lab
tutorial/image/build.sh --update-mirrors # the same, moving the mirrors to upstream's tips
```

The whole image is built in three steps: the lab image (everything but the
bakes), the bakes, in a bake container started from it (see Bakes; the first
time, or after a toolchain change, this compiles every bake, about ten
minutes each on four cores), and the lab image plus the bakes.

The git mirrors live outside Docker, in `$CACTUP_TUTORIAL_MIRRORS` (default
`~/.cache/cactup-tutorial/mirrors`; about 3 GB, a quarter of an hour to fetch
the first time), and the image is built with that directory as its `mirrors`
build context. `build.sh` first brings them to the committed lock,
`tutorial/mirrors/mirrors.lock` (`mirror.py pin`: seconds when they already
are, a fetch only for commits they lack), so every build serves the same
commits. `--update-mirrors` instead moves them to upstream's current tips
(`mirror.py sync`) and rewrites the lock in the checkout; commit it,
knowing the bakes will be redone, and reread notebook 10's excerpt of
SimFactory's `qbd.ini`, which comes from the mirrors. The `mdb` branch in
the image's mirror of Cactup is always built from the pinned commit's
`mdb/`, never from the checkout.

The base image is pinned by digest and the Debian archive by a
snapshot.debian.org date, both in the Dockerfile's base stage; move them
together, on purpose (it changes the toolchain, and so every bake). Python
packages are pinned by `jupyter/constraints.txt` (every package in
`/opt/venv`; regenerate it from a built image with the command at its top)
and the labextension's npm packages by `jupyter/labext/package-lock.json`
(`npm ci`). Neither is part of the toolchain the bakes depend on (that is
Debian's packages), so moving them rebuilds no bake.

The two cactup builds get their stamps from git: "current" is the last commit
that touched cactup's inputs, "previous" the one before, so a build needs two
such commits.

Checks (the `just` recipes, and what each runs):

| Recipe | Runs | What it checks |
|---|---|---|
| `just test` | `pytest tests`, in `tutorial/.venv` (made from `tests/requirements.txt` on first use) | magics, lexers, session, mirrors, make shim, hub logins |
| `just check-platform` | `tests/platform/smoke.sh`, `tests/platform/replay.sh` | install, update, SLURM, a simulation; a replayed build, its executable, real rebuilds |
| `just check` | `tests/run_all.py` | every notebook, headless, in order and alone |
| `just check-hub` | `tests/hub/run.sh --keep`, `tests/hub/browse.sh`, `run.sh --down` | a hub on this machine, end to end and in a browser (see Deploying) |

(`tests/browser/run.sh cactup-tutorial:lab` checks the frontend alone, on the
lab image.) `just lab` runs the image as `run_all.py` does, with a CPU quota
of 4 and 8 GB of memory, publishing it on 127.0.0.1:8888 (`just lab 9999`
for another port).

## Deploying

`deploy/` runs the tutorial for a room: JupyterHub, one container per
attendee, and Caddy in front, as one compose project. What the machine needs
for a given number of attendees, measured, is in `SIZING.md`.

| Piece | What it does |
|---|---|
| `deploy/compose.yaml` | The `hub` service, and Caddy as `caddy` (profile `tls`) or `caddy-plain` (profile `plain`). Two networks: `front` (Caddy and the hub) and `cactup-tutorial-users`, internal, for the attendees' containers. |
| `deploy/hub/` | The hub's image: `quay.io/jupyterhub/jupyterhub:5.5.2` (the version the tutorial image's `jupyterhub-singleuser` has; they must match), DockerSpawner, the idle culler, and `cactup_cyol` (choose your own login, the token's rotator, the account tools, the cpuset assignment), all pinned. `jupyterhub_config.py` reads its settings from the environment. |
| `deploy/caddy/` | One Caddyfile per mode: `auto`, `provided` (profile `tls`), `plain`; each imports `hub.caddy`, what every mode serves (the hub under `HUB_PATH`; the rest of the site proxied to `SITE_PROXY`, or redirected to the hub). |
| `deploy/.env.example` | Every setting, explained. Copy it to `deploy/.env`. |
| `deploy/token` | Shows the session token, big, for the room; `--rotate` makes a new one. |
| `tests/hub/` | `run.sh` brings a hub up on this machine and runs `check_hub.py` against it (`--keep` leaves it up, `--down` removes it); `browse.sh` then looks at it in headless Chromium (screenshots); `check_hub.py` also checks a deployed hub. |

### Each attendee's container

DockerSpawner starts `cactup-tutorial:tutorial` as `cactup-<username>`,
labeled `org.cactup-tutorial.attendee=<username>`, with:

- hostname `cactup-tutorial` (the MDB entry is discovered on it, and the
  entrypoint refuses any other);
- two volumes of its own, which outlive the container (a new one is made on
  every start, so a new image takes effect at an attendee's next start):
  `cactup-home-<username>` for `/home/cactus` (seeded from the image's
  skeleton on first start) and `cactup-slurm-<username>` for
  `/var/spool/slurmctld` (SLURM's state: without it a new container would
  restart job ids at 1, and cactup could mistake a new job for an old
  simulation's);
- a cpuset of `CPUS_PER_ATTENDEE` cores (4): the least used slice of the
  machine's cores, counting the slices the hub handed out itself (a room
  logging in at once starts many containers before Docker lists any) and
  those of the containers running (after a hub restart), so attendees share
  cores only when there are more of them than slices (`CPUSET=1`, which
  needs Docker to apply cpusets: rootful Docker, or rootless with the cpuset
  controller delegated; cores beyond a whole slice go unused);
- a memory cap (`MEM_LIMIT`, 8 GB, as the tutorial's machine entry says: a
  cap against a runaway, not a reservation; see `SIZING.md`), a 1 GB
  `/dev/shm` for OpenMPI, and at most 4096 processes;
- the machine's NVIDIA GPUs with `GPU=1` (needs the NVIDIA container
  toolkit; notebook 4b's `gpu` partition works only then);
- the network `cactup-tutorial-users`, internal: no route out, so code run in
  a notebook can't reach the internet or the site's network, and the
  tutorial needs neither (installs come from the image's mirrors, updates
  from the container's own update site, the MDB from the image). Containers
  on it do reach the hub, each other (their notebook servers want a token,
  their SLURM a key of their own) and the host's address on that bridge: on
  a host with services listening on all addresses, add a firewall rule
  dropping traffic from the bridge to the host (Docker names the bridge
  `br-` and the start of the network's id), after the first `docker compose
  up` makes the network:

  ```sh
  sudo iptables -I INPUT -i br-$(docker network inspect -f '{{.Id}}' cactup-tutorial-users | cut -c1-12) -j DROP
  ```

  The rule lasts until a reboot, and names this network only: one made
  again (after `docker compose down`) has a new id.

Usernames are lowercase letters, digits and dashes; DockerSpawner's names
for containers and volumes spell a dash `-2d` (`ada-l` → `cactup-ada-2dl`).

### Logins: choose your own

The login page has a third field, "Session token (new accounts only)"
(JupyterHub 5's extra login field), and above the form, what to type:

- a known username logs in with its password; the token field is ignored;
- an unknown username with the current session token creates the account
  with the password typed (at least 8 characters), and logs in. Not for a
  name in `HUB_ADMINS`: an admin's account is made on the machine (below),
  so nobody holding the token can take an admin name first;
- anything else gets JupyterHub's "Invalid username or password". The
  reason goes to the hub's log: `docker compose logs hub | grep 'login
  refused'`. The usual ones: a mistyped token, a name someone else has
  taken, a name with characters other than lowercase letters, digits and
  dashes, a password under 8 characters.

Accounts are scrypt hashes in `/srv/jupyterhub/cyol-accounts.sqlite`, in the
hub's volume. The token is a silly sentence (`daisy gathered 15 mighty
walnuts!`), after the template of Steve Brandt's generator
(https://www.cct.lsu.edu/~sbrandt/passwds.txt), from word lists of our own
(`deploy/hub/cactup_cyol/words/`, avoiding words with variant spellings).
Case, spacing and punctuation don't matter when typing it. The hub's
`cyol-rotator` service replaces it every `TOKEN_ROTATE_MINUTES` (60; 0 never
by time), and the previous one keeps working for `TOKEN_GRACE_MINUTES` (5),
so someone typing it as it changes isn't turned away. The rotator writes the
current token to `$SHARED_DIR/session-token` (mode 0640, group
`SHARED_GID`): anyone in that group reads it with `cat` or `deploy/token`.

Failed logins are limited, each within 10 minutes: 5 per address and
username (one attendee's typos lock only that name, from that address), 20
per username from any address, and 100 wrong session tokens per address.
The second bounds guessing a password even by someone who can claim any
address: from inside an attendee's container the hub can be reached
directly, where the address header is whatever the client sends. Its price:
someone can lock a name out for 10 minutes. The third bounds guessing the
token, and stops only signing up from that address: logging in goes on, so
a room that shares one address isn't locked out by its own typos. Tries made
while locked out aren't counted, so a lock ends 10 minutes after the failure
that set it; an attendee who is locked out should stop trying, and wait or
pick another name. A hub restart (`docker compose restart hub`, which leaves
the servers running) clears every lock.

The address is often the same for the whole room. Caddy passes each
attendee's address in `X-Real-IP`, which JupyterHub reads before
`X-Forwarded-For`, setting it itself, so a client coming through Caddy
can't forge it: with `tls` it is the connection's address, and with `plain`
the rightmost public address in `X-Forwarded-For`, or the site's proxy's own
when there is none. So attendees on a private network behind the site's
proxy share the proxy's address, those behind a NAT the NAT's, and with
rootless Docker (whose port forwarding hides the client) or over IPv6 (Docker
forwards it to the containers' IPv4 network) everyone has Docker's address.

The account tools run in the hub's container, so they need Docker access on
the machine (which is root's power: the hub's Docker socket can do anything
Docker can):

```sh
just account ada        # one account: asks for its password
just accounts 30        # prepared accounts (attendee01, ...), printed as username,password
just password ada       # a forgotten password: asks for the new one
```

The hub's admin page lists the usernames, for someone who forgot theirs.
Deleting a user there doesn't free the name: the account stays in the
account database.

### TLS: three ways

`COMPOSE_PROFILES` and `TLS` in `.env` choose:

- `COMPOSE_PROFILES=tls`, `TLS=auto`: Caddy gets and renews a certificate
  for `DOMAIN` from Let's Encrypt. `DOMAIN` must point at the machine, ports
  80 and 443 be open to the internet, and the machine reach Let's Encrypt.
- `COMPOSE_PROFILES=tls`, `TLS=provided`: the site's certificate, as
  `cert.pem` (the full chain: the server certificate, then the
  intermediates) and `key.pem` (unencrypted) in `TLS_CERT_DIR`. Copy the
  files in: links (certbot's `live/` directory holds links into
  `../../archive`) don't resolve inside Caddy's container. Caddy doesn't
  watch the files: after the site renews them, `just reload-caddy` (it
  reloads with `--force`: without it, Caddy sees an unchanged Caddyfile and
  keeps the old certificate).

  With either, Caddy serves HTTPS on 443 and redirects 80 to it.
- `COMPOSE_PROFILES=plain`: plain HTTP on `PLAIN_BIND:PLAIN_PORT`
  (127.0.0.1:8000), for the site's own proxy to put HTTPS in front of: a
  web server already on the machine, say, that has the site's certificate
  and renews it. For Debian's Apache, `just setup` does the proxy's part:
  it writes the settings below to `/etc/apache2/cactup-tutorial-proxy.conf`
  and adds an `Include` of it to the virtual host that serves
  `https://DOMAIN/` (the original file is kept beside it as
  `*.before-cactup-tutorial`), enables `proxy`, `proxy_http` and `headers`,
  and reloads Apache once `apache2ctl configtest` passes (it puts back what
  it changed otherwise). It leaves `/.well-known/acme-challenge/` to Apache,
  so certbot's renewals keep working. `sh deploy/setup.sh apache` runs that
  part alone (after changing `DOMAIN` or `PLAIN_PORT`). Any other proxy
  must pass WebSocket upgrades (kernels and terminals use them), pass
  the `Host` header through unchanged (JupyterLab and the hub compare it
  with the browser's `Origin`; nginx: `proxy_set_header Host $host;`,
  Apache: `ProxyPreserveHost On`), set `X-Forwarded-For` (appending) and
  `X-Forwarded-Proto: https`, allow idle connections of an hour or more and
  uploads of 100 MB or more, pass the path through unchanged (`/tutorial/…`
  stays `/tutorial/…`: the hub expects its `HUB_PATH`), and connect from a
  private address (Caddy trusts `X-Forwarded-For` from those only). If it
  runs on another machine,
  set `PLAIN_BIND` to this machine's address on the network they share, and
  firewall `PLAIN_PORT` to the proxy alone.

The hub's cookies are marked Secure (`SECURE_COOKIES=1`): attendees always
come over HTTPS, and a browser must not send the login cookie over a plain
`http://` request.

### Where on the site

The hub answers under `HUB_PATH` (`/tutorial`: `https://DOMAIN/tutorial/`;
empty: the whole site). The rest of the site shows `SITE_PROXY`'s pages,
fetched on each request (`https://max-morris.github.io/Cactup/`, the
project's docs: `https://DOMAIN/` is their front page, and their own links,
to `/Cactup/...`, pass through as they are); with `SITE_PROXY` empty it
redirects to the hub. The proxy needs the machine to reach that site during
the workshop (HTTPS out to `max-morris.github.io`), and Caddy to look its
name up. Docker gives a container the host's nameservers when it starts it:
one started at boot before the machine had its DHCP lease has none for
good, and `https://DOMAIN/` answers 502 (Caddy's log: `lookup
max-morris.github.io ... server misbehaving`) while the hub works. Docker
waits for the network only as long as the boot does: on Debian with
ifupdown, the interface wants `auto eth0`, not `allow-hotplug eth0`, in
`/etc/network/interfaces`. Already hit: `docker compose restart caddy-plain`
(or `caddy`).

One setting moves the hub: JupyterHub's `base_url` and Caddy's routes both
follow `HUB_PATH`, and `just token` shows the address with it. The routes are
in `caddy/hub.caddy` (shared by the three modes), with `site-proxy.caddy` and
`site-hub.caddy` for the rest of the site; `caddy/run.sh`, Caddy's
entrypoint, splits `SITE_PROXY` into the host and path they use. Change
`HUB_PATH` with no attendee's server running (the admin page stops them
all): a running one keeps serving at the old address. Then `just up`.

### Setting it up

On the machine (`SIZING.md` says what it needs, and has the disk and CPU
checks to run on it first):

1. Docker Engine, with cgroup v2 (`docker info -f '{{.CgroupVersion}}'`
   prints 2), `just`, and a checkout of this repository (only
   `tutorial/deploy` is used on the machine). The first `just up` needs to
   reach quay.io, Docker Hub and PyPI (for the hub's image and Caddy's).
2. The tutorial image: built there (`just build`, an hour or more the first
   time), or built elsewhere and copied, `just ship user@server` from the
   other machine (about 18.5 GB; Docker access on both sides, and `zstd`).
3. `just setup` (as yourself; it asks sudo for what needs root, and running
   it again is harmless; the script is `deploy/setup.sh`):

   - makes `deploy/.env` from `.env.example`, with `DOMAIN` set to the
     machine's name (`hostname -f`) and the TLS mode chosen: when something
     already serves port 443 on the machine, Caddy goes behind it
     (`COMPOSE_PROFILES=plain`); otherwise Caddy gets a Let's Encrypt
     certificate itself (`TLS=auto`);
   - adds you to the `docker` group, if Docker refuses you;
   - makes the token's group `cactup-tutorial` (with you in it; add whoever
     else may see the token) and its directory `/srv/cactup-tutorial`, and
     writes `SHARED_GID`. Under rootless Docker the hub can't write a
     directory it reaches through a group (its container keeps none of
     yours), so it uses `~/.local/share/cactup-tutorial` with
     `SHARED_GID=0` instead: only you, and your group's members, read the
     token;
   - with `plain` behind Debian's Apache: points the virtual host that
     serves `https://DOMAIN/` at Caddy (see TLS: three ways).

   Log in again if it says to (new groups apply to new logins).
4. Check `deploy/.env`: `HUB_ADMINS` at least, and anything the guesses
   above got wrong (`DOMAIN`, the TLS mode; `TLS=provided` and its
   certificate; `HUB_PATH` and `SITE_PROXY` if not `/tutorial` and the
   docs).
5. `just up`: it checks Docker, the image and the token's directory, then
   starts the hub and Caddy.
6. The admins' accounts, before anyone sees the token: `just account NAME`
   for each name in `HUB_ADMINS`. They get the hub's admin page
   (`/tutorial/hub/admin`): servers to stop or start, users.
7. `just token`, then sign up at the site with it, as an attendee would. After
   that first sign-up, `docker inspect -f '{{.HostConfig.CpusetCpus}}'
   cactup-<username>` shows the container's cores (empty: Docker isn't
   applying cpusets; see `CPUSET`).

### During and after the workshop

- `just token` keeps the token on a screen and follows rotations (large
  letters need `figlet` installed; otherwise enlarge the terminal's font). To
  show it from a laptop: `ssh -t MACHINE .../tutorial/deploy/token` (without
  `-t` it prints once). `just rotate` makes a new one at once, say after the
  room has signed up. `just logs` follows the hub's and Caddy's logs. Showing and rotating the token needs a login on the
  machine, in the group; the account tools above need Docker access.
- The idle culler stops a server after `CULL_TIMEOUT` seconds (5 hours)
  without notebook activity, looking every 5 minutes. It judges by Jupyter
  activity only, so the timeout should outlast the longest queue (`batch`,
  4 hours): stopping a container requeues the jobs that were running in it.
  For the attendee, nothing is lost: they log in again, their server starts
  in seconds with every file as it was, and the requeued jobs run again.
- Restarting the hub (`just up` after changing `.env` or pulling, `docker
  compose restart hub`, a new hub image) leaves the attendees' servers
  running: the hub picks them up again when it is back. The hub's proxy runs
  in its container, so for the seconds it is away attendees' pages lose their
  connection; JupyterLab reconnects by itself, and kernels and jobs keep
  running throughout.
- Only a clean stop (`docker stop`, the hub's stop, the culler) saves
  SLURM's state fully: a `docker kill`, `docker rm -f` or host crash can
  lose submits from its last couple of seconds (and reuse their job ids),
  and a kill in the first seconds of a start leaves a job it had requeued
  on SLURM's two-minute hold. A job whose launch failed on a drained node
  ends up "launch failed requeued held"; `scontrol release <job>` lets it
  run again. After a restart, `scontrol show job` shows the jobs the
  entrypoint requeued with a high priority (100000 and down) that keeps
  their turn; every other job has priority 1.
- A new tutorial image (`docker load` of a rebuilt one) reaches each
  attendee at their server's next start.
- After the workshop, in this order: stop the attendees' servers (the admin
  page's "Stop All", or `docker ps -q -f label=org.cactup-tutorial.attendee
  | xargs -r docker stop`); `docker compose down -v` (the hub and Caddy, and
  their volumes: accounts, token, hub database, certificates); then the
  attendees' volumes, and what else is left:

  ```sh
  docker volume ls -q -f name=^cactup-home- -f name=^cactup-slurm- | xargs -r docker volume rm
  docker image rm cactup-tutorial:tutorial cactup-tutorial-hub:local   # 18.5 GB and the hub's
  sudo rm -r /srv/cactup-tutorial && sudo groupdel cactup-tutorial
  ```

### Checking a hub

`just check-hub` runs `tutorial/tests/hub/run.sh`, which brings a hub up on
this machine (its own compose project, network `cactup-hubtest-users`, and
plain HTTP on 127.0.0.1:18000/tutorial/, so it doesn't meet a real
deployment; run one at a time) and runs `check_hub.py` against it:

- the hub at `/tutorial/`, and the rest of the site redirecting;
- sign-ups through the login page with the session token, and the refusals
  (no token, a wrong token, a short password, a taken name with the wrong
  password);
- two attendees' servers started through the hub's API, with different
  cores where Docker applies cpusets, and every notebook run in order in
  both at once, with `run_all.py`'s checks;
- every setting `jupyterhub_config.py` makes, with its optional ones on, is
  one JupyterHub knows (it only warns about a misspelled one, and ignores
  it);
- a hub restart: both servers keep running, untouched;
- a stop and a start: the home survives, and SLURM's job ids keep counting
  up.

It removes everything it made, unless `--keep`; then `tests/hub/browse.sh`
looks at the hub in headless Chromium, as an attendee meets it (the login
page and its token field, a refused token, signing up, notebook 1 and a
cell run, the File menu, a terminal), leaving screenshots, and `run.sh
--down` removes it all. With rootless Docker, `run.sh` turns cpusets off
(rootless Docker drops them). Against a deployed hub, `check_hub.py --url
https://DOMAIN/tutorial --shared /srv/cactup-tutorial` (it needs Python's
`requests`, and Docker access, on the machine) checks the same, except the
hub's settings and the restart, which `--hub-container
cactup-tutorial-hub-1` adds (that restarts the live hub). It makes accounts named like `check1a2b-0`; remove
their volumes after, `docker volume ls -q -f
'name=^cactup-(home|slurm)-check[0-9a-f]{4}-2d[0-9]+$' | xargs -r docker
volume rm`. The pytest suite's login tests need
JupyterHub 5.5.2 installed (`pip install jupyterhub==5.5.2`); without it
they are skipped.
