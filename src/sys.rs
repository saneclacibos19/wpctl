use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::CommandExt;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

const PM: &str = "/system/bin/pm";
const AM: &str = "/system/bin/am";
const CMD: &str = "/system/bin/cmd";
const DUMPSYS: &str = "/system/bin/dumpsys";
const GETPROP: &str = "/system/bin/getprop";
const SERVICE: &str = "/system/bin/service";
const PS: &str = "/system/bin/ps";

#[derive(Clone, Debug)]
pub struct User {
    pub id: i32,
    pub name: String,
    pub managed: bool,
    pub quiet: bool,
    pub running: bool,
}

fn out_of(o: &Output) -> String {
    let mut s = String::from_utf8_lossy(&o.stdout).to_string();
    s.push_str(&String::from_utf8_lossy(&o.stderr));
    s
}

fn run(program: &str, args: &[&str]) -> Result<Output, String> {
    Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{}: {}", program, e))
}

pub fn users() -> Result<Vec<User>, String> {
    let o = run(DUMPSYS, &["user"])?;
    let text = out_of(&o);
    let mut list: Vec<User> = Vec::new();
    let mut cur: Option<User> = None;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("UserInfo{") {
            if let Some(u) = cur.take() {
                list.push(u);
            }
            let body = t.trim_start_matches("UserInfo{");
            let body = body.split('}').next().unwrap_or("");
            let mut parts = body.splitn(3, ':');
            let id = parts.next().and_then(|v| v.trim().parse::<i32>().ok());
            let name = parts.next().unwrap_or("").to_string();
            if let Some(id) = id {
                cur = Some(User { id, name, managed: false, quiet: false, running: false });
            }
        } else if let Some(u) = cur.as_mut() {
            let t = line.trim();
            if let Some(v) = t.strip_prefix("Type:") {
                u.managed = v.trim().contains("MANAGED");
            } else if let Some(v) = t.strip_prefix("Flags:") {
                let mut bits = v.trim().split_whitespace();
                let num = bits.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
                let names = v.to_string();
                u.quiet = num & 0x80 != 0 || names.contains("QUIET_MODE");
            } else if let Some(v) = t.strip_prefix("State:") {
                u.running = v.trim().contains("RUNNING");
            }
        }
    }
    if let Some(u) = cur.take() {
        list.push(u);
    }
    if list.is_empty() {
        return Err("не удалось прочитать список пользователей".into());
    }
    Ok(list)
}

/// Профиль по роли: основной — пользователь 0, рабочий — первый управляемый.
pub fn resolve(role: &str, list: &[User]) -> Option<User> {
    if role == crate::config::WORK {
        list.iter()
            .filter(|u| u.id > 0 && u.managed)
            .min_by_key(|u| u.id)
            .cloned()
    } else {
        list.iter()
            .find(|u| u.id == 0)
            .or_else(|| list.iter().find(|u| !u.managed))
            .cloned()
    }
}

static SDK: AtomicI32 = AtomicI32::new(0);

pub fn sdk() -> i32 {
    let cached = SDK.load(Ordering::Relaxed);
    if cached > 0 {
        return cached;
    }
    let v = run(GETPROP, &["ro.build.version.sdk"])
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<i32>().ok())
        .unwrap_or(0);
    if v > 0 {
        SDK.store(v, Ordering::Relaxed);
    }
    v
}

/// Transaction codes follow IUserManager.aidl declaration order per release branch.
pub fn quiet_codes(sdk: i32) -> Option<(u32, u32)> {
    // (isQuietModeEnabled, requestQuietModeEnabled)
    match sdk {
        31 | 32 => Some((50, 77)),
        33 => Some((54, 82)),
        34 => Some((61, 91)),
        35 => Some((63, 97)),
        36 => Some((64, 98)),
        _ => None,
    }
}

fn parcel_bool(text: &str) -> Result<bool, String> {
    if text.contains("ffffffff") {
        return Err("система отклонила запрос".into());
    }
    let after = text.split("Parcel(").nth(1).ok_or_else(|| "пустой ответ binder".to_string())?;
    let mut words = after.split_whitespace();
    let _header = words.next();
    let val = words.next().ok_or_else(|| "короткий ответ binder".to_string())?;
    let v = u32::from_str_radix(val.trim(), 16).map_err(|_| "некорректный ответ binder".to_string())?;
    Ok(v != 0)
}

pub fn quiet_get(user: i32) -> Result<bool, String> {
    let sdk = sdk();
    let (isq, _) = quiet_codes(sdk).ok_or_else(|| format!("Android SDK {} не поддерживается", sdk))?;
    let o = run(SERVICE, &["call", "user", &isq.to_string(), "i32", &user.to_string()])?;
    parcel_bool(&out_of(&o))
}

static QUIET_OK: AtomicBool = AtomicBool::new(false);

/// Один раз за процесс сверяет номера транзакций Quiet Mode с состоянием из dumpsys user.
pub fn quiet_verify(user: i32, listed: bool) -> Result<(), String> {
    if QUIET_OK.load(Ordering::Relaxed) {
        return Ok(());
    }
    if quiet_get(user)? != listed {
        return Err(format!("Quiet Mode не подтверждён на этой прошивке (SDK {})", sdk()));
    }
    QUIET_OK.store(true, Ordering::Relaxed);
    Ok(())
}

pub fn quiet_set(user: i32, on: bool, only_if_no_credential: bool) -> Result<bool, String> {
    let sdk = sdk();
    let (_, req) = quiet_codes(sdk).ok_or_else(|| format!("Android SDK {} не поддерживается", sdk))?;
    // Номер транзакции — догадка по версии. Если он не тот, запрос уйдёт в чужой
    // метод IUserManager, поэтому сначала сверяем чтение с dumpsys user.
    if !QUIET_OK.load(Ordering::Relaxed) {
        let listed = users()?.into_iter().find(|u| u.id == user).map(|u| u.quiet).ok_or("профиль не найден")?;
        quiet_verify(user, listed)?;
    }
    let mut c = Command::new(SERVICE);
    c.args([
        "call",
        "user",
        &req.to_string(),
        "s16",
        "android",
        "i32",
        if on { "1" } else { "0" },
        "i32",
        &user.to_string(),
        "null",
        "i32",
        // QUIET_MODE_DISABLE_ONLY_IF_CREDENTIAL_NOT_REQUIRED: не показывать запрос пароля.
        if only_if_no_credential { "1" } else { "0" },
    ])
    .uid(1000)
    .gid(1000);
    let o = c.output().map_err(|e| format!("service: {}", e))?;
    let text = out_of(&o);
    let accepted = parcel_bool(&text).unwrap_or(false);
    if !accepted {
        return Err("не удалось изменить Quiet Mode".into());
    }
    quiet_get(user)
}

pub fn installed(user: i32) -> Result<BTreeSet<String>, String> {
    let o = run(PM, &["list", "packages", "--user", &user.to_string()])?;
    if !o.status.success() {
        return Err("не удалось получить список пакетов профиля".into());
    }
    let mut set = BTreeSet::new();
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        if let Some(p) = line.trim().strip_prefix("package:") {
            set.insert(p.to_string());
        }
    }
    if set.is_empty() {
        return Err("не удалось получить список пакетов профиля".into());
    }
    Ok(set)
}

pub fn apk_map(user: i32) -> Result<Vec<(String, String)>, String> {
    let o = run(PM, &["list", "packages", "-f", "--user", &user.to_string()])?;
    let mut v = Vec::new();
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        let Some(body) = line.trim().strip_prefix("package:") else { continue };
        if let Some((path, pkg)) = body.rsplit_once('=') {
            if path.ends_with(".apk") {
                v.push((pkg.to_string(), path.to_string()));
            }
        }
    }
    Ok(v)
}

pub fn launchers(user: i32) -> Result<Vec<String>, String> {
    let o = run(
        CMD,
        &[
            "package",
            "query-activities",
            "--brief",
            "--user",
            &user.to_string(),
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.LAUNCHER",
        ],
    )?;
    let text = out_of(&o);
    let mut set = BTreeSet::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("Activity") || t.contains('=') || !t.contains('/') {
            continue;
        }
        let pkg = t.split('/').next().unwrap_or("");
        if crate::config::valid_pkg(pkg) {
            set.insert(pkg.to_string());
        }
    }
    if set.is_empty() && !text.contains("0 activities found") {
        return Err(format!("не удалось получить список приложений: {}", text.trim()));
    }
    Ok(set.into_iter().collect())
}

#[derive(Clone, Copy, Debug)]
pub struct AppState {
    pub enabled: i32,
    pub suspended: bool,
    pub stopped: bool,
}

fn parse_running(text: &str, user: i32, pkgs: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let prefix = format!("u{}_", user);
    for line in text.lines() {
        let mut cols = line.split_whitespace();
        let (Some(owner), Some(name)) = (cols.next(), cols.next()) else { continue };
        // `ps` подписывает процессы приложений как u<user>_a<id>; так профили не перепутать.
        if !owner.starts_with(&prefix) {
            continue;
        }
        for pkg in pkgs {
            if name == pkg || name.strip_prefix(pkg).is_some_and(|rest| rest.starts_with(':')) {
                out.insert(pkg.clone());
            }
        }
    }
    out
}

/// Приложения пользователя, у которых сейчас есть процесс.
pub fn running(user: i32, pkgs: &[String]) -> BTreeSet<String> {
    match run(PS, &["-A", "-o", "USER,NAME"]) {
        Ok(o) => parse_running(&String::from_utf8_lossy(&o.stdout), user, pkgs),
        Err(_) => BTreeSet::new(),
    }
}

/// Разбор `dumpsys package`: состояние приписывается пакету из ближайшего заголовка.
/// Строка `User N:` без `installed=` — это заголовок другого раздела, а не состояние.
fn parse_states(text: &str, user: i32) -> BTreeMap<String, AppState> {
    let needle = format!("User {}:", user);
    let mut out = BTreeMap::new();
    let mut cur: Option<&str> = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Package [") {
            cur = rest.split(']').next();
        } else if t.starts_with(&needle) && t.contains("installed=") {
            let Some(pkg) = cur else { continue };
            if !t.split_whitespace().any(|kv| kv == "installed=true") {
                continue;
            }
            let mut enabled = None;
            let mut suspended = None;
            let mut stopped = false;
            for kv in t.split_whitespace() {
                if let Some(v) = kv.strip_prefix("enabled=") {
                    enabled = v.parse().ok();
                } else if let Some(v) = kv.strip_prefix("suspended=") {
                    suspended = v.parse().ok();
                } else if let Some(v) = kv.strip_prefix("stopped=") {
                    stopped = v == "true";
                }
            }
            if let (Some(enabled), Some(suspended)) = (enabled, suspended) {
                out.entry(pkg.to_string()).or_insert(AppState { enabled, suspended, stopped });
            }
        }
    }
    out
}

pub fn app_state(user: i32, pkg: &str) -> Result<Option<AppState>, String> {
    let o = run(DUMPSYS, &["package", pkg])?;
    if !o.status.success() {
        return Err(format!("не удалось прочитать состояние {}", pkg));
    }
    Ok(parse_states(&String::from_utf8_lossy(&o.stdout), user).remove(pkg))
}

/// Фактическое состояние нескольких пакетов. `dumpsys package` принимает только ОДИН
/// фильтр (остальные аргументы игнорируются), поэтому запрос идёт по одному пакету.
pub fn app_states(user: i32, pkgs: &[String]) -> Result<BTreeMap<String, AppState>, String> {
    let mut out = BTreeMap::new();
    for pkg in pkgs {
        if let Some(st) = app_state(user, pkg)? {
            out.insert(pkg.clone(), st);
        }
    }
    Ok(out)
}

/// Пакеты, без которых основной профиль перестаёт работать. Префикс покрывает
/// и вложенные пакеты (`com.android.providers` -> `com.android.providers.media`).
const PROTECTED: &[&str] = &[
    "android",
    "com.android.systemui",
    "com.android.settings",
    "com.android.phone",
    "com.android.telecom",
    "com.android.shell",
    "com.android.permissioncontroller",
    "com.android.bluetooth",
    "com.android.providers",
    "com.android.webview",
    "com.google.android.webview",
    "com.google.android.gms",
    "com.google.android.gsf",
    "com.android.vending",
];

pub fn protected(pkg: &str) -> bool {
    PROTECTED.iter().any(|b| match pkg.strip_prefix(b) {
        Some(rest) => rest.is_empty() || rest.starts_with('.'),
        None => false,
    })
}

/// Пакеты, без которых основной профиль не разблокировать: лаунчер и клавиатура.
pub fn essentials() -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let mut push = |raw: &str| {
        let pkg = raw.trim().split('/').next().unwrap_or("");
        if crate::config::valid_pkg(pkg) {
            set.insert(pkg.to_string());
        }
    };
    if let Ok(o) = run(
        CMD,
        &[
            "package",
            "resolve-activity",
            "--brief",
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.HOME",
        ],
    ) {
        if let Some(line) = out_of(&o).lines().map(|l| l.trim()).filter(|l| l.contains('/')).next_back() {
            push(line);
        }
    }
    if let Ok(o) = run("/system/bin/settings", &["get", "secure", "default_input_method"]) {
        push(&out_of(&o));
    }
    set
}

/// Ответ системы: код выхода плюс признаки ошибки в тексте.
fn check(o: &Output) -> Result<String, String> {
    let text = out_of(o);
    if !o.status.success() || text.contains("Exception") || text.contains("Error") {
        return Err(text.trim().to_string());
    }
    Ok(text)
}

// Команды без проверки состояния: пакетные операции проверяют всю пачку одним запросом.
pub fn disable_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["disable-user", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn enable_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["enable", "--user", &user.to_string(), pkg])?).map(|_| ())
}

/// Снять флаг stopped после force-stop, не запуская приложение.
pub fn unstop_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["unstop", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn suspend_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["suspend", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn unsuspend_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["unsuspend", "--user", &user.to_string(), pkg])?).map(|_| ())
}

/// Снимает приостановку пачкой за один запуск pm.
pub fn unsuspend_many(user: i32, pkgs: &[String]) -> Result<(), String> {
    let u = user.to_string();
    let mut args: Vec<&str> = vec!["unsuspend", "--user", &u];
    args.extend(pkgs.iter().map(|p| p.as_str()));
    check(&run(PM, &args)?).map(|_| ())
}

pub fn stop_app(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(AM, &["stop-app", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn force_stop(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(AM, &["force-stop", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn screen_keyguard() -> Result<(bool, bool), String> {
    let o = run(DUMPSYS, &["window"])?;
    let text = out_of(&o);
    let mut screen = true;
    let mut keyguard = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(v) = t.split("isKeyguardShowing=").nth(1) {
            keyguard = v.starts_with("true");
        }
        if let Some(v) = t.split("mScreenOnFully=").nth(1) {
            screen = v.starts_with("true");
        }
        if t.starts_with("mAwake=") {
            if let Some(v) = t.strip_prefix("mAwake=") {
                screen = screen && v.starts_with("true");
            }
        }
    }
    Ok((screen, keyguard))
}

pub fn root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn top_activity() -> Option<(i32, u64, String)> {
    let o = run(DUMPSYS, &["activity", "activities"]).ok()?;
    parse_top_activity(&String::from_utf8_lossy(&o.stdout))
}

fn parse_top_activity(text: &str) -> Option<(i32, u64, String)> {
    for line in text.lines() {
        let Some(idx) = line.find("topResumedActivity=").or_else(|| line.find("mResumedActivity")) else {
            continue;
        };
        let rest = &line[idx..];
        let token = rest
            .split_once('{')
            .and_then(|(_, record)| u64::from_str_radix(record.split_whitespace().next()?, 16).ok())
            .unwrap_or(0);
        let Some(u) = rest.find(" u") else { continue };
        let after = &rest[u + 2..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        let uid: i32 = digits.parse().ok()?;
        let Some(comp) = after[digits.len()..].split_whitespace().next() else { continue };
        if let Some(pkg) = comp.split('/').next() {
            if crate::config::valid_pkg(pkg) {
                return Some((uid, token, pkg.to_string()));
            }
        }
    }
    None
}

#[test]
fn activity_token_is_hexadecimal() {
    assert_eq!(parse_top_activity("topResumedActivity=ActivityRecord{1af u10 com.foo/.Main t9}"),
               Some((10, 431, "com.foo".into())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_codes_are_known_only() {
        for sdk in 31..=36 {
            let (get, set) = quiet_codes(sdk).expect("поддерживаемая версия");
            assert!(get > 0 && set > get);
        }
        assert_eq!(quiet_codes(30), None);
        assert_eq!(quiet_codes(37), None);
    }

    #[test]
    fn protected_packages() {
        assert!(protected("com.android.systemui"));
        assert!(protected("com.android.providers.media"));
        assert!(protected("android"));
        assert!(!protected("com.android.chrome"));
        assert!(!protected("com.android.provider"));
    }

    #[test]
    fn incomplete_or_uninstalled_is_not_an_active_package() {
        for fields in ["installed=false suspended=false enabled=0", "installed=true suspended=false",
                       "installed=true enabled=0", "installed=true suspended=false enabled=?"] {
            let text = format!("Package [com.a.b] (123):\n User 0: {}", fields);
            assert!(parse_states(&text, 0).is_empty());
        }
    }

    #[test]
    fn states_are_attributed_to_packages() {
        let text = "\
Packages:
  Package [com.a.b] (1111):
    userId=10111
    pkg=Package{2222 com.a.b}
    User 0: ceDataInode=1 installed=true hidden=false suspended=true stopped=false notLaunched=false enabled=2 instant=false virtual=false
  Package [com.c.d] (3333):
    userId=10112
    User 0: ceDataInode=2 installed=true hidden=false suspended=false stopped=true notLaunched=false enabled=0 instant=false virtual=false
    User 10: ceDataInode=3 installed=true hidden=false suspended=true stopped=false notLaunched=false enabled=3 instant=false virtual=false
  Package [com.e.f] (4444):
    User 0: ceDataInode=4 installed=true hidden=false suspended=false stopped=false notLaunched=false enabled=3 instant=false virtual=false
      installReason=4
    User 0:
  queryable via uses-library:
";
        let s = parse_states(text, 0);
        assert_eq!(s.len(), 3);
        assert!(s["com.a.b"].suspended);
        assert_eq!(s["com.a.b"].enabled, 2);
        assert!(!s["com.c.d"].suspended);
        assert_eq!(s["com.c.d"].enabled, 0);
        assert!(s["com.c.d"].stopped);
        // Пустой заголовок `User 0:` ниже не должен стирать прочитанное состояние.
        assert_eq!(s["com.e.f"].enabled, 3);
        let other = parse_states(text, 10);
        assert_eq!(other.len(), 1);
        assert!(other["com.c.d"].suspended);
    }

    #[test]
    fn running_processes_are_matched_by_package_and_user() {
        let text = "\
USER         NAME
u10_a123     com.foo
u10_a124     com.foo:remote
u10_a125     com.foo.bar
u0_a123      com.foo
system       com.foo
u1_a123      com.foo
u10_i42      com.foo:isolated
";
        let pkgs = vec!["com.foo".to_string(), "com.foo.bar".to_string()];
        let found = parse_running(text, 10, &pkgs);
        assert!(found.contains("com.foo"));
        assert!(found.contains("com.foo.bar"));
        let main = parse_running(text, 0, &pkgs);
        assert_eq!(main.len(), 1);
        assert!(main.contains("com.foo"));
    }
}
