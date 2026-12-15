# Work Profile Controller

Модуль управляет приложениями основного и рабочего профиля и Quiet Mode рабочего профиля. Профиль выбирается в настройках.
Кнопка «Изменить» — добавление и удаление приложений. Способы остановки: отключение, мягкая/жёсткая остановка, приостановка.
Статус приложения: «Активно» при живом процессе, «Остановлено» без процесса, «Отключено» и «Приостановлено» по состоянию системы. Кнопка «Включить остановленные» снимает отключение и приостановку, наложенные модулем, и флаг жёсткой остановки.

- WebUI: менеджер root → Модули → Work Profile Controller.
- Настройки: `/data/adb/wpctl/config.json`.
- Демон: `/data/adb/modules/wpctl/bin/wpctl daemon`.

Аварийное восстановление (root):

    sh /data/adb/modules/wpctl/restore.sh

или

    /data/adb/modules/wpctl/bin/wpctl stop
    /data/adb/modules/wpctl/bin/wpctl restore-all

Только выбранный профиль, без Quiet Mode:

    /data/adb/modules/wpctl/bin/wpctl restore-apps

Полная документация — в README репозитория.
