#! /bin/bash
# cosma8 TEST submitscript (script "test") — marked test = true in meta.toml
# (design §11.2). Same #SBATCH header as submitscripts/default.sh but WITHOUT
# restart chaining (a testsuite is one-shot — no recovery, no chain, design
# §11.6); the payload re-invokes `cactup test run` on the compute node with
# the §11.6 locator flags (--test-dir + --results-id) instead of `sim run`.
#
# The mail directives share one line, which @KNOB-OR-DROP-LINE(mail)@ drops when no
# email is set (design §6.1).
#SBATCH -t @WALLTIME@
#SBATCH -p @QUEUE@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH -J @TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
# Account required: DiRAC COSMA rejects a job without a project. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
#SBATCH -A @KNOB(allocation)@
cd @SOURCEDIR@
module load openmpi/5.0.3
module load fftw/3.3.10
module load gnu_comp/14.1.0
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
