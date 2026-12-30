+++
title = "Porting a Cluster"
description = "Complete walkthrough: add your HPC cluster to cactup"
+++

# Porting a Cluster to cactup

This is a complete, hands-on guide to adding your HPC cluster to cactup. We'll walk through creating a machine definition step-by-step using a concrete example.

## Prerequisites

- cactup installed on your cluster
- Access to the cluster's build system (compilers, MPI, modules, etc.)
- Administrator or power-user knowledge of your batch scheduler (SLURM, PBS, etc.)
- A test installation on the cluster (for validation)

## Step 1: Create the machine definition

Start with an existing machine as a template. If your cluster is similar to `mike2.hpc.lsu.edu`, use it as the base:

```sh
cactup machine create myclu --from-existing mike2 --no-prompt
```

If you're starting from scratch, let `machine create` work out what kind
of machine this is:

```sh
cactup machine create myclu --no-prompt
```

It starts from `generic` and fills in the parts for the *kinds* of machine
that it finds here: `slurm` where `sinfo` answers, and `cuda` where
partitions (or, without Slurm, this host) have NVIDIA GPUs. It says what
it inferred. Name the kinds with `--kind` to choose them yourself:

```sh
cactup machine create myclu --kind slurm --no-prompt
cactup machine create myclu --kind slurm,cpu --no-prompt
cactup machine create myclu --from-existing generic --no-prompt
```

The first one still infers whether to add `cuda`; the second one never
does. The last one copies `generic` as it is, whatever the host.

| Kind      | What it sets up |
|-----------|-----------------|
| `generic` | No batch system: jobs run on this host. |
| `slurm`   | Slurm's `sbatch`/`squeue`/`scancel`, and a queue for each partition that `sinfo` lists, with its node size, memory, GPUs and time limit. Its submit and run scripts serve every queue; `cactup build submit` compiles on a node of the default CPU partition; a bare `cactup build` still compiles where you run it, unless you set `[build] default-action = "submit"`. |
| `cpu`     | `generic`'s optionlist alone, as flavor `default`: a CPU build that runs on every queue. |
| `cuda`    | Two flavors: `cpu`, which is `generic`'s optionlist, and `cuda`, built with `nvcc` for the GPUs named in the partitions' GRES types or node features, or else found by `nvidia-smi`. |

Each kind sets either how jobs run (`generic` or `slurm`) or what the build
targets (`cpu` or `cuda`). Kinds that set different things combine: write
them with commas (`--kind slurm,cuda`), with spaces (`--kind "slurm cuda"`), or repeat
the flag. `generic` and `slurm` do not combine, nor do `cpu` and `cuda`. A
bare `--kind` lists the kinds.

The `cpu` flavor runs on every queue, the GPU partitions too; the `cuda`
flavor runs only on the partitions with NVIDIA GPUs. A partition whose GPUs
are AMD's or Intel's gets only `cpu`; one whose GPUs are not named is taken
for NVIDIA's, and `machine create` says so. Without `-q`, a sim of the
`cpu` flavor goes to the default partition, or to the first CPU partition
when the default one has GPUs; a sim of the `cuda` flavor goes to the default
partition when it has NVIDIA GPUs, and else to the first one that does (the
`default-queue` in each flavor's `[cactup.runs-on]`). Neither flavor is the
default, so every build names one: `--flavor cpu` or `--flavor cuda`. The
one exception is a machine whose every queue has NVIDIA GPUs (a GPU
workstation, or a cluster of NVIDIA partitions only): there `cuda` is the
default.

On a Slurm machine, a build compiles on one node and its binary runs on
others, so `-march=native` would name the wrong CPU. `machine create` puts
the oldest CPU of the nodes in its place, as named by their node features
in `sinfo` (`haswell`, `cascadelake`, `epyc`, `milan`, …) and by this host,
which runs a foreground build:

| Oldest CPU | Flags |
|---|---|
| AVX-512 (Skylake-SP, Cascade Lake, Ice Lake, Sapphire Rapids, Zen 4) | `-march=skylake-avx512 -mtune=generic` |
| AVX2 (Haswell to client Skylake, Zen 1 to 3) | `-march=haswell -mtune=generic` |
| SSE4.2 (Nehalem to Ivy Bridge) | `-march=nehalem -mtune=generic` |

These are the x86-64 levels v4, v3 and v2, spelled as CPU names because
gcc before 11 does not know `-march=x86-64-v3`. Where a partition's
features name no CPU, the flag goes, and `machine create` names the
partition: the build then runs on any x86-64 CPU. An Arm partition does
not lower the level of the others. On a workstation `-march=native` stays,
since the build and its runs share one CPU.

Where `sinfo` is not there (creating a machine for a cluster from your
laptop, with `--kind slurm`), the machine gets one queue that leaves the
partition to Slurm, and `machine create` says to list the partitions in
`meta.toml`. Where no GPU says what it is, the `cuda` flavor assumes
`sm_80` (an A100), and `machine create` says so. Check both against the
site's documentation either way: a kind fills in what can be found out, not
the modules, the MPI or the account rules of the site.

Or let cactup auto-detect your current machine and use it as a base:

```sh
cactup machine create myclu --from-existing --no-prompt
```

This creates `~/.cactup/machines/myclu/` with:

```
~/.cactup/machines/myclu/
  meta.toml
  optionlists/
    default.toml
  submitscripts/
    default.sh
    test.sh
  runscripts/
    default.sh
    test.sh
  buildsubmitscripts/
    default.sh
  hostname.regexp
```

(A clone of another cluster has whatever scripts that cluster has; the
`buildsubmitscripts/` directory above is `generic`'s.)

`generic`'s `buildsubmitscripts/default.sh` backgrounds a build on the
workstation that it was submitted from (`cactup build submit`); `generic` itself
sets `[build].default-action = "run"`, so a bare `cactup build` still compiles
in the foreground. On a cluster you either rewrite that script with your
scheduler's directives or delete it along with its `[buildsubmitscripts]`
table: it is optional, and only needed if your cluster forbids compiling on
the login node. Step 4 below covers when and how.

## Step 2: Edit meta.toml

Open `~/.cactup/machines/myclu/meta.toml` and update the machine identity:

```toml
[machine]
name = "My Cluster"
nickname = "myclu"
location = "Your Institution"
description = "Describe your cluster briefly"
status = "personal"
hostname = "login.myclu.edu"
```

### Paths section

Set the home directories for installations, simulations, and tests:

```toml
[paths]
install-home = "/home/@USER@"
simulation-home = "/scratch/@USER@/simulations"
test-home = "/scratch/@USER@/tests"
```

Replace paths to match your cluster's filesystem layout.

### Hardware section

Specify your cluster's hardware:

```toml
[hardware]
max-cpus-per-node = 128           # CPUs per compute node
memory = 262144                    # RAM per node in MB
```

Check your cluster's specs:

```sh
# SLURM example
sinfo -o "%n %c %m" | head -1  # CPUs and memory per node
```

To get node counts derived (`sim submit -T 256` asking for as many nodes as
256 tasks need), declare `max-cpus-per-node` per queue, under
`[queues.<name>]`. A machine that you create is an overlay, and its top-level
`[hardware]` value counts as detected: `machine create` may have copied it
from the host that it ran on, which on a cluster is a login node. A detected
value still sizes the default layout, but cactup derives no node count from
it: `sim submit -T 256` stays on one node unless you give `-n` or `-t`.

### Build section

Set the default parallel make jobs:

```toml
[build]
make = "make -j@MAKEJOBS@"
make-jobs = 128
```

### Scheduler section

This is the most cluster-specific part. Configure commands for your batch system.

#### SLURM example:

```toml
[scheduler]
submit = "sbatch @SCRIPTFILE@"
allocation-env = "SLURM_JOB_ID"
get-status = "squeue -j @JOB_ID@"
stop = "scancel @JOB_ID@"
submit-pattern = "Submitted batch job ([0-9]+)"
status-pattern = "@JOB_ID@ "
queued-pattern = " PD "
running-pattern = " R "
holding-pattern = '\(JobHeldUser\)'
exec-host = "hostname -s"
exec-host-pattern = '(\S+)'
max-walltime = "24:00:00"
```

> **Note:** `allocation` is **not** a `[scheduler]` key — the account to charge
> is a per-user *knob* (`cactup knob allocation my_project`), not part of the
> machine definition. Writing it here is an error, not a no-op: every
> `meta.toml` table rejects keys that cactup does not know, naming the offender and
> listing the accepted spellings. That is deliberate — a typo like
> `max-cpu-per-node` should fail loudly rather than silently do nothing. Keep a
> value that cactup has no key for in a `#` comment.

Test each pattern against real scheduler output:

```sh
# Test submit-pattern
sbatch test.sh
# Output: "Submitted batch job 12345"
# Pattern should extract: 12345

# Test status-pattern
squeue -j 12345
# Output: "12345 default myuser  R   0:10   1 node001"
# Pattern "@JOB_ID@ " should match "12345 "

# Test running-pattern
echo " R   0:10"
# Pattern " R " should match
```

#### PBS/Torque example:

```toml
[scheduler]
submit = "qsub @SCRIPTFILE@"
allocation-env = "PBS_JOBID"
get-status = "qstat @JOB_ID@"
stop = "qdel @JOB_ID@"
submit-pattern = "([0-9.]+)"
status-pattern = "@JOB_ID@"
queued-pattern = " Q "
running-pattern = " R "
holding-pattern = " H "
exec-host = "hostname -s"
exec-host-pattern = '(\S+)'
max-walltime = "24:00:00"
```

### Environment section

Set up the build environment (modules, paths, etc.):

```toml
[environment]
env-setup = """
module load gcc
module load openmpi
export PATH="/opt/bin:$PATH"
export LD_LIBRARY_PATH="/opt/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
"""
```

### Queues section

Define the scheduler queues/partitions available on your cluster:

```toml
[queues.default]
gpu = false
default = true
max-walltime = "24:00:00"

[queues.gpu]
gpu = true
max-walltime = "12:00:00"

[queues.long]
gpu = false
max-walltime = "72:00:00"
```

Get queue info:

```sh
# SLURM example
sinfo -o "%P %l %D" | head -5
```

### Script routes

Tell cactup which submit and run script serves each queue. Each key names a
script file (`submitscripts/default.sh`, `runscripts/test.sh`, ...):

```toml
[submitscripts]
"default" = { queues = ["default", "gpu"] }
"test" = { queues = ["default"], test = true }

[runscripts]
"default" = { queues = ["default", "gpu"] }
"test" = { queues = ["default"], test = true }
```

Optionlists need no table here: every `*.toml` file that you put in `optionlists/`
(next step) is one of the machine's flavors.

## Step 3: Create optionlists

An optionlist is a `[cactup]` header (cactup-only metadata) plus an `[options]`
table of raw Cactus `NAME = value` pairs — the same names that you'd put in a
hand-written Einstein Toolkit `.cfg` optionlist. Values are strings, booleans, or
integers (floats are rejected); `VERSION` is required and is always emitted
first. See [Optionlists](optionlists.html) for the full reference.

Edit `optionlists/default.toml` with your cluster's compilers and flags:

```toml
[cactup]
default = true
description = "Default build on myclu"

[cactup.runs-on]
queues = ["default", "long"]     # where the binary may run; omit for any queue

[options]
VERSION = "2024-06-01"

CPP = "cpp"
CC  = "gcc"
CXX = "g++"
FPP = "cpp"
F90 = "gfortran"

CFLAGS   = "-g -std=gnu99"
CXXFLAGS = "-g -std=gnu++17"
F90FLAGS = "-g -fcray-pointer -ffixed-line-length-none"

OPTIMISE           = "yes"
C_OPTIMISE_FLAGS   = "-O2 -march=native"
CXX_OPTIMISE_FLAGS = "-O2 -march=native"
F90_OPTIMISE_FLAGS = "-O2 -march=native"

OPENMP = "yes"
MPI    = "MPICH"
```

If your cluster has CUDA, create `optionlists/cuda.toml` and mark its binary
`gpu = true` so its simulations only run on GPU queues:

```toml
[cactup]
description = "CUDA GPU build on myclu"

[cactup.runs-on]
queues = ["gpu"]
gpu = true

[options]
VERSION = "2024-06-01"

CC  = "gcc"
CXX = "g++"
F90 = "gfortran"

CUCC      = "nvcc"
CUCCFLAGS = "-std=c++17 -arch=sm_80"

OPTIMISE = "yes"
OPENMP   = "yes"
MPI      = "MPICH"
```

## Step 4: Update submit scripts

Edit `submitscripts/default.sh`. Here's a complete SLURM example:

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
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@

# Set up checkpoint walltime
export CHECKPOINT_WALLTIME=@CHECKPOINT_WALLTIME@

cd @RUNDIR@-active

srun @EXECUTABLE@ @PARFILE@
```

The last two directives are there only when they have a value: the
dependency on the previous job of a chain (a variable of this submit), and
the mail options when the user has an address (the `mail` knob). A
`-OR-DROP-LINE` token removes its whole line when its value is empty (see
[drop-line tokens](scripts-and-variables.html#substitution-rules)), so a
conditional directive needs no Python. The mail type is the user's choice
too, with Slurm's `ALL` when they have made none.

The script does not write the environment setup: cactup puts the machine's
setup (and any provisioning steps) into every `.sh` submit and run script
itself, after the directives, so writing `@ENV_SETUP@` as well would run it
twice. Only a `.py` script prints `ENV_SETUP` itself (see
[Scripts & Variables](scripts-and-variables.html#environment-setup-env_setup)).

If your cluster uses modules or special configurations, adjust accordingly.

For GPU jobs, you may need:

```bash
#SBATCH --gres=gpu:@VAR-OR-DROP-LINE(GPUS_PER_NODE)@  # GPUs used on each node; no line on a CPU run
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
```

Create `submitscripts/test.sh` for test submissions (smaller, faster):

```bash
#!/bin/bash

#SBATCH --job-name=test-@CONFIGURATION@
#SBATCH --nodes=1
#SBATCH --ntasks=2
#SBATCH --time=00:30:00
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
#SBATCH --partition=@QUEUE@

cd @RUNDIR@-active

srun @EXECUTABLE@ @PARFILE@
```

### Build submit scripts: does your cluster need one?

Most clusters let you compile on the login node, and don't need anything
here: delete the `buildsubmitscripts/` directory and the `[buildsubmitscripts]`
table that a clone of `generic` came with, and skip the rest of this subsection.
Some clusters (often GPU clusters with
a strict login-node policy) forbid it, the same way they'd forbid running a
simulation there. If yours is one of them, keep (or add) a fourth script
directory alongside the three above:

```
~/.cactup/machines/myclu/
  buildsubmitscripts/
    default.sh
```

It's routed in meta.toml exactly like `[submitscripts]`/`[runscripts]`, in
its own table:

```toml
[buildsubmitscripts]
"default" = { queues = ["default", "gpu"] }
```

The queue that a build job lands on only decides where `make` runs, so any queue
may build any flavor: the CUDA flavor can compile on `default`, and the CPU
flavor on `gpu`. Neither the flavor's `[cactup.runs-on]` nor a queue's
`build-universes` is checked for a build job.

And in `[build]`, tell cactup an unqualified `cactup build` should go to the
queue rather than trying (and failing) to compile on the login node (a clone
of `generic` says `default-action = "run"`; change it):

```toml
[build]
default-action = "submit"
queue          = "default"    # the build job's own queue/walltime/shape —
walltime       = "2:00:00"    # all optional, and independent of a run's
nodes          = 1
tasks          = 1
cpus-per-task  = 32
```

The script itself is structurally identical to `submitscripts/default.sh` —
same `#SBATCH` directives — except the final line
re-invokes cactup to build instead of to run:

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

`@CONFIG_DIR@` and `@ATTEMPT_ID@` are the build analogs of the run
submitscript's `@SIMULATION_DIR@`/`@RESTART_ID@` (see
[Scripts & Variables](scripts-and-variables.html)): they let the compute node
locate exactly which build attempt to run without touching cactup's global
state on this machine at all. Don't hand-write these two — they come from
cactup itself when it generates the script, not from anything you configure.

If your cluster needs the same GPU-reservation logic that your run submitscript
has (see the qbd example in [Scripts & Variables](scripts-and-variables.html)),
write `buildsubmitscripts/default.py` instead of `.sh` — the calling
convention is identical to a `.py` submit script.

## Step 5: Update run scripts

Edit `runscripts/default.sh`:

```bash
#!/bin/bash

set -e

cd @RUNDIR@-active

if [ @RUNDEBUG@ -eq 0 ]; then
    @EXECUTABLE@ @PARFILE@
else
    @DEBUGGER@ --args @EXECUTABLE@ @PARFILE@   # launched with --debug
fi
```

Edit `runscripts/test.sh` for interactive test runs:

```bash
#!/bin/bash

set -e

cd @RUNDIR@-active

@EXECUTABLE@ @PARFILE@
```

## Step 6: Write hostname.regexp

Create `hostname.regexp` to auto-detect your machine. The whole file is one
regular expression; it claims a host when it matches the full hostname or its
short form:

```
^login\d+\.myclu\.edu$
```

If the hostname alone cannot identify the cluster, add a `discover.py`
instead of (or as well as) the regexp; it only runs when the regexp does not
match:

```python
import os

def is_machine(hostname):
    # Check hostname pattern AND filesystem marker
    if not hostname.startswith("compute"):
        return False
    return os.path.exists("/etc/myclu-marker")
```

## Step 7: Test the machine definition

Verify your machine is recognized:

```sh
cactup machine show myclu
```

This should show:

```
Machine: My Cluster
Nickname: myclu
CPUs per node: 128
Simulation home: /scratch/username/simulations
Test home: /scratch/username/tests
Queues: default (gpu=no), gpu (gpu=yes), long (gpu=no)
```

Test machine discovery:

```sh
cactup machine forget       # Clear cache
cactup machine show         # Should auto-detect myclu
cactup --hostname login3.myclu.edu machine show   # Try other hostnames
```

## Step 8: Test with a build and small simulation

Install a release on your cluster:

```sh
cactup install ET_2025_05_v0 --no-prompt
```

Build a test config:

```sh
cactup build testconfig --flavor default
```

Run the test suite:

```sh
cactup test run --config testconfig -n 1
```

If tests pass, try a small simulation:

```sh
cactup sim run testsim testsim.par --config testconfig -n 1
```

## Step 9: Test batch submission (if applicable)

If you added `buildsubmitscripts/` in Step 4, submit a build to the queue
first — it exercises the buildsubmitscript, the job-id parsing, and the
compute-node re-invocation before you've committed to a full run:

```sh
cactup build submit testconfig2 --follow
cactup build show testconfig2
```

`--follow` streams `make`'s output until the job finishes, so you'll see a
compile error immediately rather than having to go looking for it.

Submit a test to the queue:

```sh
cactup test submit --config testconfig -n 1 -w 1:00:00
```

Monitor:

```sh
cactup test show              # Status
cactup test log --follow      # Output
```

Submit a small simulation:

```sh
cactup sim submit testsim testsim.par -n 2 -w 1:00:00
```

## Step 10: Validate common operations

Test the key workflows:

```sh
# Build with different options
cactup build config1 --optimize
cactup build config2 --debug
cactup build config3 --flavor cuda

# Run simulations
cactup sim submit mysim mysim.par -n 4 -w 2:00:00 -q default
cactup sim submit mysim mysim.par -n 2 -w 1:00:00 -q gpu --gpu
cactup sim show mysim --long
cactup sim log mysim --follow

# Monitor
cactup sim list --long
cactup sim delete mysim
```

## Troubleshooting

### Machine not detected

Check what hostname cactup sees and whether your pattern claims it:

```sh
cactup -v machine show                       # warns about a regexp that failed to compile
cactup --hostname "$(hostname -f)" -v machine show
```

If you use a `discover.py`, `-v` also prints its traceback when it raises.
At the Python prompt:

```python
def is_machine(hostname):
    return hostname == "login.myclu.edu"

import socket
hostname = socket.getfqdn()
print(f"Current FQDN: {hostname}")
print(f"is_machine result: {is_machine(hostname)}")
```

Use `cactup --machine myclu` to force selection while debugging.

### Build fails

Check the environment setup:

```sh
cactup --trace build testconfig
```

This prints all commands. Look for missing modules or compiler errors.

### Scheduler commands don't work

Test patterns manually:

```sh
sbatch test.sh > /tmp/out.txt
cat /tmp/out.txt
# Compare output to submit-pattern in meta.toml
```

### Submit scripts fail

Check the generated script:

```sh
cactup --trace sim submit mysim mysim.par -n 1 -w 1:00:00
```

This shows the full script before submission. Run it manually to debug.

## Distributing your machine

Once your machine is working:

1. **Share with your team**: Copy `~/.cactup/machines/myclu/` to colleagues
2. **Merge to system MDB**: Submit your machine definition to the cactup project (GitHub), as a directory under `mdb/`. The `mdb-generation` key under `[cactup]` in its `meta.toml` only matters in your overlay (the system MDB's generation is `mdb/GENERATION`), so you can remove it from the copy that you submit
3. **Document**: Add a README or notes about your cluster setup

A new machine that uses only what existing machines already use merges as it
is. If it needs something new from cactup — a `meta.toml` key, a template
variable, a changed default — the published MDB would stop loading in cactup
builds that users already have, and the change must come with a **generation
bump**. See [MDB Generations](mdb-generations.html) for the rule and the
procedure.

## Next steps

- [Machine Discovery](machine-discovery.html) — refine your hostname.regexp
- [meta.toml Reference](meta-toml.html) — advanced configuration options
- [Scripts & Variables](scripts-and-variables.html) — customize submit/run scripts for special cases
