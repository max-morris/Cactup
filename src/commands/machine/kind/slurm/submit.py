# Slurm submit script (script "default"), written by
# `cactup machine create --kind slurm`. It is this machine's own copy: edit
# it to suit the site.
#
# cactup runs this file with python3 and submits what it prints. Every
# script variable is a global here (a string), and `typed` holds the same
# variables as ints and bools.
#
# Sites often want more than this asks for. Common additions:
#   lines.append("#SBATCH --exclusive")   # whole nodes, never shared
#   lines.append("#SBATCH --mem=0")       # all of each node's memory
#   lines.append("#SBATCH --qos=...")     # a quality of service

lines = ["#! /bin/bash"]
# An empty QUEUE leaves the choice to Slurm's default partition.
if QUEUE:
    lines.append("#SBATCH --partition={0}".format(QUEUE))
# The allocation knob, which -a sets for one command. A site that rejects
# jobs without an account should raise CactupError here when it is empty.
allocation = knob("allocation", "")
if allocation:
    lines.append("#SBATCH --account={0}".format(allocation))
lines.append("#SBATCH --time={0}".format(WALLTIME))
lines.append("#SBATCH --nodes={0}".format(NODES))
lines.append("#SBATCH --ntasks-per-node={0}".format(TASKS_PER_NODE))
lines.append("#SBATCH --cpus-per-task={0}".format(CPUS_PER_TASK))
# GPUS_PER_TASK is 0 on a queue without GPUs.
if typed["GPUS_PER_TASK"] > 0:
    lines.append("#SBATCH --gpus-per-task={0}".format(GPUS_PER_TASK))
lines.append("#SBATCH --job-name={0}".format(JOB_NAME))
if CHAINED_JOB_ID:
    lines.append("#SBATCH --dependency=afterany:{0}".format(CHAINED_JOB_ID))
mail = knob("mail", "")
if mail:
    lines.append("#SBATCH --mail-type={0}".format(knob("mail-type", "ALL")))
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append("#SBATCH --no-requeue")
lines.append("#SBATCH --output={0}".format(STDOUT_FILE))
lines.append("#SBATCH --error={0}".format(STDERR_FILE))

# A .py script places env-setup itself, after the directives.
lines.append(ENV_SETUP)

lines.append("cd {0}".format(SOURCEDIR))
lines.append(
    "exec {0} sim run {1} --installation={2} --sim-dir={3} --machine={4}"
    " --restart-id={5}".format(
        CACTUP, SIMULATION_NAME, ALIAS, SIMULATION_DIR, MACHINE, RESTART_ID,
    )
)

print("\n".join(lines))
