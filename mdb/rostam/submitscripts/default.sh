#! /bin/bash
# rostam submitscript for every partition. A GPU run asks for its GPUs:
# --gres is per node (@GPUS_PER_NODE@); a CPU run on medusa or buran asks
# for none: GPUS_PER_TASK is 0 there, which drops the line. --mpi=pmi2/pmix is an srun option (this cluster's
# sbatch does not accept it) and lives on the runscript launch line.
#
#
# Account optional: not known to be required here. The allocation knob, which
# -a sets for one command; with none, the line is left out (an empty one makes
# the scheduler read the next directive as the account).
#SBATCH -A @KNOB-OR-DROP-LINE(allocation)@
#SBATCH -p @QUEUE@
#SBATCH -t @WALLTIME@
#SBATCH -N @NODES@ -n @TASKS@
#SBATCH --cpus-per-task @CPUS_PER_TASK@
#SBATCH --gpus-per-task @VAR-OR-DROP-LINE(GPUS_PER_TASK)@ --gres=gpu:@GPUS_PER_NODE@
#SBATCH -d afterany:@VAR-OR-DROP-LINE(CHAINED_JOB_ID)@
#SBATCH -J @SHORT_SIMULATION_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH -o @STDOUT_FILE@
#SBATCH -e @STDERR_FILE@
cd @SOURCEDIR@
exec @CACTUP@ sim run @SIMULATION_NAME@ --installation=@ALIAS@ --sim-dir=@SIMULATION_DIR@ --machine=@MACHINE@ --restart-id=@RESTART_ID@
