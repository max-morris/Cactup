#! /bin/bash
# wheeler submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/wheeler.sub.
#
# The old script used the chained-job ternary
# @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@, which is
# @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1), and the arithmetic
# expression -n @(@NUM_PROCS@*@NUM_THREADS@)@ (Wheeler allocates one SLURM
# task per *core*, not per MPI rank), which is @CPUS@.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@*@NUM_THREADS@ -> @CPUS@ (TASKS × CPUS_PER_TASK)
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives only with an address (the old script emitted them always)
#   -A only when an allocation is set (the old ini declared no allocation)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# No -p directive, as upstream (the old `queue = NOQUEUE` was a placeholder;
# SLURM uses the cluster's default partition).
#
# Account optional: the old ini declared no allocation. The allocation knob,
# which -a sets for one command; with none, the line is left out (an empty one
# makes the scheduler read the next directive as the account).
#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @CPUS@
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
