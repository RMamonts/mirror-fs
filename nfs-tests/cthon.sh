#!/usr/bin/env bash
# Run cthon04 against mirror-fs over NFSv3. Args go to cthon.py.
# Needs sudo (server, mount). Drop ,nolock and ensure rpcbind + rpc.statd are running for lock tests.
# Override CTHON_ROOT to change the work dir.
set -euo pipefail
cd "$(dirname "$0")/.."
. nfs-tests/lib.sh

root=${CTHON_ROOT:-/tmp/cthon}
serve $root export
mount_export export ,nolock
python3 nfs-tests/cthon.py --mount $root/mnt --log $root/log.txt "$@"
