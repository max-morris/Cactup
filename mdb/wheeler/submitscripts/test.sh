#! /bin/bash
# wheeler TEST submitscript (script "test") — marked test = true in
# meta.toml (design §11.2). Same #SBATCH header as submitscripts/default.sh
# but WITHOUT restart chaining (a testsuite is one-shot — no recovery, no
# chain, design §11.6); the payload re-invokes `cactup test run` on the
# compute node with the §11.6 locator flags (--test-dir + --results-id)
# instead of `sim run`.
#
# -n is @CPUS@, TASKS × CPUS_PER_TASK (Wheeler allocates one SLURM task per
# *core*, not per MPI rank).
#
# Account optional: the old ini declared no allocation. The allocation knob,
# which -a sets for one command; with none, the line is left out (an empty one
# makes the scheduler read the next directive as the account).
#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @CPUS@
#SBATCH -J @TEST_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
