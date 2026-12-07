#! /bin/bash
# db1.hpc.lsu.edu submitscript (script "sing"), ported from simfactory2
# mdb/submitscripts/db-sing-nv.sub. Serves the Singularity build flavors (the
# et-sing and et-sing-cpu build universes; upstream db-sing-cpu reused
# db-sing-nv's submitscript). The GPU directives (--gpus-per-task, --gres)
# apply to both; --gres is per node (@GPUS_PER_NODE@), as in default.sh, and
# --gpus-per-task carries the §8.5 GPUS_PER_TASK topology variable (see
# default.sh).
#
# The old script used simfactory's ternary
# expression @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@,
# which is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1). The mail
# directives share one line, which @KNOB-OR-DROP-LINE(mail)@ drops when no
# address is set.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@/@NUM_THREADS@ -> TASKS/CPUS_PER_TASK
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
#
# Account required: LSU/LONI clusters reject a job without an allocation. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH -A @KNOB(allocation)@
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --cpus-per-task @CPUS_PER_TASK@
#SBATCH --gpus-per-task @GPUS_PER_TASK@
#SBATCH --gres=gpu:@GPUS_PER_NODE@
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
