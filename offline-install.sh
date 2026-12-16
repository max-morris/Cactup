#!/bin/sh
# Install cactup from this directory, without internet access. Takes the
# options of cactup-init.sh, which does the work.
#
# CI puts this in cactup-offline.tar.gz as install.sh (ci/assemble-site.sh).
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
CACTUP_UPDATE_ROOT=$here
export CACTUP_UPDATE_ROOT
exec sh "$here/cactup-init.sh" "$@"
