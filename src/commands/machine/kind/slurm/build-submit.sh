#! /bin/bash
# Slurm build submit script (script "default"), written by
# `cactup machine create --kind slurm`. `cactup build submit` uses it to
# compile on a compute node; the job shape comes from [build] in meta.toml.
# It is this machine's own copy: edit it to suit the site.
#
# The build applies the build-phase env-setup itself; the setup that cactup
# puts after these directives only has to reach the cactup binary.
#SBATCH --partition=@VAR-OR-DROP-LINE(QUEUE)@
#SBATCH --account=@KNOB-OR-DROP-LINE(allocation)@
#SBATCH --time=@WALLTIME@
#SBATCH --nodes=@NODES@
#SBATCH --ntasks=@TASKS@
#SBATCH --cpus-per-task=@CPUS_PER_TASK@
#SBATCH --job-name=@JOB_NAME@
#SBATCH --mail-type=@KNOB-OPTIONAL(mail-type, ALL)@ --mail-user=@KNOB-OR-DROP-LINE(mail)@
#SBATCH --output=@STDOUT_FILE@
#SBATCH --error=@STDERR_FILE@

cd @SOURCEDIR@
exec @CACTUP@ build run @CONFIGURATION@ --installation=@ALIAS@ --config-dir=@CONFIG_DIR@ --machine=@MACHINE@ --attempt-id=@ATTEMPT_ID@
