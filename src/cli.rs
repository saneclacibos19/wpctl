use serde_json::{json, Value};
use std::process::{Command, Stdio};

use crate::actions;
use crate::config::{self, Config, Mode};
use crate::icons;
use crate::sys;
use crate::util::{self, Paths};

fn out(v: Value) -> i32 {
    println!("{}", v);
    0
}

fn fail(msg: impl Into<String>) -> i32 {
    println!("{}", json!({"ok": false, "error": msg.into()}));
    1
}

fn parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "1" | "true" | "on" | "yes" => Ok(true),
        "0" | "false" | "off" | "no" => Ok(false),
        _ => Err(format!("ожидалось 1/0: {}", s)),
    }
}

fn parse_mode(s: &str) -> Result<Mode, String> {
    Mode::parse(s).ok_or_else(|| format!("режим: disable/soft/hard/suspend, а не {}", s))
}

fn parse_u64(s: &str) -> Result<u64, String> {
    let v: u64 = s.parse().map_err(|_| format!("не число: {}", s))?;
    if v > config::MAX_DELAY {
        return Err("задержка слишком велика".into());
    }
    Ok(v)
}

// WebUI передаёт JSON как hex: строку команды RegExp/shell не переживёт.
fn unhex(s: &str) -> Result<Vec<u8>, String> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() % 2 != 0 || b.len() > 200_000 {
        return Err("некорректные данные".into());
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for c in b.chunks(2) {
        let h = (c[0] as char).to_digit(16).ok_or("некорректные данные")?;
        let l = (c[1] as char).to_digit(16).ok_or("некорректные данные")?;
        out.push((h * 16 + l) as u8);
    }
    Ok(out)
}

// frozen/applied/quiet_owned — состояние этого устройства, а не настройки.
fn take_settings(cfg: &mut Config) {
    cfg.quiet_owned = false;
    for app in cfg.apps.values_mut() {
        app.frozen = false;
        app.applied = None;
    }
}

fn pairs(args: &[String]) -> Result<Vec<(&str, &str)>, String> {
    let mut v = Vec::new();
    for a in args {
        let (k, val) = a.split_once('=').ok_or_else(|| format!("ожидалось key=value: {}", a))?;
        v.push((k, val));
    }
    Ok(v)
}

fn after_save(paths: &Paths) {
    util::signal_daemon(paths, libc::SIGHUP);
}

fn icon_url(paths: &Paths, pkg: &str) -> Option<String> {
    let p = paths.icons().join(format!("{}.png", pkg));
    let meta = std::fs::metadata(&p).ok()?;
    if meta.len() == 0 {
        return None;
    }
    let t = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(format!("cache/icons/{}.png?v={}", pkg, t))
}

fn status(paths: &Paths) -> Value {
    let (cfg, cfg_err) = match Config::load(&paths.config()) {
        Ok(v) => v,
        Err(e) => (Config::default(), Some(e)),
    };
    let sdk = sys::sdk();
    let labels = icons::read_labels(paths);
    let pid = util::daemon_pid(paths);
    let users = sys::users().unwrap_or_default();
    let user = sys::pick_profile(cfg.profile_user, &users);
    let installed = user.as_ref().ok().and_then(|u| sys::installed(u.id).ok());
    let profile = match &user {
        Ok(u) => json!({
            "found": true,
            "user": u.id,
            "name": u.name,
            "running": u.running,
            "quiet": u.quiet,
            "quiet_owned": cfg.quiet_owned,
            "supported": sys::quiet_codes(sdk).is_some(),
        }),
        Err(e) => json!({"found": false, "user": 0, "name": "", "running": false,
            "quiet": false, "quiet_owned": cfg.quiet_owned,
            "supported": sys::quiet_codes(sdk).is_some(), "error": e}),
    };
    let apps: Vec<Value> = cfg
        .apps
        .iter()
        .map(|(pkg, app)| {
            let label = labels.get(pkg).cloned().unwrap_or_else(|| pkg.clone());
            json!({
                "pkg": pkg,
                "label": label,
                "icon": icon_url(paths, pkg),
                "custom": app.custom,
                "auto": app.auto,
                "mode": app.mode,
                "applied": app.applied,
                "effective_mode": cfg.effective_mode(pkg),
                "frozen": app.frozen,
                "installed": installed.as_ref().map(|s| s.contains(pkg)).unwrap_or(true),
                "exit": app.exit,
                "screen": app.screen,
                "unfreeze": app.unfreeze,
                "effective_exit": cfg.exit_rule(pkg),
                "effective_screen": cfg.screen_rule(pkg),
                "effective_unfreeze": cfg.unfreeze_for(pkg),
            })
        })
        .collect();
    let profiles: Vec<Value> = users
        .into_iter()
        .filter(|u| u.id > 0 && u.managed)
        .map(|u| json!({"id": u.id, "name": u.name, "running": u.running, "quiet": u.quiet}))
        .collect();
    json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "sdk": sdk,
        "profiles": profiles,
        "daemon": {"running": pid.is_some(), "pid": pid},
        "config_error": cfg_err,
        "config": cfg,
        "profile": profile,
        "apps": apps,
    })
}

fn available(paths: &Paths) -> Value {
    let Ok((cfg, _)) = Config::load(&paths.config()) else {
        return json!({"ok": false, "error": "конфигурация недоступна"});
    };
    let Some(user) = sys::find_profile(cfg.profile_user).ok() else {
        return json!({"ok": false, "error": "рабочий профиль не найден"});
    };
    let labels = icons::read_labels(paths);
    let mut list = Vec::new();
    match sys::launchers(user.id) {
        Ok(pkgs) => {
            for pkg in pkgs {
                list.push(json!({
                    "pkg": pkg,
                    "label": labels.get(&pkg).cloned().unwrap_or_else(|| pkg.clone()),
                    "icon": icon_url(paths, &pkg),
                    "added": cfg.apps.contains_key(&pkg),
                }));
            }
        }
        Err(e) => return json!({"ok": false, "error": e}),
    }
    list.sort_by(|a, b| {
        a["label"].as_str().unwrap_or("").to_lowercase().cmp(&b["label"].as_str().unwrap_or("").to_lowercase())
    });
    json!({"ok": true, "apps": list})
}

fn diag(paths: &Paths) -> Value {
    let (cfg, err) = Config::load(&paths.config()).unwrap_or((Config::default(), Some("ошибка".into())));
    let user = sys::find_profile(cfg.profile_user);
    let dex = paths.dex().exists();
    json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "arch": std::env::consts::ARCH,
        "sdk": sys::sdk(),
        "root": sys::root(),
        "boot_id": util::boot_id(),
        "daemon_pid": util::daemon_pid(paths),
        "config_path": paths.config().to_string_lossy(),
        "config_error": err,
        "dex": dex,
        "icons": std::fs::read_dir(paths.icons()).map(|d| d.filter_map(|e| e.ok()).count()).unwrap_or(0),
        "profile": match user { Ok(u) => json!({"id": u.id, "name": u.name, "quiet": u.quiet, "running": u.running, "managed": u.managed}), Err(e) => json!({"error": e}) },
        "log": util::read_log_tail(paths, 4096),
    })
}

fn spawn_daemon(paths: &Paths) -> Result<i32, String> {
    let _ = std::fs::remove_file(paths.stopped());
    if let Some(pid) = util::daemon_pid(paths) {
        return Ok(pid);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Command::new(exe)
        .arg("supervise")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("запуск демона: {}", e))?;
    for _ in 0..60 {
        if let Some(pid) = util::daemon_pid(paths) {
            return Ok(pid);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Err("демон не запустился".into())
}

fn stop_daemon(paths: &Paths) -> Result<(), String> {
    let _ = std::fs::write(paths.stopped(), b"");
    if let Some(pid) = util::daemon_pid(paths) {
        unsafe { libc::kill(pid, libc::SIGTERM) };
        for _ in 0..60 {
            if util::daemon_pid(paths).is_none() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let _ = std::fs::remove_file(paths.pid());
    }
    Ok(())
}

pub fn run(args: &[String], paths: &Paths) -> i32 {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        return fail("нет команды");
    };
    let rest = &args[1..];
    match cmd {
        "version" => out(json!({"ok": true, "version": env!("CARGO_PKG_VERSION")})),
        "status" => out(status(paths)),
        "available" => out(available(paths)),
        "icons" => {
            let Some(user) = sys::find_profile(Config::load(&paths.config()).map(|c| c.0.profile_user).unwrap_or(0)).ok() else {
                return fail("рабочий профиль не найден");
            };
            match icons::ensure(paths, user.id) {
                Ok(n) => out(json!({"ok": true, "generated": n})),
                Err(e) => fail(e),
            }
        }
        "diag" => out(diag(paths)),
        "add" => {
            if rest.is_empty() {
                return fail("укажите пакеты");
            }
            let Some(user) = sys::find_profile(Config::load(&paths.config()).map(|c| c.0.profile_user).unwrap_or(0)).ok() else {
                return fail("рабочий профиль не найден");
            };
            match actions::add(paths, user.id, rest) {
                Ok(n) => {
                    after_save(paths);
                    out(json!({"ok": true, "added": n}))
                }
                Err(e) => fail(e),
            }
        }
        "remove" => {
            if rest.is_empty() {
                return fail("укажите пакет");
            }
            let Some(user) = sys::find_profile(Config::load(&paths.config()).map(|c| c.0.profile_user).unwrap_or(0)).ok() else {
                return fail("рабочий профиль не найден");
            };
            for pkg in rest {
                if !config::valid_pkg(pkg) {
                    return fail(format!("некорректный пакет: {}", pkg));
                }
                if let Err(e) = actions::remove(paths, user.id, pkg) {
                    return fail(e);
                }
            }
            after_save(paths);
            out(json!({"ok": true, "removed": rest.len()}))
        }
        "freeze" | "unfreeze" => {
            let Some(pkg) = rest.first() else { return fail("укажите пакет") };
            let Some(user) = sys::find_profile(Config::load(&paths.config()).map(|c| c.0.profile_user).unwrap_or(0)).ok() else {
                return fail("рабочий профиль не найден");
            };
            let r = if cmd == "freeze" {
                actions::freeze(paths, user.id, pkg, actions::Why::Manual)
            } else {
                actions::unfreeze(paths, user.id, pkg)
            };
            match r {
                Ok(changed) => out(json!({"ok": true, "changed": changed})),
                Err(e) => fail(e),
            }
        }
        "profile" => {
            let Some(on) = rest.first() else { return fail("укажите on/off") };
            let on = match on.as_str() {
                "on" => true,
                "off" => false,
                _ => return fail("укажите on/off"),
            };
            let Some(user) = sys::find_profile(Config::load(&paths.config()).map(|c| c.0.profile_user).unwrap_or(0)).ok() else {
                return fail("рабочий профиль не найден");
            };
            match actions::set_quiet(paths, user.id, on, false) {
                Ok(_) => {
                    after_save(paths);
                    out(json!({"ok": true}))
                }
                Err(e) => fail(e),
            }
        }
        "cfg" => {
            let _l = match util::ConfigLock::take(paths) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let mut cfg = match Config::load_required(&paths.config()) {
                Ok(c) => c,
                Err(e) => return fail(e),
            };
            let kvs = match pairs(rest) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            for (k, v) in kvs {
                let r = match k {
                    "enabled" => parse_bool(v).map(|b| cfg.enabled = b),
                    "verbose" => parse_bool(v).map(|b| cfg.verbose = b),
                    "theme" => {
                        if matches!(v, "auto" | "light" | "dark") {
                            cfg.theme = v.to_string();
                            Ok(())
                        } else {
                            Err("тема: auto/light/dark".into())
                        }
                    }
                    "lang" => {
                        if matches!(v, "auto" | "ru" | "en") {
                            cfg.lang = v.to_string();
                            Ok(())
                        } else {
                            Err("язык: auto/ru/en".into())
                        }
                    }
                    "profile_user" => v
                        .parse::<i32>()
                        .map(|n| cfg.profile_user = n)
                        .map_err(|_| "profile_user: число".to_string()),
                    "exit_on" => parse_bool(v).map(|b| cfg.global.exit.on = b),
                    "exit_delay" => parse_u64(v).map(|n| cfg.global.exit.delay = n),
                    "screen_on" => parse_bool(v).map(|b| cfg.global.screen.on = b),
                    "screen_delay" => parse_u64(v).map(|n| cfg.global.screen.delay = n),
                    "unfreeze" => parse_bool(v).map(|b| cfg.global.unfreeze = b),
                    "mode" => parse_mode(v).map(|m| cfg.global.mode = m),
                    _ => Err(format!("неизвестный ключ: {}", k)),
                };
                if let Err(e) = r {
                    return fail(e);
                }
            }
            match cfg.save(&paths.config()) {
                Ok(_) => {
                    after_save(paths);
                    out(json!({"ok": true}))
                }
                Err(e) => fail(e),
            }
        }
        "appcfg" => {
            let Some(pkg) = rest.first() else { return fail("укажите пакет") };
            let _l = match util::ConfigLock::take(paths) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let mut cfg = match Config::load_required(&paths.config()) {
                Ok(c) => c,
                Err(e) => return fail(e),
            };
            let kvs = match pairs(&rest[1..]) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            let mut app = match cfg.apps.get(pkg).cloned() {
                Some(a) => a,
                None => return fail("приложение не в списке"),
            };
            for (k, v) in kvs {
                let r = match k {
                    "custom" => parse_bool(v).map(|b| app.custom = b),
                    "auto" => parse_bool(v).map(|b| app.auto = b),
                    "exit_on" => parse_bool(v).map(|b| app.exit.on = b),
                    "exit_delay" => parse_u64(v).map(|n| app.exit.delay = n),
                    "screen_on" => parse_bool(v).map(|b| app.screen.on = b),
                    "screen_delay" => parse_u64(v).map(|n| app.screen.delay = n),
                    "unfreeze" => parse_bool(v).map(|b| app.unfreeze = b),
                    "mode" => parse_mode(v).map(|m| app.mode = m),
                    _ => Err(format!("неизвестный ключ: {}", k)),
                };
                if let Err(e) = r {
                    return fail(e);
                }
            }
            cfg.apps.insert(pkg.clone(), app);
            match cfg.save(&paths.config()) {
                Ok(_) => {
                    after_save(paths);
                    out(json!({"ok": true}))
                }
                Err(e) => fail(e),
            }
        }
        "profilecfg" => {
            let _l = match util::ConfigLock::take(paths) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let mut cfg = match Config::load_required(&paths.config()) {
                Ok(c) => c,
                Err(e) => return fail(e),
            };
            let kvs = match pairs(rest) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            for (k, v) in kvs {
                let r = match k {
                    "inactive_on" => parse_bool(v).map(|b| cfg.profile.inactive.on = b),
                    "inactive_delay" => parse_u64(v).map(|n| cfg.profile.inactive.delay = n),
                    "screen_on" => parse_bool(v).map(|b| cfg.profile.screen.on = b),
                    "screen_delay" => parse_u64(v).map(|n| cfg.profile.screen.delay = n),
                    "auto_restore" => parse_bool(v).map(|b| cfg.profile.auto_restore = b),
                    _ => Err(format!("неизвестный ключ: {}", k)),
                };
                if let Err(e) = r {
                    return fail(e);
                }
            }
            match cfg.save(&paths.config()) {
                Ok(_) => {
                    after_save(paths);
                    out(json!({"ok": true}))
                }
                Err(e) => fail(e),
            }
        }
        "apply-global" => {
            let _l = match util::ConfigLock::take(paths) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let mut cfg = match Config::load_required(&paths.config()) {
                Ok(c) => c,
                Err(e) => return fail(e),
            };
            let g = cfg.global.clone();
            for app in cfg.apps.values_mut() {
                app.custom = false;
                app.exit = g.exit.clone();
                app.screen = g.screen.clone();
                app.unfreeze = g.unfreeze;
                app.mode = g.mode;
            }
            match cfg.save(&paths.config()) {
                Ok(_) => {
                    after_save(paths);
                    out(json!({"ok": true}))
                }
                Err(e) => fail(e),
            }
        }
        "restore-all" => {
            let Some(user) = sys::find_profile(Config::load(&paths.config()).map(|c| c.0.profile_user).unwrap_or(0)).ok() else {
                return fail("рабочий профиль не найден");
            };
            match actions::restore_all(paths, user.id) {
                Ok((n, q)) => {
                    after_save(paths);
                    out(json!({"ok": true, "unfrozen": n, "quiet": q}))
                }
                Err(e) => fail(e),
            }
        }
        "export" => match Config::load_required(&paths.config()) {
            Ok(cfg) => out(json!({"ok": true, "json": serde_json::to_string_pretty(&cfg).unwrap_or_default()})),
            Err(e) => fail(e),
        },
        "import" => {
            let Some(data) = rest.first() else {
                return fail("нет данных");
            };
            let raw = match unhex(data) {
                Ok(v) => v,
                Err(e) => return fail(e),
            };
            let Ok(text) = String::from_utf8(raw) else {
                return fail("некорректный JSON");
            };
            let mut cfg: Config = match serde_json::from_str(&text) {
                Ok(c) => c,
                Err(_) => return fail("некорректный JSON"),
            };
            // frozen/applied/quiet_owned — состояние этого устройства, а не настройки.
            take_settings(&mut cfg);
            let _l = match util::ConfigLock::take(paths) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            match cfg.save(&paths.config()) {
                Ok(_) => {
                    after_save(paths);
                    out(json!({"ok": true, "apps": cfg.apps.len()}))
                }
                Err(e) => fail(e),
            }
        }
        "start" => match spawn_daemon(paths) {
            Ok(pid) => out(json!({"ok": true, "pid": pid})),
            Err(e) => fail(e),
        },
        "stop" => match stop_daemon(paths) {
            Ok(_) => out(json!({"ok": true})),
            Err(e) => fail(e),
        },
        "restart" => {
            if let Err(e) = stop_daemon(paths) {
                return fail(e);
            }
            match spawn_daemon(paths) {
                Ok(pid) => out(json!({"ok": true, "pid": pid})),
                Err(e) => fail(e),
            }
        }
        "reload" => {
            after_save(paths);
            out(json!({"ok": true}))
        }
        _ => fail(format!("неизвестная команда: {}", cmd)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_payload() {
        assert_eq!(unhex("7b7d").unwrap(), b"{}".to_vec());
        assert!(unhex("7").is_err());
        assert!(unhex("zz").is_err());
        assert!(unhex("").is_err());
    }

    #[test]
    fn import_keeps_settings_only() {
        let mut cfg: Config = serde_json::from_str(
            r#"{"theme":"dark","quiet_owned":true,
                "apps":{"com.a.b":{"custom":true,"mode":"disable","frozen":true,"applied":"disable"}}}"#,
        )
        .unwrap();
        take_settings(&mut cfg);
        let app = &cfg.apps["com.a.b"];
        assert_eq!(cfg.theme, "dark");
        assert!(app.custom && !app.frozen);
        assert_eq!(app.mode, Mode::Disable);
        assert!(app.applied.is_none());
        assert!(!cfg.quiet_owned);
    }
}

