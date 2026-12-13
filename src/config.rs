use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const MAX_DELAY: u64 = 30 * 24 * 3600;
pub const VERSION: u32 = 1;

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

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default = "auto_theme")]
    pub theme: String,
    #[serde(default = "auto_theme")]
    pub lang: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub verbose: bool,
    #[serde(default)]
    pub profile_user: i32,
    #[serde(default)]
    pub global: Global,
    #[serde(default)]
    pub profile: ProfileRules,
    #[serde(default)]
    pub apps: BTreeMap<String, App>,
    #[serde(default)]
    pub quiet_owned: bool,
}

fn one() -> u32 {
    VERSION
}

fn auto_theme() -> String {
    "auto".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: VERSION,
            theme: "auto".to_string(),
            lang: "auto".to_string(),
            enabled: true,
            verbose: false,
            profile_user: 0,
            global: Global::default(),
            profile: ProfileRules::default(),
            apps: BTreeMap::new(),
            quiet_owned: false,
        }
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
    pub fn check(&self) -> Result<(), String> {
        match self.theme.as_str() {
            "auto" | "light" | "dark" => {}
            _ => return Err(format!("неизвестная тема: {}", self.theme)),
        }
        match self.lang.as_str() {
            "auto" | "ru" | "en" => {}
            _ => return Err(format!("неизвестный язык: {}", self.lang)),
        }
        if self.profile_user < 0 {
            return Err("некорректный профиль".into());
        }
        valid_rule(&self.global.exit)?;
        valid_rule(&self.global.screen)?;
        valid_rule(&self.profile.inactive)?;
        valid_rule(&self.profile.screen)?;
        for (pkg, app) in &self.apps {
            if !valid_pkg(pkg) {
                return Err(format!("некорректный пакет: {}", pkg));
            }
            valid_rule(&app.exit)?;
            valid_rule(&app.screen)?;
        }
        Ok(())
    }

    fn normalize(&mut self) {
        if self.global.exit.on && self.global.screen.on {
            self.global.screen.on = false;
        }
        if self.profile.inactive.on && self.profile.screen.on {
            self.profile.screen.on = false;
        }
        for app in self.apps.values_mut() {
            if app.exit.on && app.screen.on {
                app.screen.on = false;
            }
        }
    }

    pub fn effective_mode(&self, pkg: &str) -> Mode {
        match self.apps.get(pkg) {
            Some(a) if a.custom => a.mode,
            _ => self.global.mode,
        }
    }

    pub fn exit_rule(&self, pkg: &str) -> Option<u64> {
        let a = self.apps.get(pkg)?;
        if !self.enabled || !a.auto {
            return None;
        }
        let r = if a.custom { &a.exit } else { &self.global.exit };
        if r.on {
            Some(r.delay)
        } else {
            None
        }
    }

    pub fn screen_rule(&self, pkg: &str) -> Option<u64> {
        let a = self.apps.get(pkg)?;
        if !self.enabled || !a.auto {
            return None;
        }
        let r = if a.custom { &a.screen } else { &self.global.screen };
        if r.on {
            Some(r.delay)
        } else {
            None
        }
    }

    pub fn unfreeze_for(&self, pkg: &str) -> bool {
        match self.apps.get(pkg) {
            Some(a) => {
                if a.custom {
                    a.unfreeze
                } else {
                    self.global.unfreeze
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
        let read = Config::read_file;
        match read(path) {
            Ok(c) => Ok((c, None)),
            Err(e) => {
                let bak = path.with_extension("json.bak");
                match read(&bak) {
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
        match Config::read_file(path) {
            Ok(c) => Ok(c),
            Err(e) => match Config::read_file(&bak) {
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
        let _ = fs::hard_link(path, &bak);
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

    #[test]
    fn inherited_rules() {
        let mut c = Config::default();
        c.global.exit = Rule { on: true, delay: 60 };
        c.apps.insert("com.a.b".into(), App::from_global(&c.global.clone()));
        assert_eq!(c.exit_rule("com.a.b"), Some(60));
        {
            let a = c.apps.get_mut("com.a.b").unwrap();
            a.custom = true;
            a.exit = Rule { on: true, delay: 5 };
        }
        assert_eq!(c.exit_rule("com.a.b"), Some(5));
        c.apps.get_mut("com.a.b").unwrap().auto = false;
        assert_eq!(c.exit_rule("com.a.b"), None);
        c.enabled = false;
        assert_eq!(c.exit_rule("com.a.b"), None);
    }

    #[test]
    fn languages() {
        let mut c = Config::default();
        assert_eq!(c.lang, "auto");
        c.lang = "xx".into();
        assert!(c.check().is_err());
        c.lang = "en".into();
        assert!(c.check().is_ok());
    }

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("wpk-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("config.json");
        let mut c = Config::default();
        c.apps.insert(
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
        c.save(&p).unwrap();
        let (loaded, err) = Config::load(&p).unwrap();
        assert!(err.is_none());
        assert!(loaded.apps["com.a.b"].frozen);
        fs::write(&p, b"{broken").unwrap();
        let (fallback, err) = Config::load(&p).unwrap();
        assert!(err.is_some());
        assert!(fallback.apps.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
