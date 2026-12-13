use std::collections::BTreeMap;

use crate::config::{App, Config, Mode};
use crate::sys;
use crate::util::{log, ConfigLock, Paths};

#[derive(Clone, Copy, PartialEq)]
pub enum Why {
    Manual,
    Exit,
    Screen,
}

pub fn add(paths: &Paths, role: &str, user: i32, pkgs: &[String]) -> Result<usize, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let installed = sys::installed(user)?;
    // Лаунчер и клавиатура основного профиля: отключив их, устройство не разблокировать.
    let essential = if role == crate::config::MAIN { sys::essentials() } else { Default::default() };
    let mut n = 0;
    for pkg in pkgs {
        if !crate::config::valid_pkg(pkg) {
            return Err(format!("некорректный пакет: {}", pkg));
        }
        if essential.contains(pkg) || (role == crate::config::MAIN && sys::protected(pkg)) {
            return Err(format!("{} — системный пакет профиля, отключать нельзя", pkg));
        }
        if !installed.contains(pkg) {
            return Err(format!("{} не установлен в профиле", pkg));
        }
        let b = cfg.block_mut(role);
        if !b.apps.contains_key(pkg) {
            b.apps.insert(pkg.clone(), App::from_global(&b.global.clone()));
            n += 1;
        }
    }
    cfg.save(&paths.config())?;
    Ok(n)
}

pub fn remove(paths: &Paths, role: &str, user: i32, pkg: &str) -> Result<(), String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    if let Some(app) = cfg.block(role).apps.get(pkg) {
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
    cfg.block_mut(role).apps.remove(pkg);
    cfg.save(&paths.config())?;
    Ok(())
}

/// Итог пакетной операции: что получилось, что нет и общая ошибка.
#[derive(Default)]
pub struct Report {
    pub done: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub error: Option<String>,
}

fn taken(st: Option<&sys::AppState>, mode: Mode) -> bool {
    match st {
        Some(s) => match mode {
            Mode::Disable => s.enabled >= 2,
            _ => s.suspended,
        },
        None => false,
    }
}

/// Кого морозить: только список управления и правила, без обращения к системе.
fn candidates(cfg: &Config, role: &str, items: &[(String, Why)]) -> (Vec<(String, Mode)>, Vec<(String, String)>) {
    let mut plan = Vec::new();
    let mut failed = Vec::new();
    for (pkg, why) in items {
        let Some(app) = cfg.block(role).apps.get(pkg) else {
            failed.push((pkg.clone(), "приложение не в списке управления".into()));
            continue;
        };
        if app.frozen {
            continue;
        }
        if *why != Why::Manual {
            let on = match why {
                Why::Exit => cfg.exit_rule(role, pkg).is_some(),
                _ => cfg.screen_rule(role, pkg).is_some(),
            };
            if !(cfg.enabled && app.auto && on) {
                continue;
            }
        }
        plan.push((pkg.clone(), cfg.effective_mode(role, pkg)));
    }
    (plan, failed)
}

/// Убрать тех, кого уже выключили не мы: иначе разморозка снимет чужое состояние.
fn applicable(plan: Vec<(String, Mode)>, states: &BTreeMap<String, sys::AppState>) -> Vec<(String, Mode)> {
    plan.into_iter()
        .filter(|(pkg, mode)| !(mode.persistent() && taken(states.get(pkg), *mode)))
        .collect()
}

/// Кого размораживать: только отмеченных модулем, чужое состояние не трогаем.
fn thaw_candidates(cfg: &Config, role: &str, pkgs: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let mut plan = Vec::new();
    let mut failed = Vec::new();
    for pkg in pkgs {
        match cfg.block(role).apps.get(pkg) {
            None => failed.push((pkg.clone(), "приложение не в списке управления".into())),
            Some(app) if !app.frozen => failed.push((pkg.clone(), "выключено не модулем".into())),
            Some(_) => plan.push(pkg.clone()),
        }
    }
    (plan, failed)
}

/// Заморозка пачки: один запрос состояния до, одна запись настроек, одна проверка после.
pub fn freeze_many(paths: &Paths, role: &str, user: i32, items: &[(String, Why)]) -> Report {
    let mut report = Report::default();
    let Ok(_l) = ConfigLock::take(paths) else {
        report.error = Some("конфигурация занята".into());
        return report;
    };
    let mut cfg = match Config::load_required(&paths.config()) {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(e);
            return report;
        }
    };
    let (plan, failed) = candidates(&cfg, role, items);
    report.failed = failed;
    if plan.is_empty() {
        return report;
    }
    // Состояние нужно только постоянным режимам: мягкие просто останавливают процессы.
    let need_state: Vec<String> = plan.iter().filter(|(_, m)| m.persistent()).map(|(p, _)| p.clone()).collect();
    // Без чтения состояния нельзя понять, кто уже отключён человеком: не трогаем никого.
    let states = if need_state.is_empty() {
        BTreeMap::new()
    } else {
        match sys::app_states(user, &need_state) {
            Ok(s) => s,
            Err(e) => {
                report.error = Some(e);
                return report;
            }
        }
    };
    let plan = applicable(plan, &states);
    if plan.is_empty() {
        return report;
    }
    // Мягкие режимы только останавливают процессы; постоянные — если ещё не стоят.
    let mut apply: Vec<(String, Mode)> = Vec::new();
    for (pkg, mode) in plan {
        if !mode.persistent() {
            let r = match mode {
                Mode::Soft => sys::stop_app(user, &pkg),
                _ => sys::force_stop(user, &pkg),
            };
            match r {
                Ok(_) => {
                    if cfg.verbose {
                        log(paths, &format!("остановлен ({}): {}", mode.name(), pkg));
                    }
                }
                Err(e) => report.failed.push((pkg, e)),
            }
            continue;
        }
        apply.push((pkg, mode));
    }
    if apply.is_empty() {
        return report;
    }
    // Отметки на диск ДО команд: после аварийного перезапуска демон знает, кого возвращать.
    {
        let b = cfg.block_mut(role);
        for (pkg, mode) in &apply {
            if let Some(app) = b.apps.get_mut(pkg) {
                app.frozen = true;
                app.applied = Some(*mode);
            }
        }
    }
    if let Err(e) = cfg.save(&paths.config()) {
        report.error = Some(e);
        return report;
    }
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    for (pkg, mode) in &apply {
        let r = match mode {
            Mode::Disable => sys::disable_cmd(user, pkg).and_then(|_| sys::force_stop(user, pkg)),
            _ => sys::suspend_cmd(user, pkg).and_then(|_| sys::force_stop(user, pkg)),
        };
        if let Err(e) = r {
            errors.insert(pkg.clone(), e);
        }
    }
    // Одна проверка на всю пачку. Если она не удалась, отметки остаются: сверка при
    // следующем запуске разберётся, а приложение без записи остаться не должно.
    let check: Vec<String> = apply.iter().map(|(p, _)| p.clone()).collect();
    let after = match sys::app_states(user, &check) {
        Ok(a) => a,
        Err(e) => {
            report.error = Some(format!("проверка заморозки: {}", e));
            return report;
        }
    };
    let mut rollback = false;
    for (pkg, mode) in &apply {
        if !errors.contains_key(pkg) && taken(after.get(pkg), *mode) {
            report.done.push(pkg.clone());
            continue;
        }
        let e = errors.remove(pkg).unwrap_or_else(|| "система не применила режим".into());
        report.failed.push((pkg.clone(), e));
        if let Some(app) = cfg.block_mut(role).apps.get_mut(pkg) {
            app.frozen = false;
            app.applied = None;
        }
        rollback = true;
    }
    if rollback {
        if let Err(e) = cfg.save(&paths.config()) {
            report.error = Some(e);
        }
    }
    report
}

/// Разморозка пачки: один запрос состояния, команды по одной, одна проверка и одна запись.
pub fn unfreeze_many(paths: &Paths, role: &str, user: i32, pkgs: &[String]) -> Report {
    let mut report = Report::default();
    let Ok(_l) = ConfigLock::take(paths) else {
        report.error = Some("конфигурация занята".into());
        return report;
    };
    let mut cfg = match Config::load_required(&paths.config()) {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(e);
            return report;
        }
    };
    let (plan, failed) = thaw_candidates(&cfg, role, pkgs);
    report.failed = failed;
    if plan.is_empty() {
        return report;
    }
    let states = match sys::app_states(user, &plan) {
        Ok(s) => s,
        Err(e) => {
            report.error = Some(e);
            return report;
        }
    };
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    for pkg in &plan {
        let st = states.get(pkg);
        let mut r = Ok(());
        if st.map(|s| s.enabled >= 2).unwrap_or(false) {
            r = sys::enable_cmd(user, pkg);
        }
        if r.is_ok() && st.map(|s| s.suspended).unwrap_or(false) {
            r = sys::unsuspend_cmd(user, pkg);
        }
        if let Err(e) = r {
            errors.insert(pkg.clone(), e);
        }
    }
    // Одна проверка: что реально снялось. Без неё отметки не снимаем.
    let after = match sys::app_states(user, &plan) {
        Ok(a) => a,
        Err(e) => {
            report.error = Some(format!("проверка разморозки: {}", e));
            return report;
        }
    };
    let mut changed = false;
    for pkg in &plan {
        if after.get(pkg).map(|s| s.suspended || s.enabled >= 2).unwrap_or(false) {
            let e = errors.remove(pkg).unwrap_or_else(|| "система не сняла режим".into());
            report.failed.push((pkg.clone(), e));
            continue;
        }
        report.done.push(pkg.clone());
        if let Some(app) = cfg.block_mut(role).apps.get_mut(pkg) {
            app.frozen = false;
            app.applied = None;
            changed = true;
        }
    }
    if changed {
        if let Err(e) = cfg.save(&paths.config()) {
            report.error = Some(e);
        }
    }
    report
}

pub fn freeze(paths: &Paths, role: &str, user: i32, pkg: &str, why: Why) -> Result<bool, String> {
    let r = freeze_many(paths, role, user, &[(pkg.to_string(), why)]);
    if let Some(e) = r.error {
        return Err(e);
    }
    match r.failed.into_iter().next() {
        Some((_, e)) => Err(e),
        None => Ok(!r.done.is_empty()),
    }
}

pub fn unfreeze(paths: &Paths, role: &str, user: i32, pkg: &str) -> Result<bool, String> {
    let r = unfreeze_many(paths, role, user, &[pkg.to_string()]);
    if let Some(e) = r.error {
        return Err(e);
    }
    match r.failed.into_iter().next() {
        Some((_, e)) => Err(e),
        None => Ok(!r.done.is_empty()),
    }
}

pub fn set_quiet(paths: &Paths, role: &str, user: i32, on: bool, auto: bool) -> Result<bool, String> {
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
    cfg.block_mut(role).quiet_owned = on && auto;
    cfg.save(&paths.config())?;
    log(paths, &format!("Quiet Mode {}", if on { "включён" } else { "выключен" }));
    Ok(true)
}

pub fn restore_all(paths: &Paths, role: &str, user: i32) -> Result<(usize, bool), String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let mut n = 0;
    {
        let b = cfg.block_mut(role);
        for (pkg, app) in b.apps.iter_mut() {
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
    }
    let quiet = sys::quiet_get(user).unwrap_or(false);
    if quiet && cfg.block(role).quiet_owned {
        let _ = sys::quiet_set(user, false);
        cfg.block_mut(role).quiet_owned = false;
    }
    cfg.save(&paths.config())?;
    Ok((n, quiet))
}

pub fn reconcile(paths: &Paths, role: &str, user: i32) {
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
    if cfg.block(role).quiet_owned && !quiet {
        cfg.block_mut(role).quiet_owned = false;
        dirty = true;
    }
    // Одно чтение состояния на все отмеченные приложения, а не запрос на каждое.
    let marked: Vec<(String, Mode)> = cfg
        .block(role)
        .apps
        .iter()
        .filter(|(_, a)| a.frozen)
        .map(|(p, a)| (p.clone(), a.applied.unwrap_or(Mode::Suspend)))
        .collect();
    let names: Vec<String> = marked.iter().map(|(p, _)| p.clone()).collect();
    let states = sys::app_states(user, &names).unwrap_or_default();
    for (pkg, mode) in &marked {
        let st = states.get(pkg);
        match mode {
            Mode::Disable => {
                if st.map(|s| s.enabled >= 2).unwrap_or(false) {
                    let _ = sys::force_stop(user, pkg);
                } else if !quiet && sys::disable_cmd(user, pkg).is_ok() {
                    let _ = sys::force_stop(user, pkg);
                    log(paths, &format!("отключение восстановлено: {}", pkg));
                }
            }
            Mode::Suspend => {
                if st.map(|s| s.suspended).unwrap_or(false) {
                    let _ = sys::force_stop(user, pkg);
                } else if !quiet && sys::suspend_cmd(user, pkg).is_ok() {
                    let _ = sys::force_stop(user, pkg);
                    log(paths, &format!("заморозка восстановлена: {}", pkg));
                }
            }
            _ => {
                if let Some(app) = cfg.block_mut(role).apps.get_mut(pkg) {
                    app.frozen = false;
                    app.applied = None;
                    dirty = true;
                }
            }
        }
    }
    if dirty {
        let _ = cfg.save(&paths.config());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{App, Rule, WORK};

    fn app(mode: Mode, frozen: bool) -> App {
        App {
            custom: true,
            auto: true,
            exit: Rule { on: true, delay: 0 },
            screen: Rule::default(),
            unfreeze: false,
            mode,
            applied: None,
            frozen,
        }
    }

    fn cfg(app: App) -> Config {
        let mut c = Config::default();
        c.block_mut(WORK).apps.insert("com.a.b".into(), app);
        c
    }

    fn states(enabled: i32, suspended: bool) -> BTreeMap<String, sys::AppState> {
        BTreeMap::from([("com.a.b".to_string(), sys::AppState { enabled, suspended })])
    }

    #[test]
    fn foreign_state_is_not_taken() {
        let c = cfg(app(Mode::Disable, false));
        let items = vec![("com.a.b".to_string(), Why::Manual)];
        let (plan, failed) = candidates(&c, WORK, &items);
        assert!(failed.is_empty());
        assert_eq!(plan.len(), 1);
        // Пакет уже отключён человеком — это не наша заморозка.
        assert!(applicable(plan, &states(2, false)).is_empty());
        assert_eq!(applicable(vec![("com.a.b".into(), Mode::Disable)], &states(0, false)).len(), 1);
    }

    #[test]
    fn manual_freeze_ignores_global_switch() {
        let mut c = cfg(app(Mode::Suspend, false));
        let auto = vec![("com.a.b".to_string(), Why::Exit)];
        assert_eq!(candidates(&c, WORK, &auto).0.len(), 1);
        c.enabled = false;
        assert!(candidates(&c, WORK, &auto).0.is_empty());
        let manual = vec![("com.a.b".to_string(), Why::Manual)];
        assert_eq!(candidates(&c, WORK, &manual).0.len(), 1);
    }

    #[test]
    fn thaw_refuses_state_we_did_not_set() {
        let c = cfg(app(Mode::Suspend, false));
        let (plan, failed) = thaw_candidates(&c, WORK, &["com.a.b".to_string()]);
        assert!(plan.is_empty());
        assert_eq!(failed[0].1, "выключено не модулем");
    }

    #[test]
    fn thaw_takes_own_mark() {
        let c = cfg(app(Mode::Suspend, true));
        let (plan, failed) = thaw_candidates(&c, WORK, &["com.a.b".to_string()]);
        assert_eq!(plan, vec!["com.a.b".to_string()]);
        assert!(failed.is_empty());
    }
}
