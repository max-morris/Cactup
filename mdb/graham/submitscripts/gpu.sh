#! /bin/bash
# Graham submitscript (script "gpu", for the CUDA flavor), ported from
# simfactory2 mdb/submitscripts/graham-gpu.sub. Same as the "default" (CPU)
# submitscript plus the `--gres=gpu:p100` directive; serves the gpu queue.
#
# The old script used expression templates —
#   --cpus-per-task=@(int(32/@NODE_PROCS@))@   (== CPUS_PER_TASK)
#   @("@CHAINED_JOB_ID@" != "" ? "--dependency=afterany:…" : "")@
# — the first is the canonical CPUS_PER_TASK, the second
# is @VAR-OR-DROP-LINE(CHAINED_JOB_ID)@ here (design §6.1): with no job to chain to,
# the dependency line is dropped.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NUM_PROCS@ -> TASKS
#   --output/--error use STDOUT_FILE/STDERR_FILE (same
#     @RUNDIR@/@SIMULATION_NAME@.{out,err} defaults, but they honor -o/-e)
#   mail directives dropped without a mail knob (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# No partition directive: Compute Canada schedules by account (NO_QUEUE).
#
# Account optional: the Alliance charges a user's only account by default. The
# allocation knob, which -a sets for one command; with none, the line is left
# out (an empty one makes the scheduler read the next directive as the
# account).
#SBATCH --account=@KNOB-OR-DROP-LINE(allocation)@
#SBATCH --time=@WALLTIME@
#SBATCH --nodes=@NODES@ --ntasks=@TASKS@ --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --mem @MEMORY@MB
#SBATCH --gres=gpu:p100:@TASKS_PER_NODE@
#SBATCH --dependency=afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH --export=ALL
#SBATCH --job-name=@SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
