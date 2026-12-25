#!/bin/sh
set -eu
echo "stopped" > "${EVUIOS_DATA_DIR:-/tmp}/service.state"
