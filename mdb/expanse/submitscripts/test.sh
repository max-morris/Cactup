#! /bin/bash
# expanse TEST submitscript (script "test") — marked test = true in meta.toml
# (design §11.2). Same #SBATCH header as submitscripts/default.sh but WITHOUT
# restart chaining (a testsuite is one-shot — no recovery, no chain, design
# §11.6); the payload re-invokes `cactup test run` on the compute node with
# the §11.6 locator flags (--test-dir + --results-id) instead of `sim run`.
#
# It serves the compute queue alone, so --mem is 0, as in default.sh; the
# mail directives share one line, which @KNOB-OR-DROP-LINE(mail)@ drops when
# no address is set.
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
#SBATCH -J @TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --no-requeue
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
