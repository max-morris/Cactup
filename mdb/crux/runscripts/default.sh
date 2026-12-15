#!/bin/bash
# Crux runscript (script "default"), ported from simfactory2
# mdb/runscripts/crux.run.
#
# The old script used computed float templates (simfactory's @(…)@) —
#   @(1.0*(@NODE_PROCS@*@NUM_THREADS@)/@MAX_CPUS_PER_NODE@)@   (OpenMP threads per core)
#   @(@NODE_PROCS@*@NUM_THREADS@)@               (OpenMP threads per node)
# The cores used on each node are @CPUS_PER_NODE@ (design §6.3); the float ratios
# are worked out when the job runs, by ratio() below. Variable renames vs. simfactory (design §6.3):
# NUM_PROCS -> TASKS, NODE_PROCS -> TASKS_PER_NODE, NUM_THREADS ->
# CPUS_PER_TASK. (The original wrote `env | sort > ENVIRONMENT` — no
# SIMFACTORY/ dir — kept verbatim.)
#
# Run-time arithmetic: a float ratio, printed as Python prints one ("4.0").
ratio() { awk -v a="$1" -v b="$2" 'BEGIN { x = a / b; if (x == int(x)) printf "%.1f\n", x; else print x }'; }

cd @RUNDIR@-active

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
env | sort > ENVIRONMENT

export OMP_PROC_BIND=true
export OMP_PLACES=cores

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
    mpiexec -n @TASKS@ --ppn @TASKS_PER_NODE@ --depth @CPUS_PER_TASK@ --cpu-bind depth --envlist OMP_NUM_THREADS,CACTUS_NUM_THREADS,CACTUS_NUM_PROCS,OMP_PROC_BIND,OMP_PLACES,LD_LIBRARY_PATH @EXECUTABLE@ -L 3 @PARFILE@
else
    gdb --args @EXECUTABLE@ -L 3 @PARFILE@
fi

echo "Stopping:"
date
