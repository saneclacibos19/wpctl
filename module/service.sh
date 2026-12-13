#!/system/bin/sh
MODDIR=${0%/*}
[ -e "$MODDIR/disable" ] && exit 0
i=0
while [ "$(getprop sys.boot_completed)" != "1" ] && [ $i -lt 600 ]; do
  sleep 1
  i=$((i + 1))
done
"$MODDIR/bin/wpctl" start >/dev/null 2>&1
