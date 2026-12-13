#!/system/bin/sh
MODDIR=${0%/*}
"$MODDIR/bin/wpctl" restart
echo "Work Profile Controller: демон перезапущен"
