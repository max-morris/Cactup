#! /bin/bash
# qbd BUILD submitscript for the CPU partitions: chosen by the queue, for any
# config built there (`cactup build submit <cfg> -q single`). QB4 makes you
# compile on a compute node; on these partitions no GPU reservation is needed,
# so this is the GPU script without the --gres derivation. Batch header plus
# the compute-node re-invocation, nothing else.
#
# Account required: LSU/LONI clusters reject a job without an allocation. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH -A @KNOB(allocation)@
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --cpus-per-task @CPUS_PER_TASK@
#SBATCH -J @JOB_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ build run @CONFIGURATION@ --installation=@ALIAS@ --config-dir=@CONFIG_DIR@ --machine=@MACHINE@ --attempt-id=@ATTEMPT_ID@
