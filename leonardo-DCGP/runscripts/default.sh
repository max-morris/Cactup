#! /bin/bash
# LEONARDO DCGP runscript (script "default"), ported from simfactory2
# mdb/runscripts/leonardo-DCGP.run.
#
# The old script used computed float templates (simfactory's @(…)@) —
#   @(1.0*@NUM_PROCS@/@NODES@)@                       (MPI processes per node)
#   @(1.0*(@NUM_PROCS@*@NUM_THREADS@)/(@NODES@*@MAX_CPUS_PER_NODE@))@ (OpenMP threads per core)
#   @PPN_USED@                                        (OpenMP threads per node)
# The cores used on each node are @CPUS_PER_NODE@ (design §6.3); the float ratios
# are worked out when the job runs, by ratio() below. Variable renames vs. simfactory (design §6.3):
# NUM_PROCS -> TASKS, NUM_THREADS -> CPUS_PER_TASK. Metadata dir SIMFACTORY/
# -> .cactup/ (design §9.3).
#
# Run-time arithmetic: a float ratio, printed as Python prints one ("4.0").
ratio() { awk -v a="$1" -v b="$2" 'BEGIN { x = a / b; if (x == int(x)) printf "%.1f\n", x; else print x }'; }

echo "Preparing:"
set -x                          # Output commands
set -e                          # Abort on errors

cd @RUNDIR@-active

echo "Checking:"
pwd
hostname
date

echo "Environment:"
export GMON_OUT_PREFIX=gmon.out
export OMP_NUM_THREADS=@CPUS_PER_TASK@
export CACTUS_NUM_PROCS=@TASKS@
export CACTUS_NUM_THREADS=@CPUS_PER_TASK@
env > .cactup/ENVIRONMENT

export MPI_PROCESS_PER_NODE=$(ratio @TASKS@ @NODES@)
export MPI_PROCESS=@TASKS@

echo "Job setup:"
echo "   Allocated:"
echo "      Nodes:                      @NODES@"
echo "      Cores per node:             @MAX_CPUS_PER_NODE@"
echo "   SLURM setting"
echo "      SLURM_NNODES :  ${SLURM_NNODES}"
echo "      SLURM_NPROCS :  ${SLURM_NPROCS}"
echo "      SLURM_NTASKS :  ${SLURM_NTASKS}"
echo "      SLURM_CPUS_ON_NODE  :  ${SLURM_CPUS_ON_NODE}"
echo "      SLURM_CPUS_PER_TASK :  ${SLURM_CPUS_PER_TASK}"
echo "      SLURM_TASKS_PER_NODE:  ${SLURM_TASKS_PER_NODE}"
echo "   Running:"
echo "      MPI processes:              @TASKS@"
echo "      OpenMP threads per process: @CPUS_PER_TASK@"
echo "      MPI processes per node:     $(ratio @TASKS@ @NODES@)"
echo "      OpenMP threads per core:    $(ratio @CPUS@ $(( @NODES@ * @MAX_CPUS_PER_NODE@ )))"
echo "      OpenMP threads per node:    @CPUS_PER_NODE@"

export I_MPI_DEBUG=5

ulimit -c unlimited
export decfort_dump_flag=TRUE

echo "Starting:"

srun @EXECUTABLE@ -L 1 @PARFILE@

echo "Stopping:"
date

echo "Done."
