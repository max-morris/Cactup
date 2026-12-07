#! /bin/bash
# golub TEST submitscript (script "test") — marked test = true in meta.toml
# (design §11.2). Same directive header as submitscripts/default.sh but
# WITHOUT restart chaining (a testsuite is
# one-shot — no recovery, no chain, design §11.6); the payload re-invokes
# `cactup test run` on the compute node with the §11.6 locator flags
# (--test-dir + --results-id) instead of `sim run`.
#
#PBS -q @QUEUE@
#PBS -r n
#PBS -l walltime=@WALLTIME@
# Account optional: not known to be required here. The allocation knob, which
# -a sets for one command; with none, the line is left out (an empty one makes
# the scheduler read the next directive as the account).
#PBS -A @KNOB-OR-DROP-LINE(allocation)@
#PBS -l nodes=@NODES@:ppn=@MAX_CPUS_PER_NODE@
#PBS -V
#PBS -N @TEST_NAME@
#PBS -m @KNOB-OPTIONAL(mail-type, abe)@
#PBS -o @STDOUT_FILE@
#PBS -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
