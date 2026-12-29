+++
title = "CLI Reference"
description = "Complete cactup command-line interface documentation"
+++

# cactup Command-Line Interface

The reference below is **generated directly from cactup's command definitions**, so it always matches the version that you have installed. For task-oriented guides, start with the [User Guide](../users/getting-started.html).

## Full command reference

Most commands read `cactup <SUBJECT> <VERB> [NAME] [OPTIONS]`: `cactup sim submit bbh`, `cactup config list`. `cactup installation` is another spelling of `cactup inst`.

The common commands come first, in this page as in `cactup --help`. `cactup <COMMAND> --help` prints the same for one command.

A command shows the options that it uses. Every command also accepts the other global options, so an alias such as `alias cactup='cactup --machine mel5'` works with all of them. `--no-validate-certs` covers every connection made by any command, updates of cactup and of the machine database included. A job option such as `--nodes` on a build that runs here is ignored with a warning.

The help says in one line what an option does. What follows from it is in the guides. Two of the global options accept a risk; read about them before you use them:

- `--risky-allow-untrusted-artifacts` builds code that nobody has reviewed, and sends your Cactarium token with the requests: see [Code that nobody has reviewed](../users/sharing-simulations.html#code-that-nobody-has-reviewed).
- `--no-validate-certs` lets anyone on the network replace the code that you download, and read your passwords: see [When certificates cannot be validated](../users/updating.html#when-certificates-cannot-be-validated).

`cactup releases`, `cactup install`, and `cactup inst refetch` read the releases of the Einstein Toolkit from `https://bitbucket.org/einsteintoolkit/manifest.git`, unless `--manifest-url` names another git repository. The machine is found by the host's name: `--hostname`, else the text in `~/.hostname`, else the name that the system gives (see [Machine Discovery](../authors/machine-discovery.html)), and `--machine` skips the search.

{{cactup:cli}}

## Exit codes

- `0` — Success
- `1` — General error (a command failed at runtime)
- `2` — CLI argument error (invalid flags or arguments)

## Environment variables

- `CACTUP_HOME` — An absolute path that is cactup's root directory (the installer honors it too). Every `~/.cactup` below means this directory when it is set. When it is unset, the root defaults to `.cactup` under your home directory. See [Updating cactup](../users/updating.html#moving-cactups-home-cactup_home).
- Scheduler variables (e.g. `SLURM_JOB_ID`, `PBS_JOBID`) — how cactup detects whether it is running inside a job allocation. Which variables matter is declared per machine via `[scheduler].allocation-env`.
- `@ENV(NAME)@` tokens in MDB templates, parfiles and paths read arbitrary environment variables at use time; `@ENV-OPTIONAL(NAME)@` and `@ENV-OPTIONAL(NAME, default)@` tolerate an unset one — see [Scripts & Variables](../authors/scripts-and-variables.html#substitution-rules).

## Knobs and `-K`

Knobs are per-machine default values stored in `~/.cactup/database.json` and
managed with `cactup knob` (standard knobs such as `allocation` and `queue`, plus
user-defined custom knobs created with `-c`). The global `-K NAME=VALUE` flag —
also spelled `-K NAME VALUE`, repeatable, accepted before or after the
subcommand — overlays a knob for one command without storing it. Templates read
knobs with `@KNOB(name)@`; see [Running Simulations](../users/running-simulations.html#knobs).

## Directory layout

- `~/.cactup/` — cactup's root: metadata, database, and caches.
- `~/.cactup/bin/cactup` — a symbolic link to the current build,
  `~/.cactup/bin/cactup-<build>`. Every build keeps its own file so that jobs
  run the build that they were submitted with; a build replaced by an update is
  marked by `cactup-<build>.retired`; only `cactup update --prune` deletes
  builds retired more than 30 days ago. See
  [Updating cactup](../users/updating.html).
- `~/.cactup/update-check` — when cactup last checked for a new build (at most
  once every 24 hours).
- `~/.cactup/mdb/` — the system machine database, managed by cactup; never
  edit it:
  - `repo/` — a git repository holding the published `mdb` branch;
  - `<commit>/` — one exported revision per commit in use;
  - `gen-<N>` — a symbolic link to the revision that cactup builds of
    generation `N` use, refreshed at most every 6 hours.
- `~/.cactup/mdb-builtin/` — the built-in `generic` machine, unpacked from
  the binary when no system machine database provides one.
- `~/.cactup/machines/` — your own machine definitions (the user overlay).
- `~/.cactup/machine-backups/<name>/generation-<N>/` — a machine's files as
  they were before cactup brought it forward from MDB generation `N`. Kept
  until you remove them.
- `~/.cactup/refetch-backups/<alias>/<timestamp>/` — files backed up before
  `cactup inst refetch --overwrite-modified` (or `-f`, or a targeted
  `--overwrite <name>`) fetches over a repo with local changes.
- Install prefix (default `~/.cactup/cacti/`) — Cactus source trees and builds; override with `--install-prefix`.
- `<installation root>/.cactup/fetch-state.toml` — per-repo record of what
  `cactup` itself fetched into an installation; `refetch --prune` only ever
  removes repos recorded here.
- `<installation root>/.cactup/thornlists/` — timestamped snapshots of an
  installation's live thornlist, taken before `refetch --replace-thornlist`
  (or `-f`) overwrites it.
- `<installation root>/Cactus/repos/` — the fetched component repos backing
  the arrangement symlinks under `Cactus/arrangements/`. `cactup inst
  delta` reports how these differ from the last fetch; `cactup config delta`
  reports how they differ from a config's last build.
- `<installation root>/Cactus/configs/<name>/cactup-config.toml` — a config's
  build metadata, including the per-repo source state that it was built from, which
  is what lets a later `cactup build` notice edited or refetched sources.
- `simulation-home` / `test-home` — simulation and test-suite output roots, set per machine or by the knobs of the same names (fallbacks `~/.cactup/simulations/` and `~/.cactup/tests/`).
- `~/.cactup/inputs/` — inputs downloaded by `cactup import` for simulations, and archives that it unpacked (the machine's `inputs-home`, or the knob of that name, moves it; `cactup cache inputs` lists it).
- `<install-home>/.cactup-build-cache/` — the build cache's objects, beside the installations (the `build-cache-home` knob moves it; `cactup cache stats` says where it is).
