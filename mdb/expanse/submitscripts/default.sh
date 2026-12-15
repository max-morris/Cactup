#! /bin/bash
# expanse submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/expanse.sub.
#
# The old script used two expression templates:
#   --mem=@("@QUEUE@" == "compute" ? "0" : "249208M")@
#   @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@
# This script serves the compute queue alone (meta.toml routes it there), so
# --mem is 0, the whole node; a shared-node queue gets a script of its own.
# The second is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ (design §6.1).
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NODE_PROCS@/@NUM_THREADS@ -> TASKS_PER_NODE/CPUS_PER_TASK
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives only with an address (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# The old script named the job -J @SIMULATION_NAME@ (the full name); kept.
#SBATCH -t @WALLTIME@
# Account required: SDSC Expanse rejects a job without an account. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH --account=@KNOB(allocation)@
#SBATCH --partition=@QUEUE@
#SBATCH --nodes=@NODES@
#SBATCH --mem=0
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --export=ALL
#SBATCH -J @SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --no-requeue
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
