#!/system/bin/sh
MODDIR=${0%/*}
"$MODDIR/bin/wpctl" stop >/dev/null 2>&1
"$MODDIR/bin/wpctl" restore-all >/dev/null 2>&1
rm -rf /data/adb/wpctl
