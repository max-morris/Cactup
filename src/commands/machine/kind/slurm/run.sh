#! /bin/bash
# Slurm run script (script "default"), written by
# `cactup machine create --kind slurm`. It runs inside the allocation that
# submitscripts/default.sh requested, so srun takes the node and task layout
# from there. It is this machine's own copy: edit it to suit the site.
#
# srun needs an MPI built with Slurm support (PMI or PMIx), which most
# cluster MPIs are. Where it is not, launch with
#   mpirun -np @TASKS@ @EXECUTABLE@ -L 3 @PARFILE@

echo "Preparing:"
set -x
set -e

cd @RUNDIR@-active

echo "Checking:"
pwd
hostname
date

echo "Environment:"
export CACTUS_NUM_PROCS=@TASKS@
export CACTUS_NUM_THREADS=@CPUS_PER_TASK@
export GMON_OUT_PREFIX=gmon.out
export OMP_NUM_THREADS=@CPUS_PER_TASK@
export OMP_PLACES=cores
export OMP_STACKSIZE=8192
env | sort > .cactup/ENVIRONMENT

echo "Starting:"
export CACTUS_STARTTIME=$(date +%s)

# Since Slurm 22.05 srun no longer inherits --cpus-per-task from the batch
# job, so it is given again here.
time srun -n @TASKS@ --cpus-per-task=@CPUS_PER_TASK@ @EXECUTABLE@ -L 3 @PARFILE@

echo "Stopping:"
date
echo "Done."
