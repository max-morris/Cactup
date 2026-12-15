#! /bin/bash
# golub submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/golub.sub (PBS directives consumed by sbatch's
# compatibility mode — see meta.toml [scheduler].submit).
#
# The old script used three expression templates:
#   #PBS -q @(ifthen(":" in "@QUEUE@", <before-colon>, "@QUEUE@"))@
#   #SBATCH @(ifthen(":" in "@QUEUE@", "--constraint="+<after-colon>, ""))@
#   #PBS @('@CHAINED_JOB_ID@' != '' ? '-W depend=afterany:…' : '')@
# The first two split a "name:feature" queue. This script serves the
# secondary queue alone (meta.toml routes it there), so there is nothing to
# split; meta.toml says how to ask for a node feature. The third is
# @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ (design §6.1).
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
#
#PBS -q @QUEUE@
#PBS -r n
#PBS -l walltime=@WALLTIME@
# Account optional: not known to be required here. The allocation knob, which
# -a sets for one command; with none, the line is left out (an empty one makes
# the scheduler read the next directive as the account).
#PBS -A @KNOB-OR-DROP-LINE(allocation)@
#PBS -l nodes=@NODES@:ppn=@MAX_CPUS_PER_NODE@
#PBS -W depend=afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#PBS -V
#PBS -N @SHORT_SIMULATION_NAME@
#PBS -m @KNOB-OPTIONAL(mail-type, abe)@
#PBS -o @STDOUT_FILE@
#PBS -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
