#! /bin/bash
# Frontier TEST submitscript (script "test") — marked test = true in
# meta.toml (design §11.2). Same #SBATCH header as submitscripts/default.sh
# but WITHOUT restart chaining (a testsuite is one-shot — no recovery, no
# chain, design §11.6); the payload re-invokes `cactup test run` on the
# compute node with the §11.6 locator flags (--test-dir + --results-id)
# instead of `sim run`.
#
# The mail directives share one line, which @KNOB-OR-DROP-LINE(mail)@ drops when no
# email is set (design §6.1).
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
# Account required: OLCF rejects a job without a project account. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH --account=@KNOB(allocation)@
#SBATCH --job-name=@TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --time=@WALLTIME@
#SBATCH --partition=@QUEUE@
#SBATCH --nodes=@NODES@
#SBATCH --gpus-per-node=@TASKS_PER_NODE@
#SBATCH --gpu-bind=closest
#SBATCH --cpus-per-task=1
#SBATCH --export=ALL
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
