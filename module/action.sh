#!/system/bin/sh
MODDIR=${0%/*}
"$MODDIR/bin/wpctl" restart || exit 1
echo "Work Profile Controller: демон перезапущен"
