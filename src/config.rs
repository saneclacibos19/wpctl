use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const MAX_DELAY: u64 = 30 * 24 * 3600;
pub const VERSION: u32 = 2;
/// Роли профилей. Файл настроек привязан к роли, а не к номеру пользователя.
pub const MAIN: &str = "main";
pub const WORK: &str = "work";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Rule {
    #[serde(default)]
    pub on: bool,
    #[serde(default)]
    pub delay: u64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Disable,
    Soft,
    Hard,
    Suspend,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Disable => "disable",
            Mode::Soft => "soft",
            Mode::Hard => "hard",
            Mode::Suspend => "suspend",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "disable" => Some(Mode::Disable),
            "soft" => Some(Mode::Soft),
            "hard" => Some(Mode::Hard),
            "suspend" => Some(Mode::Suspend),
            _ => None,
        }
    }
    pub fn persistent(self) -> bool {
        matches!(self, Mode::Disable | Mode::Suspend)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Global {
    #[serde(default)]
    pub exit: Rule,
    #[serde(default)]
    pub screen: Rule,
    #[serde(default)]
    pub unfreeze: bool,
    #[serde(default)]
    pub mode: Mode,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProfileRules {
    #[serde(default)]
    pub inactive: Rule,
    #[serde(default)]
    pub screen: Rule,
    #[serde(default)]
    pub auto_restore: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct App {
    #[serde(default)]
    pub custom: bool,
    #[serde(default = "yes")]
    pub auto: bool,
    #[serde(default)]
    pub exit: Rule,
    #[serde(default)]
    pub screen: Rule,
    #[serde(default)]
    pub unfreeze: bool,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub applied: Option<Mode>,
    #[serde(default)]
    pub frozen: bool,
}

impl App {
    pub fn from_global(g: &Global) -> Self {
        App {
            custom: false,
            auto: true,
            exit: g.exit.clone(),
            screen: g.screen.clone(),
            unfreeze: g.unfreeze,
            mode: g.mode,
            applied: None,
            frozen: false,
        }
    }
}

/// Независимые настройки одного профиля.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Block {
    #[serde(default)]
    pub global: Global,
    #[serde(default)]
    pub profile: ProfileRules,
    #[serde(default)]
    pub apps: BTreeMap<String, App>,
    #[serde(default)]
    pub quiet_owned: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct Config {
    pub version: u32,
    pub theme: String,
    pub lang: String,
    pub enabled: bool,
    pub verbose: bool,
    /// Какая роль выбрана в интерфейсе; фактическая может откатиться на main, если роли нет.
    pub selected: String,
    pub profiles: BTreeMap<String, Block>,
}

fn auto_theme() -> String {
    "auto".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: VERSION,
            theme: auto_theme(),
            lang: auto_theme(),
            enabled: true,
            verbose: false,
            selected: WORK.to_string(),
            profiles: BTreeMap::from([(MAIN.to_string(), Block::default()), (WORK.to_string(), Block::default())]),
        }
    }
}

/// Формат чтения: поддерживает v1 (один профиль) и v2 (блоки по ролям).
#[derive(Deserialize, Default)]
struct Raw {
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    verbose: Option<bool>,
    #[serde(default)]
    selected: Option<String>,
    #[serde(default)]
    profiles: Option<BTreeMap<String, Block>>,
    // v1
    #[serde(default)]
    global: Option<Global>,
    #[serde(default)]
    profile: Option<ProfileRules>,
    #[serde(default)]
    apps: Option<BTreeMap<String, App>>,
    #[serde(default)]
    quiet_owned: Option<bool>,
}

impl From<Raw> for Config {
    fn from(raw: Raw) -> Self {
        let mut c = Config::default();
        if let Some(v) = raw.theme {
            c.theme = v;
        }
        if let Some(v) = raw.lang {
            c.lang = v;
        }
        if let Some(v) = raw.enabled {
            c.enabled = v;
        }
        if let Some(v) = raw.verbose {
            c.verbose = v;
        }
        match raw.profiles {
            Some(mut p) => {
                p.entry(MAIN.to_string()).or_default();
                p.entry(WORK.to_string()).or_default();
                c.profiles = p;
            }
            None => {
                // v1 знал только рабочий профиль: profile_user = 0 означал «выбрать автоматически».
                let block = Block {
                    global: raw.global.unwrap_or_default(),
                    profile: raw.profile.unwrap_or_default(),
                    apps: raw.apps.unwrap_or_default(),
                    quiet_owned: raw.quiet_owned.unwrap_or(false),
                };
                c.profiles.insert(WORK.to_string(), block);
                c.selected = WORK.to_string();
            }
        }
        if let Some(s) = raw.selected {
            if s == MAIN || s == WORK {
                c.selected = s;
            }
        }
        c.ensure_blocks();
        c
    }
}

impl<'de> Deserialize<'de> for Config {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Config::from(Raw::deserialize(d)?))
    }
}

pub fn valid_pkg(pkg: &str) -> bool {
    !pkg.is_empty()
        && pkg.len() <= 200
        && pkg.split('.').count() >= 2
        && pkg.split('.').all(|p| {
            !p.is_empty()
                && p.len() <= 64
                && p.bytes().next().map(|b| b.is_ascii_alphabetic() || b == b'_').unwrap_or(false)
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

fn valid_rule(r: &Rule) -> Result<(), String> {
    if r.delay > MAX_DELAY {
        return Err(format!("задержка {} с слишком велика", r.delay));
    }
    Ok(())
}

impl Config {
    pub fn block(&self, role: &str) -> &Block {
        &self.profiles[role]
    }

    pub fn block_mut(&mut self, role: &str) -> &mut Block {
        self.profiles.entry(role.to_string()).or_default()
    }

    pub fn ensure_blocks(&mut self) {
        for role in [MAIN, WORK] {
            self.profiles.entry(role.to_string()).or_default();
        }
    }

    pub fn check(&self) -> Result<(), String> {
        match self.theme.as_str() {
            "auto" | "light" | "dark" => {}
            _ => return Err(format!("неизвестная тема: {}", self.theme)),
        }
        match self.lang.as_str() {
            "auto" | "ru" | "en" => {}
            _ => return Err(format!("неизвестный язык: {}", self.lang)),
        }
        if self.selected != MAIN && self.selected != WORK {
            return Err(format!("неизвестный профиль: {}", self.selected));
        }
        for (role, b) in &self.profiles {
            if role != MAIN && role != WORK {
                return Err(format!("неизвестный профиль: {}", role));
            }
            valid_rule(&b.global.exit)?;
            valid_rule(&b.global.screen)?;
            valid_rule(&b.profile.inactive)?;
            valid_rule(&b.profile.screen)?;
            for (pkg, app) in &b.apps {
                if !valid_pkg(pkg) {
                    return Err(format!("некорректный пакет: {}", pkg));
                }
                valid_rule(&app.exit)?;
                valid_rule(&app.screen)?;
            }
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.ensure_blocks();
        for b in self.profiles.values_mut() {
            if b.global.exit.on && b.global.screen.on {
                b.global.screen.on = false;
            }
            if b.profile.inactive.on && b.profile.screen.on {
                b.profile.screen.on = false;
            }
            for app in b.apps.values_mut() {
                if app.exit.on && app.screen.on {
                    app.screen.on = false;
                }
            }
        }
    }

    pub fn effective_mode(&self, role: &str, pkg: &str) -> Mode {
        let b = self.block(role);
        match b.apps.get(pkg) {
            Some(a) if a.custom => a.mode,
            _ => b.global.mode,
        }
    }

    pub fn exit_rule(&self, role: &str, pkg: &str) -> Option<u64> {
        let b = self.block(role);
        let a = b.apps.get(pkg)?;
        if !self.enabled || !a.auto {
            return None;
        }
        let r = if a.custom { &a.exit } else { &b.global.exit };
        if r.on {
            Some(r.delay)
        } else {
            None
        }
    }

    pub fn screen_rule(&self, role: &str, pkg: &str) -> Option<u64> {
        let b = self.block(role);
        let a = b.apps.get(pkg)?;
        if !self.enabled || !a.auto {
            return None;
        }
        let r = if a.custom { &a.screen } else { &b.global.screen };
        if r.on {
            Some(r.delay)
        } else {
            None
        }
    }

    pub fn unfreeze_for(&self, role: &str, pkg: &str) -> bool {
        let b = self.block(role);
        match b.apps.get(pkg) {
            Some(a) => {
                if a.custom {
                    a.unfreeze
                } else {
                    b.global.unfreeze
                }
            }
            None => false,
        }
    }

    pub fn load(path: &Path) -> Result<(Config, Option<String>), String> {
        if !path.exists() {
            let bak = path.with_extension("json.bak");
            if !bak.exists() {
                return Ok((Config::default(), None));
            }
        }
        match Self::read_file(path) {
            Ok(c) => Ok((c, None)),
            Err(e) => {
                let bak = path.with_extension("json.bak");
                match Self::read_file(&bak) {
                    Ok(c) => Ok((c, Some(format!("восстановлено из резерва: {}", e)))),
                    Err(_) => Ok((Config::default(), Some(format!("конфигурация сброшена: {}", e)))),
                }
            }
        }
    }

    pub fn load_required(path: &Path) -> Result<Config, String> {
        let bak = path.with_extension("json.bak");
        if !path.exists() && !bak.exists() {
            return Ok(Config::default());
        }
        match Self::read_file(path) {
            Ok(c) => Ok(c),
            Err(e) => match Self::read_file(&bak) {
                Ok(c) => Ok(c),
                Err(_) => Err(e),
            },
        }
    }

    fn read_file(path: &Path) -> Result<Config, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
        let mut cfg: Config = serde_json::from_str(&raw).map_err(|e| format!("json: {}", e))?;
        cfg.normalize();
        cfg.check()?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.check()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut out = self.clone();
        out.normalize();
        out.version = VERSION;
        let data = serde_json::to_vec_pretty(&out).map_err(|e| e.to_string())?;
        {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| e.to_string())?;
            f.write_all(&data).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        let bak = path.with_extension("json.bak");
        let _ = fs::remove_file(&bak);
        // Жёсткая ссылка почти бесплатна; на ФС без них — обычная копия.
        if fs::hard_link(path, &bak).is_err() {
            let _ = fs::copy(path, &bak);
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        if let Some(dir) = path.parent() {
            if let Ok(d) = fs::File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names() {
        assert!(valid_pkg("com.foo.bar"));
        assert!(valid_pkg("com.android.chrome"));
        assert!(!valid_pkg("com"));
        assert!(!valid_pkg("com..x"));
        assert!(!valid_pkg("com.foo;rm"));
        assert!(!valid_pkg(""));
    }

    fn cfg_with_rule(role: &str) -> Config {
        let mut c = Config::default();
        c.block_mut(role).global.exit = Rule { on: true, delay: 60 };
        let g = c.block(role).global.clone();
        c.block_mut(role).apps.insert("com.a.b".into(), App::from_global(&g));
        c
    }

    #[test]
    fn inherited_rules() {
        let mut c = cfg_with_rule(WORK);
        assert_eq!(c.exit_rule(WORK, "com.a.b"), Some(60));
        assert_eq!(c.exit_rule(MAIN, "com.a.b"), None);
        {
            let a = c.block_mut(WORK).apps.get_mut("com.a.b").unwrap();
            a.custom = true;
            a.exit = Rule { on: true, delay: 5 };
        }
        assert_eq!(c.exit_rule(WORK, "com.a.b"), Some(5));
        c.block_mut(WORK).apps.get_mut("com.a.b").unwrap().auto = false;
        assert_eq!(c.exit_rule(WORK, "com.a.b"), None);
        c.enabled = false;
        assert_eq!(c.exit_rule(WORK, "com.a.b"), None);
    }

    #[test]
    fn profiles_are_independent() {
        let mut c = Config::default();
        c.block_mut(MAIN).global.screen = Rule { on: true, delay: 0 };
        let g = c.block(MAIN).global.clone();
        c.block_mut(MAIN).apps.insert("com.m.a".into(), App::from_global(&g));
        assert_eq!(c.screen_rule(MAIN, "com.m.a"), Some(0));
        assert_eq!(c.screen_rule(WORK, "com.m.a"), None);
        assert!(c.block(WORK).apps.is_empty());
    }

    #[test]
    fn migrates_v1_to_work() {
        let raw = r#"{"version":1,"theme":"dark","profile_user":14,
            "global":{"mode":"suspend","exit":{"on":true,"delay":30}},
            "profile":{"auto_restore":true},
            "apps":{"com.a.b":{"frozen":true,"applied":"suspend"}},
            "quiet_owned":true}"#;
        let c: Config = serde_json::from_str(raw).unwrap();
        assert_eq!(c.selected, WORK);
        assert!(c.block(WORK).apps.contains_key("com.a.b"));
        assert!(c.block(WORK).quiet_owned);
        assert!(c.block(MAIN).apps.is_empty());
        assert_eq!(c.exit_rule(WORK, "com.a.b"), Some(30));
        assert_eq!(c.block(WORK).global.mode, Mode::Suspend);
    }

    #[test]
    fn empty_v1_selects_work() {
        let c: Config = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(c.selected, WORK);
        assert!(c.block(WORK).apps.is_empty());
        assert!(c.block(MAIN).apps.is_empty());
    }

    #[test]
    fn migrates_v1_auto_to_work() {
        let raw = r#"{"version":1,"apps":{"com.a.b":{"auto":true}}}"#;
        let c: Config = serde_json::from_str(raw).unwrap();
        assert_eq!(c.selected, WORK);
        assert!(c.block(WORK).apps.contains_key("com.a.b"));
    }

    #[test]
    fn languages() {
        let mut c = Config::default();
        assert_eq!(c.lang, "auto");
        c.lang = "xx".into();
        assert!(c.check().is_err());
        c.lang = "en".into();
        assert!(c.check().is_ok());
        c.selected = "both".into();
        assert!(c.check().is_err());
    }

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("wpk-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("config.json");
        let mut c = Config::default();
        c.block_mut(WORK).apps.insert(
            "com.a.b".into(),
            App {
                custom: true,
                auto: true,
                exit: Rule { on: true, delay: 3 },
                screen: Rule::default(),
                unfreeze: true,
                mode: Mode::Suspend,
                applied: Some(Mode::Suspend),
                frozen: true,
            },
        );
        c.block_mut(MAIN).apps.insert("com.m.a".into(), App::from_global(&Global::default()));
        c.save(&p).unwrap();
        let (loaded, err) = Config::load(&p).unwrap();
        assert!(err.is_none());
        assert!(loaded.block(WORK).apps["com.a.b"].frozen);
        assert!(loaded.block(MAIN).apps.contains_key("com.m.a"));
        assert_eq!(loaded.version, VERSION);
        fs::write(&p, b"{broken").unwrap();
        let (fallback, err) = Config::load(&p).unwrap();
        assert!(err.is_some());
        assert!(fallback.block(WORK).apps.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
