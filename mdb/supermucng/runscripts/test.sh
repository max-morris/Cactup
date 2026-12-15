#! /bin/bash
# supermucng TEST runscript (script "test") — marked test = true in meta.toml
# (design §11.2). Instead of launching a parfile like runscripts/default.py,
# it drives `make <config>-testsuite` and lets the Cactus flesh harness launch
# each test (design §11.6). The launcher mirrors default.py's mpiexec (per-test
# task count via $nprocs).
#
# Testsuite-only variables (design §11.9): TESTSUITE_RESULTS_DIR (where the
# harness output must land, under test-home) and TESTSUITE_SELECT (which
# tests to run; empty = all).
# env-setup is auto-prepended by cactup for .sh scripts (design §6.1).

echo "Preparing testsuite:"
set -x                          # Output commands
set -e                          # Abort on errors

cd @SOURCEDIR@

set +x -v # -x is too verbose
module load slurm_setup
set -x +v

echo "Checking:"
pwd
hostname
date

# Same environment block as runscripts/default.py.
export CACTUS_SET_THREAD_BINDINGS=1
export CXX_MAX_TASKS=500
export GMON_OUT_PREFIX=gmon.out
export OMP_MAX_TASKS=500
export OMP_NUM_THREADS=@CPUS_PER_TASK@
export OMP_STACKSIZE=8192       # kByte
export PTHREAD_MAX_TASKS=500
export I_MPI_PIN_CELL=core
export I_MPI_PIN_DOMAIN=omp:compact

# The flesh testsuite harness substitutes the literal placeholders
# $nprocs/$exe/$parfile into this command (design §11.6); single quotes keep
# them out of the shell's hands. The launcher mirrors runscripts/default.py.
export CCTK_TESTSUITE_RUN_PROCESSORS=@TASKS@
export CCTK_TESTSUITE_RUN_COMMAND='mpiexec -n $nprocs $exe $parfile'

# Redirect testsuite output into test-home (design §11.6): the flesh harness
# honors TESTS_DIR and writes each test's run dirs plus summary.log under
# @CONFIGURATION@/ inside it, keeping the source tree clean.
mkdir -p @TESTSUITE_RESULTS_DIR@
export TESTS_DIR=@TESTSUITE_RESULTS_DIR@

echo "Running testsuite (selection: '@TESTSUITE_SELECT@', empty = all):"
export CACTUS_STARTTIME=$(date +%s)

export CCTK_TESTSUITE_RUN_TESTS="@TESTSUITE_SELECT@"
make @CONFIGURATION@-testsuite PROMPT=no

echo "Stopping:"
date
echo "Done."
