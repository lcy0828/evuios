#!/bin/sh
set -eu
echo "active" > "${EVUIOS_DATA_DIR:-/tmp}/ota_guard.state"
