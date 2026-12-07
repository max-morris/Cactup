#! /bin/bash
# db1.hpc.lsu.edu TEST submitscript (script "sing-test") — marked test = true
# in meta.toml (design §11.2). Same #SBATCH header as submitscripts/sing.sh
# (including the verbatim GPU directives) but WITHOUT restart chaining (a
# testsuite is one-shot — no recovery, no chain, design §11.6); the payload
# re-invokes `cactup test run` on the compute node with the §11.6 locator
# flags (--test-dir + --results-id) instead of `sim run`.
#
# --gres is per node (@GPUS_PER_NODE@); the mail directives share one line,
# which @KNOB-OR-DROP-LINE(mail)@ drops when no address is set.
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
#SBATCH -J @TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
