#!/system/bin/sh
ui_print "- Work Profile Controller"

DATA=/data/adb/wpctl
def=en
case "$(/system/bin/getprop persist.sys.locale 2>/dev/null)" in
  ru*) def=ru ;;
esac
if [ -f "$DATA/config.json" ]; then
  cur=$(/system/bin/sed -n 's/.*"lang"[[:space:]]*:[[:space:]]*"\([a-z][a-z]\)".*/\1/p' "$DATA/config.json" 2>/dev/null | /system/bin/head -n 1)
  case "$cur" in
    ru|en) def=$cur ;;
  esac
fi

ui_print "- Language / Язык"
ui_print "  Volume Up   -> English"
ui_print "  Volume Down -> Русский"

sel=""
if [ -x /system/bin/getevent ] && [ -x /system/bin/timeout ]; then
  i=0
  while [ "$i" -lt 12 ]; do
    ev=$(/system/bin/timeout 1 /system/bin/getevent -qlc 1 2>/dev/null)
    case "$ev" in
      *KEY_VOLUMEUP*)
        sel=en
        break
        ;;
      *KEY_VOLUMEDOWN*)
        sel=ru
        break
        ;;
    esac
    i=$((i + 1))
  done
fi
[ -z "$sel" ] && sel="$def"
case "$sel" in
  ru|en) ;;
  *) sel=en ;;
esac

if [ "$sel" = "ru" ]; then
  ui_print "- Установка модуля..."
else
  ui_print "- Installing the module..."
fi

chown -R 0:0 "$MODPATH"
find "$MODPATH" -type d -exec chmod 0755 {} +
find "$MODPATH" -type f -exec chmod 0644 {} +
chmod 0755 "$MODPATH/bin/wpctl" "$MODPATH"/*.sh
"$MODPATH/bin/wpctl" version >/dev/null || abort "! Cannot run wpctl / Не удалось запустить wpctl"
mkdir -p "$DATA"
chmod 0700 "$DATA"

saved=0
"$MODPATH/bin/wpctl" cfg lang=$sel >/dev/null 2>&1 && saved=1

if [ "$sel" = "ru" ]; then
  if [ "$saved" = 1 ]; then
    ui_print "- Готово. Язык интерфейса: русский."
  else
    ui_print "- Не удалось сохранить язык; будет выбран язык системы."
  fi
  ui_print "- Перезагрузите устройство и откройте WebUI в менеджере."
else
  if [ "$saved" = 1 ]; then
    ui_print "- Done. Interface language: English."
  else
    ui_print "- Could not save the language; the system language will be used."
  fi
  ui_print "- Reboot and open the WebUI in your root manager."
fi
