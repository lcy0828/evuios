#!/bin/bash
# 每次启用前以最高权限运行一次。写进 $EVUIOS_MODULE_FILES 的文件，会出现在车机里同样的位置，停用后恢复原样。
# 在车上现有的文件上修改，比带一份改好的更能适应车机升级。这里给 /etc/hosts 加一行。
set -euo pipefail

mkdir -p "$EVUIOS_MODULE_FILES/etc"
{
    cat /etc/hosts
    echo '127.0.0.1 __NAME__.example'
} >"$EVUIOS_MODULE_FILES/etc/hosts"
echo "车机系统 $EVUIOS_FIRMWARE，已经准备好"
