# Slurm submit script for test suites (script "test"), written by
# `cactup machine create --kind slurm`. It is this machine's own copy: edit
# it to suit the site.
#
# The same directives as submitscripts/default.py, without restart chaining:
# a test suite runs once. The job runs `cactup test run` on the compute node.

lines = ["#! /bin/bash"]
# An empty QUEUE leaves the choice to Slurm's default partition.
if QUEUE:
    lines.append("#SBATCH --partition={0}".format(QUEUE))
allocation = knob("allocation", "")
if allocation:
    lines.append("#SBATCH --account={0}".format(allocation))
lines.append("#SBATCH --time={0}".format(WALLTIME))
lines.append("#SBATCH --nodes={0}".format(NODES))
lines.append("#SBATCH --ntasks-per-node={0}".format(TASKS_PER_NODE))
lines.append("#SBATCH --cpus-per-task={0}".format(CPUS_PER_TASK))
if typed["GPUS_PER_TASK"] > 0:
    lines.append("#SBATCH --gpus-per-task={0}".format(GPUS_PER_TASK))
lines.append("#SBATCH --job-name={0}".format(JOB_NAME))
mail = knob("mail", "")
if mail:
    lines.append("#SBATCH --mail-type={0}".format(knob("mail-type", "ALL")))
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append("#SBATCH --no-requeue")
lines.append("#SBATCH --output={0}".format(STDOUT_FILE))
lines.append("#SBATCH --error={0}".format(STDERR_FILE))

lines.append(ENV_SETUP)

lines.append("cd {0}".format(SOURCEDIR))
lines.append(
    "exec {0} test run {1} --installation={2} --test-dir={3} --machine={4}"
    " --results-id={5}".format(
        CACTUP, TEST_NAME, ALIAS, TEST_DIR, MACHINE, RESULTS_ID,
    )
)

print("\n".join(lines))
