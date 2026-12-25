#!/bin/sh
set -eu
echo "restored_oem" > "${EVUIOS_DATA_DIR:-/tmp}/ota_guard.state"
