#!/usr/bin/env python3
"""Run the tutorial's notebooks headless, as an attendee would, and check them.

    tutorial/tests/run_all.py [--image IMAGE] [--out DIR] [--only 1,2] [--no-alone]

Each run starts a fresh tutorial container (hostname cactup-tutorial, on a
network with no route out) and executes notebooks in it with nbclient, as
the tutorial user, with CACTUP_TUTORIAL_STRICT=1: a cell whose command fails
unexpectedly (or a cell marked --expect-fail that succeeds) fails the run.

- In order: every notebook, one after another, in one container; then the
  editor-files check (below); then every notebook again, in the same
  container, since every cell must be safe to run again; then a full
  cactup-tutorial-reset from a notebook, catch-up in the same kernel, and a
  kernel started afterward.
- Alone: each notebook in a container of its own, relying on its catch-up
  cell for everything earlier notebooks would have done (in parallel).

For each notebook it checks that the outputs contain what they must
(EXPECT, or on the second pass RERUN), that none contains what must never
appear (NEVER), that no cell not marked --expect-fail printed an error on
the way (a cell's status is only its last command's), and, in order, that
catch-up had nothing to do (on the second pass, but for notebook 2
switching back to MyCactus, and notebook 3 removing what its first run made). The
executed notebooks are saved in --out.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# What each notebook's outputs must contain, in order of appearance.
EXPECT = {
    "01": [
        r"Hello from cactup-tutorial, as cactus",
        r"interrupted",
        r"cactup is installed",
        r"cactup +updated to \w+",
        r"ET_2026_05_v0 \(latest\)",
        r"Success! Installed release ET_2026_05_v0 into '/home/cactus/\.cactup/cacti/MyCactus",
        r"file:///opt/cactup-mirrors/",
        r"cactup-tutorial \(System MDB",
    ],
    "03": [
        r"Success! Installed custom thornlist",
        r"Switched to installation et-mp",
        r"Built config tutorial",
        r"\+CarpetX/TestReal4",
        r"flesh: SKIP: remote URL",
        r"origin now points at https://github.com/max-morris/Cactus.git",
        r"now on a different commit",
        r"Rebuilding config tutorial from scratch: the Cactus flesh changed",
        r"Built config tutorial",
        r"TestReal4\[state4\]: PASS",
        r"Switched to installation MyCactus",
    ],
    "04a": [
        r"Success! Installed custom thornlist '/opt/cactup-tutorial/thornlists/carpetx.th'",
        r"Success! Installed release master",
        r"- carpetx \(custom thornlist",
        r"Switched to installation carpetx",
        r"et-master\n  release: +master",
        r"Switched to installation MyCactus",
        r"Deleted installation carpetx",
    ],
    "04b": [
        r"gpu \[gpu\]",
        r"Success! Installed custom thornlist '/opt/cactup-tutorial/thornlists/tutorial-gpu.th'",
        r"Built config tutorial-gpu",
        r"runs on: gpu +gpu: true",
        r"only compatible with queue\(s\) gpu",
        r"Simulation gpu-try was created\.",
        r"gpu +inact",
        r"Using simulation gpu-try\.\nIt has the same parfile and build, and it never started\.",
        r"Required partition not available",
        r"gpu-try\s+INACTIVE",
        r"Moved simulation gpu-try to",
        r"Built config tutorial-debug",
        r"flags: debug=true",
        r"Config tutorial-debug is now active",
        r"Config tutorial is now active",
        r"Deleted config tutorial-debug",
    ],
    "05": [
        r"Submitted shape-4x1 restart output-0000 as job",
        r"#SBATCH --ntasks=4\n#SBATCH --ntasks-per-node=4\n#SBATCH --cpus-per-task=1",
        r"#SBATCH --ntasks=2\n#SBATCH --ntasks-per-node=2\n#SBATCH --cpus-per-task=2",
        r"this machine is a single node, but this run asks for 2 nodes",
        r"shape-4x1\.out:MPI initialized with 4 MPI processes",
        r"shape-4x1\.out:OMP initialized with 1 OMP threads",
        r"shape-2x2\.out:MPI initialized with 2 MPI processes",
        r"shape-2x2\.out:OMP initialized with 2 OMP threads",
        r"Moved simulation shape-2n to",
        r"universes: taskset",
        r"Built config tutorial-taskset",
        r"universe: taskset \(coerce-run-universe: true\)",
        r'name = "taskset"',
        r"CarpetX: locally edited since the build",
        r"Built config tutorial \(",
        r"INFO \(WaveToyX\): Hello from notebook 5: initial condition Gaussian",
        r"changed contents \(removing stale build state\): WaveToyX",
        r"INFO \(WaveToyX\): Hello from a parameter file: initial condition Gaussian",
        r"flesh: locally edited since the build",
        r"Edited in: +notebook 5",
        r"built with local edits, now reverted",
        r"the source tree matches what this config was built from",
        r"Moved simulation wave-taskset to",
    ],
    "06a": [
        r"- cactup-tutorial \(Cactup tutorial\) \[personal\] \(detected\)",
        r"\./hostname\.regexp",
        r"Created machine mylab at '/home/cactus/\.cactup/machines/mylab'",
        r"max-cpus-per-node = \d+",
        r"nickname: mylab",
        r"hardware: max-cpus-per-node=4 .*\n?.*memory=7372 MB",
        r"unknown field `max-cpu-per-node`",
        r"mdb-generation = 5",
        r"is MDB generation 6, and this cactup reads 5",
        r"config \"tutorial\" was built for machine \"cactup-tutorial\", not \"mylab\"",
        r"Submitted lab1 restart output-0000 as job",
        r"state:\s+FINISHED",
        r"machine:\s+mylab",
        r"--machine=mylab --restart-id=0",
        r"Moved simulation lab1 to",
    ],
    "06b": [
        r"long  max-walltime 01:00:00",
        r"only compatible with queue\(s\) debug, short, batch \(not \"long\"\)",
        r"queue = \"long\"\nQUEUE = \"batch\"",
        r"submitscripts: default \(debug, short, batch, gpu\), test \(debug, short, batch, gpu\) \[test\], long",
        r"#SBATCH --comment=long-queue",
        r"the long queue is for multithreaded runs, but this one asks for 1 thread per task",
        r"Lab note: set for one command",
        r"(Created custom knob|Set) lab-note = kept by cactup",
        r"Lab note: kept by cactup",
        r"Deleted custom knob lab-note",
        r"- small\n\s+The CPU build without Cottonmouth, for the short and long queues\n\s+runs on queues: short, long",
        r"disabled thorns: Cottonmouth/CottonmouthZ4c4m, Cottonmouth/CottonmouthLinearWaveID",
        r"universes: taskset, nice",
        r"LAB_UNIVERSE=nice\nLAB_WRAPPED=yes",
        r"Detected machine changed from cactup-tutorial to mylab",
        r"Detected machine changed from mylab to cactup-tutorial",
        r"Detected machine changed from cactup-tutorial to mylab",
        r"Detected machine changed from mylab to cactup-tutorial",
        r"Moved simulation u1 to",
        r"Deleted user-MDB machine mylab",
        r"cactup-tutorial \(System MDB",
    ],
    "07": [
        r"> CactusUtils/TerminationTrigger",
        r"> ExternalLibraries/HDF5",
        r"> ExternalLibraries/Silo",
        r"Built config tutorial-ckpt",
        r"(Over)?[Ww]rote ~/wave_ckpt.par",
        r"submitting 8 chained jobs",
        r"Submitted chain restart output-0001 as job \d+ \(chained after job \d+\)",
        r"\(Dependency\)",
        r"output-0001: PRESUBMITTED",
        r"OutputGH: iteration",
        r"cactup: interrupted, stopping",
        r"output-0007 \(active\): FINISHED",
        r"run::compute-node run of output-0000",
        r"run::output-0000 finished",
        r"run::compute-node run of output-0001",
        # output-0000's checkpoint, and output-0001 recovering from that iteration.
        r"output-0000/chain\.out:INFO \(CarpetX\): Checkpointing before terminating at iteration (\d+),(?:[^\n]*\n){1,2}?output-0001/chain\.out:INFO \(CarpetX\): RecoverGH: iteration \1,",
        r"Checkpointing before terminating at iteration 9600",
        r"checkpoint\.chkpt\.it\d+\.silo",
        r"Requested graceful termination of output-0000",
        r"output-0000 stopped",
        r"Found termination signal in termination file",
        r"Checkpointing before terminating at iteration",
        r"CHECKPOINT_WALLTIME_SECONDS = 60",
        r"CACTUP = \"/home/cactus/\.cactup/bin/cactup-\w+\"",
        r"Moved simulation stopme to",
    ],
    "08": [
        r"(Over)?[Ww]rote ~/standing.par",
        r"@KNOB\(cells\)@: knob cells is unset or empty",
        r"Simulation standing-16 was created\.",
        r"Using simulation standing-16\.\nIt has the same parfile and build, and it never started\.",
        r"Cactus::cctk_run_title = \"standing-16: 16 cells, restart 0\"\nCarpetX::ncells_x = 16",
        r"# Generated for computed, restart 0, on 1 process\(es\)\.",
        r"Cactus::cctk_final_time = 1\.154701",
        r"CarpetX::ncells_x = 24",
        r"standing-64\s+FINISHED",
        r" 16³ cells: L2 error 9\.5\d\de-03 at t = 1\.000\n 32³ cells: L2 error 2\.3\d\de-03 at t = 1\.000\n 64³ cells: L2 error 5\.7\d\de-04 at t = 1\.000",
        r"ratios: 4\.\d\d, 4\.\d\d",
        r"Moved simulation computed to",
    ],
    "09": [
        r"Use `cactup test submit`, or run inside an interactive allocation",
        r"state:\s+DONE \(12 passed, 3 failed\)",
        r"openPMD is not enabled",
        r"test\.cc:52:3: err\s*or:",
        r"the build failed \(exit status: 2\)",
        r"state:\s+FAILED",
        r"\(latest\): FAILED",
        r"cactup: interrupted, stopping",
        r"build-script",
        r"make -j4 tutorial-utils",
        r"\+  constexpr int order = 3;",
        r"Built config tutorial \(",
        r"state:\s+DONE \(1 passed, 0 failed\)",
        r"local edits reverted: CarpetX",
        r"the source tree matches what this config was built from",
        r"Parameter \'WaveToyX::initial_conditon\' not found",
        r"run::output-0000 failed \(exit status: 1\)",
        r"Moved simulation typo to",
    ],
    "10": [
        r"bin\s+bitbucket-pipelines\.yml",
        r"anvil\.ini",
        r"nickname\s+= qbd",
        r"aliaspattern\s+= \^qbd",
        r"make\s+= srun -p gpu2",
        r"maxwalltime\s+= 72:00:00",
        r"qbd \(System MDB, '/home/cactus/\.cactup/mdb/[0-9a-f]{40}/qbd'\)",
        r"max-cpus-per-node=64 default-cpus-per-task=32",
        r"gpu2 \(default\) \[gpu\]",
        r"gpu4 \[gpu\].*default-cpus-per-task 16",
        r"workq\s+max-walltime \S+\s+default-cpus-per-task 8",
        r"buildsubmitscripts: gpu-partition \(gpu2, gpu4\), cpu-partition",
        r"hostname\.regexp",
        r"\^qbd\\d\+\(\\\.loni\\\.org\|\)\$",
        r'default-action = "submit"',
        r"cpus-per-task = 64",
        r"allocation \(unset\)",
        r"Unknown substitution variable @NUM_PROCS@ on line \d+",
        r"Submitted sf restart output-0000 as job \d+",
        r'Cactus::cctk_run_title = "sf: 2 processes, 2 threads each"',
        r"restart\.toml",
        r"Moved simulation sf to",
    ],
    "02": [
        r"Built config tutorial",
        r"status: complete",
        r"Submitted lw restart output-0000 as job \d+",
        r"state: +FINISHED",
        r"Done\.",
        r"cottonmouthz4c4m-hamcons\.tsv",
        r"21 snapshots of gt along x",
    ],
}

# The second pass, run again from the top: what must still show.
RERUN = {
    "01": [
        r"cactup +updated to \w+",
        r"file:///opt/cactup-mirrors/",
    ],
    "02": [
        r"is up to date|Built config tutorial",
        r"state: +FINISHED",
        r"21 snapshots of gt along x",
    ],
    # Catch-up removes what the first run made, so it runs as the first did.
    "03": EXPECT["03"],
    "04a": [
        r"Success! Installed custom thornlist '/opt/cactup-tutorial/thornlists/carpetx.th'",
        r"already exists",
        r"Deleted installation carpetx",
    ],
    "04b": [
        r"already exists",
        r"tutorial-gpu is up to date",
        r"Using simulation gpu-try\.\nIt has the same parfile and build, and it never started\.",
        r"Required partition not available",
        r"Moved simulation gpu-try to",
        r"Built config tutorial-debug",
    ],
    "05": [
        r"Submitted shape-4x1 restart output-0000 as job",
        r"#SBATCH --ntasks=4\n#SBATCH --ntasks-per-node=4\n#SBATCH --cpus-per-task=1",
        r"#SBATCH --ntasks=2\n#SBATCH --ntasks-per-node=2\n#SBATCH --cpus-per-task=2",
        r"this machine is a single node, but this run asks for 2 nodes",
        r"shape-4x1\.out:MPI initialized with 4 MPI processes",
        r"shape-4x1\.out:OMP initialized with 1 OMP threads",
        r"shape-2x2\.out:MPI initialized with 2 MPI processes",
        r"shape-2x2\.out:OMP initialized with 2 OMP threads",
        r"Moved simulation shape-2n to",
        r"universes: taskset",
        # Up to date, or restored from its bake: notebooks 5 and 9 put the files
        # they edit back with git, which gives them new mtimes, and cactup's
        # thorn stamps follow mtimes as make does.
        r"Config tutorial-taskset is up to date|Built config tutorial-taskset",
        r"universe: taskset \(coerce-run-universe: true\)",
        r'name = "taskset"',
        r"CarpetX: locally edited since the build",
        r"Built config tutorial \(",
        r"INFO \(WaveToyX\): Hello from notebook 5: initial condition Gaussian",
        r"changed contents \(removing stale build state\): WaveToyX",
        r"INFO \(WaveToyX\): Hello from a parameter file: initial condition Gaussian",
        r"flesh: locally edited since the build",
        r"Edited in: +notebook 5",
        r"built with local edits, now reverted",
        r"the source tree matches what this config was built from",
        r"Moved simulation wave-taskset to",
    ],
    "06a": [
        r"- cactup-tutorial \(Cactup tutorial\) \[personal\] \(detected\)",
        r"\./hostname\.regexp",
        r"Created machine mylab at '/home/cactus/\.cactup/machines/mylab'",
        r"max-cpus-per-node = \d+",
        r"nickname: mylab",
        r"hardware: max-cpus-per-node=4 .*\n?.*memory=7372 MB",
        r"unknown field `max-cpu-per-node`",
        r"mdb-generation = 5",
        r"is MDB generation 6, and this cactup reads 5",
        r"config \"tutorial\" was built for machine \"cactup-tutorial\", not \"mylab\"",
        r"Submitted lab1 restart output-0000 as job",
        r"state:\s+FINISHED",
        r"machine:\s+mylab",
        r"--machine=mylab --restart-id=0",
        r"Moved simulation lab1 to",
    ],
    "06b": [
        r"long  max-walltime 01:00:00",
        r"only compatible with queue\(s\) debug, short, batch \(not \"long\"\)",
        r"queue = \"long\"\nQUEUE = \"batch\"",
        r"submitscripts: default \(debug, short, batch, gpu\), test \(debug, short, batch, gpu\) \[test\], long",
        r"#SBATCH --comment=long-queue",
        r"the long queue is for multithreaded runs, but this one asks for 1 thread per task",
        r"Lab note: set for one command",
        r"(Created custom knob|Set) lab-note = kept by cactup",
        r"Lab note: kept by cactup",
        r"Deleted custom knob lab-note",
        r"- small\n\s+The CPU build without Cottonmouth, for the short and long queues\n\s+runs on queues: short, long",
        r"disabled thorns: Cottonmouth/CottonmouthZ4c4m, Cottonmouth/CottonmouthLinearWaveID",
        r"universes: taskset, nice",
        r"LAB_UNIVERSE=nice\nLAB_WRAPPED=yes",
        r"Detected machine changed from cactup-tutorial to mylab",
        r"Detected machine changed from mylab to cactup-tutorial",
        r"Detected machine changed from cactup-tutorial to mylab",
        r"Detected machine changed from mylab to cactup-tutorial",
        r"Moved simulation u1 to",
        r"Deleted user-MDB machine mylab",
        r"cactup-tutorial \(System MDB",
    ],
    "07": [
        r"> CactusUtils/TerminationTrigger",
        r"> ExternalLibraries/HDF5",
        r"> ExternalLibraries/Silo",
        # Up to date, or restored from its bake: notebooks 5 and 9 put the files
        # they edit back with git, which gives them new mtimes, and cactup's
        # thorn stamps follow mtimes as make does.
        r"Config tutorial-ckpt is up to date|Built config tutorial-ckpt",
        r"(Over)?[Ww]rote ~/wave_ckpt.par",
        r"submitting 8 chained jobs",
        r"Submitted chain restart output-0001 as job \d+ \(chained after job \d+\)",
        r"\(Dependency\)",
        r"output-0001: PRESUBMITTED",
        r"OutputGH: iteration",
        r"cactup: interrupted, stopping",
        r"output-0007 \(active\): FINISHED",
        r"run::compute-node run of output-0000",
        r"run::output-0000 finished",
        r"run::compute-node run of output-0001",
        # output-0000's checkpoint, and output-0001 recovering from that iteration.
        r"output-0000/chain\.out:INFO \(CarpetX\): Checkpointing before terminating at iteration (\d+),(?:[^\n]*\n){1,2}?output-0001/chain\.out:INFO \(CarpetX\): RecoverGH: iteration \1,",
        r"Checkpointing before terminating at iteration 9600",
        r"checkpoint\.chkpt\.it\d+\.silo",
        r"Requested graceful termination of output-0000",
        r"output-0000 stopped",
        r"Found termination signal in termination file",
        r"Checkpointing before terminating at iteration",
        r"CHECKPOINT_WALLTIME_SECONDS = 60",
        r"CACTUP = \"/home/cactus/\.cactup/bin/cactup-\w+\"",
        r"Moved simulation stopme to",
    ],
    "08": [
        r"(Over)?[Ww]rote ~/standing.par",
        r"@KNOB\(cells\)@: knob cells is unset or empty",
        r"Simulation standing-16 was created\.",
        r"Using simulation standing-16\.\nIt has the same parfile and build, and it never started\.",
        r"Cactus::cctk_run_title = \"standing-16: 16 cells, restart 0\"\nCarpetX::ncells_x = 16",
        r"# Generated for computed, restart 0, on 1 process\(es\)\.",
        r"Cactus::cctk_final_time = 1\.154701",
        r"CarpetX::ncells_x = 24",
        r"standing-64\s+FINISHED",
        r" 16³ cells: L2 error 9\.5\d\de-03 at t = 1\.000\n 32³ cells: L2 error 2\.3\d\de-03 at t = 1\.000\n 64³ cells: L2 error 5\.7\d\de-04 at t = 1\.000",
        r"ratios: 4\.\d\d, 4\.\d\d",
        r"Moved simulation computed to",
    ],
    "09": [
        r"Use `cactup test submit`, or run inside an interactive allocation",
        r"state:\s+DONE \(12 passed, 3 failed\)",
        r"openPMD is not enabled",
        r"test\.cc:52:3: err\s*or:",
        r"the build failed \(exit status: 2\)",
        r"state:\s+FAILED",
        r"\(latest\): FAILED",
        r"cactup: interrupted, stopping",
        r"build-script",
        r"make -j4 tutorial-utils",
        r"\+  constexpr int order = 3;",
        r"Built config tutorial \(",
        r"state:\s+DONE \(1 passed, 0 failed\)",
        r"local edits reverted: CarpetX",
        r"the source tree matches what this config was built from",
        r"Parameter \'WaveToyX::initial_conditon\' not found",
        r"run::output-0000 failed \(exit status: 1\)",
        r"Moved simulation typo to",
    ],
    "10": [
        r"bin\s+bitbucket-pipelines\.yml",
        r"anvil\.ini",
        r"nickname\s+= qbd",
        r"aliaspattern\s+= \^qbd",
        r"make\s+= srun -p gpu2",
        r"maxwalltime\s+= 72:00:00",
        r"qbd \(System MDB, '/home/cactus/\.cactup/mdb/[0-9a-f]{40}/qbd'\)",
        r"max-cpus-per-node=64 default-cpus-per-task=32",
        r"gpu2 \(default\) \[gpu\]",
        r"gpu4 \[gpu\].*default-cpus-per-task 16",
        r"workq\s+max-walltime \S+\s+default-cpus-per-task 8",
        r"buildsubmitscripts: gpu-partition \(gpu2, gpu4\), cpu-partition",
        r"hostname\.regexp",
        r"\^qbd\\d\+\(\\\.loni\\\.org\|\)\$",
        r'default-action = "submit"',
        r"cpus-per-task = 64",
        r"allocation \(unset\)",
        r"Unknown substitution variable @NUM_PROCS@ on line \d+",
        r"Submitted sf restart output-0000 as job \d+",
        r'Cactus::cctk_run_title = "sf: 2 processes, 2 threads each"',
        r"restart\.toml",
        r"Moved simulation sf to",
    ],
}

# What no notebook may ever show: the build replay missing its bake or
# showing through, cactup noticing edits nobody made, a Python traceback.
NEVER = [
    r"not precomputed",
    # A replay that left the build script without what configure writes.
    # (Anchored: notebook 9 prints the build script, which has the message.)
    r"(?m)^cactup: build cache off",
    r"the source tree has moved",
    r"Traceback \(most recent call last\)",
    r"make_shim",
    # cactup panics on a closed pipe (`cactup ... | head`).
    r"panicked at",
]

# What a notebook may not print anywhere, beyond NEVER: notebook 7's chain
# must not lose a job (later jobs would still finish the run and match
# every expectation).
NEVER_IN = {
    "07": [r"run::output-\d+ failed"],
}

# What a cell not marked --expect-fail may not print, even if its last
# command succeeded: an error from cactup (or anything else) on the way.
ERRORS = [
    r"(?mi)^error: ",
    r"(?m)^fatal: ",
    r"(?m)^\w+: error: ",
    r"command not found",
    r"(?m)^(?:ls|cat|cd|cp|mv|rm|find|grep|head|tail|bash|sh): .*No such file or directory",
]

RUNNER = r'''
import json, os, sys
import nbformat
from nbclient import NotebookClient
from nbclient.exceptions import CellExecutionError

src, dst = sys.argv[1], sys.argv[2]
nb = nbformat.read(src, as_version=4)
client = NotebookClient(nb, timeout=1800, kernel_name="python3",
                        resources={"metadata": {"path": os.path.dirname(src)}})
error = None
try:
    client.execute()
except CellExecutionError as e:
    error = str(e)[-3000:]
nbformat.write(nb, dst)
cells = []
for cell in nb.cells:
    if cell.cell_type != "code":
        continue
    text = []
    for out in cell.get("outputs", []):
        if out.get("output_type") == "stream":
            text.append(out.get("text", ""))
        elif out.get("output_type") in ("display_data", "execute_result", "update_display_data"):
            text.append(out.get("data", {}).get("text/plain", ""))
        elif out.get("output_type") == "error":
            text.append("\n".join(out.get("traceback", [])))
    cells.append({"source": cell.source[:200], "text": "".join(text)})
print(json.dumps({"error": error, "cells": cells}))
'''


def docker(*args: str, check: bool = True, **kw) -> subprocess.CompletedProcess:
    return subprocess.run(["docker", *args], check=check, text=True, capture_output=True, **kw)


class Container:
    def __init__(self, image: str, tag: str):
        self.name = f"cactup-tutorial-runall-{tag}-{os.getpid()}"
        self.net = f"{self.name}-net"
        docker("network", "create", "--internal", self.net)
        try:
            docker("run", "-d", "--name", self.name, "--network", self.net, "--hostname", "cactup-tutorial",
                   "--cpus", "4", "-e", "CACTUP_TUTORIAL_TOKEN=runall", image)
            for _ in range(180):
                if docker("exec", self.name, "curl", "-fs", "http://127.0.0.1:8888/api",
                          check=False).returncode == 0:
                    break
                time.sleep(1)
            else:
                raise SystemExit(f"{self.name}: the notebook server did not start")
        except BaseException:
            self.close()
            raise

    def shell(self, script: str) -> subprocess.CompletedProcess:
        return subprocess.run(["docker", "exec", "-i", "-u", "cactus", "-w", "/home/cactus", "-e",
                               "HOME=/home/cactus", "-e", "USER=cactus", self.name, "bash", "-c",
                               "umask 022; export PATH=/home/cactus/.cactup/bin:$PATH; " + script],
                              text=True, capture_output=True)

    def run(self, notebook: str, out_dir: Path) -> dict:
        path = f"/home/cactus/notebooks/{notebook}"
        executed = f"/tmp/{notebook}"
        # As the notebook server's kernels run: umask 022, and the CPUs the
        # entrypoint exports.
        proc = subprocess.run(
            ["docker", "exec", "-i", "-u", "cactus", "-w", "/home/cactus/notebooks", "-e", "HOME=/home/cactus",
             "-e", "USER=cactus", "-e", "CACTUP_TUTORIAL_STRICT=1", self.name, "sh", "-c",
             'umask 022; export CACTUP_TUTORIAL_CPUS="$(sed -n "s/^Cpus_allowed_list:[[:space:]]*//p" '
             '/proc/self/status)"; exec /opt/venv/bin/python - "$@"', "sh", path, executed],
            input=RUNNER, text=True, capture_output=True,
        )
        if proc.returncode != 0:
            return {"error": proc.stderr[-3000:], "cells": []}
        subprocess.run(["docker", "cp", f"{self.name}:{executed}", str(out_dir / notebook)],
                       check=False, capture_output=True)
        return json.loads(proc.stdout)

    def close(self) -> None:
        docker("rm", "-f", self.name, check=False)
        docker("network", "rm", self.net, check=False)


def number(notebook: str) -> str:
    """A notebook's number as its file name spells it: "01", "04a"."""
    return notebook.split("-", 1)[0]


def check(label: str, notebook: str, result: dict, expect: dict, quiet_catch_up: bool,
          allowed_catch_up: str = r"$^") -> list[str]:
    """Problems with one executed notebook."""
    problems = []
    if result["error"]:
        problems.append(f"{label} {notebook}: a cell failed:\n{result['error']}")
    if not result["cells"]:
        problems.append(f"{label} {notebook}: no cells ran")
    text = "\n".join(c["text"] for c in result["cells"])
    if number(notebook) not in expect:
        problems.append(f"{label} {notebook}: nothing to check it against (add it to EXPECT and RERUN)")
    position = 0
    for pattern in expect.get(number(notebook), []):
        m = re.compile(pattern).search(text, position)
        if m is None:
            problems.append(f"{label} {notebook}: expected output not found (in order): {pattern}")
        else:
            position = m.end()
    for cell in result["cells"]:
        patterns = NEVER + NEVER_IN.get(number(notebook), []) + ([] if "--expect-fail" in cell["source"] else ERRORS)
        for pattern in patterns:
            if re.search(pattern, cell["text"]):
                problems.append(f"{label} {notebook}: forbidden output {pattern!r} in cell:\n{cell['source']}")
        if quiet_catch_up and "cactup-tutorial-catch-up" in cell["source"]:
            lines = [ln for ln in cell["text"].splitlines()
                     if ln.startswith("catch-up:") and not re.search(allowed_catch_up, ln)]
            if lines:
                problems.append(f"{label} {notebook}: catch-up had things to do after the notebooks before it:\n"
                                + "\n".join(lines))
    return problems


def editor_files(box: Container) -> list[str]:
    """Opening and saving a thorn's source in JupyterLab, and a vim swap file
    beside it, must not change the thorn's shape (see "Editor files" in the
    README): the save alone may earn an incremental rebuild of the saved file
    (its mtime moved, as make sees it), never "thorn contents changed"; the
    build after it is up to date; and no checkpoint lands in the source tree."""
    rel = "Cactus/arrangements/Cottonmouth/CottonmouthZ4c4m/src/CottonmouthZ4c4m_sync_state.cpp"
    script = f"""
import json, urllib.request
base = "http://127.0.0.1:8888/api/contents/{rel}"
def call(method, url, body=None):
    req = urllib.request.Request(url, method=method, data=None if body is None else json.dumps(body).encode(),
                                 headers={{"Authorization": "token runall", "Content-Type": "application/json"}})
    with urllib.request.urlopen(req) as r:
        return r.status, json.loads(r.read() or b"null")
status, _ = call("POST", base + "/checkpoints")
_, model = call("GET", base + "?type=file&format=text&content=1")
call("PUT", base, {{"type": "file", "format": "text", "content": model["content"]}})
print(status)
"""
    problems = []
    posted = subprocess.run(["docker", "exec", "-i", box.name, "/opt/venv/bin/python", "-"], input=script,
                            text=True, capture_output=True)
    if posted.stdout.strip() != "201":
        problems.append(f"editor files: creating a checkpoint returned {posted.stdout.strip() or posted.stderr}")
    out = box.shell(f"touch ~/{rel.rsplit('/', 1)[0]}/.CottonmouthZ4c4m_sync_state.cpp.swp; "
                    "cactup build tutorial 2>&1; echo '@@again'; cactup build tutorial 2>&1; echo '@@stray'; "
                    "find -L ~/Cactus -name .ipynb_checkpoints | sed -n 1p; echo '@@kept'; "
                    "find ~/.local/share/jupyter/checkpoints -name 'CottonmouthZ4c4m_sync_state*' | sed -n 1p").stdout
    first, rest = (out.split("@@again", 1) + [""])[:2]
    again, rest = (rest.split("@@stray", 1) + [""])[:2]
    stray, kept = (rest.split("@@kept", 1) + [""])[:2]
    if "thorn contents changed" in first or not re.search(r"is up to date|thorn sources were edited", first):
        problems.append(f"editor files: the build after a checkpoint, a save and a swap file changed the thorn's "
                        f"shape, or did not run:\n{first}")
    if "is up to date" not in again:
        problems.append(f"editor files: the build after that one wasn't up to date:\n{again}")
    if stray.strip():
        problems.append(f"editor files: a checkpoint landed in the source tree: {stray.strip()}")
    if not kept.strip():
        problems.append("editor files: no checkpoint under ~/.local/share/jupyter/checkpoints")
    return problems


def scratch_notebook(box: Container, name: str, cells: list[str]) -> None:
    """Write a notebook of %%shell cells into ~/notebooks in the container."""
    nb = {"nbformat": 4, "nbformat_minor": 5, "metadata": {"kernelspec": {"name": "python3",
          "display_name": "Python 3", "language": "python"}},
          "cells": [{"cell_type": "code", "metadata": {}, "execution_count": None, "outputs": [], "id": f"c{i}",
                     "source": src} for i, src in enumerate(cells)]}
    subprocess.run(["docker", "exec", "-i", "-u", "cactus", box.name, "sh", "-c",
                    f"cat > /home/cactus/notebooks/{name}"], input=json.dumps(nb), text=True, check=True)


def code_cells(box: Container, notebook: str) -> list[str]:
    source = subprocess.run(["docker", "exec", box.name, "cat", f"/opt/cactup-tutorial/notebooks/{notebook}"],
                            capture_output=True, text=True, check=True).stdout
    return ["".join(c["source"]) for c in json.loads(source)["cells"] if c["cell_type"] == "code"]


# What catch-up may say on the second pass, when the notebooks before it ran.
AGAIN_CATCH_UP = {
    "02": r"made MyCactus the active installation",
    "03": r"et-mp|its simulations to",
}


# What catch-up may say after an attendee stopped in the middle of notebook
# 5's hacking: it puts the edited files back and rebuilds from them.
RESTORED = r"put ~/Cactus/\S+ back to its committed state|rebuilding the tutorial config"


def stop_in_hacking(box: Container, nb5: str, out_dir: Path, then: str) -> list[str]:
    """Notebook 5 run to the end of its hacking section (all three files
    edited and built, none reverted), then notebook THEN from the top: its
    catch-up puts the files back, and nothing else differs."""
    cells = code_cells(box, nb5)
    flesh = next((i for i, c in enumerate(cells) if "Banner.c" in c and "write_text" in c), None)
    stop = next((i for i, c in enumerate(cells) if flesh is not None and i > flesh
                 and "cactup build tutorial" in c), None)
    if stop is None:
        return ["stop in hacking: notebook 5 has no flesh edit and build to stop after"]
    scratch_notebook(box, "zz-stop-in-hacking.ipynb", cells[1:stop + 1])
    first = box.run("zz-stop-in-hacking.ipynb", out_dir)
    if first["error"]:
        return [f"stop in hacking: notebook 5's first cells failed:\n{first['error']}"]
    result = box.run(then, out_dir)
    problems = check(f"{then} after stopping in notebook 5:", then, result, RERUN, True, RESTORED)
    catch_up = next((c["text"] for c in result["cells"] if "cactup-tutorial-catch-up" in c["source"]), "")
    restored = set(re.findall(r"put ~/Cactus/(\S+) back to its committed state", catch_up))
    if len(restored) != 3:
        problems.append(f"{then} after stopping in notebook 5: catch-up didn't put back all three files:\n"
                        f"{catch_up}")
    return problems


# Where to stop a notebook partway before running it again from the top (the
# last cell to run, by a piece of its text), and what its catch-up may say
# then.
STOPS = {
    "06a": ("cactup sim show lab1", r"moved your machine entry mylab to"),
    "06b": ("node7.example.org", r"$^"),
}


def stop_and_rerun(box: Container, notebook: str, out_dir: Path) -> list[str]:
    """NOTEBOOK run up to its stop cell (STOPS), then again from the top: as
    on a second run."""
    marker, allowed = STOPS[number(notebook)]
    cells = code_cells(box, notebook)
    stop = next((i for i, c in enumerate(cells) if marker in c), None)
    if stop is None:
        return [f"stop and rerun: {notebook} has no cell with {marker!r}"]
    scratch_notebook(box, "zz-stop.ipynb", cells[1:stop + 1])
    first = box.run("zz-stop.ipynb", out_dir)
    if first["error"]:
        return [f"stop and rerun: {notebook}'s first cells failed:\n{first['error']}"]
    return check(f"{notebook} after stopping partway:", notebook, box.run(notebook, out_dir), RERUN, True, allowed)


def reset_then_catch_up(box: Container, out_dir: Path) -> list[str]:
    """A full reset run from a notebook, then catch-up in the same kernel,
    and a kernel started afterward: the server and the kernel's shell must
    both survive the reset."""
    problems = []
    scratch_notebook(box, "zz-reset.ipynb", [
        "%%shell\ncactup-tutorial-reset -y",
        "%%shell\ncactup-tutorial-catch-up 2",
        "%%shell\ncactup list\npwd\nls",
    ])
    result = box.run("zz-reset.ipynb", out_dir)
    text = "\n".join(c["text"] for c in result["cells"])
    if result["error"]:
        problems.append(f"reset: a cell failed:\n{result['error']}")
    for pattern in (r"as it was at the start", r"installed cactup", r"installing ET_2026_05_v0",
                    r"- MyCactus .*\(active\)", r"/home/cactus/notebooks\n01-getting-started\.ipynb"):
        if not re.search(pattern, text):
            problems.append(f"reset: expected output not found: {pattern}\n{text[-1500:]}")
    # A kernel started by the notebook server itself (nbclient starts its own,
    # without the server's runtime directory).
    started = box.shell(
        "curl -s -o /tmp/kernel.json -w '%{http_code}' -X POST -H 'Authorization: token runall' "
        "http://127.0.0.1:8888/api/kernels && "
        "curl -s -o /dev/null -X DELETE -H 'Authorization: token runall' "
        "http://127.0.0.1:8888/api/kernels/$(jq -r .id /tmp/kernel.json)"
    ).stdout.strip()
    if not started.startswith("201"):
        problems.append(f"reset: the notebook server could not start a kernel afterward (HTTP {started})")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--image", default="cactup-tutorial:tutorial")
    parser.add_argument("--out", default=None, help="where to save the executed notebooks")
    parser.add_argument("--only", default=None, help="comma-separated notebook numbers")
    parser.add_argument("--no-alone", action="store_true", help="skip the one-container-per-notebook runs")
    args = parser.parse_args()
    out = Path(args.out or tempfile.mkdtemp(prefix="runall-"))
    listing = docker("run", "--rm", "--entrypoint", "ls", args.image, "/opt/cactup-tutorial/notebooks").stdout
    notebooks = sorted(n for n in listing.split() if n.endswith(".ipynb"))
    if args.only:
        wanted = {n.zfill(2) if n.isdigit() else n.zfill(3) for n in args.only.split(",")}
        notebooks = [n for n in notebooks if number(n) in wanted]
    if not notebooks:
        raise SystemExit("no notebooks to run")
    problems: list[str] = []

    (out / "in-order").mkdir(parents=True, exist_ok=True)
    (out / "again").mkdir(parents=True, exist_ok=True)
    box = Container(args.image, "order")
    try:
        for i, nb in enumerate(notebooks):
            # Catch-up has nothing to do once the notebooks before it ran here.
            started = time.monotonic()
            found = check("in order:", nb, box.run(nb, out / "in-order"), EXPECT, i > 0)
            problems += found
            print(f"{'ok  ' if not found else 'FAIL'} in order: {nb} ({time.monotonic() - started:.0f} s)",
                  flush=True)
            if nb.startswith("02"):
                found = editor_files(box)
                problems += found
                print(f"{'ok  ' if not found else 'FAIL'} editor files after {nb}", flush=True)
        for nb in notebooks:
            started = time.monotonic()
            # (Except: running notebook 2 after notebook 3 switches back to
            # MyCactus, and notebook 3's catch-up takes away what its first
            # run made; each says so.)
            found = check("again:", nb, box.run(nb, out / "again"), RERUN, True, AGAIN_CATCH_UP.get(number(nb), r"$^"))
            problems += found
            print(f"{'ok  ' if not found else 'FAIL'} again: {nb} ({time.monotonic() - started:.0f} s)",
                  flush=True)
        for nb5 in (nb for nb in notebooks if nb.startswith("05")):
            (out / "stopped").mkdir(exist_ok=True)
            for then in [nb for nb in notebooks if nb.startswith(("04b", "07"))] + [nb5]:
                found = stop_in_hacking(box, nb5, out / "stopped", then)
                problems += found
                print(f"{'ok  ' if not found else 'FAIL'} {then} after stopping in notebook 5's hacking",
                      flush=True)
        for nb in (nb for nb in notebooks if number(nb) in STOPS):
            (out / "stopped").mkdir(exist_ok=True)
            found = stop_and_rerun(box, nb, out / "stopped")
            problems += found
            print(f"{'ok  ' if not found else 'FAIL'} {nb} again, after stopping partway", flush=True)
        found = reset_then_catch_up(box, out / "again")
        problems += found
        print(f"{'ok  ' if not found else 'FAIL'} a full reset from a notebook, then catch-up", flush=True)
    finally:
        box.close()

    if not args.no_alone:
        (out / "alone").mkdir(exist_ok=True)

        def alone(nb: str) -> tuple[str, list[str], float]:
            started = time.monotonic()
            box = Container(args.image, f"alone{number(nb)}")
            try:
                return nb, check("alone:", nb, box.run(nb, out / "alone"), EXPECT, False), time.monotonic() - started
            finally:
                box.close()

        def nine_before_five() -> list[str]:
            """Notebook 9 in a fresh container, then notebook 5: 9 leaves the
            source tree as fetched, and 5 starts from it."""
            box = Container(args.image, "nine-five")
            (out / "nine-five").mkdir(exist_ok=True)
            try:
                found = []
                for nb in [nb for nb in notebooks if nb.startswith("09")] + \
                          [nb for nb in notebooks if nb.startswith("05")]:
                    found += check("9 before 5:", nb, box.run(nb, out / "nine-five"), EXPECT, False)
                return found
            finally:
                box.close()

        with ThreadPoolExecutor(max_workers=4) as pool:
            pair = (pool.submit(nine_before_five)
                    if any(nb.startswith("09") for nb in notebooks) and any(nb.startswith("05") for nb in notebooks)
                    else None)
            for nb, found, took in pool.map(alone, notebooks):
                problems += found
                print(f"{'ok  ' if not found else 'FAIL'} alone: {nb} ({took:.0f} s)", flush=True)
            if pair is not None:
                found = pair.result()
                problems += found
                print(f"{'ok  ' if not found else 'FAIL'} notebook 9 before notebook 5, in a fresh container", flush=True)

    print(f"executed notebooks: {out}")
    for p in problems:
        print(p, file=sys.stderr)
    print(f"{len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
