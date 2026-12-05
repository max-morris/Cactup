#!/bin/bash
# fuchs submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/fuchs.sub.
#
# The old script's chained-job ternary (note afterok, not afterany, kept)
# @("@CHAINED_JOB_ID@" != "" ? "-d afterok:@CHAINED_JOB_ID@" : "")@
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@/@NUM_THREADS@ -> TASKS/CPUS_PER_TASK
#   --output/--error use STDOUT_FILE/STDERR_FILE (same
#     @RUNDIR@/@SIMULATION_NAME@.{out,err} defaults, but they honor -o/-e)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# Kept verbatim: the hardcoded --partition=parallel (the old script did not
# use @QUEUE@), --constraint=dual, --mem-per-cpu=2600, and the bare
# --mail-type with no --mail-user (SLURM mails the submitting user).
#SBATCH --partition=parallel
#SBATCH --constraint=dual
#SBATCH --time=@WALLTIME@
#SBATCH --ntasks=@TASKS@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH -d afterok:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --job-name=@SHORT_SIMULATION_NAME@
#SBATCH --mem-per-cpu=2600
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
