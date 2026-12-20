# Work Profile Controller

**English** · [Русский](README.ru.md)

A root module for Android that manages apps in the main and work profiles, and the work profile itself, through stock system calls. One Rust daemon, a Material 3 WebUI, and no APK, Zygisk, LSPosed, network access or PC.

[![Android 12 to 16](https://img.shields.io/badge/Android-12%E2%80%9316-3DDC84?logo=android&logoColor=white)](#installation)
[![arm64](https://img.shields.io/badge/ABI-arm64-5B5BD6)](#installation)
[![KernelSU / OriginSU](https://img.shields.io/badge/root-KernelSU%20%2F%20OriginSU-6E56CF)](#installation)
[![Rust](https://img.shields.io/badge/daemon-Rust-DEA584?logo=rust&logoColor=black)](#architecture-and-files)

**[Download wpctl-1.1.1.zip](dist/wpctl-1.1.1.zip)**

## Screenshots

| Work profile | Global rules and apps |
| --- | --- |
| <img src="docs/1-work-profile.jpg" width="300" alt="Work profile tab: state, manual turn-off and automation rules"> | <img src="docs/2-global-rules.jpg" width="300" alt="Global rules and the managed app list"> |

| Stop method | Profile apps |
| --- | --- |
| <img src="docs/3-stop-method.jpg" width="300" alt="Stop method picker with works and limits for each method"> | <img src="docs/4-profile-apps.jpg" width="300" alt="Profile apps picker with search and multiple selection"> |

## What it does

- Stops selected apps of the current profile (main or work) with the chosen method. Data, settings and accounts stay in place.
- After exit: freezes an app when it leaves the foreground, immediately or after a delay. The timer follows activity stops, not pauses, so dialogs, the notification shade, split screen and picture-in-picture do not count as leaving.
- After screen off: freezes an app when the screen turns off, immediately or after a delay. Turning the screen on cancels a pending timer.
- Four stop methods: Disable, Soft stop, Hard stop and Suspend.
- Real status in the app list and in the app details: `Active` while the app has a live process, `Stopped` when it does not, `Disabled` or `Suspended` according to the system state.
- `Turn on stopped apps` next to `Apply to all`: enables apps disabled by the module, unsuspends suspended ones and clears Android's `stopped` flag for enabled apps in the list. Apps disabled or suspended outside the module are left alone.
- Unfreeze on unlock: restores apps the module froze and leaves everything else alone.
- Edit mode: adds apps of the current profile and removes managed ones in one pass, with search, icons and multiple selection.
- Manual freeze and unfreeze. Removing an app from the list restores the state it had before.
- Global rules with per-app overrides, a per-app automation switch, and a one-tap return to the global rules.
- Two profiles, independent: the main one and the work one, each with its own apps, rules and stop method. One daemon serves both.
- Quiet Mode for the work profile: stop after inactivity, stop after screen off, enable on unlock, and manual on and off.
- WebUI in English and Russian, following the system language. Material 3 Expressive, light, dark and system themes, local assets only.

## Stop methods

| Method | Command | Behavior | Status while stopped |
| --- | --- | --- | --- |
| Disable (default) | `pm disable-user` + `am force-stop` | Full block. The module restores the app with `pm enable`. Most launchers hide the icon. | `Disabled` |
| Soft stop | `am stop-app` | Stops the processes. The app can open again right away. | `Stopped`; `Active` while it runs |
| Hard stop | `pm disable-user` + `am force-stop` | Same as Disable. The block survives reboots. Most launchers hide the icon. | `Disabled` |
| Suspend | `pm suspend` + `am force-stop` | Block with a grayed-out icon. The module restores the app with `pm unsuspend`. | `Suspended` |

You can override the global method in each app’s custom rules. The module records Hard stop as Disable. To keep an app blocked until you restore it manually, turn off `Unfreeze on unlock` in its active rules. Before launching it, open its card in the module and tap `Unfreeze`. Removing the app from the list or tapping `Turn on stopped apps` also clears the block. The same controls apply to Suspend. Only Soft stop is a one-off action.

Each rule set (global, app, profile) allows one active stop rule: after exit or inactivity, or after screen off. Turning one on turns the other off.

### Disable, Hard stop and the icon

`pm disable-user` cannot keep the colored icon without Zygisk or a launcher modification, because launchers filter disabled packages. The WebUI shows this warning next to the method. Suspend keeps a visible gray icon. The module re-enables a disabled package with `pm enable` on unfreeze or removal.

## Installation

Requirements: Android 12–16, arm64, and a KernelSU-compatible root manager (KernelSU, OriginSU, KazeSU). The main profile works on its own; Quiet Mode needs an existing managed work profile. 32-bit builds are not provided.

1. Download `wpctl-1.1.1.zip`.
2. Install the ZIP in the root manager. KazeSU accepts the KernelSU format.
3. Reboot so the manager applies the module at boot. For a manual `ksud` install without a reboot, run `/data/adb/modules/wpctl/bin/wpctl start`.
4. Open the manager, go to Modules → Work Profile Controller → WebUI.

## Usage

- Apps: global rules, the managed list and two actions under the rules. `Apply to all` copies the global rules to every app. `Turn on stopped apps` restores apps stopped by the module: it enables disabled apps, unsuspends suspended ones and clears the hard-stop flag for enabled apps in the list. It is disabled when there is nothing to restore or the profile is off. Apps disabled or suspended outside the module are not touched.
- Status on an app card is live: `Active` only while the app has a process; `Stopped` when it is enabled but not running; `Disabled` or `Suspended` when the system reports that state. A profile turned off shows `Deactivated`. Status is refreshed when you open or return to the WebUI and while the Apps or Profile tab is open. Edit opens the picker for adding and removing, with search by name or package, icons and multiple selection. The list is preloaded, so the sheet opens without waiting.
- Profile: for the work profile, Quiet Mode state, manual on and off, inactivity and screen rules, auto-restore; for the main profile the tab explains that profile rules are unavailable.
- Settings: theme, global automation switch, profile selection (main or work), backup as JSON (export and import), daemon state, diagnostics, log, recovery.

Delays take a number and a unit (seconds, minutes, hours). Zero means immediately. The interface follows the system language. To force one, run `/data/adb/modules/wpctl/bin/wpctl cfg lang=en`.

### How leaving an app is detected

The daemon reads the event log (`logcat -b events`) and follows `wm_resume_activity`, `wm_set_resumed_activity` and `wm_stop_activity`. The after-exit timer starts when the activity that was in front stops, current or previous, because event order is not guaranteed. It starts only if no other activity of the same package is in the foreground. A dialog, the shade or picture-in-picture pauses the app but does not count as leaving.

### Quiet Mode

The module calls `UserManager.requestQuietModeEnabled` over binder, the same way SystemUI does, from uid 1000:

```
service call user <code> s16 android i32 <1|0> i32 <user> null i32 0
```

Transaction codes come from `IUserManager.aidl` for Android 12–16 and were checked on Android 16. When the Android version is unknown, the WebUI disables profile controls and says why.

The profile password is not bypassed. If the system requires authentication, turning the profile on can ask for confirmation. The module does not use `DONT_ASK_CREDENTIAL`.

A profile you turned off yourself is not turned back on by automation. Auto-restore only handles a profile the module stopped, and only with Restore on unlock enabled.

### How the two levels interact

- Per-app rules beat the global rules.
- While the profile is off, per-app operations are skipped.
- Freezing an app that is already frozen does nothing.

## Architecture and files

```
module/
  module.prop          module metadata (WebUI enabled)
  customize.sh         permissions at install
  post-fs-data.sh      creates /data/adb/wpctl
  service.sh           waits for boot and starts the daemon
  uninstall.sh         stops the daemon, unfreezes apps, removes settings
  action.sh            action button in the manager: restart the daemon
  restore.sh           emergency restore
  bin/wpctl            static Rust binary (arm64)
  bin/icons.dex        icon and label helper (app_process)
  webroot/             WebUI (HTML, CSS, JS, local assets only)
src/                   Rust: config, sys, actions, daemon, cli, icons
tools/icon/            source for icons.dex
build.sh               reproducible ZIP build
```

- Settings: `/data/adb/wpctl/config.json`, written atomically, with a `.bak` backup and flock.
- Log: `/data/adb/wpctl/wpctl.log`, rotated at 256 KB, important events only by default.
- Daemon: one process, one `timerfd(CLOCK_BOOTTIME_ALARM)` armed for the next timer, one child `logcat`. No `dumpsys` polling and no thread per timer.
- Status: package state comes from `dumpsys package`; one `ps` scan per status request marks apps with a live process in the selected user. The daemon itself does not poll processes.
- Crash safety: a freeze is recorded in the config before the system call. Android does not keep suspensions across reboots, so on start the daemon freezes again every app marked by the module and leaves suspensions made by anything else alone. Unfreeze on unlock then clears it, if enabled.

## Build

Rust with the `aarch64-linux-android` target, Android NDK 28.x, JDK 21 (`javac`), `d8` from build-tools and Python 3.

```sh
./build.sh
# output: dist/wpctl-1.1.1.zip
```

Override paths with `NDK`, `ANDROID_JAR`, `D8`, `JAVAC` and `CARGO`.

## Tested

Nothing A001, Android 16, SDK 36, arm64, OriginSU/KernelSU 4.3.0. Emulator: Android 16, x86_64, userdebug.

<details>
<summary>Checks performed</summary>

On the device (Nothing A001, Android 16):

- ZIP install through `ksud`, daemon start, `service.sh`, `action.sh` (1.1.0);
- adding an app and freezing or unfreezing it from the WebUI (`ru.vk.store`, `com.google.android.documentsui`);
- disable on the phone: user 14 `enabled=3`, user 0 unchanged, unfreeze restored `enabled=1`;
- edit mode in headless Chromium: existing marks, unmark, add new, Apply;
- mutually exclusive rules: enabling both leaves after exit or inactivity on;
- after-exit rule with 0 s and 10 s delays, timer cancelled on return to the app;
- the same package in two profiles: `com.google.android.documentsui` frozen only in user 14, `suspended=false` in user 0;
- foreign suspensions left alone (state checked before freezing);
- Quiet Mode on and off from the WebUI; user 14 stops and starts;
- input validation: a package with `;`, a negative delay and an unknown key are rejected;
- idle resources: daemon about 3.8 MB RSS, `logcat` about 4.6 MB, two CPU ticks in 30 s (about 0.07% of one core);
- daemon restart and `logcat` restart after `kill -9`;
- 1.1.1 arm64 binary deployed to the phone, daemon restarted, read-only `status` checked on the main profile and against work user 14; no app state was changed.

On the Android 16 emulator (x86_64):

- freeze 5 s after exit;
- screen rule: freeze after screen off, unfreeze on unlock;
- Quiet Mode after profile inactivity, auto-restore on unlock;
- a profile turned off by hand is not restored;
- daemon crash (`kill -9`) and restart through `service.sh`, freeze state kept;
- emulator reboot: the system drops suspension, and `service.sh` makes the daemon restore it from the module mark;
- profile on after Quiet Mode: `pm suspend` is not applied to a stopped profile; after the profile starts, the daemon freezes marked apps again;
- automatic scenario: screen off → Quiet Mode → screen on and unlock → profile on, app unfrozen;
- `uninstall.sh` unfreezes apps in both profiles and removes `/data/adb/wpctl`; `restore.sh` unfreezes without the daemon;
- 1.1.1 status and restore, checked through the CLI and the WebUI in headless Chromium bridged to the emulator:
  - `Active` only with a live process; `Disabled`, `Suspended`, `Stopped` after the matching method; launching a soft- or hard-stopped app shows `Active` again;
  - the same package (`com.android.calendar`) in user 0 and user 10 is detected separately: force-stopping the work copy kept the main one active;
  - a work app disabled, suspended and hard-stopped by the module showed `Disabled`, `Suspended` and `Stopped`; disabling it through `pm disable-user` made it a foreign state;
  - `restore-apps` restored the disable, suspend and hard-stop cases (3 apps), left the foreign-disabled app disabled and refused to run while the work profile was off;
  - `Turn on stopped apps` was disabled when the profile was off or nothing was left to restore, and showed `Apps restored: 1` after restoring a disabled app;
  - the English UI had no visible Cyrillic strings in the Apps, Profile, Settings, picker, detail, export/import and confirmation screens; all static Russian labels were checked against `lang.js`.

</details>

## Known limitations

- Timers use `timerfd(CLOCK_BOOTTIME_ALARM)`, so the kernel wakes the device at the deadline during deep sleep. If a firmware restricts alarm timers or kills processes aggressively, a timer can fire late, on wake. This was not tested on battery in deep sleep.
- Tested on Android 16 (SDK 36) on arm64, on the emulator and on a physical Nothing A001. Android 12–15, 32-bit ABIs and unusual firmware are untested.
- The main profile was not tested end to end on a physical device; it was tested on the emulator, including isolation from the work profile.
- The launcher and the keyboard of the main profile are not offered in the picker: disabling them leaves the device impossible to unlock.
- Quiet Mode on Android 12–15 uses transaction codes from the matching AIDL branches; on a device only SDK 36 was checked.
- Apps with a separate profile password can ask for confirmation when the profile is turned on. That is system behavior and is not bypassed.
- Icons and labels are read through `app_process` (hidden API). An app whose icon cannot be resolved shows a letter.
- Some system apps and apps with special roles can handle suspension poorly. The module leaves apps that are already suspended or disabled by the user alone.
- Disable hides the icon in most launchers. That is a launcher limitation. A colored icon under a full block needs Zygisk or a launcher modification.
- `Turn on stopped apps` restores enabled/unblocked state; it does not launch apps. An app brought back from Disable, Suspend or Hard stop shows `Stopped` until you open it. Soft stop leaves no persistent block, so the button does nothing for it.
- Active detection matches the process name to the package (or `package:*`) and the process owner to the selected user (`u<id>_...`). An app whose process runs under another package name in a shared UID can show `Stopped` while the shared process is alive. Normal apps and work-profile apps are matched.
- The WebUI uses the fixed path `/data/adb/modules/wpctl/bin/wpctl`; renaming the module folder is not supported.
- Daemon autostart after a real reboot is tested on a KernelSU device: `service.sh` started it, and when `dumpsys user` was not ready yet at boot the daemon retried by itself and found both profiles 5 s later.
- There is no automatic restart if the daemon dies, only a reboot, the action button or `wpctl start`. State stays consistent.
- Android can drop suspensions on reboot. The daemon reapplies them at startup. Disable and Hard stop persist even if the daemon is off.

## Emergency recovery

If the WebUI is unavailable, from a root terminal:

```sh
su
/data/adb/modules/wpctl/bin/wpctl stop
/data/adb/modules/wpctl/bin/wpctl restore-all
# or
sh /data/adb/modules/wpctl/restore.sh
```

`restore-apps` enables disabled apps, unsuspends suspended ones and clears the hard-stop flag for the selected profile, leaving apps disabled or suspended outside the module alone. `restore-all` unfreezes only apps marked by the module, in both profiles, and turns the work profile on if the module turned it off. If the module folder is already gone, unfreeze by hand:

```sh
su
# the profile user is listed in dumpsys user (parentId=0, MANAGED)
# Disable or Hard stop (only for apps disabled by the module):
pm enable --user 14 <package>
# Suspend instead:
pm unsuspend --user 14 <package>
```

## Removal

The manager runs `uninstall.sh`: the daemon stops, apps of both profiles are unfrozen, Quiet Mode is turned back on, `/data/adb/wpctl` is removed. Settings survive module updates because they live outside the module folder.
