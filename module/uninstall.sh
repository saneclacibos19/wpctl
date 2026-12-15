#!/system/bin/sh
MODDIR=${0%/*}
sh "$MODDIR/restore.sh" || exit 1
rm -rf /data/adb/wpctl
