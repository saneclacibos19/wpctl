#!/system/bin/sh
# Аварийное восстановление: выполнить от root, если WebUI недоступен.
MODDIR=${0%/*}
"$MODDIR/bin/wpctl" stop || exit 1
"$MODDIR/bin/wpctl" restore-all || exit 1
echo "Готово. Все приложения, замороженные модулем, разморожены."
