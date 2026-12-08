# MDB generations

This file travels with the machine database. It is published on the `mdb`
branch of the Cactup repository alongside `GENERATION`, which holds the
number of the generation the MDB is written in. Every cactup binary is built
for exactly one generation and always reads the newest published MDB commit
of that generation; a binary of an older generation keeps working from the
last revision of its own generation and warns that a newer one exists.

A generation changes whenever an MDB change would break a deployed reader:
either a `meta.toml` key or table that a binary of the current generation
would reject, or a change that makes overlays written for the current
generation invalid. The full rules and the maintainer procedure are on the
documentation site:
<https://max-morris.github.io/Cactup/authors/mdb-generations.html>.

User-MDB overlays (`~/.cactup/machines/<name>/meta.toml`) record the
generation they were written for:

```toml
[cactup]
mdb-generation = 3
```

`cactup machine create` writes that line. An overlay without it is assumed
to match the running cactup's generation, with a warning. A cactup newer than
an overlay brings it forward on its own the first time it loads it, and keeps
a copy of the old files in `~/.cactup/machine-backups/<name>/generation-<N>/`
(kept forever; the copy is for reading, or for a cactup still on the old
generation: copied back, it is brought forward again by the next load). Each
entry below says what that migration does for you and what it leaves to you.
Where it cannot keep the machine behaving exactly as before, it stops and
says what to change by hand: follow the recipe of that entry, then set
`mdb-generation` to its number, and cactup goes on from there. If it could
not update the machine just now (another cactup held it too long, or a file
could not be read or written), nothing needs editing: clear that and run the
command again. Changes marked optional are never made for you. A script is
edited only where a template token gives way to another in a `.sh` file, a
`.py` script never. A generation-1 overlay is not migrated automatically:
follow Generation 2's recipe by hand. An overlay newer than the running
cactup is refused: run `cactup update`.

A cactup older than this feature does not update overlays: it refuses an
older one. To use it, apply the recipe of every entry below after the
overlay's generation, in order, then set `mdb-generation` to the newest of
them.

## Generation 1

The first published generation. Overlays add `mdb-generation = 1` under
`[cactup]`.

## Generation 2

"Variant" used to name two unrelated things, and both are renamed. An
optionlist is now a **flavor** (`cactup build --flavor`), and a machine's
flavors are simply the `.toml` files in its `optionlists/` directory. The
submit, run and build-submit scripts are routed by queue and get tables named
after their directories. Where a flavor's binary may run is grouped under
`[cactup.runs-on]` in its optionlist. That table is checked only when the
binary runs (`sim`, `test`), never for the queue a build is submitted to.

Automatically: nothing. A generation-1 overlay is never migrated, because
its script routing and flavor list rest on defaults that no longer exist, so
there is no safe mechanical translation. cactup refuses it, untouched, and
points here; follow the recipe below by hand. Once
`mdb-generation = 2` is set, the later generations are brought forward
automatically.

To bring a generation-1 overlay forward:

1. In `meta.toml`, rename the script tables. Their entries keep the same
   shape:
   - `[variants.submitscript]` becomes `[submitscripts]`
   - `[variants.runscript]` becomes `[runscripts]`
   - `[variants.buildsubmitscript]` becomes `[buildsubmitscripts]`
2. Delete the `[variants.optionlist]` table and its `variants = [...]` line.
   Every `optionlists/*.toml` file is a flavor now, so delete any file you
   do not want offered. With more than one flavor, mark the implicit one with
   `default = true` in its `[cactup]` header, as before.
3. Delete `default = true` from every script entry (the queue tables keep
   theirs). A script now serves exactly the queues it lists. There is no
   fallback script, and a kind's only script is no longer implicitly the
   default either. So the normal `[submitscripts]` and `[runscripts]` must
   list every queue, which the load checks. Test scripts serve only the
   queues they list, and a test run never borrows a normal script, so a
   queue no test script lists cannot run the testsuite. The same goes for
   builds and `[buildsubmitscripts]`. An entry left with nothing but its
   queues can return to the array form: `"x" = { queues = ["q"] }` is
   `"x" = ["q"]`.
4. If a script table set `default-universe = "<name>"`, delete that line and
   add `universe = "<name>"` to every entry in that table that did not name
   its own universe. An entry written as an array becomes the table form:
   `"x" = ["q"]` becomes `"x" = { queues = ["q"], universe = "<name>" }`.
5. In every `optionlists/*.toml`, move `gpu` and `compatible-queues` out of
   `[cactup]` into a new `[cactup.runs-on]` table, and rename
   `compatible-queues` to `queues`:

   ```toml
   [cactup]
   description = "CPU-only build"

   [cactup.runs-on]
   queues = ["single", "workq"]
   gpu    = false
   ```

   The `[cactup]` header now rejects keys it does not know, so a leftover
   `gpu` or `compatible-queues` there is an error rather than a silently
   skipped check.

   The same goes for any optionlist of your own that you build from with
   `cactup build --optionlist FILE` and that carries a `[cactup]` header:
   move its keys the same way before the config's next rebuild.

   `[cactup.runs-on]` may also name a `default-queue`: where a simulation or
   test of that flavor goes without `-q` when there is no `queue` knob, or
   the knob names a queue the flavor may not run on, ahead of the machine's
   default. It must be one of `queues`. Set it
   on a flavor that may not use the machine's default queue.
6. Set `mdb-generation = 2` under `[cactup]` in `meta.toml`.

## Generation 3

The phase environment setups are renamed after their phase, a provisioning
step of its own sits beside each setup, and `[scheduler]` gains two keys for
telling whether a job is still alive.

- `env-build-setup`, `env-submit-setup` and `env-run-setup` are now
  `build-env-setup`, `submit-env-setup` and `run-env-setup`, in
  `[environment]` and in `[universes.*]`. `env-setup` keeps its name. The old
  names are unknown keys: a machine that still has one fails to load.
- New keys, in `[environment]` and in `[universes.*]` (where they replace the
  machine's key by key, as the setups do): `provision`, run in every phase
  wherever `env-setup` is, and `build-provision`, `submit-provision` and
  `run-provision`, run in their phase only. In each phase cactup runs the
  setup (`env-setup`, then the phase's `*-env-setup`), then `provision`,
  then the phase's own `*-provision`. Each provisioning step runs in a
  subshell of its own, under `set -e`: what it exports or changes is lost
  when it ends, and a failure stops the build, the submit script or the run
  script, exactly as under `set -e` (a failing command or `exit N` does; a
  false `a && b`, even on the step's last line, does not). For a queued
  job, `provision` runs twice, as `env-setup` does: in the submit script
  and in the run or build script the job runs. Provisioning is for what makes or fetches what a phase needs (a
  software environment, a file under `$HOME`); a setup now only sets the
  environment, and cactup's tests require every machine's build setup to run
  to its end anywhere. `@ENV_SETUP@` carries the provisioning steps after the
  setup, so a `.py` script that prints `ENV_SETUP` provisions with no change.
  Provisioning is not run before the scheduler commands (`submit` and
  `blocking-submit`, which get the submit universe's setup; `get-status`,
  `get-status-many`, `stop` and `exec-host`, which get the machine's own
  `env-setup` and `submit-env-setup`), by the `make <config>-realclean`
  script a build adds when the Cactus flesh has moved, or by
  `cactup cache doctor`.
- A `.py` build-submit script's `ENV_SETUP` is now the submit phase's block
  in the submit universe (the route's `universe`, else a declared `host`),
  the same block a `.sh` build-submit script gets at its top. Before, it was
  the submit phase's block in the build universe, so a build universe's
  `env-setup` and `submit-env-setup` reached a `.py` build-submit script
  (and its provisioning keys would have); they no longer do. The other way
  round, the submit universe's keys (the route's `universe`, else a
  declared `host` universe) now reach it, where before they did not. Put
  what the batch script needs in the machine's `submit-env-setup` (or the
  submit universe's). The same goes for `@ENV_SETUP@` written inline in a
  `.sh` build-submit script: it expanded to the build universe's block and
  now expands to the submit universe's (the block cactup puts at the top of
  a `.sh` script was already the submit universe's).
- New, optional, in `[scheduler]`: `job-ids = "scheduler" | "pids"` (default
  `"scheduler"`; `"pids"` declares that a job id is the pid of a process on
  the host the job was submitted from, as on a machine whose `get-status` is
  `ps @JOB_ID@`), and `unknown-job-pattern`, a regular expression matching a
  line of `get-status`'s output (stdout or stderr) that says the scheduler
  does not know the job, with `@JOB_ID@` substituted as in the other
  patterns. The first binaries of this generation do not act on either;
  later ones do, with no further generation: with `"pids"` they record the
  submitting host and the process's start time with each job id and ask
  `ps`/`stop` only there and only while the pid is still that process, and
  stop only a job whose process leads its own process group (so such a
  machine's `submit` must start each job with `setsid`, as the in-repo
  ones now do);
  with `unknown-job-pattern`, a status query whose output has neither a
  line for the job nor a line the pattern matches is a failed query, which
  `stop` and `delete` refuse on, so the pattern must match what the command
  really prints for a job the scheduler no longer knows.

Automatically: cactup renames the three phase setups in `[environment]` and
in every `[universes.*]` table, in place and keeping comments (step 1). It
adds no provisioning key and moves no line out of a setup, so each setup runs
where it did; if a setup looks like it makes or fetches something, the update
prints a note naming it, and step 2 is yours to do. It stops, changing
nothing, when one table has both the old and the new name of a setup (it
cannot tell which you mean), when the renamed `meta.toml` would not load, or
when a build-submit script (a `.py` one that prints `ENV_SETUP`, or a `.sh`
one with `@ENV_SETUP@` inline) would now get a different environment block
for a build universe its route serves. Nothing is changed then, not even
step 1's renames: follow the recipe below by hand, step 1 included, then set
`mdb-generation = 3`. Step 4 is optional and never made for you.

To bring a generation-2 overlay forward:

1. In `meta.toml`, rename every `env-build-setup` to `build-env-setup`,
   `env-submit-setup` to `submit-env-setup` and `env-run-setup` to
   `run-env-setup`, in `[environment]` and in each `[universes.<name>]`
   table.
2. Read each setup (`env-setup` and the three above, in `[environment]` and
   in each universe). Move anything that makes or fetches something (creates
   a directory or a file, downloads, installs or builds a package, writes a
   cache) into the provisioning key of the same scope: from `env-setup` into
   `provision`, from `build-env-setup` into `build-provision`, and so on,
   in the same table. Keep in the setup what the phase must see: `export`s
   (of directories the provisioning step creates, too), module loads, the
   module system's init file. A provisioning step runs after the setup, so
   it can use what the setup loads, but nothing it exports reaches the
   phase. The setup may name what provisioning creates (`PATH` and other
   exports of directories it makes) but must not source or run it: on a
   host where it does not exist yet, `. ~/venv/bin/activate` (or a conda
   `activate`) left in the setup is fatal before provisioning ever makes
   it. Replace such a line with the exports it would make (`export
   PATH=~/venv/bin:$PATH`, as rostam's `arm-conda` does). For example, a build setup that wrote a stub file and put its
   directory on `PERL5LIB`:

   ```toml
   build-env-setup = """
   stub=$HOME/.cache/my-perl5
   [ -e "$stub/diagnostics.pm" ] || { mkdir -p "$stub"; printf '...' > "$stub/diagnostics.pm"; }
   export PERL5LIB=$stub${PERL5LIB:+:$PERL5LIB}
   """
   ```

   becomes

   ```toml
   build-env-setup = """
   export PERL5LIB=$HOME/.cache/my-perl5${PERL5LIB:+:$PERL5LIB}
   """
   build-provision = """
   stub=$HOME/.cache/my-perl5
   [ -e "$stub/diagnostics.pm" ] || { mkdir -p "$stub"; printf '...' > "$stub/diagnostics.pm"; }
   """
   ```

   Universes: a universe that sets a provisioning key replaces the
   machine's, key by key, as with the setups, and one that does not
   inherits the machine's. So check every universe that set its own copy of
   a setup you moved lines out of (its own `env-setup` when you moved lines
   from the machine's `env-setup` into `provision`, and so on): in
   generation 2 its copy replaced the machine's whole setup, so the moved
   lines never ran there; now it inherits the machine's provisioning key
   and runs it (in a build or run script inside its wrapper: a container,
   which may lack the `python3` or `curl` the step uses). Unless the step
   should run there
   too, set the key empty in that universe: `provision = ""` (or
   `build-provision = ""`, and so on) turns the machine's off there.

   A provisioning step runs under `set -e`, so a command in it that fails
   stops the phase; a false test in `a && b` or `a || b` does not. For a
   build that is no change: the build script always ran its setup under
   `set -e`. For a submit or run script it is. There the setup is put at
   the top of the script, ahead of any `set -e` of the script's own (every
   submit and run script in the MDB, `.sh` or `.py`, puts it there). A run
   script runs in the interpreter its first line names, `bash` in the MDB.
   A submit script runs as the scheduler or `[scheduler].submit` starts
   it: under `sbatch` and `exec nohup @SCRIPTFILE@` (or `setsid`) in the
   interpreter its first line names (`bash` in the MDB); under PBS or
   Torque `qsub` (crux, qb, smic, thornyflat) in the user's login shell,
   since none of their scripts sets `#PBS -S` (usually `bash`); and under
   `sh @SCRIPTFILE@` (hal1, hal2, hedges, mel5, spine) in `/bin/sh`. So in
   generation 2 a failing line of `env-setup`, `submit-env-setup` or
   `run-env-setup` there was not fatal, unless the script ran under
   `set -e` from its first line, with one exception: in `/bin/sh` (those
   five machines' submit scripts, or a login shell that is `sh`) `.` of a
   missing file ends the script, where `bash` only prints an error and
   goes on. A step
   moved into `provision`, `submit-provision` or `run-provision` now stops
   the submit or run script whenever it fails, in any shell. Make sure it
   succeeds wherever it runs, or end what may fail with `|| true`.
3. If a `.py` build-submit script of yours prints `ENV_SETUP`, or a `.sh`
   one has `@ENV_SETUP@` inline: it now gets the submit universe's block (the
   one a `.sh` script always had at its top), not the build universe's. If it relied on a build universe's `env-setup` or
   `submit-env-setup` reaching it, move what the batch script needs into
   `submit-env-setup` (the machine's, or the submit universe's); and check
   that the submit universe (the route's `universe`, else a declared `host`
   universe), whose keys never reached it before, does not now set
   something it should not.
4. Optionally, in `[scheduler]`: on a machine whose jobs are background
   processes (`get-status = "ps @JOB_ID@"`), add `job-ids = "pids"`; on a
   batch system, add `unknown-job-pattern` with what its status command says
   of a job it does not know: `'slurm_load_jobs error: Invalid job id
   specified'` for Slurm's `squeue -j @JOB_ID@`, `'Unknown Job Id'` for
   Torque's `qstat @JOB_ID@`, and `'Unknown Job Id|Job has finished'` for
   PBS Pro's (the second for a finished job, when job history is on).
5. Set `mdb-generation = 3` under `[cactup]` in `meta.toml`.

## Generation 4

`[paths]` gains `inputs-home`: where `cactup import` keeps the files and
unpacked archives a shared simulation (`.sim`) needs as inputs. Omitted, it
is `~/.cactup/inputs`. A user's `inputs-home` knob still wins over it.
`@USER@` and `@ENV(NAME)@` work as in `simulation-home`; a value that cannot
be resolved fails only `cactup import`, never a build or a simulation. The
in-repo machines whose `simulation-home` is on a work, scratch or project
filesystem now set it beside their simulations (`/work/@USER@/inputs`,
`@ENV(SCRATCH)@/inputs`, ...), except where that is one user's own
directory, which would leave everyone else unable to import. Inputs are often large, and a simulation
reads them where they were unpacked, so put it where the compute nodes see
it and the home quota does not suffer.

Nothing else changed: a generation-3 machine is a valid generation-4 machine
once its `mdb-generation` says 4.

Automatically: cactup only raises `mdb-generation`; it never adds
`inputs-home`, so inputs keep going to `~/.cactup/inputs`. Step 1 is
optional. This step never stops.

To bring an overlay machine forward:

1. Optionally, in `[paths]`, add `inputs-home`, an absolute path (with
   `@USER@` or `@ENV(NAME)@` if you like), beside `simulation-home` when that
   is on a work or scratch filesystem. Without it, inputs go to
   `~/.cactup/inputs` unless your `inputs-home` knob says otherwise.
2. Set `mdb-generation = 4` under `[cactup]` in `meta.toml`.

## Generation 5

Templates gain two drop-line tokens, `@KNOB-OR-DROP-LINE(name)@` and
`@ENV-OR-DROP-LINE(NAME)@`. Set and non-empty, each is replaced exactly as
`@KNOB(name)@` or `@ENV(NAME)@` would be; unset or empty, the whole line
holding it is removed, newline included. They are for a line that must not
go out with an empty value: a bare `#SBATCH -A ` makes sbatch read the next
directive as the account. One empty drop token on a line drops it; a drop
token in a comment does nothing. They work in `.sh` scripts, optionlists
and parfiles only: they are an error in a single command (`[scheduler]`
commands, `[build].make`, a universe `wrapper`), in `[paths]` values and
`wrapper-argv` words, and on a line tied to the next or the one before it.
In a shell script that is a line ending in a backslash, inside a quoted
string, or in `|`, `&&` or `||`, or one opening a heredoc (a heredoc's body
lines may go); in an optionlist, a line ending in a backslash; in a
parfile, a string spanning lines.

`-a ACCOUNT` is now shorthand for `-K allocation=ACCOUNT`, so every script
reads one `allocation` knob: the command line (`-a` or `-K`), else the
simulation's own `allocation` knob, else the global one. `@ALLOCATION@` and
the `.py` global `ALLOCATION` still work, as aliases of that value. Before,
`ALLOCATION` saw `-a` but not a simulation's own knob, and
`@KNOB(allocation)@` and `knob("allocation")` saw a simulation's own knob but
not `-a`.

The in-repo machines now say whether they need an account. Where the site
rejects a job without one (the LSU/LONI machines, crux, frontier,
perlmutter-p1, delta, expanse, supermucng, leonardo-DCGP, marconiA3,
cosma8), a submit with no allocation is refused before anything is queued:
`.sh` scripts write `@KNOB(allocation)@`, `.py` scripts raise `CactupError`.
Elsewhere (frontera, graham, nibi-gpu, golub, tianhe1a, anvil, rostam,
wheeler) the account line is left out: `.sh` scripts write
`@KNOB-OR-DROP-LINE(allocation)@`, `.py` scripts write the line only when the
knob is set. The qbc and db1 runscripts pass `srun -A` only when an
allocation is set, with a shell `${alloc:+-A "$alloc"}` over
`alloc='@KNOB-OPTIONAL(allocation)@'`, since that `-A` sits in the middle of
a line.

Automatically: cactup only raises `mdb-generation`. Scripts are not edited:
`@ALLOCATION@` and `ALLOCATION` keep working, and the new meaning of `-a`
comes from the binary. The drop-line changes (steps 2 to 5) are optional and
never made for you. This step never stops.

To bring an overlay machine forward:

1. Set `mdb-generation = 5` under `[cactup]` in `meta.toml`. Nothing else is
   required: a generation-4 machine is a valid generation-5 machine, and
   `@ALLOCATION@` and `ALLOCATION` still work, now following `-a` and a
   simulation's own `allocation` knob alike.

Optionally, and recommended where a script can write an empty account
directive (`#SBATCH -A ` with no allocation set):

2. Find every account directive in your scripts: `grep -rn ALLOCATION` in
   the machine's `submitscripts/`, `buildsubmitscripts/` and `runscripts/`.
3. In a `.sh` script, a directive such as `#SBATCH -A @ALLOCATION@`,
   `#SBATCH --account=@ALLOCATION@` or `#PBS -A @ALLOCATION@` becomes:
   - `#SBATCH -A @KNOB(allocation)@` (and so on) if your site rejects a job
     without an account: a submit with none then stops with a message
     naming `-a` and `cactup knob allocation`;
   - `#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@` if it does not: with none
     set, the line is left out instead of going out empty.
   Give the token a line of its own, not one tied to its neighbors (see
   above).
4. In a `.py` script, replace `ALLOCATION` with `knob("allocation", "")`
   and append the directive only when it is non-empty, or
   `raise CactupError(...)` when it is empty and your site requires one.
5. An `-A` in the middle of a command line (`srun -A @ALLOCATION@ …`) can't
   use a drop-line token. Bind it to a shell variable first,
   `alloc='@KNOB-OPTIONAL(allocation)@'`, and pass `${alloc:+-A "$alloc"}`.

## Generation 6

Generation 6 draws one line through the template tokens. A **variable**
(`@NAME@`) is a fact of one invocation, worked out by cactup: the topology,
the walltime, this simulation's paths, the job to chain to, who runs it. A
**knob** (`@KNOB(name)@`) is the user's choice, kept across invocations. An
**environment variable** (`@ENV(NAME)@`) is whatever the rendering process
has in its environment. Four things changed with it.

**A variable's drop-line form.** `@VAR-OR-DROP-LINE(NAME)@` is replaced
exactly as `@NAME@` would be; with an empty string, the number 0 or false,
the whole line holding it is removed, newline included, under the same rules
as `@KNOB-OR-DROP-LINE(name)@` (generation 5): one empty drop token on a line
drops it, a drop token in a comment does nothing, and it is an error in a
single command, in `[paths]` values and `wrapper-argv` words, and on a line
tied to the next or the one before it.

**Variables that only copied a knob are gone:** `ALLOCATION` (the
`allocation` knob), `EMAIL` (the `email` knob), `MAIL` and `MAIL_TYPE` (the
`mail` and `mail-type` knobs). Read the knob instead. `-a`, `--mail` and
`--mail-type` are shorthand for `-K allocation=`, `-K mail=` and
`-K mail-type=`, so the flags reach the knob.

**The mail knobs.** `mail` is the one notification address. With none set,
it falls back to a stored `email` (the knob of earlier releases), then to
`git config user.email`, as `email` did; a stored `mail` outranks a stored
`email`. `mail-type` has no default of its own any more: its values are the
scheduler's words, passed through as written, so each script names its
scheduler's default (`@KNOB-OPTIONAL(mail-type, ALL)@` for Slurm,
`@KNOB-OPTIONAL(mail-type, abe)@` for PBS). Every in-repo script hard-coded
its type before (`ALL`, or `abe` on PBS); each reads the knob now. So a
`mail-type` stored for an earlier release takes effect: it must be in the
scheduler's words (`END,FAIL` for Slurm, `ae` for PBS). A script with no
address line (fuchs, tianhe1a, crux, qb, smic, golub) has the scheduler mail
the submitting user whatever `mail` says; `mail-type` `NONE` (`n` on PBS)
stops that.

**`user` is no knob.** `@USER@` is the login name of whoever runs cactup, in
scripts as it already was in `[paths]`, even where a `user` knob said
otherwise. The `email` and `user` knobs are retired: a stored value stays on
disk, unread except as `mail`'s fallback.

Together these are what most `.py` submit scripts were for:

```sh
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --gpus-per-task=@VAR-OR-DROP-LINE(GPUS_PER_TASK)@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
```

The first line goes when there is no job to chain to, the second when the
job uses no GPU, the third when no address is set (both mail options share
the line, so they go together).

The in-repo machines use them: 41 `.py` scripts whose only logic was such a
line, a refusal without an account (now `@KNOB(allocation)@`), or none at
all, are `.sh` scripts now. With no `mail-type` stored they
render the same text (frontier's default submit script drops a disabled
`##SBATCH` line that sbatch never read). The `.py` scripts that remain compute something: a
`--gres` count, a memory size, a queue name split in two, a refusal for a
layout the site rejects. thornyflat's keep their `#PBS -M` and `#PBS -m`
directives on two lines, which one token cannot drop together. db1's and
qbc's build universes pass `-A @KNOB-OPTIONAL(allocation)@` to `srun`, as
`-A @ALLOCATION@` did.

Automatically: cactup raises `mdb-generation`. In `meta.toml`, the
optionlists and `.sh` scripts it spells the removed variables as knob reads,
and says so:
`@ALLOCATION@` as `@KNOB-OPTIONAL(allocation)@` and `@MAIL_TYPE@` as
`@KNOB-OPTIONAL(mail-type, all)@`, which render what the variables did, and
`@EMAIL@` and `@MAIL@` as `@KNOB-OPTIONAL(mail)@`, as the in-repo machines
did. `@MAIL@` was empty with no `mail` knob, where the read now falls back to
the git identity; the note says so. These are the exact equivalents, not
always the best forms: an account line reads better as `@KNOB(allocation)@`
or `@KNOB-OR-DROP-LINE(allocation)@` (step 2). `.py` scripts are never
edited: one that still names a removed variable is noted (step 2), and fails
loudly when it is rendered, before anything is queued, with a Python
`NameError`. The step stops where a machine could change without a word: on
a `.py` script that reads a removed variable by name
(`globals().get("EMAIL")`), which would come back empty (step 2), and on a
read of the `email`, `user`, `mail` or `mail-type` knob anywhere (step 3): a
mail line dropped, or written where it was not.

To bring an overlay machine forward:

1. Set `mdb-generation = 6` under `[cactup]` in `meta.toml`.
2. Replace the removed variables in `.py` scripts. cactup has spelled them
   in `meta.toml`, the optionlists and `.sh` scripts as the reads below that
   keep their old value; check its notes, and pick the better form where one
   is given:
   - `@ALLOCATION@` becomes `@KNOB(allocation)@` where an account is
     required, `@KNOB-OR-DROP-LINE(allocation)@` for a directive on a line of
     its own, or `@KNOB-OPTIONAL(allocation)@` mid-line (empty when unset,
     as `@ALLOCATION@` was).
   - `@EMAIL@` and `@MAIL@` become `@KNOB-OR-DROP-LINE(mail)@` on a mail
     directive, else `@KNOB-OPTIONAL(mail)@`. `@MAIL@` had no default:
     `mail` now falls back to the git identity, so a script that used
     `@MAIL@` writes a mail line where it wrote none, unless `mail` is set
     blank.
   - `@MAIL_TYPE@` becomes `@KNOB-OPTIONAL(mail-type, ALL)@`, with your
     scheduler's default in place of `ALL`. A hard-coded `--mail-type=ALL`
     can take the same token, so the user's choice reaches the scheduler.
   - In a `.py` script: `ALLOCATION` becomes `knob("allocation", "")`,
     `EMAIL` and `MAIL` become `knob("mail", "")`, and `MAIL_TYPE` becomes
     `knob("mail-type", "ALL")`, again with your scheduler's default. A read
     by name (`globals().get("EMAIL")`) becomes the same call.
3. Replace reads of the changed knobs:
   - `email` becomes `mail`: `@KNOB-OR-DROP-LINE(email)@` is
     `@KNOB-OR-DROP-LINE(mail)@`, `knob("email", …)` is `knob("mail", …)`.
     Note that `mail` now has the git identity as its default, as the
     `EMAIL` variable had.
   - `user` becomes `@USER@` (`USER` in a `.py` script).
   - A read of `mail` gets the git identity where it got nothing before;
     drop the read, or keep it if that is what you want.
   - A read of `mail-type` with no default of its own
     (`@KNOB-OPTIONAL(mail-type)@`, `knob("mail-type", "")`) gets nothing
     where it got `all`; name your scheduler's default in it. The required
     `@KNOB(mail-type)@` now fails when the knob is unset.

Optionally:

4. A `.py` script whose only logic is a line written when a variable or a
   knob is set can become a `.sh` script with the same name. Write each
   `lines.append` as a line of the script, a variable as `@NAME@`, a knob as
   `@KNOB(name)@`, and a guarded line with `@VAR-OR-DROP-LINE(NAME)@` or
   `@KNOB-OR-DROP-LINE(name)@`. The variable form drops where `if NAME:`
   was false: an empty string, the number 0, false. Put several guarded
   directives on one line, so the token drops them all. Leave out
   `lines.append(ENV_SETUP)`: a `.sh` submit script gets the environment
   setup inserted after its leading block of comments and directives, a
   runscript right after its `#!` line. Then delete the `.py` file; a script
   may not exist as both.

## Generation 7

Four variables carry the products of the topology that scheduler directives
take:

| Variable | Value |
|---|---|
| `CPUS` | `TASKS × CPUS_PER_TASK`, the cores of the whole job |
| `CPUS_PER_NODE` | `TASKS_PER_NODE × CPUS_PER_TASK`, the cores used by the job on each node |
| `GPUS` | `TASKS × GPUS_PER_TASK`; 0 on a CPU run |
| `GPUS_PER_NODE` | `TASKS_PER_NODE × GPUS_PER_TASK`; 0 on a CPU run |

When `--tasks` does not divide evenly over the nodes, `TASKS_PER_NODE` is the
count on the busiest node, and so are the two `_PER_NODE` products. Ask for the
whole job's count with `CPUS` or `GPUS`, never `NODES × CPUS_PER_NODE`.

A directive line is read by the scheduler, never by a shell, so it cannot
compute a product itself, and a template has no arithmetic. Before these, a
script that asked for `--gres=gpu:N` per node, or one SLURM task per core,
had to be a `.py` script.

The in-repo machines use them, and other `.py` scripts with nothing left to
compute are `.sh` again:

- db1's four submit scripts and rostam's two take `--gres=gpu:@GPUS_PER_NODE@`;
  rostam drops its GPU line on a CPU run with
  `@VAR-OR-DROP-LINE(GPUS_PER_TASK)@`.
- wheeler's two take `-n @CPUS@`.
- expanse's and golub's two each tested the queue, and only one answer was
  reachable: each script serves one queue (expanse `compute`, golub
  `secondary`), so `--mem=0` stays and golub's `queue:feature` split had
  nothing to split. golub's `meta.toml` says how to ask for a node feature.
- The default run scripts of crux, golub, sciama, leonardo-DCGP and
  marconiA3 print `@CPUS_PER_NODE@`, and work out their float ratios
  (threads per core, MPI processes per node) in the job's shell. A run
  script is shell: what it computes when the job runs needs no template.

They render the same text as before, but for the mail and GPU directives
that now share a line, the wording of the required-allocation refusal, and
a ratio in a log line that is not a whole number, which the job prints to
six digits.

Nothing else changed: a generation-6 machine is a valid generation-7 machine
once its `mdb-generation` says 7.

Automatically: cactup only raises `mdb-generation`. Step 2 is optional. This
step never stops.

To bring an overlay machine forward:

1. Set `mdb-generation = 7` under `[cactup]` in `meta.toml`.

Optionally:

2. A `.py` script whose only computation is one of the four products can
   become a `.sh` script with the same name: write the product as its
   variable (`typed["TASKS_PER_NODE"] * typed["GPUS_PER_TASK"]` is
   `@GPUS_PER_NODE@`), and follow generation 6, step 4, for the rest. In a
   `.py` script the four are globals like any other variable.
