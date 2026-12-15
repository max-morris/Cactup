# rostam submitscript for every partition. A GPU run asks for its GPUs:
# --gres is per node (TASKS_PER_NODE × GPUS_PER_TASK); a CPU run on medusa
# or buran asks for none. --mpi=pmi2/pmix is an srun option (this cluster's
# sbatch does not accept it) and lives on the runscript launch line.
#
# .py variant (design §6.1): chaining and the mail / allocation directives
# are conditionals (cactup's @NAME@ engine is literal-only, D7).

lines = ["#! /bin/bash"]
# Account optional: not known to be required here. The allocation knob, which
# -a sets for one command; with none, the line is left out (an empty one makes
# the scheduler read the next directive as the account).
allocation = knob("allocation", "")
if allocation:
    lines.append("#SBATCH -A {0}".format(allocation))
lines.append("#SBATCH -p {0}".format(QUEUE))
lines.append("#SBATCH -t {0}".format(WALLTIME))
lines.append("#SBATCH -N {0} -n {1}".format(NODES, TASKS))
lines.append("#SBATCH --cpus-per-task {0}".format(CPUS_PER_TASK))
if typed["GPU"]:
    lines.append("#SBATCH --gpus-per-task {0}".format(GPUS_PER_TASK))
    lines.append("#SBATCH --gres=gpu:{0}".format(
        typed["TASKS_PER_NODE"] * typed["GPUS_PER_TASK"]))
if CHAINED_JOB_ID:
    lines.append("#SBATCH -d afterany:{0}".format(CHAINED_JOB_ID))
lines.append("#SBATCH -J {0}".format(SHORT_SIMULATION_NAME))
mail = knob("mail", "")
if mail:
    lines.append("#SBATCH --mail-type={0}".format(knob("mail-type", "ALL")))
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append("#SBATCH -o {0}".format(STDOUT_FILE))
lines.append("#SBATCH -e {0}".format(STDERR_FILE))

lines.append(ENV_SETUP)

lines.append("cd {0}".format(SOURCEDIR))
lines.append(
    "exec {0} sim run {1} --installation={2} --sim-dir={3} --machine={4}"
    " --restart-id={5}".format(
        CACTUP, SIMULATION_NAME, ALIAS, SIMULATION_DIR, MACHINE,
        RESTART_ID,
    )
)

print("\n".join(lines))
