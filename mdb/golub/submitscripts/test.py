# golub TEST submitscript (script "test") — marked test = true in meta.toml
# (design §11.2). Same directive header as submitscripts/default.py (including
# the queue:feature split) but WITHOUT restart chaining (a testsuite is
# one-shot — no recovery, no chain, design §11.6); the payload re-invokes
# `cactup test run` on the compute node with the §11.6 locator flags
# (--test-dir + --results-id) instead of `sim run`.
#
# .py script (design §6.1): the queue:feature split ("name:feature" selects
# an sbatch constraint) is computed — cactup's @NAME@ engine is literal-only
# (D7), so it moves into Python.

if ":" in QUEUE:
    queue_name = QUEUE[:QUEUE.find(":")]
    constraint = QUEUE[QUEUE.find(":") + 1:]
else:
    queue_name = QUEUE
    constraint = ""

lines = ["#! /bin/bash"]
lines.append("#PBS -q {0}".format(queue_name))
lines.append("#PBS -r n")
lines.append("#PBS -l walltime={0}".format(WALLTIME))
# Account optional: not known to be required here. The allocation knob, which
# -a sets for one command; with none, the line is left out (an empty one makes
# the scheduler read the next directive as the account).
allocation = knob("allocation", "")
if allocation:
    lines.append("#PBS -A {0}".format(allocation))
lines.append("#PBS -l nodes={0}:ppn={1}".format(NODES, MAX_CPUS_PER_NODE))
if constraint:
    lines.append("#SBATCH --constraint={0}".format(constraint))
lines.append("#PBS -V")
lines.append("#PBS -N {0}".format(TEST_NAME))
lines.append("#PBS -m {0}".format(knob("mail-type", "abe")))
lines.append("#PBS -o {0}".format(STDOUT_FILE))
lines.append("#PBS -e {0}".format(STDERR_FILE))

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
