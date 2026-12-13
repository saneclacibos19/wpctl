use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::CommandExt;
use std::process::{Command, Output};

const PM: &str = "/system/bin/pm";
const AM: &str = "/system/bin/am";
const CMD: &str = "/system/bin/cmd";
const DUMPSYS: &str = "/system/bin/dumpsys";
const GETPROP: &str = "/system/bin/getprop";
const SERVICE: &str = "/system/bin/service";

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

pub fn sdk() -> i32 {
    run(GETPROP, &["ro.build.version.sdk"])
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<i32>().ok())
        .unwrap_or(0)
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

pub fn quiet_set(user: i32, on: bool) -> Result<bool, String> {
    let sdk = sdk();
    let (_, req) = quiet_codes(sdk).ok_or_else(|| format!("Android SDK {} не поддерживается", sdk))?;
    // Номер транзакции — догадка по версии. Если он не тот, запрос уйдёт в чужой
    // метод IUserManager, поэтому сначала сверяем чтение с dumpsys user.
    let listed = users()?.into_iter().find(|u| u.id == user).map(|u| u.quiet).ok_or("профиль не найден")?;
    if quiet_get(user)? != listed {
        return Err(format!("Quiet Mode не подтверждён на этой прошивке (SDK {})", sdk));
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
        "0",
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

pub fn is_suspended(user: i32, pkg: &str) -> Result<bool, String> {
    let o = run(DUMPSYS, &["package", pkg])?;
    let text = out_of(&o);
    let needle = format!("User {}:", user);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with(&needle) {
            for kv in t.split_whitespace() {
                if let Some(v) = kv.strip_prefix("suspended=") {
                    return Ok(v == "true");
                }
            }
        }
    }
    Err("пакет не установлен в профиле".into())
}

pub fn enabled_state(user: i32, pkg: &str) -> Result<i32, String> {
    let o = run(DUMPSYS, &["package", pkg])?;
    let text = out_of(&o);
    let needle = format!("User {}:", user);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with(&needle) {
            for kv in t.split_whitespace() {
                if let Some(v) = kv.strip_prefix("enabled=") {
                    return v.parse::<i32>().map_err(|_| "некорректное состояние пакета".to_string());
                }
            }
        }
    }
    Err("пакет не установлен в профиле".into())
}

pub fn is_disabled(user: i32, pkg: &str) -> Result<bool, String> {
    enabled_state(user, pkg).map(|v| v >= 2)
}

#[derive(Clone, Copy, Debug)]
pub struct AppState {
    pub enabled: i32,
    pub suspended: bool,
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
            let mut st = AppState { enabled: 0, suspended: false };
            for kv in t.split_whitespace() {
                if let Some(v) = kv.strip_prefix("enabled=") {
                    st.enabled = v.parse().unwrap_or(0);
                } else if let Some(v) = kv.strip_prefix("suspended=") {
                    st.suspended = v == "true";
                }
            }
            out.insert(pkg.to_string(), st);
        }
    }
    out
}

/// Фактическое состояние нескольких пакетов. `dumpsys package` принимает только ОДИН
/// фильтр (остальные аргументы игнорируются), поэтому запрос идёт по одному пакету.
pub fn app_states(user: i32, pkgs: &[String]) -> Result<BTreeMap<String, AppState>, String> {
    let mut out = BTreeMap::new();
    for pkg in pkgs {
        out.extend(parse_states(&out_of(&run(DUMPSYS, &["package", pkg])?), user));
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

pub fn suspend_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["suspend", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn unsuspend_cmd(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(PM, &["unsuspend", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn stop_app(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(AM, &["stop-app", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn force_stop(user: i32, pkg: &str) -> Result<(), String> {
    check(&run(AM, &["force-stop", "--user", &user.to_string(), pkg])?).map(|_| ())
}

pub fn enable(user: i32, pkg: &str) -> Result<(), String> {
    enable_cmd(user, pkg)?;
    if is_disabled(user, pkg).unwrap_or(false) {
        Err("система не включила пакет".into())
    } else {
        Ok(())
    }
}

pub fn unsuspend(user: i32, pkg: &str) -> Result<(), String> {
    unsuspend_cmd(user, pkg)?;
    if is_suspended(user, pkg).unwrap_or(false) {
        Err("система не сняла приостановку пакета".into())
    } else {
        Ok(())
    }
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
    let text = String::from_utf8_lossy(&o.stdout);
    for line in text.lines() {
        let Some(idx) = line.find("topResumedActivity=").or_else(|| line.find("mResumedActivity")) else {
            continue;
        };
        let rest = &line[idx..];
        let token = rest
            .find('{')
            .and_then(|b| rest[b + 1..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u64>().ok())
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
        // Пустой заголовок `User 0:` ниже не должен стирать прочитанное состояние.
        assert_eq!(s["com.e.f"].enabled, 3);
        let other = parse_states(text, 10);
        assert_eq!(other.len(), 1);
        assert!(other["com.c.d"].suspended);
    }
}
