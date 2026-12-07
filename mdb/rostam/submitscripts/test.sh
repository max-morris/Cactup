#! /bin/bash
# rostam TEST submitscript — marked test = true in meta.toml.
# Same #SBATCH header as submitscripts/default.sh but no restart chaining
# (a testsuite is one-shot, design §11.6). Payload re-invokes
# `cactup test run` on the compute node.
#
# Account optional: not known to be required here. The allocation knob, which
# -a sets for one command; with none, the line is left out (an empty one makes
# the scheduler read the next directive as the account).
#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --cpus-per-task @CPUS_PER_TASK@
#SBATCH --gpus-per-task @VAR-OR-DROP-LINE(GPUS_PER_TASK)@ --gres=gpu:@GPUS_PER_NODE@
#SBATCH -J @TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
