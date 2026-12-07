# Slurm build submit script (script "default"), written by
# `cactup machine create --kind slurm`. `cactup build submit` uses it to
# compile on a compute node; the job shape comes from [build] in meta.toml.
# It is this machine's own copy: edit it to suit the site.

lines = ["#! /bin/bash"]
# An empty QUEUE leaves the choice to Slurm's default partition.
if QUEUE:
    lines.append("#SBATCH --partition={0}".format(QUEUE))
allocation = knob("allocation", "")
if allocation:
    lines.append("#SBATCH --account={0}".format(allocation))
lines.append("#SBATCH --time={0}".format(WALLTIME))
lines.append("#SBATCH --nodes={0}".format(NODES))
lines.append("#SBATCH --ntasks={0}".format(TASKS))
lines.append("#SBATCH --cpus-per-task={0}".format(CPUS_PER_TASK))
lines.append("#SBATCH --job-name={0}".format(JOB_NAME))
mail = knob("mail", "")
if mail:
    lines.append("#SBATCH --mail-type={0}".format(knob("mail-type", "ALL")))
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append("#SBATCH --output={0}".format(STDOUT_FILE))
lines.append("#SBATCH --error={0}".format(STDERR_FILE))

# The build applies the build-phase env-setup itself; this one only has to
# reach the cactup binary.
lines.append(ENV_SETUP)

lines.append("cd {0}".format(SOURCEDIR))
lines.append(
    "exec {0} build run {1} --installation={2} --config-dir={3} --machine={4}"
    " --attempt-id={5}".format(
        CACTUP, CONFIGURATION, ALIAS, CONFIG_DIR, MACHINE, ATTEMPT_ID,
    )
)

print("\n".join(lines))
