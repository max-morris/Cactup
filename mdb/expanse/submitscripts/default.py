# expanse submitscript (script "default"), ported from simfactory2
# mdb/submitscripts/expanse.sub.
#
# .py script (design §6.1): the old script used TWO expression templates —
#   --mem=@("@QUEUE@" == "compute" ? "0" : "249208M")@
#   @("@CHAINED_JOB_ID@" != "" ? "-d afterany:@CHAINED_JOB_ID@" : "")@
# — and cactup's @NAME@ engine is literal-only (D7); both conditionals move
# into Python.
#
# Changes vs. simfactory (design §6.3, §8.3.1):
#   @NODE_PROCS@/@NUM_THREADS@ -> TASKS_PER_NODE/CPUS_PER_TASK
#   -o/-e use STDOUT_FILE/STDERR_FILE (same @RUNDIR@/@SIMULATION_NAME@.{out,err}
#     defaults, but they honor cactup's -o/-e flags)
#   mail directives guarded by `if mail:` (the old script emitted them always)
#   @SIMFACTORY@ run --basedir=… -> @CACTUP@ sim run --installation/--sim-dir/
#     --machine (the compute-node re-invocation locator)
# The old script named the job -J @SIMULATION_NAME@ (the full name); kept.

lines = ["#! /bin/bash"]
lines.append("#SBATCH -t {0}".format(WALLTIME))
# Account required: SDSC Expanse rejects a job without an account. The
# allocation knob, which -a sets for one command; with none, cactup refuses
# before submitting, naming both.
allocation = knob("allocation", "")
if not allocation:
    raise CactupError(
        "{0} needs an allocation: pass -a ACCOUNT, or set it once with "
        "`cactup knob allocation ACCOUNT`".format(MACHINE)
    )
lines.append("#SBATCH --account={0}".format(allocation))
lines.append("#SBATCH --partition={0}".format(QUEUE))
lines.append("#SBATCH --nodes={0}".format(NODES))
lines.append("#SBATCH --mem={0}".format("0" if QUEUE == "compute" else "249208M"))
lines.append("#SBATCH --ntasks-per-node={0}".format(TASKS_PER_NODE))
lines.append("#SBATCH --cpus-per-task={0}".format(CPUS_PER_TASK))
lines.append("#SBATCH --export=ALL")
lines.append("#SBATCH -J {0}".format(SIMULATION_NAME))
mail = knob("mail", "")
if mail:
    lines.append("#SBATCH --mail-type={0}".format(knob("mail-type", "ALL")))
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append("#SBATCH --no-requeue")
if CHAINED_JOB_ID:
    lines.append("#SBATCH -d afterany:{0}".format(CHAINED_JOB_ID))
lines.append("#SBATCH -o {0}".format(STDOUT_FILE))
lines.append("#SBATCH -e {0}".format(STDERR_FILE))

# env-setup is NOT auto-prepended for .py scripts (design §6.1); place it
# after the directive header.
lines.append(ENV_SETUP)

lines.append("cd {0}".format(SOURCEDIR))
lines.append(
    "exec {0} sim run {1} --installation={2} --sim-dir={3} --machine={4}"
    " --restart-id={5}".format(
        CACTUP, SIMULATION_NAME, ALIAS, SIMULATION_DIR, MACHINE,
        RESTART_ID,
    )
)

print("\n".join(lines))
