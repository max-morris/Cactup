# A submit script reading a removed variable softly.
lines = ["#!/bin/sh"]
mail = globals().get("EMAIL", "")
if mail:
    lines.append("#SBATCH --mail-user={0}".format(mail))
lines.append(ENV_SETUP)
print("\n".join(lines))
