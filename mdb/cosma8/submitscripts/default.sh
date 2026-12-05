#! /bin/bash
# cosma8 submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/cosma8.sub.
#
# The old script's chained-job ternary
# @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@/@NODE_PROCS@ -> TASKS/TASKS_PER_NODE
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives dropped without a mail knob (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# The old payload re-loaded three modules after cd @SOURCEDIR@; kept verbatim.
#SBATCH -t @WALLTIME@
#SBATCH -p @QUEUE@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
# Account required: DiRAC COSMA rejects a job without a project. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH -A @KNOB(allocation)@
cd @SOURCEDIR@
module load openmpi/5.0.3
module load fftw/3.3.10
module load gnu_comp/14.1.0
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
