#! /bin/bash
# Slurm run script for test suites (script "test"), written by
# `cactup machine create --kind slurm`. Instead of launching one parameter
# file it runs `make <config>-testsuite`, and the Cactus test harness launches
# each test with the srun command below. It is this machine's own copy: edit
# it to suit the site.

echo "Preparing testsuite:"
set -x
set -e

cd @SOURCEDIR@

echo "Checking:"
pwd
hostname
date

export OMP_NUM_THREADS=@CPUS_PER_TASK@
export OMP_STACKSIZE=8192

# The harness substitutes $nprocs, $exe and $parfile itself; the single
# quotes keep them away from the shell.
export CCTK_TESTSUITE_RUN_PROCESSORS=@TASKS@
export CCTK_TESTSUITE_RUN_COMMAND='srun -n $nprocs --cpus-per-task=@CPUS_PER_TASK@ $exe $parfile'

# The harness writes each test's output under $TESTS_DIR/@CONFIGURATION@/,
# which keeps the source tree clean.
mkdir -p @TESTSUITE_RESULTS_DIR@
export TESTS_DIR=@TESTSUITE_RESULTS_DIR@

echo "Running testsuite (selection: '@TESTSUITE_SELECT@', empty = all):"
export CACTUS_STARTTIME=$(date +%s)

export CCTK_TESTSUITE_RUN_TESTS="@TESTSUITE_SELECT@"
make @CONFIGURATION@-testsuite PROMPT=no

echo "Stopping:"
date
echo "Done."
