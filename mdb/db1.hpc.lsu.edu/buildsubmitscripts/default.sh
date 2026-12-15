#! /bin/bash
# db1.hpc.lsu.edu BUILD submitscript (script "default"), chosen by the gpu
# queue for every flavor.
#
# Builds on a compute node rather than the shared login node: a whole node's
# 48 cores instead of a polite -j8. A Singularity flavor's build universe
# wraps make in its own srun, which runs as a step of this job. Mirrors qbd's
# buildsubmitscripts/gpu-partition.py, minus its --gres derivation: the gpu
# partition bills only GPUs and caps nothing per GPU, so a build reserves
# none.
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
