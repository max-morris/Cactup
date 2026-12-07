#! /bin/bash
# Slurm submit script for test suites (script "test"), written by
# `cactup machine create --kind slurm`. It is this machine's own copy: edit
# it to suit the site.
#
# The same directives as submitscripts/default.sh, without restart chaining:
# a test suite runs once. The job runs `cactup test run` on the compute node.
#SBATCH --partition=@VAR-OR-DROP-LINE(QUEUE)@
#SBATCH --account=@KNOB-OR-DROP-LINE(allocation)@
#SBATCH --time=@WALLTIME@
#SBATCH --nodes=@NODES@
#SBATCH --ntasks-per-node=@TASKS_PER_NODE@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --gpus-per-task=@VAR-OR-DROP-LINE(GPUS_PER_TASK)@
#SBATCH --job-name=@JOB_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --no-requeue
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@

cd @SOURCEDIR@
exec @CACTUP@ test run @TEST_NAME@ --installation=@ALIAS@ --test-dir=@TEST_DIR@ --machine=@MACHINE@ --results-id=@RESULTS_ID@
