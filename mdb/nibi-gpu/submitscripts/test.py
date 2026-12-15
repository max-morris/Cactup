# nibi-gpu TEST submitscript (script "test") — marked test = true in
# meta.toml (design §11.2). Same #SBATCH header as submitscripts/default.py
# (including the computed --exclusive/--mem/--gpus-per-node directives) but
# WITHOUT restart chaining (a testsuite is one-shot — no recovery, no chain,
# design §11.6); the payload re-invokes `cactup test run` on the compute node
# with the §11.6 locator flags (--test-dir + --results-id) instead of
# `sim run`.
#
# .py script (design §6.1): the --exclusive/--mem/--gpus-per-node directives
# are computed, and the mail directives are guarded by `if mail:` — cactup's
# @NAME@ engine is literal-only (D7), so both move into Python.

ppn_used = typed["TASKS_PER_NODE"] * typed["CPUS_PER_TASK"]
mem_mb = int((2044000 * ppn_used + ppn_used - 1) / typed["MAX_CPUS_PER_NODE"])
exclusive = "--exclusive " if ppn_used == 112 else " "

lines = ["#! /bin/bash"]
lines.append("#SBATCH -t {0}".format(WALLTIME))
# Account optional: the Alliance charges a user's only account by default. The
# allocation knob, which -a sets for one command; with none, the line is left
# out (an empty one makes the scheduler read the next directive as the
# account).
allocation = knob("allocation", "")
if allocation:
    lines.append("#SBATCH --account={0}".format(allocation))
lines.append("#SBATCH --partition={0}".format(QUEUE))
lines.append("#SBATCH --nodes={0}".format(NODES))
lines.append("#SBATCH {0}--mem={1}M".format(exclusive, mem_mb))
lines.append("#SBATCH --ntasks-per-node={0}".format(TASKS_PER_NODE))
lines.append("#SBATCH --cpus-per-task={0}".format(CPUS_PER_TASK))
lines.append("#SBATCH --gpus-per-node={0}".format(min(8, typed["TASKS_PER_NODE"])))
lines.append("#SBATCH --export=ALL")
lines.append("#SBATCH -J {0}".format(TEST_NAME))
mail = knob("mail", "")
if mail:
    lines.append("#SBATCH --mail-type={0}".format(knob("mail-type", "ALL")))
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append("#SBATCH --no-requeue")
lines.append("#SBATCH -o {0}".format(STDOUT_FILE))
lines.append("#SBATCH -e {0}".format(STDERR_FILE))

# env-setup is NOT auto-prepended for .py scripts (design §6.1).
lines.append(ENV_SETUP)

lines.append("cd {0}".format(SOURCEDIR))
lines.append(
    "exec {0} test run {1} --installation={2} --test-dir={3} --machine={4}"
    " --results-id={5}".format(
        CACTUP, TEST_NAME, ALIAS, TEST_DIR, MACHINE, RESULTS_ID,
    )
)

print("\n".join(lines))
