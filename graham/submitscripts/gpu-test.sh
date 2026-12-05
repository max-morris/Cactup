#! /bin/bash
# Graham TEST submitscript (script "gpu-test") — marked test = true in meta.toml
# (design §11.2). Same #SBATCH header as submitscripts/gpu.sh but WITHOUT
# restart chaining (a testsuite is one-shot — no recovery, no chain, design
# §11.6); the payload re-invokes `cactup test run` on the compute node with
# the §11.6 locator flags (--test-dir + --results-id) instead of `sim run`.
#
# The mail directives share one line, which @KNOB-OR-DROP-LINE(mail)@ drops when no
# email is set (design §6.1).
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
#SBATCH --export=ALL
#SBATCH --job-name=@TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
