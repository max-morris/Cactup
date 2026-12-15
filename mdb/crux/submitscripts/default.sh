#! /bin/bash
# Crux submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/crux.sub (PBS Pro).
#
# The old script's chained-job ternary
# @('@CHAINED_JOB_ID@' != '' ? '-W depend=afterany:@CHAINED_JOB_ID@' : '')@
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# `#PBS -m` takes the mail-type knob (abe without one). There is no -M
# address line: PBS mails the submitting user.
#PBS -q "@QUEUE@"
#PBS -r n
#PBS -l walltime=@WALLTIME@
# Account required: ALCF rejects a job without a project. The allocation knob,
# which -a sets for one command; with none, cactup refuses before submitting,
# naming both.
#PBS -A @KNOB(allocation)@
#PBS -l select=@NODES@:system=crux
#PBS -l place=scatter
#PBS -W depend=afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#PBS -V
#PBS -l filesystems=home:eagle:grand
#PBS -N @SHORT_SIMULATION_NAME@
#PBS -m @KNOB-OPTIONAL(mail-type, abe)@
#PBS -o @STDOUT_FILE@
#PBS -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
