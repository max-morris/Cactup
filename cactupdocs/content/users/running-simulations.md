+++
title = "Running Simulations"
description = "Create, submit, and run Cactus simulations with flexible topology, checkpoint, and restart options"
+++

# Running Simulations

This guide covers everything that you need to know about creating, submitting, and running Cactus simulations with cactup.

## Creating a simulation

A simulation is created from a **parfile** (`.par`) or computed parfile (`.py`):

```sh
cactup sim create mysim mysim.par
```

This creates a simulation named `mysim` using the active config. You can also specify a config:

```sh
cactup sim create mysim mysim.par --config myconfig
```

By default, cactup stores simulations under your machine's `simulation-home`. You can specify a custom location:

```sh
cactup sim create mysim mysim.par --sim-dir /scratch/mysim
```

To replace an existing simulation:

```sh
cactup sim create mysim mysim.par --overwrite
```

### Parfile substitution

A `.par` parfile is a template: cactup expands `@NAME@` tokens in it when the
restart starts, using the same variables seen by submit and run scripts. A copy of
your parfile is kept as the master; each restart gets its own expanded
`<name>.par` next to its output.

```
# Every variable from the variable reference is available:
IO::out_dir           = "@RUNDIR@"
Cactus::cctk_run_title = "@SIMULATION_NAME@ restart @RESTART_ID@"

# Read a knob (see Knobs below). The plain form is REQUIRED: submitting with
# the knob unset is an error. -OPTIONAL falls back to empty or a default.
kadathimporter::filename = "@KNOB(kadath-initial-data)@"
IO::checkpoint_dir       = "@KNOB-OPTIONAL(checkpoint-root, "checkpoints")@"

# Read an environment variable — resolved on the compute node, not where you
# typed `submit`.
IO::out_dir = "@ENV(SCRATCH)@/@SIMULATION_NAME@"

# A literal @ in a value is written @@. Comments are copied through as they
# are, so this line's @ and the @NAME@ above need nothing: email me@example.org
ADMBase::comment = "email me@@example.org"
```

`cactup sim submit` checks the parfile before anything is queued: a stray `@`,
an unknown variable or a required knob that is unset fail the submit on the
spot. Environment variables are the one thing that it cannot check — their values
belong to the compute node — so `@ENV(NAME)@` is only judged when the job
runs.

A `.py` parfile is the escape hatch for computed parfiles: cactup runs it with
`python3` and its stdout becomes the parfile. Every variable is a Python
global, and knobs are available as the `knobs` dict and the
`knob(name, default)` helper. See
[Scripts & Variables](../authors/scripts-and-variables.html) for the complete
token grammar, the variable reference, and the Python conventions.

## Running simulations

### Quick run (interactive)

Run a simulation interactively on your current machine or allocation, bypassing the batch queue:

```sh
cactup sim run mysim
```

This runs in the foreground. Press Ctrl-C to stop it gracefully (cactup sends a TERMINATE signal).

### Batch submission

Submit a simulation to the batch queue:

```sh
cactup sim submit mysim mysim.par
```

This implicitly creates the simulation and submits it in one command. If the simulation already exists:

```sh
cactup sim submit mysim
```

When the active config has exactly one simulation, the name can be left out:

```sh
cactup sim submit
```

## Implicit creation with submit/run

Both `sim submit` and `sim run` can create the simulation if it doesn't exist:

```sh
cactup sim submit mysim mysim.par -n 4 -w 1:00:00
```

This creates `mysim` and submits it in one step. Use `--overwrite` to replace an existing simulation:

```sh
cactup sim submit mysim mysim.par --overwrite
```

A simulation that `sim submit` creates stays even when its submit fails, whether cactup refused the request (a queue that the config can't use, a topology that doesn't fit, a parfile that doesn't substitute) or the scheduler refused the job. Only the restart made for the refused job is taken back. Fix what was wrong and run the same command again: a simulation that has never started is used as it is, as long as it was made from the same parfile and the config has not been rebuilt since. Otherwise the command stops and says why; `--overwrite` replaces it. With `--overwrite`, cactup first checks the config, the queue and the topology, so a request refused there leaves the old simulation as it was; past those checks, the old one is replaced as soon as the new one is created, whatever happens next.

## Topology and resource control

Control how the simulation runs on compute nodes with topology flags. These apply to both `sim submit` and `sim run`. A `sim run` has no job of its own, so it ignores `-o` and `-e` with a warning. Its `-J` only sets the name read by a parfile or a run script as `@JOB_NAME@`:

### Nodes and tasks

```sh
cactup sim submit mysim -n 4        # 4 nodes
cactup sim submit mysim -T 128      # 128 MPI tasks total
cactup sim submit mysim -t 32       # 32 tasks per node
```

If you don't specify:
- Tasks per node (`-t`) defaults to filling the node: `floor(MAX_CPUS_PER_NODE / CPUS_PER_TASK)` (one task per CPU when `-c` is 1). On a GPU queue it is also no more than the node's GPUs can feed. With `-T`, the tasks spread evenly over the nodes.
- Total tasks (`-T`) defaults to nodes × tasks-per-node (or the selected script's `tasks` setting when it declares one)
- Nodes (`-n`) defaults to as many as the tasks need, `ceil(tasks / tasks-per-node)`, for `sim submit`. A `sim run` inside a job allocation (`salloc`) uses the allocation's nodes, but no more than the tasks need. Otherwise it is 1: a `sim run` on a login node, or on a machine without a batch system, runs on that one machine.

For example, a 4-node submission with 32 CPUs per node and no `-T` or `-t` creates 4 × 32 = 128 tasks. The other way round, `-T 256 -c 1` on 64-CPU nodes is submitted on 4 nodes, and `-T 100 -c 1` on 2 nodes with 50 tasks each. On a GPU queue the GPUs can decide it instead: `-T 100 -c 1` on nodes with 2 GPUs is 50 nodes, one task per GPU. Whenever cactup picks more than one node for you, it says so, and why:

```console
$ cactup sim submit mysim -T 100 -c 1 -q gpu2
Asking for 50 nodes: at most 2 tasks per node (the queue's 2 GPUs per node at 1 GPU per task) for 100 tasks; pass -n to choose
```

The tasks don't always split evenly. `-T 130 -c 1` on 64-CPU nodes is 3 nodes
of 44 tasks each, room for 132. A script that asks the scheduler for a count per
node (`--ntasks-per-node`, or cores or GPUs per node) asks for 44 on every node.
When that happens, cactup warns you and names each script and the value that it
read:

```console
$ cactup sim submit mysim -T 130 -c 1
Asking for 3 nodes: at most 64 tasks per node (the queue's 64 CPUs per node at 1 CPU per task) for 130 tasks; pass -n to choose
warning: 130 tasks are not divisible into 3 nodes of 44 tasks each
warning: these values assume 44 tasks on every node
  submitscripts/default.sh  TASKS_PER_NODE=44
Pass --tasks 132 to give every node 44 tasks.
```

Use a task count that gives every node the same number of tasks unless you
know how the machine's scheduler places the remainder.

Node counts are derived only from a node size declared by the machine database (in a machine that you created yourself, per queue). If cactup had to detect it from the machine that it runs on (a login node), it keeps one node unless you give `-n` or `-t`.

An explicit `-n` always wins. If the tasks can't fit on the nodes that you asked for, `sim submit` refuses before anything reaches the scheduler, and says how many nodes would work:

```console
$ cactup sim submit mysim -n 1 -T 256 -c 1 -q checkpt
Error: 256 tasks of 1 CPU each do not fit on 1 node: a node of queue "checkpt" has room for 64 of them (64 CPUs per node at 1 CPU per task); ask for -n 4, or leave out -n to have it derived
```

On a GPU queue the count that it suggests is one that the GPUs allow too.

### CPUs per task

Control thread count per MPI rank:

```sh
cactup sim submit mysim -c 2        # 2 CPUs (threads) per task
```

This is useful for hybrid MPI+OpenMP runs. The default is the machine's
`default-cpus-per-task`, or 1 where it declares none.

cactup doesn't stop you from asking a node for more CPUs than it has: threads
can share a core. It warns you, though, and says what fits:

```console
$ cactup sim run mysim -T 4 -c 8
warning: 4 tasks of 8 CPUs each oversubscribe a node of 16 CPUs
Put at most 2 tasks of 8 CPUs on a node.
```

### GPU support

Enable GPUs (if your machine supports them):

```sh
cactup sim submit mysim --gpu
```

You usually don't need this: a queue marked `gpu = true` in the machine
database turns GPUs on by itself.

Control how many GPUs each MPI task gets:

```sh
cactup sim submit mysim -G 2       # 2 GPUs per task
```

If you don't specify it, you get **1 GPU per task** — the right answer almost
everywhere, and it stays right when you change the rest of the layout. A machine
whose partitions want something else declares `default-gpus-per-task`.

Unlike CPUs, GPUs can't be oversubscribed. If a layout needs more GPUs per node
than the queue has, cactup refuses it up front rather than submitting a job that
will never schedule:

```
$ cactup sim submit mysim -q gpu2 -c 16 -t 4
Error: This layout needs 4 GPUs per node (1 per task × 4 tasks/node) but queue
"gpu2" has 2; lower --tpn/--tasks to put at most 2 ranks on a node
```

Some machines enforce extra rules of their own and will refuse a request with a
message explaining what to change — those come from the machine's submit script,
not from cactup itself.

`--gpus-per-task` applies only to GPU runs; passing it when the run isn't using
GPUs is an error rather than being silently ignored. On a non-GPU run the
`@GPUS_PER_TASK@` script variable is `0`, and so are `@GPUS@` and
`@GPUS_PER_NODE@`.

## Walltime and checkpointing

### Walltime

Specify the total runtime for the entire simulation (including restarts):

```sh
cactup sim submit mysim -w 10:00:00        # 10 hours
cactup sim submit mysim -w 2-12:00:00      # 2 days, 12 hours
```

Without `-w`, the walltime is the limit of the queue. (A queued build first
looks at `[build].walltime` in the machine definition.)

The walltime format is `[D-]H:M:S`. Leading fields may be left out, so `S`,
`M:S`, and `H:M:S` are all valid (`30:00` = 30 minutes). Fields do **not** need
zero-padding — `6:00:00` and `06:00:00` are equivalent.

If the simulation needs more time than a single queue job allows, cactup **chains** jobs: it automatically submits follow-up jobs at configured checkpoints, with restart data from the previous job. You only specify the total walltime; cactup handles the rest. `sim run` never chains: its walltime is at most the limit of the queue.

### Checkpoint buffer

cactup reserves time at the end of each job window for graceful shutdown and checkpoint writing:

```sh
cactup sim submit mysim --checkpt-buffer 00:15:00   # 15-minute buffer
```

By default, the buffer is `max(walltime / 24, 10 minutes)`, ensuring cactup has time to write a checkpoint before the hard wall-clock limit. The checkpoint becomes `@CHECKPOINT_WALLTIME@ = hard walltime − buffer` in submit scripts.

## Queue and allocation control

### Queue selection

Specify which batch queue to submit to:

```sh
cactup sim submit mysim -q gpu       # GPU queue
cactup sim submit mysim -q cpu       # CPU queue
```

If not specified, cactup uses your `queue` knob if you set one, else the
flavor's default queue if its optionlist names one, else the machine's
default queue. A `queue` knob naming a queue that your config's binary may
not run on (a GPU partition, say, for a CPU-only build) is passed over with a
note, so one knob does not break every flavor that it cannot serve; `--force-queue`
keeps it. The `queue` knob applies to simulations and test runs only. Builds
have their own, `build-queue` (see [Building Configs](building-configs.html)).

### Allocation and account

Specify an account or allocation to charge:

```sh
cactup sim submit mysim -a my_project
```

The default allocation comes from the `allocation` knob if you've set one.
`-a my_project` is shorthand for `-K allocation=my_project` (see below): it
outranks a simulation's own `allocation` knob and the one that you set with
`cactup knob`, and scripts see the same value whichever way it was given.
Passing both `-a` and `-K allocation=` with different values is an error.
`sim run` and `test run` accept `-a` as well, though their help leaves it out:
on a few clusters the run script charges the account too.

Some machines refuse to submit without an allocation (their scheduler rejects
a job that names none); there, cactup stops before anything is queued and
tells you to pass `-a` or set the knob. On the others an unset allocation just
leaves the account out of the job script.

### Job name

By default, the job name is the simulation's name (for a queued build,
`build-` and the config's name; for tests, the test run's name). Override it:

```sh
cactup sim submit mysim --job-name my-run-123
```

## Knobs

A **knob** is a value that cactup remembers for you on this machine. The
**standard knobs** — `allocation`, `queue`, `build-queue`, `mail`,
`mail-type`, `wisdom-frequency`, `wisdom-kind` — are the defaults behind the
flags above: `-a` beats the `allocation` knob, which beats the machine's
default. `-a`, `--mail` and `--mail-type` are shorthand for `-K allocation=`,
`-K mail=` and `-K mail-type=`.

`wisdom-frequency` says how often a command ends with a piece of cactup
wisdom: `off`, `rare` (1 command in 15), `normal` (1 in 8, the default),
`chatty` (1 in 4), or `always`. `wisdom-kind` is `all` (the default) or
`relevant`, for cactup tips only.

Releases before December 2026 also had `user` and `email` knobs. Both are
retired: cactup takes the user from whoever runs it, and `mail` is now the one
notification address. It falls back to a stored `email`, then to
`git config user.email`. `cactup knob` lists a retired knob that is still
stored. `cactup knob delete email` moves a stored `email` to `mail` when no
`mail` is stored, and removes it otherwise.

Three more standard knobs configure how cactup updates itself —
`autoupdate` (`auto`, the default, `notify` or `off`), `update-url` and
`mdb-url`. They are described in [Updating cactup](updating.html) and, unlike
the others, are not frozen into the simulations that you submit. The same goes for
`build-cache`, `build-cache-relocate`, `build-cache-size` and
`build-cache-preserve-exact-warnings`, described in
[Building Configs](building-configs.html), and for the path knobs:
`install-home`, `simulation-home`, `test-home`, `scratch-home` and
`build-cache-home`, each an absolute path that wins over your machine's
value of the same name. `simulation-home` and `test-home` are fixed into an
installation when it is installed, so set them before `cactup install`.

```sh
cactup knob                        # show every knob
cactup knob allocation             # show one
cactup knob allocation hpc_xxx     # set one
```

### Custom knobs

You can also define your own. A custom knob is a named value for your
parfiles, scripts and optionlists to read through `@KNOB(name)@` — a path to
initial data, a resolution tag, anything that you would otherwise edit into the
parfile by hand on every machine. Names are kebab-case: lowercase letters,
digits after the first character, dashes inside.

```sh
# The first time, -c/--custom says "yes, make a new knob":
cactup knob -c kadath-initial-data /work/me/ID/BHNS.info

# From then on, set it like any other knob:
cactup knob kadath-initial-data /work/me/ID/BHNS_v2.info
```

Setting a name that is neither standard nor an existing custom knob is an
error, so a typo cannot quietly create a knob that nothing reads. `cactup knob`
lists standard and custom knobs separately. To get rid of a custom knob:

```sh
cactup knob delete kadath-initial-data
```

On a standard knob, `delete` only clears the stored value: the knob goes back
to its default (standard knobs always exist).

### Overriding a knob for one command: `-K`

`-K NAME=VALUE` (or `-K NAME VALUE`) is a global flag that overlays a knob for
the duration of one command. Nothing is stored; the value applies everywhere
the command would have read the knob — the topology defaults, and every
`@KNOB(name)@` in the scripts, optionlist or parfile that it processes. The knob
need not exist yet.

```sh
cactup -K queue=gpu sim submit mysim                       # like -q gpu
cactup sim submit bhns bhns.par -K kadath-initial-data /work/me/ID/other.info
cactup -K allocation=hpc_yyy -K mail-type=NONE sim submit mysim
```

Flags placed after the subcommand work too, and the flag repeats. The
effective knob values — overlay included — are frozen into the restart when
you submit, so the job sees exactly what you saw, even if you change a knob
while it waits in the queue.

## Notifications

Receive email updates:

```sh
cactup sim submit mysim --mail user@example.com       # Send email to...
cactup sim submit mysim --mail-type END,FAIL          # ...at the end or on failure
```

With no `--mail`, the `mail` knob is used, which defaults to
`git config user.email`. Set it blank (`cactup knob mail ""`) for no email at
all. Some machines' scripts give the scheduler no address, so it mails the
account that submitted the job whatever `mail` says; a `mail-type` of `NONE`
(`n` on PBS) stops that.

The mail type is passed to the scheduler as you write it, so it uses the
scheduler's own words. With neither `--mail-type` nor the `mail-type` knob,
the machine's script picks its scheduler's default (`ALL` on Slurm, `abe` on
PBS). On Slurm:

```sh
--mail-type ALL         # Begin, end, fail, requeue
--mail-type BEGIN,END   # Only at start and finish
--mail-type FAIL        # Only on failure
```

On PBS it is letters: `a` (abort), `b` (begin), `e` (end), or `n` for none.

## Output redirection

Control where stdout/stderr go:

```sh
cactup sim submit mysim -o sim.out -e sim.err
```

The default comes from the job script of the machine: most write
`<simulation>.out` and `<simulation>.err` in the restart's directory (for a test
run, `test.out` and `test.err` in its own directory).

## Universe control

Override the build universe for this submission (advanced):

```sh
cactup sim submit mysim --universe et-sif     # Force a specific universe
cactup sim submit mysim --no-universe          # Force native (host) execution
```

By default, the simulation runs in the universe that it was built in.

## Forcing submission

To bypass safety checks:

```sh
cactup sim submit mysim --force              # Bypass all checks
cactup sim submit mysim --force-queue        # Bypass queue compatibility check
```

`--force` on `sim submit` and `sim run` stands for `--force-queue`,
`--ignore-machine`, `--no-sim-check`, and `--overwrite`: with a parfile on the
command line, **it replaces an existing simulation of that name**. On `sim create`
it stands for the last three.

All three commands also create the simulation while a build of its config is
running, which is refused without `--force`: the simulation keeps a copy of the
executable, and the build may have written only half of it. Use `--force` only
if you know what you're doing.

## Stopping and cleaning

Stop a running or queued simulation:

```sh
cactup sim stop mysim              # Graceful stop (sends TERMINATE signal)
cactup sim stop mysim --force      # Kill the job (scheduler `stop` command)
```

On a machine without a batch system (the generic machine, where a job is a
background process), cactup records with each job the host that it was started
on and when its process started. It asks about the job, and stops it, only on
that host and only while that process is still running; a job that has ended
is taken as gone even if its process number now belongs to another process,
which is never stopped. Run from another host, `sim stop --force` says the
job runs on the host that submitted it and to stop it there, and changes
nothing, and `sim delete` refuses, while the simulation's run still holds
its lock; once the run has let go of it (a lock left behind by a lost host
expires within 15 minutes) the job is taken as ended. cactup stops only a
job whose process group holds nothing but the job and the processes that it
started (the machine's `submit` starts it with `setsid`; a job submitted
without it from an interactive shell is in such a group too), and otherwise
says so and leaves it: no single command stops the job alone then, so stop
it and the processes that it started yourself (`pstree -p <pid>` shows them), or
interrupt the run where it runs (Ctrl-C). A `cactup sim run` typed alone at
a shell prompt has a group of its own, so `sim stop --force` from another
terminal stops it; one started from a script, or with other commands in a
pipeline, does not, and is left alone. A simulation submitted by an older
cactup, without that record, is not stopped for you if a process with its
number is running: check that it is the job and stop it yourself, as cactup
says (`kill -- -<group>` where its process group holds only the job, which
stops the whole run; else it names the processes to stop).

On a batch system whose machine definition says how the scheduler reports a
job that it does not know, a status query that fails (the scheduler not
answering, say) stops `sim delete` (and the wait of a graceful `sim stop`)
with the scheduler's output instead of taking the job for ended, and `sim
list` shows the simulation as `UNKNOWN`; try again once the scheduler
answers.

On a batch system, the job of a simulation's newest restart is looked at
for 14 days after the restart finished (only on the machine that the
simulation was made for: two clusters sharing a home directory do not share job
numbers): if the scheduler still lists it, it is either put back in the
queue (preemption, `scontrol requeue`) or just leaving it (Slurm lists an
ended job as completing for a moment, or timed out for a few minutes), and
cactup cannot tell which (a job listed as completed, Slurm's `CD` or
Torque's `C`, has simply ended). `sim list` and `sim show` then show that
restart as `QUEUED AGAIN` (queued or held) or `STILL LISTED` (listed running: `sim
show` adds that it is leaving the queue or starting again), `sim stop` cancels the job (with or without
`--force`), `sim delete` refuses until it has left or is stopped (or with
`--force`, which cancels it), `sim submit` chains the new submission behind
it, and `sim run` refuses to start beside it (`sim stop` it, or wait). `sim list`, `sim show` and
`sim delete` ask Slurm for all your jobs at once, and `squeue` leaves a job
that timed out (`TO`) out of that list, so for those minutes they show the
restart as finished (or the simulation as inactive) and `sim delete` goes
ahead, while `sim stop`, `sim submit` and `sim run`, which ask about the one
job, still see it listed.

If the scheduler cannot be asked about such a job (it does not answer, or
the machine's `unknown-job-pattern` misses its message for a job that it has
forgotten), `sim list` and `sim show` show the restart as it recorded its
end, and `sim delete` notes it and goes ahead. The commands that act take
the safe reading instead, since the job may have been queued again: `sim
submit` and `sim run` refuse, printing the failed query, and `sim stop`
asks the scheduler to cancel the job anyway and says it could not ask.
Where the scheduler takes the cancel, or refuses it saying it does not
know the job (by the machine's `unknown-job-pattern`: Torque's `qdel`
says "Unknown Job Id"), that settles it: cactup records the stop, and from
then on takes the job as ended (unless it really was queued again and
runs). `--force` on `sim submit` or `sim run` does the same and goes ahead
(the new submission not chained: Slurm refuses a dependency on a job that it
has forgotten). If the cancel fails otherwise (the controller not
reached), or fails for a job just listed by the scheduler, it is an
error and nothing is recorded: try again once the scheduler answers. If
the scheduler's message for a forgotten job is among what it printed,
the machine's `unknown-job-pattern` does not match it, and every message
on this path says so: fix the pattern. When `sim stop`
has nothing to cancel, it says what it knows: that the scheduler does not
know the job, or lists it as over, or (where it did not ask) that the
restart has recorded its end. Either way, it names the later restarts
submitted chained behind a job (`sim submit` again while one was queued)
that are still waiting, and the scheduler command that stops each: they
run after the job that they are chained behind, and cactup does not stop them
for you. One that has been canceled, or has run, is not named.

`sim stop` stops a simulation's running restart first: only when none is
running does it turn to the newest restart's job. `sim submit` also refuses while the simulation runs
in the foreground on a batch system: wait for that run, or interrupt it. A simulation run in the foreground (`cactup sim run`) on a batch
system has no job known to the scheduler: `sim stop --force` tells you to
interrupt it where it runs, and `sim delete` refuses while it runs.

Clean up aborted restart data:

```sh
cactup sim clean mysim
```

This removes incomplete restart checkpoints, useful if a job crashed mid-restart.

## Managing simulations

See all simulations:

```sh
cactup sim list                    # Summary
cactup sim list --long             # Extended details
cactup sim list --all              # Across all installations
```

View one simulation:

```sh
cactup sim show mysim              # Summary
cactup sim show mysim --long       # Full details with per-restart info
cactup sim show mysim --output-dir          # Print the current output directory
cactup sim show mysim --output-dir --restart-id 2  # Print the 3rd restart output dir
```

`--long` also prints the paths of the optionlist and thornlist that this
simulation's executable was built from. Those are copies taken when the simulation was
created, so they still answer "which thorns and compiler flags produced this
run?" long after the config itself has been rebuilt or deleted. Simulations
created by an older cactup show `(not recorded)`.

## Viewing output

Stream simulation output:

```sh
cactup sim log mysim               # Last 100 lines
cactup sim log mysim --follow      # Live split-pane view of stdout/stderr
```

See [Monitoring & Logs](monitoring.html) for the follow-pane keybindings
and the `--follow-out`/`--follow-err` single-stream variants.

Get the output directory:

```sh
OUTDIR=$(cactup sim show mysim --output-dir)
ls $OUTDIR          # See all output files
```

## Delete and trash

Move a simulation to trash (keeps data):

```sh
cactup sim delete mysim
```

Permanently delete:

```sh
cactup sim delete mysim --force    # Permanent deletion
```

Data in trash can be recovered from your `simulation-home/TRASH/` directory.

## Full command reference

{{cactup:cli command="sim create"}}

{{cactup:cli command="sim submit"}}

{{cactup:cli command="sim run"}}

{{cactup:cli command="sim stop"}}

{{cactup:cli command="sim clean"}}

{{cactup:cli command="sim delete"}}

{{cactup:cli command="sim list"}}

{{cactup:cli command="sim show"}}

{{cactup:cli command="sim log"}}

## Examples

### Single-node interactive run with all defaults

```sh
cactup sim run mysim
```

### 4-node, 2-hour batch submission with email notifications

```sh
cactup sim submit mysim mysim.par -n 4 -w 2:00:00 \
  --mail me@example.com --mail-type ALL
```

### GPU-accelerated run on 2 nodes with 4 CPUs per task

```sh
cactup sim submit mysim -n 2 --gpu -c 4 -w 4:00:00 -q gpu
```

### Large simulation with automatic job chaining (24-hour total time)

```sh
cactup sim submit bigrun bigrun.par -n 64 -w 24:00:00
```

This automatically chains jobs and restarts as needed to reach 24 hours total runtime.

## Troubleshooting

**"Parfile not found"**: Check the path to your `.par` file.

**"knob NAME is unset or empty"**: The parfile reads `@KNOB(NAME)@` and the
knob has no value on this machine. Set it once with `cactup knob NAME VALUE`
(`-c` first if it is a new custom knob), or pass `-K NAME=VALUE` to this
command.

**"stray '@'"**: A `.par` parfile is a template, so a literal `@` outside a
`#` comment must be written `@@`. The message names the line.

**"Config not found"**: Build the config first with `cactup build myconfig`.

**"config \<c\> is only compatible with queue(s) …"** or **"was built with GPU support but this run is non-GPU"**: the config's binary may not run on the chosen queue — its flavor says where it may run. `cactup config show` prints the config's `runs on:` line, and `cactup machine show --flavors` shows each flavor's queues and GPU flag. Pick a listed queue, rebuild with a different `--flavor`, or use `--force-queue` to override (use carefully).

**"Queue not found"**: Check available queues with `cactup machine show` and pick a valid `-q` name.

**Simulation doesn't start**: Check the queue status with your scheduler (e.g., `squeue` on SLURM). Use `cactup sim log mysim` to see errors.

## Next steps

- [Monitoring & Logs](monitoring.html) — track running simulations
- [Test Suites](test-suites.html) — validate your config before large runs
