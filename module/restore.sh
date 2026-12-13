#!/system/bin/sh
# Аварийное восстановление: выполнить от root, если WebUI недоступен.
MODDIR=${0%/*}
"$MODDIR/bin/wpctl" stop
"$MODDIR/bin/wpctl" restore-all
echo "Готово. Все приложения, замороженные модулем, разморожены."
