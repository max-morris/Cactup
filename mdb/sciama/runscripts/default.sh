#! /bin/bash
# Sciama runscript (script "default"), ported from simfactory2
# mdb/runscripts/sciama.run.
#
# The old script used computed float templates (simfactory's @(…)@) —
#   @(1.0*@NUM_PROCS@/@NODES@)@                       (MPI processes per node)
#   @(1.0*(@NUM_PROCS@*@NUM_THREADS@)/(@NODES@*@MAX_CPUS_PER_NODE@))@ (OpenMP threads per core)
# The cores used on each node are @CPUS_PER_NODE@ (design §6.3); the float ratios
# are worked out when the job runs, by ratio() below. Other rewrites
# (design §6.3): NUM_PROCS -> TASKS, NUM_THREADS -> CPUS_PER_TASK,
# (PPN_USED/NUM_THREADS) -> TASKS_PER_NODE (equal by definition),
# @ENV(MPIROOT)@ -> the shell's ${MPIROOT} (runtime environment read),
# metadata dir SIMFACTORY/ -> .cactup/ (§9.3; .cactup/NODES is also read by
# the machine's exec-host command).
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
cat ${PBS_NODEFILE} > .cactup/NODES

echo "Environment:"
module load intel_comp/2019.2
module load openmpi/4.0.1
echo "Environment:"
export CACTUS_NUM_PROCS=@TASKS@
export CACTUS_NUM_THREADS=@CPUS_PER_TASK@
export GMON_OUT_PREFIX=gmon.out
export OMP_NUM_THREADS=@CPUS_PER_TASK@
export MPIDIR=${MPIROOT}
export MPD_NODEFILE=mpd_nodefile
export MPI_NODEFILE=mpi_nodefile

echo "Starting:"
uniq ${PBS_NODEFILE} > ${MPD_NODEFILE}
for node in $(cat ${MPD_NODEFILE}); do
    for ((proc=0; $proc<@TASKS_PER_NODE@; proc=$proc+1)); do
        echo ${node}
    done
done > ${MPI_NODEFILE}
export CACTUS_STARTTIME=$(date +%s)

env | sort > .cactup/ENVIRONMENT

echo "Job setup:"
echo "   Allocated:"
echo "      Nodes:                      @NODES@"
echo "      Cores per node:             @MAX_CPUS_PER_NODE@"
echo "   Running:"
echo "      MPI processes:              @TASKS@"
echo "      OpenMP threads per process: @CPUS_PER_TASK@"
echo "      MPI processes per node:     $(ratio @TASKS@ @NODES@)"
echo "      OpenMP threads per core:    $(ratio @CPUS@ $(( @NODES@ * @MAX_CPUS_PER_NODE@ )))"
echo "      OpenMP threads per node:    @CPUS_PER_NODE@"

if [ @RUNDEBUG@ -eq 0 ]
then
	time ${MPIDIR}/bin/mpirun -v --mca btl openib,self --mca mpi_leave_pinned 0 -np @TASKS@ -npernode @TASKS_PER_NODE@ @EXECUTABLE@ -L 3 @PARFILE@
fi

echo "Stopping:"
date

echo "Done."
