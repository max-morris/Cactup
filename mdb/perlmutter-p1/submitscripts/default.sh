#! /bin/bash
# perlmutter-p1 submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/perlmutter-p1.sub.
#
# The old script's chained-job ternary
# @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@/@NODE_PROCS@/@NUM_THREADS@ -> TASKS/TASKS_PER_NODE/CPUS_PER_TASK
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives dropped without a mail knob (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# Kept verbatim: the NERSC GPU-account suffix (-A <allocation>_g), -C gpu, and
# --gpu-bind=map_gpu:0,1,2,3.
# --gpus-per-task is now the §8.5 GPUS_PER_TASK topology variable rather than a
# literal 1. Same value today (this machine declares no max-gpus-per-node, so
# the derivation falls back to 1); `--gpus-per-task N` now overrides it.
#
# Account required: NERSC rejects a job without a project (GPU jobs charge its
# `_g` account). The allocation knob, which -a sets for one command; with
# none, cactup refuses before submitting, naming both.
#SBATCH -A @KNOB(allocation)@_g
#SBATCH -C gpu
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@ -c @CPUS_PER_TASK@
#SBATCH --ntasks-per-node @TASKS_PER_NODE@
#SBATCH --gpus-per-task @GPUS_PER_TASK@
#SBATCH --gpu-bind=map_gpu:0,1,2,3
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
