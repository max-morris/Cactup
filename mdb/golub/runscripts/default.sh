#!/bin/bash
# golub runscript (script "default"), ported from simfactory2
# mdb/runscripts/golub.run.
#
# The old script used computed float templates (simfactory's @(…)@) —
#   @(1.0*(@NODE_PROCS@*@NUM_THREADS@)/@MAX_CPUS_PER_NODE@)@   (OpenMP threads per core)
#   @(@NODE_PROCS@*@NUM_THREADS@)@               (OpenMP threads per node)
# The cores used on each node are @CPUS_PER_NODE@ (design §6.3); the float ratios
# are worked out when the job runs, by ratio() below. Variable renames vs. simfactory (design §6.3):
# NUM_PROCS -> TASKS, NODE_PROCS -> TASKS_PER_NODE, NUM_THREADS ->
# CPUS_PER_TASK. (The original had `env | sort > SIMFACTORY/ENVIRONMENT`
# commented out; kept commented, with the .cactup/ dir rename, §9.3.)
#
# Run-time arithmetic: a float ratio, printed as Python prints one ("4.0").
ratio() { awk -v a="$1" -v b="$2" 'BEGIN { x = a / b; if (x == int(x)) printf "%.1f\n", x; else print x }'; }

echo "Preparing:"
set -x                          # Output commands
set -e                          # Abort on errors

echo "Checking:"
pwd
hostname
date

echo "Environment:"
export CACTUS_NUM_PROCS=@TASKS@
export CACTUS_NUM_THREADS=@CPUS_PER_TASK@
export OMP_NUM_THREADS=@CPUS_PER_TASK@
#env | sort > .cactup/ENVIRONMENT

echo "Job setup:"
echo "   Allocated:"
echo "      Nodes:                      @NODES@"
echo "      Cores per node:             @MAX_CPUS_PER_NODE@"
echo "   Running:"
echo "      MPI processes:              @TASKS@"
echo "      OpenMP threads per process: @CPUS_PER_TASK@"
echo "      MPI processes per node:     @TASKS_PER_NODE@"
echo "      OpenMP threads per core:    $(ratio @CPUS_PER_NODE@ @MAX_CPUS_PER_NODE@)"
echo "      OpenMP threads per node:    @CPUS_PER_NODE@"

echo "Starting:"
export CACTUS_STARTTIME=$(date +%s)

if [ @RUNDEBUG@ -eq 0 ]; then
    # TODO: check if one needs to manually prune the hostfile so that running
    # with 1 taks per node works otherwise OpenMPI is sometimes picky with
    # ranks and sockets
    mpirun -np @TASKS@ --map-by numa:PE=@CPUS_PER_TASK@ @EXECUTABLE@ -L 3 @PARFILE@
else
    gdb --args @EXECUTABLE@ -L 3 @PARFILE@
fi

echo "Stopping:"
date
