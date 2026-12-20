use serde_json::{json, Value};
use std::process::{Command, Stdio};

use crate::actions;
use crate::config::{self, Config, Mode};
use crate::icons;
use crate::sys::{self, User};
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
    for b in cfg.profiles.values_mut() {
        b.quiet_owned = false;
        for app in b.apps.values_mut() {
            app.frozen = false;
            app.applied = None;
        }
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

fn check_restored(cfg: &Config) -> Result<(), String> {
    for (role, b) in &cfg.profiles {
        if b.quiet_owned || b.apps.values().any(|a| a.frozen) {
            return Err(format!("{}: восстановление не завершено", role_label(role)));
        }
    }
    Ok(())
}

/// Вернуть всё, что модуль изменил, в обоих профилях.
fn restore_both(paths: &Paths) -> Result<(usize, bool), String> {
    let users = sys::users()?;
    let (mut n, mut quiet) = (0usize, false);
    let mut errors = Vec::new();
    for role in [config::MAIN, config::WORK] {
        let Some(user) = sys::resolve(role, &users) else { continue };
        match actions::restore_all(paths, role, user.id) {
            Ok((k, q)) => {
                n += k;
                quiet |= q;
            }
            Err(e) => errors.push(e),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    check_restored(&Config::load_required(&paths.config())?)?;
    Ok((n, quiet))
}

fn role_label(role: &str) -> &'static str {    if role == config::WORK {
        "Рабочий профиль"
    } else {
        "Основной профиль"
    }
}

/// Роль, с которой реально работает модуль: выбранная, если она есть на устройстве.
fn effective(cfg: &Config, users: &[User]) -> String {
    if sys::resolve(&cfg.selected, users).is_some() {
        cfg.selected.clone()
    } else {
        config::MAIN.to_string()
    }
}

fn need_profile(cfg: &Config, users: &[User]) -> Result<(String, User), String> {
    let role = effective(cfg, users);
    match sys::resolve(&role, users) {
        Some(u) => Ok((role, u)),
        None => Err(format!("{} не найден", role_label(&role))),
    }
}

/// Роль и пользователь из файла настроек: так делают все команды, которые работают
/// с «текущим» профилем из интерфейса.
fn role_user(paths: &Paths) -> Result<(String, User), String> {
    let cfg = Config::load(&paths.config()).map(|c| c.0).unwrap_or_default();
    need_profile(&cfg, &sys::users().unwrap_or_default())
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
    let role = effective(&cfg, &users);
    let user = sys::resolve(&role, &users);
    let b = cfg.block(&role);
    let pkgs: Vec<String> = b.apps.keys().cloned().collect();
    let states = user.as_ref().and_then(|u| sys::app_states(u.id, &pkgs).ok()).unwrap_or_default();
    let running = user.as_ref().map(|u| sys::running(u.id, &pkgs)).unwrap_or_default();
    let profile = match &user {
        Some(u) => json!({
            "role": role,
            "found": true,
            "user": u.id,
            "name": u.name,
            "managed": u.managed,
            "running": u.running,
            "quiet": u.quiet,
            "quiet_owned": b.quiet_owned,
            "supported": sys::quiet_codes(sdk).is_some(),
        }),
        None => json!({
            "role": role,
            "found": false,
            "user": 0,
            "name": "",
            "managed": false,
            "running": false,
            "quiet": false,
            "quiet_owned": b.quiet_owned,
            "supported": sys::quiet_codes(sdk).is_some(),
        }),
    };
    let apps: Vec<Value> = b
        .apps
        .iter()
        .map(|(pkg, app)| {
            let label = labels.get(pkg).cloned().unwrap_or_else(|| pkg.clone());
            let st = states.get(pkg);
            json!({
                "pkg": pkg,
                "label": label,
                "icon": icon_url(paths, pkg),
                "custom": app.custom,
                "auto": app.auto,
                "mode": app.mode,
                "applied": app.applied,
                "effective_mode": cfg.effective_mode(&role, pkg),
                "frozen": app.frozen,
                "installed": st.is_some() || states.is_empty(),
                "running": running.contains(pkg),
                "stopped": st.map(|s| s.stopped),
                "suspended": st.map(|s| s.suspended),
                "disabled": st.map(|s| s.enabled >= 2),
                "exit": app.exit,
                "screen": app.screen,
                "unfreeze": app.unfreeze,
                "effective_exit": cfg.exit_rule(&role, pkg),
                "effective_screen": cfg.screen_rule(&role, pkg),
                "effective_unfreeze": cfg.unfreeze_for(&role, pkg),
            })
        })
        .collect();
    let frozen_total: usize =
        cfg.profiles.values().map(|b| b.apps.values().filter(|a| a.frozen).count()).sum();
    let profiles: Vec<Value> = [config::MAIN, config::WORK]
        .iter()
        .map(|r| {
            let u = sys::resolve(r, &users);
            json!({
                "role": r,
                "available": u.is_some(),
                "id": u.as_ref().map(|u| u.id),
                "name": u.as_ref().map(|u| u.name.clone()).unwrap_or_default(),
                "quiet": u.as_ref().map(|u| u.quiet).unwrap_or(false),
                "running": u.as_ref().map(|u| u.running).unwrap_or(false),
            })
        })
        .collect();
    let warning = std::fs::read_to_string(paths.warning())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let notice = if sys::resolve(&cfg.selected, &users).is_none() {
        format!("{} не найден", role_label(&cfg.selected))
    } else {
        String::new()
    };
    json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "sdk": sdk,
        "profiles": profiles,
        "selected": cfg.selected,
        "notice": notice,
        "warning": warning,
        "frozen_total": frozen_total,
        "daemon": {"running": pid.is_some(), "pid": pid},
        "config_error": cfg_err,
        "config": {
            "theme": cfg.theme,
            "lang": cfg.lang,
            "enabled": cfg.enabled,
            "verbose": cfg.verbose,
            "selected": cfg.selected,
            "global": b.global,
            "profile": b.profile,
        },
        "profile": profile,
        "apps": apps,
    })
}

fn available(paths: &Paths) -> Value {
    let Ok((cfg, _)) = Config::load(&paths.config()) else {
        return json!({"ok": false, "error": "конфигурация недоступна"});
    };
    let users = sys::users().unwrap_or_default();
    let (role, user) = match need_profile(&cfg, &users) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    let labels = icons::read_labels(paths);
    // В основном профиле не предлагаем лаунчер и клавиатуру: отключив их, устройство
    // не разблокировать, а восстановить состояние будет нечем.
    let skip = if role == config::MAIN { sys::essentials() } else { Default::default() };
    let mut list = Vec::new();
    match sys::launchers(user.id) {
        Ok(pkgs) => {
            for pkg in pkgs {
                if skip.contains(&pkg) || (role == config::MAIN && sys::protected(&pkg)) {
                    continue;
                }
                list.push(json!({
                    "pkg": pkg,
                    "label": labels.get(&pkg).cloned().unwrap_or_else(|| pkg.clone()),
                    "icon": icon_url(paths, &pkg),
                    "added": cfg.block(&role).apps.contains_key(&pkg),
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
    let users = sys::users().unwrap_or_default();
    let role = effective(&cfg, &users);
    let user = sys::resolve(&role, &users);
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
        "profile": match user { Some(u) => json!({"role": role, "id": u.id, "name": u.name, "quiet": u.quiet, "running": u.running, "managed": u.managed}), None => json!({"role": role, "error": "не найден"}) },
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
    paths.ensure()?;
    std::fs::write(paths.stopped(), b"").map_err(|e| e.to_string())?;
    if let Some(pid) = util::daemon_pid(paths) {
        unsafe { libc::kill(pid, libc::SIGTERM) };
        for _ in 0..60 {
            if util::daemon_pid(paths) != Some(pid) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if util::daemon_pid(paths) == Some(pid) {
            if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let _ = std::fs::remove_file(paths.pid());
        }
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
            let users = sys::users().unwrap_or_default();
            let mut n = 0;
            for role in [config::MAIN, config::WORK] {
                if let Some(u) = sys::resolve(role, &users) {
                    if let Ok(k) = icons::ensure(paths, u.id) {
                        n += k;
                    }
                }
            }
            out(json!({"ok": true, "generated": n}))
        }
        "diag" => out(diag(paths)),
        "add" => {
            if rest.is_empty() {
                return fail("укажите пакеты");
            }
            let (role, user) = match role_user(paths) {
                Ok(v) => v,
                Err(e) => return fail(e),
            };
            match actions::add(paths, &role, user.id, rest) {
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
            let (role, user) = match role_user(paths) {
                Ok(v) => v,
                Err(e) => return fail(e),
            };
            for pkg in rest {
                if !config::valid_pkg(pkg) {
                    return fail(format!("некорректный пакет: {}", pkg));
                }
                if let Err(e) = actions::remove(paths, &role, user.id, pkg) {
                    return fail(e);
                }
            }
            after_save(paths);
            out(json!({"ok": true, "removed": rest.len()}))
        }
        "freeze" | "unfreeze" => {
            let Some(pkg) = rest.first() else { return fail("укажите пакет") };
            let (role, user) = match role_user(paths) {
                Ok(v) => v,
                Err(e) => return fail(e),
            };
            let r = if cmd == "freeze" {
                actions::freeze(paths, &role, user.id, pkg, actions::Why::Manual)
            } else {
                actions::unfreeze(paths, &role, user.id, pkg)
            };
            match r {
                Ok(changed) => out(json!({"ok": true, "changed": changed})),
                Err(e) => fail(e),
            }
        }
        "profile" => {
            let Some(on) = rest.first() else { return fail("укажите on/off") };
            // Команда говорит про профиль, а Quiet Mode — обратное: «выключить профиль» = Quiet Mode включить.
            let quiet = match on.as_str() {
                "on" => false,
                "off" => true,
                _ => return fail("укажите on/off"),
            };
            let cfg = Config::load(&paths.config()).map(|c| c.0).unwrap_or_default();
            let users = sys::users().unwrap_or_default();
            if effective(&cfg, &users) != config::WORK {
                return fail("Quiet Mode есть только у рабочего профиля");
            }
            let Some(user) = sys::resolve(config::WORK, &users) else {
                return fail("Рабочий профиль не найден");
            };
            match actions::set_quiet(paths, config::WORK, user.id, quiet, false, false) {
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
            // Список пользователей читаем один раз: внутри цикла он не меняется,
            // а каждый вызов — отдельный процесс dumpsys.
            let users = sys::users().unwrap_or_default();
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
                    "profile" => {
                        if v == config::MAIN || v == config::WORK {
                            cfg.selected = v.to_string();
                            Ok(())
                        } else {
                            Err("профиль: main/work".into())
                        }
                    }
                    _ => {
                        let role = effective(&cfg, &users);
                        let b = cfg.block_mut(&role);
                        match k {
                            "exit_on" => parse_bool(v).map(|b2| b.global.exit.on = b2),
                            "exit_delay" => parse_u64(v).map(|n| b.global.exit.delay = n),
                            "screen_on" => parse_bool(v).map(|b2| b.global.screen.on = b2),
                            "screen_delay" => parse_u64(v).map(|n| b.global.screen.delay = n),
                            "unfreeze" => parse_bool(v).map(|b2| b.global.unfreeze = b2),
                            "mode" => parse_mode(v).map(|m| b.global.mode = m),
                            _ => Err(format!("неизвестный ключ: {}", k)),
                        }
                    }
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
            let role = effective(&cfg, &sys::users().unwrap_or_default());
            let kvs = match pairs(&rest[1..]) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            let mut app = match cfg.block(&role).apps.get(pkg).cloned() {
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
            cfg.block_mut(&role).apps.insert(pkg.clone(), app);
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
            if effective(&cfg, &sys::users().unwrap_or_default()) != config::WORK {
                return fail("правила профиля доступны только рабочему профилю");
            }
            let kvs = match pairs(rest) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            for (k, v) in kvs {
                let b = cfg.block_mut(config::WORK);
                let r = match k {
                    "inactive_on" => parse_bool(v).map(|b2| b.profile.inactive.on = b2),
                    "inactive_delay" => parse_u64(v).map(|n| b.profile.inactive.delay = n),
                    "screen_on" => parse_bool(v).map(|b2| b.profile.screen.on = b2),
                    "screen_delay" => parse_u64(v).map(|n| b.profile.screen.delay = n),
                    "auto_restore" => parse_bool(v).map(|b2| b.profile.auto_restore = b2),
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
            let role = effective(&cfg, &sys::users().unwrap_or_default());
            let b = cfg.block_mut(&role);
            let g = b.global.clone();
            for app in b.apps.values_mut() {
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
            // Демон морозит приложения обеих ролей, поэтому и восстанавливать нужно обе:
            // иначе при удалении модуля вторая половина остаётся отключённой навсегда.
            match restore_both(paths) {
                Ok((n, quiet)) => {
                    after_save(paths);
                    out(json!({"ok": true, "unfrozen": n, "quiet": quiet}))
                }
                Err(e) => fail(e),
            }
        }
        "restore-apps" => {
            let (role, user) = match role_user(paths) {
                Ok(v) => v,
                Err(e) => return fail(e),
            };
            match actions::restore_apps(paths, &role, user.id) {
                Ok(n) => {
                    after_save(paths);
                    out(json!({"ok": true, "restored": n}))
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
            if let Err(e) = cfg.check() {
                return fail(e);
            }
            // Настройки привязаны к роли профиля, поэтому импорт на другом устройстве
            // ложится на его основной и рабочий профили.
            let essential = sys::essentials();
            for pkg in cfg.block(config::MAIN).apps.keys() {
                if sys::protected(pkg) || essential.contains(pkg) {
                    return fail(format!("{} — системный пакет профиля, отключать нельзя", pkg));
                }
            }
            take_settings(&mut cfg);
            // Сначала снимаем то, что модуль уже изменил в системе: иначе отметки
            // пропадут, а приложения останутся отключёнными без хозяина.
            if let Err(e) = restore_both(paths) {
                return fail(e);
            }
            let _l = match util::ConfigLock::take(paths) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            // Между восстановлением и взятием замка демон мог заморозить пакет.
            if let Err(e) = Config::load_required(&paths.config()).and_then(|c| check_restored(&c)) {
                return fail(e);
            }
            match cfg.save(&paths.config()) {
                Ok(_) => {
                    after_save(paths);
                    let users = sys::users().unwrap_or_default();
                    out(json!({"ok": true, "apps": cfg.block(&effective(&cfg, &users)).apps.len()}))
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
    fn missing_profile_cannot_hide_unrestored_changes() {
        let mut cfg = Config::default();
        cfg.block_mut(config::WORK).quiet_owned = true;
        assert!(check_restored(&cfg).is_err());
        cfg.block_mut(config::WORK).quiet_owned = false;
        let mut app = config::App::from_global(&Default::default());
        app.frozen = true;
        cfg.block_mut(config::MAIN).apps.insert("com.a.b".into(), app);
        assert!(check_restored(&cfg).is_err());
        take_settings(&mut cfg);
        assert!(check_restored(&cfg).is_ok());
    }

    #[test]
    fn import_keeps_settings_only() {
        let mut cfg: Config = serde_json::from_str(
            r#"{"version":2,"theme":"dark","selected":"work","profiles":{
                "work":{"quiet_owned":true,"apps":{"com.a.b":{"custom":true,"mode":"disable","frozen":true,"applied":"disable"}}},
                "main":{"apps":{"com.m.a":{"frozen":true}}}}}"#,
        )
        .unwrap();
        take_settings(&mut cfg);
        let work = cfg.block(config::WORK);
        let app = &work.apps["com.a.b"];
        assert_eq!(cfg.theme, "dark");
        assert!(app.custom && !app.frozen);
        assert_eq!(app.mode, Mode::Disable);
        assert!(app.applied.is_none());
        assert!(!work.quiet_owned);
        assert!(cfg.block(config::MAIN).apps["com.m.a"].frozen == false);
    }
}
