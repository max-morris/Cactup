#! /bin/bash
# Slurm submit script (script "default"), written by
# `cactup machine create --kind slurm`. It is this machine's own copy: edit
# it to suit the site.
#
# A directive with a -OR-DROP-LINE token is left out when its value is
# empty: the partition (Slurm's default then), the account (the allocation
# knob, which -a sets for one command), GPUs on a queue without them, the
# previous job of a chain, and mail when the user has no address. A site
# that rejects jobs without an account writes @KNOB(allocation)@ instead,
# which refuses a submit without one.
#
# Sites often want more than this asks for. Common additions:
#   #SBATCH --exclusive   (whole nodes, never shared)
#   #SBATCH --mem=0       (all of each node's memory)
#   #SBATCH --qos=...     (a quality of service)
#SBATCH --partition=@VAR-OR-DROP-LINE(QUEUE)@
#SBATCH --account=@KNOB-OR-DROP-LINE(allocation)@
#SBATCH --time=@WALLTIME@
#SBATCH --nodes=@NODES@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --gpus-per-task=@VAR-OR-DROP-LINE(GPUS_PER_TASK)@
#SBATCH --job-name=@JOB_NAME@
#SBATCH --dependency=afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --no-requeue
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@

cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
