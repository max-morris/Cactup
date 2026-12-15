#! /bin/bash
# Crux TEST submitscript (script "test") — marked test = true in meta.toml
# (design §11.2). Same #PBS header as submitscripts/default.sh but WITHOUT
# restart chaining (a testsuite is one-shot — no recovery, no chain, design
# §11.6); the payload re-invokes `cactup test run` on the compute node with
# the §11.6 locator flags (--test-dir + --results-id) instead of `sim run`.
#
# A .sh script works here since the header is fully static: cactup inserts
# env-setup after the leading directive/comment block (design §6.1), so the
# #PBS lines stay on top. (This was a .py script back when env-setup was
# inserted right after the shebang.)
#PBS -q "@QUEUE@"
#PBS -r n
#PBS -l walltime=@WALLTIME@
# Account required: ALCF rejects a job without a project. The allocation knob,
# which -a sets for one command; with none, cactup refuses before submitting.
#PBS -A @KNOB(allocation)@
#PBS -l select=@NODES@:system=crux
#PBS -l place=scatter
#PBS -V
#PBS -l filesystems=home:eagle:grand
#PBS -N @TEST_NAME@
#PBS -m @KNOB-OPTIONAL(mail-type, abe)@
#PBS -o @STDOUT_FILE@
#PBS -e @STDERR_FILE@
cd @SOURCEDIR@ || exit 1
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
