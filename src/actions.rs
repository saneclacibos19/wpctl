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
            thaw(user, pkg, app)?;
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
    /// Мягкая остановка выполнена, хотя отметки frozen у неё нет.
    pub stopped: bool,
}

fn thaw(user: i32, pkg: &str, app: &App) -> Result<(), String> {
    let mode = app.applied.unwrap_or(Mode::Suspend);
    let Some(st) = sys::app_state(user, pkg)? else {
        // Пустой dumpsys сам по себе не доказывает удаление пакета.
        return if sys::installed(user)?.contains(pkg) {
            Err(format!("не удалось прочитать состояние {}", pkg))
        } else {
            Ok(())
        };
    };
    match mode {
        Mode::Disable if st.enabled == 3 => sys::enable_cmd(user, pkg)?,
        Mode::Suspend if st.suspended => sys::unsuspend_cmd(user, pkg)?,
        _ => return Ok(()),
    }
    let after = sys::app_state(user, pkg)?.ok_or_else(|| format!("не удалось проверить {}", pkg))?;
    if taken(Some(&after), mode) {
        return Err(format!("система не сняла режим: {}", pkg));
    }
    Ok(())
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
        if role == crate::config::MAIN && sys::protected(pkg) {
            failed.push((pkg.clone(), "системный пакет профиля".into()));
            continue;
        }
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
        // force-stop сам по себе допускает перезапуск. Запоминаем фактическую блокировку.
        let mode = match cfg.effective_mode(role, pkg) {
            Mode::Hard => Mode::Disable,
            mode => mode,
        };
        plan.push((pkg.clone(), mode));
    }
    (plan, failed)
}

/// Убрать тех, кого уже выключили не мы: иначе разморозка снимет чужое состояние.
fn applicable(plan: Vec<(String, Mode)>, states: &BTreeMap<String, sys::AppState>) -> Vec<(String, Mode)> {
    plan.into_iter()
        .filter(|(pkg, mode)| !mode.persistent() || (states.contains_key(pkg) && !taken(states.get(pkg), *mode)))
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
    for pkg in &need_state {
        if !states.contains_key(pkg) {
            report.failed.push((pkg.clone(), "не удалось прочитать состояние пакета".into()));
        }
    }
    let plan = applicable(plan, &states);
    if plan.is_empty() {
        return report;
    }
    // Мягкие режимы только останавливают процессы; постоянные — если ещё не стоят.
    let mut apply: Vec<(String, Mode)> = Vec::new();
    for (pkg, mode) in plan {
        if mode == Mode::Soft {
            match sys::stop_app(user, &pkg) {
                Ok(_) => {
                    report.stopped = true;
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
        // force-stop мог завершиться ошибкой уже после успешного disable-user/suspend.
        if !after.contains_key(pkg) || taken(after.get(pkg), *mode) {
            continue;
        }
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

/// Разморозка пачки: проверяем каждый пакет, сохраняем одной записью.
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
    let mut suspend_pkgs = Vec::new();
    let mut single = Vec::new();
    for pkg in &plan {
        let mode = cfg.block(role).apps[pkg].applied.unwrap_or(Mode::Suspend);
        if mode == Mode::Suspend {
            suspend_pkgs.push(pkg.clone());
        } else {
            single.push(pkg.clone());
        }
    }
    let mut restored = Vec::new();
    if !suspend_pkgs.is_empty() {
        match sys::unsuspend_many(user, &suspend_pkgs) {
            Ok(()) => match sys::app_states(user, &suspend_pkgs) {
                Ok(states) => {
                    for pkg in &suspend_pkgs {
                        let ok = match states.get(pkg) {
                            Some(st) => !st.suspended,
                            None => sys::installed(user).map(|s| !s.contains(pkg)).unwrap_or(false),
                        };
                        if ok {
                            report.done.push(pkg.clone());
                            restored.push(pkg.clone());
                        } else {
                            report.failed.push((pkg.clone(), "система не сняла режим".into()));
                        }
                    }
                }
                // Если не удалось проверить пачкой, разбираем по одному.
                Err(_) => single.extend(suspend_pkgs),
            },
            // Один проблемный пакет не должен мешать остальным.
            Err(_) => single.extend(suspend_pkgs),
        }
    }
    for pkg in &single {
        if let Err(e) = thaw(user, pkg, &cfg.block(role).apps[pkg]) {
            report.failed.push((pkg.clone(), e));
            continue;
        }
        report.done.push(pkg.clone());
        restored.push(pkg.clone());
    }
    let mut changed = false;
    for pkg in &restored {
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
        None => Ok(!r.done.is_empty() || r.stopped),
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

pub fn set_quiet(
    paths: &Paths,
    role: &str,
    user: i32,
    on: bool,
    auto: bool,
    only_if_no_credential: bool,
) -> Result<bool, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    if !on && only_if_no_credential {
        let b = cfg.block(role);
        if !(cfg.enabled && b.profile.auto_restore && b.quiet_owned) {
            return Ok(false);
        }
    }
    let state = sys::quiet_set(user, on, only_if_no_credential)?;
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
    let mut failed = Vec::new();
    let b = cfg.block_mut(role);
    for (pkg, app) in &mut b.apps {
        if !app.frozen {
            continue;
        }
        if let Err(e) = thaw(user, pkg, app) {
            failed.push(format!("{}: {}", pkg, e));
            continue;
        }
        app.frozen = false;
        app.applied = None;
        n += 1;
    }
    let mut quiet = false;
    if b.quiet_owned {
        match sys::quiet_get(user).and_then(|on| {
            quiet = on;
            if on { sys::quiet_set(user, false, true) } else { Ok(false) }
        }) {
            Ok(false) => b.quiet_owned = false,
            Ok(true) => failed.push("не удалось включить рабочий профиль".into()),
            Err(e) => failed.push(e),
        }
    }
    cfg.save(&paths.config())?;
    if !failed.is_empty() {
        return Err(failed.join("; "));
    }
    Ok((n, quiet))
}

/// Вернуть приложениям профиля исходное состояние по кнопке «Включить остановленные»:
/// снять заморозку модуля, а у остальных — только флаг stopped после жёсткой остановки.
/// Чужое отключение и приостановку не трогаем; мягкая остановка блокировок не оставляет.
pub fn restore_apps(paths: &Paths, role: &str, user: i32) -> Result<usize, String> {
    let _l = ConfigLock::take(paths)?;
    let mut cfg = Config::load_required(&paths.config())?;
    let pkgs: Vec<String> = cfg.block(role).apps.keys().cloned().collect();
    if pkgs.is_empty() {
        return Ok(0);
    }
    if role == crate::config::WORK && sys::quiet_get(user).unwrap_or(false) {
        return Err("Профиль выключен".into());
    }
    let mut changed = false;
    let mut failed = Vec::new();
    let mut unstop = Vec::new();
    for pkg in &pkgs {
        let Some(app) = cfg.block(role).apps.get(pkg) else { continue };
        if app.frozen {
            match thaw(user, pkg, app) {
                Ok(_) => {
                    if let Some(a) = cfg.block_mut(role).apps.get_mut(pkg) {
                        a.frozen = false;
                        a.applied = None;
                    }
                    changed = true;
                    // После enable/unsuspend флаг stopped тоже мог остаться; удалённый
                    // из профиля пакет не трогаем — unstop по нему вернёт ошибку.
                    if matches!(sys::app_state(user, pkg), Ok(Some(_))) {
                        unstop.push(pkg.clone());
                    }
                }
                Err(e) => failed.push(format!("{}: {}", pkg, e)),
            }
            continue;
        }
        // Без заморозки снимаем только stopped у включённого и не приостановленного:
        // так возвращается жёсткая остановка, а чужое отключение остаётся как было.
        if let Ok(Some(st)) = sys::app_state(user, pkg) {
            if st.enabled < 2 && !st.suspended && st.stopped {
                unstop.push(pkg.clone());
            }
        }
    }
    let mut restored = 0;
    for pkg in unstop {
        match sys::unstop_cmd(user, &pkg) {
            Ok(_) => restored += 1,
            Err(e) => failed.push(format!("{}: {}", pkg, e)),
        }
    }
    if changed {
        cfg.save(&paths.config())?;
    }
    if !failed.is_empty() {
        return Err(failed.join("; "));
    }
    Ok(restored)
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
    let quiet = role == crate::config::WORK && sys::quiet_get(user).unwrap_or(true);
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
        let Some(st) = states.get(pkg) else { continue };
        match mode {
            Mode::Disable => {
                if st.enabled >= 2 {
                    let _ = sys::force_stop(user, pkg);
                } else if !quiet && sys::disable_cmd(user, pkg).is_ok() {
                    let _ = sys::force_stop(user, pkg);
                    log(paths, &format!("отключение восстановлено: {}", pkg));
                }
            }
            Mode::Suspend => {
                if st.suspended {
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
        BTreeMap::from([("com.a.b".to_string(), sys::AppState { enabled, suspended, stopped: false })])
    }

    #[test]
    fn hard_stop_uses_persistent_disable_but_soft_remains_one_shot() {
        let mut c = cfg(app(Mode::Hard, false));
        let pkg = "com.a.b".to_string();
        let items = [(pkg.clone(), Why::Exit)];
        let (plan, failed) = candidates(&c, WORK, &items);
        assert!(failed.is_empty());
        assert_eq!(plan, [(pkg.clone(), Mode::Disable)]);
        assert!(applicable(plan, &states(3, false)).is_empty());
        let b = c.block_mut(WORK);
        b.apps.get_mut(&pkg).unwrap().custom = false;
        b.global.screen.on = true;
        b.global.mode = Mode::Hard;
        let screen = [(pkg.clone(), Why::Screen)];
        assert_eq!(candidates(&c, WORK, &screen).0, [(pkg.clone(), Mode::Disable)]);
        c.block_mut(WORK).global.mode = Mode::Soft;
        assert_eq!(candidates(&c, WORK, &screen).0, [(pkg, Mode::Soft)]);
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
    fn unknown_state_and_protected_main_package_are_not_frozen() {
        let plan = vec![("com.a.b".into(), Mode::Disable)];
        assert!(applicable(plan, &BTreeMap::new()).is_empty());
        let mut c = Config::default();
        let pkg = "com.android.systemui".to_string();
        c.block_mut(crate::config::MAIN).apps.insert(pkg.clone(), app(Mode::Disable, false));
        let (plan, failed) = candidates(&c, crate::config::MAIN, &[(pkg, Why::Manual)]);
        assert!(plan.is_empty());
        assert_eq!(failed.len(), 1);
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn unavailable_android_services_preserve_marks() {
        let dir = std::env::temp_dir().join(format!("wpk-restore-{}", std::process::id()));
        let paths = Paths { root: dir.clone(), data: dir.clone() };
        let mut c = cfg(app(Mode::Suspend, true));
        c.block_mut(WORK).quiet_owned = true;
        c.save(&paths.config()).unwrap();
        assert!(restore_all(&paths, WORK, 10).is_err());
        assert!(remove(&paths, WORK, 10, "com.a.b").is_err());
        let saved = Config::load_required(&paths.config()).unwrap();
        assert!(saved.block(WORK).apps["com.a.b"].frozen);
        assert!(saved.block(WORK).quiet_owned);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn auto_restore_rechecks_permissions_under_lock() {
        let dir = std::env::temp_dir().join(format!("wpk-auto-restore-{}", std::process::id()));
        let paths = Paths { root: dir.clone(), data: dir.clone() };
        for (enabled, restore, owned) in [(false, true, true), (true, false, true), (true, true, false)] {
            let mut c = Config::default();
            c.enabled = enabled;
            c.block_mut(WORK).profile.auto_restore = restore;
            c.block_mut(WORK).quiet_owned = owned;
            c.save(&paths.config()).unwrap();
            assert_eq!(set_quiet(&paths, WORK, 10, false, false, true), Ok(false));
        }
        std::fs::remove_dir_all(&dir).unwrap();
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
