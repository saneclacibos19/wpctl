use crate::config::{App, Config, Mode};
use crate::sys;
use crate::util::{log, ConfigLock, Paths};

#[derive(Clone, Copy, PartialEq)]
pub enum Why {
    Manual,
    Exit,
    Screen,
}

pub fn add(paths: &Paths, user: i32, pkgs: &[String]) -> Result<usize, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    if cfg.profile_user == 0 {
        cfg.profile_user = user;
    }
    let installed = sys::installed(user)?;
    let mut n = 0;
    for pkg in pkgs {
        if !crate::config::valid_pkg(pkg) {
            return Err(format!("некорректный пакет: {}", pkg));
        }
        if !installed.contains(pkg) {
            return Err(format!("{} не установлен в профиле", pkg));
        }
        if !cfg.apps.contains_key(pkg) {
            cfg.apps.insert(pkg.clone(), App::from_global(&cfg.global));
            n += 1;
        }
    }
    cfg.save(&paths.config())?;
    Ok(n)
}

pub fn remove(paths: &Paths, user: i32, pkg: &str) -> Result<(), String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    if let Some(app) = cfg.apps.get(pkg) {
        if app.frozen {
            match app.applied.unwrap_or(Mode::Suspend) {
                Mode::Disable => {
                    let _ = sys::enable(user, pkg);
                }
                Mode::Suspend => {
                    if sys::is_suspended(user, pkg).unwrap_or(false) {
                        let _ = sys::unsuspend(user, pkg);
                    }
                }
                _ => {}
            }
        }
    }
    cfg.apps.remove(pkg);
    cfg.save(&paths.config())?;
    Ok(())
}

pub fn freeze(paths: &Paths, user: i32, pkg: &str, why: Why) -> Result<bool, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let manual = why == Why::Manual;
    {
        let Some(app) = cfg.apps.get(pkg) else {
            return Err("приложение не в списке управления".into());
        };
        if app.frozen {
            return Ok(false);
        }
        if !manual {
            if !cfg.enabled || !app.auto {
                return Ok(false);
            }
            let ok = match why {
                Why::Exit => cfg.exit_rule(pkg).is_some(),
                Why::Screen => cfg.screen_rule(pkg).is_some(),
                _ => true,
            };
            if !ok {
                return Ok(false);
            }
        }
    }
    let mode = cfg.effective_mode(pkg);
    if !mode.persistent() {
        match mode {
            Mode::Soft => sys::stop_app(user, pkg)?,
            Mode::Hard => sys::force_stop(user, pkg)?,
            _ => {}
        }
        if cfg.verbose {
            log(paths, &format!("остановлен ({}): {}", mode.name(), pkg));
        }
        return Ok(false);
    }
    match mode {
        Mode::Disable => match sys::is_disabled(user, pkg) {
            Ok(true) => return Ok(false),
            Ok(false) => {}
            Err(e) => return Err(e),
        },
        _ => match sys::is_suspended(user, pkg) {
            Ok(true) => return Ok(false),
            Ok(false) => {}
            Err(e) => return Err(e),
        },
    }
    {
        let app = cfg.apps.get_mut(pkg).unwrap();
        app.frozen = true;
        app.applied = Some(mode);
    }
    cfg.save(&paths.config())?;
    let res = match mode {
        Mode::Disable => sys::disable(user, pkg).and_then(|_| sys::force_stop(user, pkg)),
        _ => sys::suspend(user, pkg).and_then(|_| sys::force_stop(user, pkg)),
    };
    if let Err(e) = res {
        if let Some(app) = cfg.apps.get_mut(pkg) {
            app.frozen = false;
            app.applied = None;
        }
        let _ = cfg.save(&paths.config());
        return Err(format!("{} {}: {}", mode.name(), pkg, e));
    }
    if cfg.verbose {
        log(paths, &format!("заморожен ({}): {}", mode.name(), pkg));
    }
    Ok(true)
}

pub fn unfreeze(paths: &Paths, user: i32, pkg: &str) -> Result<bool, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let Some(app) = cfg.apps.get_mut(pkg) else {
        return Err("приложение не в списке управления".into());
    };
    if !app.frozen {
        return Ok(false);
    }
    match app.applied.unwrap_or(Mode::Suspend) {
        Mode::Disable => sys::enable(user, pkg)?,
        Mode::Suspend => {
            if sys::is_suspended(user, pkg).unwrap_or(false) {
                sys::unsuspend(user, pkg)?;
            }
        }
        _ => {}
    }
    app.frozen = false;
    app.applied = None;
    cfg.save(&paths.config())?;
    if cfg.verbose {
        log(paths, &format!("разморожен {}", pkg));
    }
    Ok(true)
}

pub fn set_quiet(paths: &Paths, user: i32, on: bool, auto: bool) -> Result<bool, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let state = sys::quiet_set(user, on)?;
    if state != on {
        return Err(if on {
            "не удалось выключить рабочий профиль".into()
        } else {
            "не удалось включить рабочий профиль".into()
        });
    }
    cfg.quiet_owned = on && auto;
    cfg.save(&paths.config())?;
    log(paths, &format!("Quiet Mode {}", if on { "включён" } else { "выключен" }));
    Ok(true)
}

pub fn restore_all(paths: &Paths, user: i32) -> Result<(usize, bool), String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let mut n = 0;
    for (pkg, app) in cfg.apps.iter_mut() {
        if !app.frozen {
            continue;
        }
        let ok = match app.applied.unwrap_or(Mode::Suspend) {
            Mode::Disable => sys::enable(user, pkg).is_ok(),
            Mode::Suspend => !sys::is_suspended(user, pkg).unwrap_or(false) || sys::unsuspend(user, pkg).is_ok(),
            _ => true,
        };
        if ok {
            app.frozen = false;
            app.applied = None;
            n += 1;
        }
    }
    let quiet = sys::quiet_get(user).unwrap_or(false);
    if quiet && cfg.quiet_owned {
        let _ = sys::quiet_set(user, false);
        cfg.quiet_owned = false;
    }
    cfg.save(&paths.config())?;
    Ok((n, quiet))
}

pub fn reconcile(paths: &Paths, user: i32) {
    let Ok(_l) = ConfigLock::take(paths) else { return };
    let mut cfg = match Config::load_required(&paths.config()) {
        Ok(c) => c,
        Err(e) => {
            log(paths, &format!("конфигурация: {}", e));
            return;
        }
    };
    let mut dirty = false;
    let quiet = sys::quiet_get(user).unwrap_or(false);
    if cfg.quiet_owned && !quiet {
        cfg.quiet_owned = false;
        dirty = true;
    }
    for (pkg, app) in cfg.apps.iter_mut() {
        if !app.frozen {
            continue;
        }
        match app.applied.unwrap_or(Mode::Suspend) {
            Mode::Disable => match sys::is_disabled(user, pkg) {
                Ok(true) => {
                    let _ = sys::force_stop(user, pkg);
                }
                Ok(false) => {
                    if !quiet && sys::disable(user, pkg).is_ok() {
                        let _ = sys::force_stop(user, pkg);
                        log(paths, &format!("отключение восстановлено: {}", pkg));
                    }
                }
                Err(_) => {}
            },
            Mode::Suspend => match sys::is_suspended(user, pkg) {
                Ok(true) => {
                    let _ = sys::force_stop(user, pkg);
                }
                Ok(false) => {
                    if !quiet && sys::suspend(user, pkg).is_ok() {
                        let _ = sys::force_stop(user, pkg);
                        log(paths, &format!("заморозка восстановлена: {}", pkg));
                    }
                }
                Err(_) => {}
            },
            _ => {
                app.frozen = false;
                app.applied = None;
                dirty = true;
            }
        }
    }
    if dirty {
        let _ = cfg.save(&paths.config());
    }
}
