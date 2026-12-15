#! /bin/bash
# sunrise submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/sunrise.sub.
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
# Kept verbatim: -D ./, --export=NONE, --get-user-env, and the payload's
# OMP_NUM_THREADS export.
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -D ./
#SBATCH --export=NONE
#SBATCH --get-user-env
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
export OMP_NUM_THREADS=@CPUS_PER_TASK@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
