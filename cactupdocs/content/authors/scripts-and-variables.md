+++
title = "Scripts & Variables"
description = "Write submit and run scripts with template variables"
+++

# Submit and Run Scripts

**Submit scripts** generate batch job submissions (e.g., SLURM `sbatch` files). **Run scripts** generate interactive simulations or test runs. **Build submit scripts** are a third, optional kind, for clusters that require compiling on a compute node rather than the login node. All three are templates that expand `@VAR@` tokens at runtime.

## Scripts directory structure

Scripts are stored alongside meta.toml:

```
<mdb>/<machine>/
  submitscripts/
    default.sh          # Submit script for queued jobs
    test.sh             # Test-marked script used by `cactup test submit`
  runscripts/
    default.sh          # Run script for interactive execution
    test.sh             # Test-marked script used by `cactup test run`
  buildsubmitscripts/    # OPTIONAL — only if the cluster forbids
    default.sh           # login-node compiling; used by `cactup build submit`
```

Each script is typically 50-200 lines. cactup expands variables, then executes the script. `buildsubmitscripts/` is the one directory of the three that can be entirely absent: most clusters let you compile on the login node and never need it. See [Porting a Cluster](porting-a-cluster.html) for a worked example, and [meta.toml Reference](meta-toml.html) for the `[build]` keys that control when it's used.

## Script types

### Submit scripts (for queued jobs)

A submit script is passed to the scheduler (e.g., `sbatch @SCRIPTFILE@`). It must:

1. **Set scheduler directives** at the top (SLURM `#SBATCH`, PBS `#PBS`, etc.)
2. **Print the job ID** (parsed by `submit-pattern` in meta.toml)
3. **Call cactus_<config>** to run the simulation

Example SLURM submit script:

```bash
#!/bin/bash

#SBATCH --job-name=@JOB_NAME@
#SBATCH --nodes=@NODES@
#SBATCH --ntasks=@TASKS@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --time=@WALLTIME@
#SBATCH --output=@SIMULATION_NAME@.out
#SBATCH --error=@SIMULATION_NAME@.err
#SBATCH --partition=@QUEUE@

# Run the simulation
cd @RUNDIR@-active
srun @EXECUTABLE@ @PARFILE@
```

### Run scripts (for interactive execution)

A run script is executed directly (not submitted to a queue). It sets up the environment and runs cactus directly. Example:

```bash
#!/bin/bash

set -e

cd @RUNDIR@-active

# @RUNDEBUG@ is 1 when the run was launched with --debug, 0 otherwise;
# @DEBUGGER@ is the debugger launch command (e.g. `gdb`).
if [ @RUNDEBUG@ -eq 0 ]; then
    @EXECUTABLE@ @PARFILE@
else
    @DEBUGGER@ --args @EXECUTABLE@ @PARFILE@
fi
```

### Build submit scripts (for queue-submitted builds)

A build submit script is the third kind, structurally a sibling of a
(simulation) submit script: same scheduler-directive header, same
`submit-pattern` job-id parsing. The difference is the last line — instead of
re-invoking `cactup sim run`, it re-invokes `cactup build run`:

```bash
#!/bin/bash

#SBATCH --job-name=@JOB_NAME@
#SBATCH --nodes=@NODES@
#SBATCH --ntasks=@TASKS@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --time=@WALLTIME@
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
#SBATCH --partition=@QUEUE@

cd @SOURCEDIR@

exec @CACTUP@ build run @CONFIGURATION@ \
    --installation=@ALIAS@ --config-dir=@CONFIG_DIR@ --machine=@MACHINE@ \
    --attempt-id=@ATTEMPT_ID@
```

`@CONFIG_DIR@`/`@ATTEMPT_ID@` are the build-submit-only variables (see below)
that let the compute node locate exactly which build to run, without
touching cactup's global state on this machine — the same role that
`@SIMULATION_DIR@`/`@RESTART_ID@` play for a simulation re-invocation. Most
machines never need a build submit script at all; it exists only for
clusters whose login-node policy forbids compiling there. See
[Porting a Cluster](porting-a-cluster.html) for when to add one and
[meta.toml Reference](meta-toml.html) for the `[build]` keys that control
when it's used, and [Building Configs](../users/building-configs.html) for
the user-facing `cactup build`/`build run`/`build submit` split that this feeds.

## Template variables

cactup expands `@…@` tokens in scripts, optionlists and parfiles. A token
reads from one of three places, which differ in who sets the value and how
long it lasts:

| | Written | Holds | Set by |
|---|---|---|---|
| **Variable** | `@NAME@`, `@VAR-OR-DROP-LINE(NAME)@` | a fact of this one invocation: a submit, a run, a build, a test | cactup, as it works out the invocation |
| **Knob** | `@KNOB(name)@` and its forms | a choice of the user's, kept across invocations | the user: `cactup knob`, `-K name=value` for one command |
| **Environment variable** | `@ENV(NAME)@` and its forms | whatever the process rendering the text has in its environment | the shell, the module system, the scheduler |

- A **variable** belongs to one invocation, and cactup works out its value
  for it: the topology (`@NODES@`, `@TASKS@`, `@GPUS_PER_TASK@`), the
  walltime, the paths of this simulation or test, the restart number, the
  job to chain to, who runs it (`@USER@`) and where (`@MACHINE@`,
  `@HOSTNAME@`). The names are a fixed list (below); an unknown one is an
  error. A variable is never something the user configures: a value that the
  user chooses and that holds across commands is a knob.
- A **knob** belongs to the user. It holds from one command to the next
  (`cactup knob allocation ACCOUNT`), a command can override it
  (`-K allocation=ACCOUNT`, or the shorthand `-a ACCOUNT`), and anyone can
  add one (`cactup knob -c name VALUE`). The account to charge, the address
  for job mail and the mail type are knobs: `@KNOB(allocation)@`,
  `@KNOB-OR-DROP-LINE(mail)@`, `@KNOB-OPTIONAL(mail-type, ALL)@`. The values in force when a job is
  submitted are frozen into it, so the job reads what the user saw.
- An **environment variable** belongs to the process doing the rendering,
  and is read at that moment, never frozen. A queued job's scripts, its run
  script included, are rendered on the login node at submit, and its parfile
  on the compute node when the job starts, so the two can see different
  values for one simulation (`@ENV(SLURM_JOB_ID)@` exists only in the
  second).

Variables, knobs and environment variables keep their own names: `@NODES@`
is upper case, `@KNOB(mail-type)@` kebab case, and `@ENV(HOME)@` whatever the
environment calls it.

### Substitution rules

The same engine expands submit/run scripts, build submit scripts, optionlists,
`[scheduler]` commands and `.par` parfiles, in one left-to-right pass:

- `@NAME@` — the variable's value. An unknown name is an error, never a
  silent leak (this catches the `@QEUEUE@` class of typo).
- `@VAR-OR-DROP-LINE(NAME)@` — the variable's value too, but when that is an
  empty string, `0` or false, the **whole line** is removed instead (see
  drop-line tokens below).
- `@@` — a literal `@`. The result is never re-scanned, so `@@NAME@@` yields
  the literal text `@NAME@`.
- A lone `@` that is neither of the above is an error.
- **Comments are skipped.** A comment is copied through verbatim: no token
  expands in it, a lone `@` (an email address, a `@NAME@` mentioned in prose)
  needs no escape, and `@@` in a comment stays `@@`. What counts as a comment
  follows the file's own syntax:
  - *Shell* (`.sh` scripts, `[scheduler]` commands, `[build].make`, universe
    `wrapper`): a `#` that begins a word, outside quotes and heredoc bodies,
    to the end of the line. A scheduler directive is **not** a comment: a
    line whose first non-blank character is a `#` glued to a word (`#SBATCH`,
    `#PBS`, `#$`) is substituted like code. A commented-out command has the
    same shape (`#module load foo`) and is scanned too, so write comments as
    `# ` with a space.
  - *Parfile* (`.par`): a `#` outside a `"…"` string, to the end of the line.
    Inside a multi-line string such as an `ActiveThorns` list, a `#` on any
    line after the first is also a comment, exactly as Cactus reads it.
  - *Optionlist* (the rendered native file): a `#` anywhere, to the end of
    the line, since Cactus strips it before reading the line.
  - `[paths]` values and universe `wrapper-argv` words have no comments;
    every character is scanned.

Two **computed** token families read values that are not variables. Each has a
required form, two optional forms and a drop-line form:

| Token | Expands to |
|---|---|
| `@ENV(NAME)@` | environment variable `NAME`; **error** if unset or empty |
| `@ENV-OPTIONAL(NAME)@` | `NAME`, or the empty string if unset or empty |
| `@ENV-OPTIONAL(NAME, default)@` | `NAME`, or `default` if unset or empty |
| `@KNOB(name)@` | the knob `name`; **error** if unset or empty |
| `@KNOB-OPTIONAL(name)@` | the knob, or the empty string |
| `@KNOB-OPTIONAL(name, default)@` | the knob, or `default` |
| `@ENV-OR-DROP-LINE(NAME)@` | `NAME`; if unset or empty, the **whole line** is removed |
| `@KNOB-OR-DROP-LINE(name)@` | the knob; if unset or empty, the **whole line** is removed |

Environment variable names are `UPPER_SNAKE`; knob names are kebab-case
(lowercase letters, digits after the first character, dashes inside). The
required and drop-line forms take no default — that would defeat them — and
blanks around the pieces are fine.

**Drop-line tokens** are for a line that must not go out with an empty value.
A scheduler reads `#SBATCH -A ` with nothing after it as "the account is the
next directive", so a machine where an account is optional writes:

```bash
#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@
```

With an allocation set (`cactup knob allocation ACCOUNT`, or `-a ACCOUNT` for
one command) the line reads `#SBATCH -A ACCOUNT`; with none, it is not there at
all. A machine that requires an account writes `@KNOB(allocation)@` instead,
and a submit with none refuses before anything is queued.

Any variable has a drop-line form as well, `@VAR-OR-DROP-LINE(NAME)@`. It drops
its line when the value is an empty string, the number `0` or false, so the
usual conditional directives need no Python:

```bash
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --gpus-per-task=@VAR-OR-DROP-LINE(GPUS_PER_TASK)@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
```

The dependency line goes when there is no job to chain to (the first
segment of a chain), the GPU line when the job uses none, and the mail line
when no address is set (both options share the line, so they go together).
`VAR` has no other form: `@NAME@` is already the required one, and a
variable always has a value.

The `mail-type` knob has no default of its own, since its words are the
scheduler's (`ALL` or `END,FAIL` for Slurm, `abe` for PBS): a script names
its scheduler's default with `@KNOB-OPTIONAL(mail-type, ALL)@`.

The rules, for every drop-line token:

- If a line has several drop-line tokens and any of them is empty, the line
  goes. The other tokens on it are still checked (an unknown `@NAME@` is
  still an error).
- A drop-line token in a comment does nothing, like any token there.
- They work in `.sh` scripts, optionlists and parfiles. They are an error in
  a single command (the `[scheduler]` commands, `[build].make`, a universe
  `wrapper`), where dropping the line would leave no command at all, and in
  `[paths]` values and `wrapper-argv` words, which have no lines.
- They are an error on a line that runs on into the next, or on a line that
  continues one. In a shell script that is a line ending in a backslash, a
  line ending inside a quoted string, a line ending in `|`, `&&` or `||`,
  and a line that opens a heredoc (a heredoc's body lines may go). In an
  optionlist it is a line ending in a backslash; in a parfile, a `"…"`
  string spanning lines. Dropping half a command breaks the rest, so give
  the token a line of its own.
- A value in the middle of a line, such as `srun -A` inside a quoted command,
  can't use one. Use a shell expansion there instead:
  `alloc='@KNOB-OPTIONAL(allocation)@'`, then `${alloc:+-A "$alloc"}`.

`@KNOB-OR-DROP-LINE(…)@` and `@ENV-OR-DROP-LINE(…)@` need MDB generation 5
or later, `@VAR-OR-DROP-LINE(NAME)@` generation 6 or later.

The **default value** is written one of three ways:

```
@ENV-OPTIONAL(SCRATCH, "/tmp/scratch dir")@     double-quoted
@ENV-OPTIONAL(SCRATCH, '/tmp/scratch dir')@     single-quoted
@ENV-OPTIONAL(NTHREADS, 4)@                     bare: letters and digits only
```

Quotes are not part of the output. Inside quotes, `\"`, `\'` and `\\` stand
for the quote or backslash itself; any other backslash is kept literally. A
bare default may contain nothing but ASCII letters and digits — a space, `/`,
`_` or `.` in one is an error that tells you to quote it — and an empty
default must be spelled `""`.

**Where the value comes from.** `@ENV(…)@` reads the environment of the
process doing the substitution. Scripts and optionlists are rendered when
the command runs, on the login node for a queued job; a run script is
rendered then too, at submit, and kept for the job. A parfile is rendered
where the run starts, on the compute node. So a run script reads the job's
own environment (`SLURM_NODELIST`, `PBS_NODEFILE`) through the shell, as
`${SLURM_NODELIST}`, never through `@ENV(…)@`. `@KNOB(…)@` reads
the knobs as they were when the command ran — stored knobs, their derived
defaults, and any `-K NAME=VALUE` overlay — and that snapshot is frozen into
the restart/build/test metadata, so a compute-node run sees the same values
without touching cactup's database. Knobs are available in scripts,
optionlists and parfiles, not in `meta.toml` `[paths]` (which resolve before
any knob context exists). See [Running Simulations](../users/running-simulations.html#knobs)
for standard vs. custom knobs and `-K`.

### Variable reference

`@CACTUP@`, which every re-invocation line above uses, is the absolute path of
the exact cactup build that rendered the script — the versioned file
`~/.cactup/bin/cactup-<build>`, not the `~/.cactup/bin/cactup` link on the
user's `PATH`. A job therefore runs the build that it was submitted with, even if
cactup updates itself while the job is queued (see
[Updating cactup](../users/updating.html#where-builds-live-and-why-jobs-are-safe)).
Always call cactup through `@CACTUP@` in scripts, never by a bare `cactup`.

{{cactup:template-vars}}

MDB generation 6 removed four variables, each of which only copied a knob:
`ALLOCATION`, `EMAIL`, `MAIL` and `MAIL_TYPE`. Read `@KNOB(allocation)@`,
`@KNOB(mail)@` and `@KNOB(mail-type)@` instead, in the form that fits
(`-OPTIONAL`, `-OR-DROP-LINE`), or `knob("…", default)` in a `.py` script.
`@USER@` is now always the login name of whoever runs cactup.

### Examples of variable expansion

Given:
- `job_name = "mysim"`
- `nodes = 4`
- `cpus_per_task = 2`
- `universe = "et-sif"`

These expansions occur:

```bash
#SBATCH --job-name=@JOB_NAME@              →  #SBATCH --job-name=mysim
#SBATCH --nodes=@NODES@                    →  #SBATCH --nodes=4
#SBATCH --cpus-per-task=@CPUS_PER_TASK@    →  #SBATCH --cpus-per-task=2
mpirun -np @TASKS@ @EXECUTABLE@ @PARFILE@  →  mpirun -np 8 /path/to/cactus_sim /path/to/sim.par
```

> **Note:** there is no `@UNIVERSE_WRAPPER@` token. When a config's build/run
> universe declares a wrapper, cactup wraps the *entire* command that your script
> runs (see [Universes](meta-toml.html#universes)) — the script itself just
> invokes `@EXECUTABLE@` and cactup applies the wrapper around it.

## Several scripts per kind

A machine can have several submit and run scripts. Each is a separate file in `submitscripts/` or `runscripts/`:

```
submitscripts/
  default.sh    # Normal simulation submission
  test.sh       # Used by `cactup test submit`
runscripts/
  default.sh    # Normal simulation run
  test.sh       # Used by `cactup test run`
```

Route them in meta.toml. Each key names a script file, and its entry lists the
queues that it serves:

```toml
[submitscripts]
"default" = { queues = ["cpu", "gpu"] }
"test" = { queues = ["cpu", "gpu"], test = true }

[runscripts]
"default" = { queues = ["cpu", "gpu"] }
"test" = { queues = ["cpu", "gpu"], test = true }
```

Users never pick a script for a simulation: cactup routes by the chosen queue
(and the config's build universe, below). A script serves exactly the queues
that it lists, with no fallback, so the normal submit scripts must list every
queue in `[queues.*]`, and so must the normal run scripts; cactup checks that
when it loads the machine.

### Test scripts

The `test = true` flag marks a script for `cactup test run` and `cactup test submit`. Tests route among the test-marked scripts only, and the two sets never mix: a normal simulation never gets a test script, and a testsuite never gets a normal one, which could not run it. Test scripts need not cover every queue. A queue that no test script lists simply cannot run the testsuite, and choosing it is an error naming the queues that can. Test runs typically use fewer nodes and tasks (e.g., single node, 2 MPI ranks). Nothing picks a test script by name: make sure every queue that should run testsuites is listed by a test submit script and a test run script (one script may serve several queues).

Example test-specific script:

```bash
#!/bin/bash
# runscripts/test.sh — optimized for quick test validation

#SBATCH --job-name=test-@CONFIGURATION@
#SBATCH --nodes=1
#SBATCH --ntasks=2           # Small test, low task count
#SBATCH --time=00:30:00       # 30 minutes for tests

cd @RUNDIR@-active

srun @EXECUTABLE@ @PARFILE@
```

## Scripts for different build universes

If your machine supports both native and Singularity builds, you may need **different run/submit scripts** for each:

```
runscripts/
  native.sh      # Native build (no container)
  singularity.sh # Singularity-wrapped run
```

In meta.toml, associate scripts with build universes:

```toml
[runscripts]
"native" = { queues = ["cpu"], build-universes = ["host"] }
"singularity" = { queues = ["cpu"], build-universes = ["et-sif"] }
```

Then cactup automatically selects the right script based on the config's build universe.

The `build-universes` key gates purely on the universe that a config was **built**
in (never the universe that you run or submit in). An omitted key means "compatible
with every build universe"; an explicitly empty list is a validation error.

### Gating queues by build universe

Queues accept the same `build-universes` key, so a machine that unifies several
upstream clusters behind one set of scheduler queues can restrict a queue to the
configs whose build universe it actually serves:

```toml
[queues.gpu]
gpu = true
build-universes = ["host"]      # only native (host-built) configs

[queues.gpu-container]
gpu = true
name = "gpu"                    # same real partition
build-universes = ["et-sif"]    # only Singularity-built configs
```

When `-q` is omitted, cactup's default-queue pick is restricted to the queues
compatible with the config's build universe; naming an incompatible queue
explicitly is a hard error (there is no `--force-queue` escape, since the gate
is structural like script routing). This gate applies to simulations and tests;
a `cactup build submit` job may compile on any of the machine's queues.

## Shell vs Python scripts

A script file is either shell (`.sh`) or Python (`.py`), and the two use
**different calling conventions**:

```
submitscripts/
  default.sh    # @VAR@-substituted, then env-setup auto-prepended after the header
  advanced.py   # run with python3; variables arrive as globals; STDOUT is the script
```

### Shell (`.sh`)

cactup substitutes every `@NAME@` token in the file, auto-prepends the phase's
env-setup (after the shebang for runscripts, after the leading `#`-directive
block for submitscripts), and that expanded text *is* the script.

### Python (`.py`)

Reach for Python when the script must compute something: a count from two
variables, a value chosen by queue, a refusal for a layout the site rejects.
A line that is there only when a variable or knob is set needs no Python; a
`.sh` script writes it with `@VAR-OR-DROP-LINE(NAME)@` or
`@KNOB-OR-DROP-LINE(name)@`.

`.py` scripts are **not** `@VAR@`-substituted. cactup runs the file with
`python3`, handing it the variable set as JSON on stdin; a prelude binds every
variable as a **module global in canonical string form** (named exactly like the
tokens — `JOB_NAME`, `NODES`, `TASKS`, uppercase), plus a `typed` dict carrying
native ints/bools under the **same uppercase keys**, and a `knobs` dict holding
the knob snapshot. Whatever the script writes to **stdout** becomes the produced
script — you don't open or write files yourself, and you own where env-setup
goes.

```python
import sys

# Variables are already globals (strings); `typed` has native ints/bools.
lines = [
    "#!/bin/bash",
    f"#SBATCH --job-name={JOB_NAME}",
    f"#SBATCH --nodes={NODES}",
    f"#SBATCH --ntasks={typed['TASKS']}",   # an int, not a string
    f"#SBATCH --account={knob('allocation')}",  # like @KNOB(allocation)@
    ENV_SETUP,                               # the resolved env-setup block
    f"srun {EXECUTABLE} {PARFILE}",
]
sys.stdout.write("\n".join(lines) + "\n")    # stdout is the generated script
```

`knob(name)` is the Python counterpart of `@KNOB(name)@`: an unset or empty
knob refuses the run with the same message that cactup would print for the token.
`knob(name, default)` mirrors `@KNOB-OPTIONAL(name, default)@`, and the raw
`knobs` dict is there when you want `in`/`.get()`. Environment variables are
plain `os.environ`, read where the script is rendered (see "Where the value
comes from" above): a `.py` run script that needs the job's environment
writes a shell expansion into the script that it prints. The same
conventions hold for a `.py` **parfile**.

An account directive never goes out empty: `#SBATCH -A ` with nothing after it
makes sbatch read the next directive as the account. Read the allocation from
the `allocation` knob: `-a ACCOUNT` sets it for one command, and it already
holds a simulation's own value where there is one. In a `.sh` script, where
the site does not require an account:

```bash
#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@
```

and where it does, `#SBATCH -A @KNOB(allocation)@`, which refuses the submit
when none is set and says to pass `-a` or set the knob. In a `.py` script:

```python
allocation = knob("allocation", "")
if allocation:
    lines.append(f"#SBATCH -A {allocation}")
```

or, where the site rejects a job without one, a refusal that names both ways
to give it:

```python
allocation = knob("allocation", "")
if not allocation:
    raise CactupError(
        f"{MACHINE} needs an allocation: pass -a ACCOUNT, or set it once with "
        "`cactup knob allocation ACCOUNT`"
    )
lines.append(f"#SBATCH -A {allocation}")
```

Python is useful for complex script generation, but shell is simpler for most machines.

#### Refusing a request

Some clusters have rules that cactup cannot know about — a partition that only grants
GPUs in certain multiples, a combination of directives that the scheduler silently
mangles. When the variables that you were handed describe a job that your machine cannot
actually run, `raise CactupError(...)`:

```python
gpus = typed['GPUS_PER_NODE']
if gpus > gres:
    raise CactupError(
        f"this layout binds {gpus} GPUs per node but {QUEUE} only reserves {gres}.\n"
        f"Raise --cpus, or drop to --tpn 1."
    )
```

cactup prints your message and stops. Nothing is submitted, and no restart
directory is left behind:

```
$ cactup sim submit mysim -c 16 --tpn 2
error: this layout binds 2 GPUs per node but gpu2 only reserves 1.
Raise --cpus, or drop to --tpn 1. (/path/to/submitscripts/default.py)
```

Write the message for the person who typed the command: say which flag to
change, not just which invariant broke. Multi-line messages are preserved.

`CactupError` is for *policy* — a request that is legitimately impossible here.
Any other exception is treated as a bug in your script and reported with its
full traceback, so a typo stays debuggable instead of looking like a site rule.

## Environment setup: @ENV_SETUP@

The `@ENV_SETUP@` variable expands to shell commands that set up the environment of the script's phase: the submit environment in a submit or build-submit script (in the submit universe, never the build universe that a build's `make` runs in), the run environment in a run script:

```bash
export PATH="/opt/bin:$PATH"
module load gcc
export LD_LIBRARY_PATH="/opt/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
```

This comes from the machine's `[environment]` section in meta.toml, with optional overrides from `[universes.*]`: `env-setup`, then the phase's own `submit-env-setup` or `run-env-setup`. When the machine has provisioning steps (`provision`, then `submit-provision` or `run-provision`; see [meta.toml](meta-toml.html#provisioning)), they follow the setup, each in a subshell of its own:

```bash
# run-provision, in a subshell: what it sets stays there; a failure stops this script
(
set -e
mkdir -p "$HOME/.cache/mytool"
:
)
case $? in 0) ;; *) exit $? ;; esac
```

Where the block goes depends on the script's kind:

- **A `.sh` script gets it at its top, from cactup, and must not write `@ENV_SETUP@` itself.** cactup puts the block into every generated `.sh` script: a run script right after its first line when that is a `#!` line (at its very top otherwise), a submit or build-submit script after its leading run of comment and blank lines (the `#!` line and the `#SBATCH`/`#PBS` directives), so the directives stay first. A `.sh` script that also writes `@ENV_SETUP@` runs the setup, and the provisioning steps, twice.
- **A `.py` script places it itself.** cactup adds nothing to what a `.py` script prints; print `ENV_SETUP` where the setup belongs, usually right after the directives. A `.py` script that prints it provisions with no change.

## Output and stdout: @STDOUT_FILE@, @STDERR_FILE@

These variables are the paths where scheduler output goes:

```bash
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
```

On workstations with no batch system, these default to:

```bash
@STDOUT_FILE@  →  @RUNDIR@/@SIMULATION_NAME@.out
@STDERR_FILE@  →  @RUNDIR@/@SIMULATION_NAME@.err
```

`-o FILE` and `-e FILE` of `sim submit` and `test submit` name other files. A run
in the foreground (`sim run`, `test run`) always writes the default ones.

## Checkpoint handling: @CHECKPOINT_WALLTIME@

For long simulations that chain across multiple jobs, the checkpoint walltime tells Cactus when to stop and write a checkpoint:

```bash
#SBATCH --time=@WALLTIME@                            # Hard job limit
@EXECUTABLE@ @PARFILE@ --walltime @CHECKPOINT_WALLTIME_HOURS@   # Stop & checkpoint before the hard limit
```

`@CHECKPOINT_WALLTIME@` is the deadline in canonical `HH:MM:SS` form; the
companion tokens `@CHECKPOINT_WALLTIME_HOURS@` and
`@CHECKPOINT_WALLTIME_SECONDS@` give the same deadline as a number, for whatever
form your Cactus invocation expects. Pass it so the run stops gracefully before
the hard wall-clock limit.

The checkpoint deadline is the hard walltime minus a buffer, set per-submission
with `--checkpt-buffer` (default: `max(walltime/24, 10 min)`).

## Debugging scripts

To see the expanded script without running it, use `--trace`:

```sh
cactup --trace sim submit mysim mysim.par -n 4 -w 1:00:00
```

The `--trace` flag prints every command that cactup runs, including the script content.

## Writing a minimal submit script

Here's a minimal SLURM submit script that handles most use cases:

```bash
#!/bin/bash

#SBATCH --job-name=@JOB_NAME@
#SBATCH --nodes=@NODES@
#SBATCH --ntasks=@TASKS@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --time=@WALLTIME@
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
#SBATCH --partition=@QUEUE@

cd @RUNDIR@-active

srun @EXECUTABLE@ @PARFILE@
```

And a minimal run script:

```bash
#!/bin/bash

set -e

cd @RUNDIR@-active

@EXECUTABLE@ @PARFILE@
```

## Script validation

Test your scripts with a small test run:

```sh
cactup build testconfig
cactup test run --config testconfig -n 1
```

If the script has errors, cactup will show them.

## Common patterns

### SLURM with GPU

`@GPU@` is 1 on a GPU run and 0 otherwise. `@GPUS_PER_TASK@` is the GPUs given
to each rank, and `@GPUS_PER_NODE@` the GPUs used on each node
(`TASKS_PER_NODE × GPUS_PER_TASK`), 0 on a CPU run, so its drop-line form
leaves the line out there:

```bash
#SBATCH --gres=gpu:@VAR-OR-DROP-LINE(GPUS_PER_NODE)@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
```

`@CPUS@` and `@CPUS_PER_NODE@` are the same products for cores, for a site
that counts one SLURM task per core (`-n @CPUS@`). When `--tasks` does not
divide evenly over the nodes, `@TASKS_PER_NODE@` is the count on the busiest
node, and so are both `_PER_NODE` products: ask for the whole job with `@CPUS@`
or `@GPUS@`, never `NODES × CPUS_PER_NODE`. When the tasks fall short of an
explicit `--tpn`, or outnumber the slots on one host, the per-node values are
off too. On any such layout, cactup warns
about every script and parfile that reads `@TASKS_PER_NODE@`,
`@CPUS_PER_NODE@` or `@GPUS_PER_NODE@`. For a `.py` script, it goes by the
names spelled in the code. A directive line cannot
compute anything, since the scheduler reads it and not a shell; a run script
can, when the job runs: `$(( @NODES@ * @MAX_CPUS_PER_NODE@ ))`.

### PBS/Torque

```bash
#PBS -N @JOB_NAME@
#PBS -l nodes=@NODES@:ppn=@TASKS_PER_NODE@
#PBS -l walltime=@WALLTIME@
```

### Running under a container

Your script does **not** wrap the executable in `singularity`/`apptainer`
itself. Declare a `[universes.*]` entry with a `wrapper-argv` (or `wrapper`) in
meta.toml and point the build/run at it; cactup wraps the whole command that your
script runs. The script stays container-agnostic:

```bash
srun @EXECUTABLE@ @PARFILE@
```

## Next steps

- [meta.toml Reference](meta-toml.html) — route scripts to queues
- [Machine Discovery](machine-discovery.html) — auto-detect machines
- [Porting a Cluster](porting-a-cluster.html) — complete example
