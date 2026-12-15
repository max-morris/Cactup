#! /bin/bash
# Frontier submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/frontier.sub.
#
# The old script's chained-job ternary
# @("@CHAINED_JOB_ID@" != "" ? "--dependency=afterany:@CHAINED_JOB_ID@" : "")@
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NODE_PROCS@ -> TASKS_PER_NODE
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives dropped without a mail knob (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
#   the old script's disabled `##SBATCH --tasks-per-node=@PPN_USED@` ("Jobs
#     with this option will not start") is left out: sbatch never read it.
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
# Account required: OLCF rejects a job without a project account. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH --account=@KNOB(allocation)@
#SBATCH --job-name=@SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --time=@WALLTIME@
#SBATCH --partition=@QUEUE@
#SBATCH --nodes=@NODES@
#SBATCH --gpus-per-node=@TASKS_PER_NODE@
#SBATCH --gpu-bind=closest
#SBATCH --cpus-per-task=1
#SBATCH --dependency=afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --export=ALL
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
