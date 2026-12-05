#! /bin/bash
# MARCONI A3 submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/marconiA3.sub.
#
# The old script used expression templates —
#   --ntasks-per-node @(@NUM_PROCS@/@NODES@)@   (== TASKS_PER_NODE)
#   @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@
# — the first is the canonical TASKS_PER_NODE, the second
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_THREADS@ -> CPUS_PER_TASK
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives dropped without a mail knob (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# Kept verbatim: BOTH partition directives from the old script (`-p @QUEUE@`
# followed by the hardcoded `--partition skl_usr_prod` — the later directive
# wins in SLURM), --mem 120000, and the `sleep 10` before the payload.
#
# Account required: CINECA rejects a job without an account. The allocation
# knob, which -a sets for one command; with none, cactup refuses before
# submitting, naming both.
#SBATCH -A @KNOB(allocation)@
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH --mem 120000
#SBATCH --partition skl_usr_prod
#SBATCH --nodes @NODES@
#SBATCH --ntasks-per-node @TASKS_PER_NODE@
#SBATCH --cpus-per-task @CPUS_PER_TASK@
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
sleep 10
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
