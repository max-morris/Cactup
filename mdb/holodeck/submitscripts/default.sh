#!/bin/bash
# holodeck submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/holodeck.sub.
#
# The old script's chained-job ternary
# @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@
# is @CHAINED_JOB_ID-OR-DROP-LINE@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@/@NODE_PROCS@ -> TASKS/TASKS_PER_NODE
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives dropped without an EMAIL (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# The old payload had no `cd @SOURCEDIR@`; kept as-is.
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --overcommit
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH -d afterany:@CHAINED_JOB_ID-OR-DROP-LINE@
#SBATCH --export=ALL
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=ALL --mail-user=@EMAIL-OR-DROP-LINE@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
