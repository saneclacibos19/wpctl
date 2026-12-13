use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use crate::actions::{self, Why};
use crate::config::Config;
use crate::sys;
use crate::util::{self, Paths};

#[derive(Clone, PartialEq)]
enum Kind {
    Freeze(String),
    AppScreen(String),
    ProfileScreen,
    ProfileInactive,
    Reapply,
    LogcatRestart,
    StartupRetry,
}

struct Timer {
    at: u64,
    kind: Kind,
}

struct Daemon {
    p: Paths,
    cfg: Config,
    user: i32,
    screen_on: bool,
    keyguard: bool,
    quiet: bool,
    running: bool,
    last_resumed: Option<(u64, String, String)>,
    prev_resumed: Option<(u64, String, String)>,
    timers: Vec<Timer>,
    tfd: i32,
    sfd: i32,
    logcat: Option<Child>,
    pending: String,
    reapply_left: u8,
}

fn write_pid(p: &Paths) -> Result<(), String> {
    let raw = format!("{}\n", std::process::id());
    util::write_atomic(&p.pid(), raw.as_bytes())
}

fn remove_pid(p: &Paths) {
    let _ = std::fs::remove_file(p.pid());
}

// Супервизор: держит ровно один демон, пока его не остановят штатно (exit 0).
pub fn supervise(p: &Paths) -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return 1;
    };
    loop {
        if p.stopped().exists() || !exe.exists() {
            return 0;
        }
        let code = match Command::new(&exe)
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut c) => c.wait().ok().and_then(|s| s.code()).unwrap_or(1),
            Err(_) => 1,
        };
        if code == 0 {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

pub fn run(p: &Paths) -> i32 {
    if !sys::root() {
        eprintln!("wpctl daemon: нужен root");
        return 1;
    }
    let _lock = match util::try_lock_daemon(p) {
        Ok(Some(f)) => f,
        Ok(None) => return 0,
        Err(e) => {
            eprintln!("wpctl daemon: {}", e);
            return 1;
        }
    };
    let mut d = match Daemon::init(p) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("wpctl daemon: {}", e);
            util::log(p, &format!("демон: {}", e));
            remove_pid(p);
            return 1;
        }
    };
    d.loop_();
    if let Some(mut c) = d.logcat.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    remove_pid(p);
    0
}

impl Daemon {
    fn init(p: &Paths) -> Result<Daemon, String> {
        p.ensure()?;
        write_pid(p)?;
        let (cfg, err) = Config::load(&p.config()).map_err(|e| e)?;
        if let Some(e) = err {
            util::log(p, &format!("конфигурация: {}", e));
        }
        let (user, quiet, running) = match sys::find_profile(cfg.profile_user) {
            Ok(u) => (u.id, u.quiet, u.running),
            Err(e) => {
                util::log(p, &format!("профиль: {}", e));
                (-1, false, false)
            }
        };
        let (screen_on, keyguard) = sys::screen_keyguard().unwrap_or((true, false));
        let mut d = Daemon {
            p: p.clone(),
            cfg,
            user,
            screen_on,
            keyguard,
            quiet,
            running,
            last_resumed: None,
            prev_resumed: None,
            timers: Vec::new(),
            tfd: -1,
            sfd: -1,
            logcat: None,
            pending: String::new(),
            reapply_left: 0,
        };
        if d.user > 0 {
            if d.cfg.profile_user == 0 {
                d.cfg.profile_user = d.user;
                if let Ok(_l) = util::ConfigLock::take(p) {
                    if let Ok(mut c) = Config::load_required(&p.config()) {
                        if c.profile_user == 0 {
                            c.profile_user = d.user;
                            let _ = c.save(&p.config());
                        }
                    }
                }
            }
            actions::reconcile(p, d.user);
        }
        d.reload();
        if d.user > 0 {
            if let Some((u, token, pkg)) = sys::top_activity() {
                if u == d.user {
                    d.last_resumed = Some((token, String::new(), pkg));
                }
            }
        }
        d.setup_signals()?;
        d.tfd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME_ALARM, libc::TFD_CLOEXEC) };
        if d.tfd < 0 {
            d.tfd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME, libc::TFD_CLOEXEC) };
        }
        if d.tfd < 0 {
            return Err(format!("timerfd: {}", std::io::Error::last_os_error()));
        }
        d.spawn_logcat();
        if d.user < 0 || d.logcat.is_none() {
            d.add(Kind::StartupRetry, 5);
        }
        util::log(
            p,
            &format!("демон запущен: user={} screen={} keyguard={}", d.user, screen_on, keyguard),
        );
        if d.screen_on {
            if !d.keyguard {
                d.unlock_actions();
            } else {
                d.schedule_idle_from_now();
            }
        }
        d.arm();
        Ok(d)
    }

    fn reload(&mut self) {
        if let Ok((c, err)) = Config::load(&self.p.config()) {
            if let Some(e) = err {
                util::log(&self.p, &format!("конфигурация: {}", e));
            }
            self.cfg = c;
        }
    }

    fn refresh_profile(&mut self) {
        if self.user < 0 {
            return;
        }
        if let Ok(u) = sys::find_profile(self.user) {
            let q = u.quiet;
            if self.cfg.quiet_owned && !q {
                self.cfg.quiet_owned = false;
                if let Ok(_l) = util::ConfigLock::take(&self.p) {
                    if let Ok(mut c) = Config::load_required(&self.p.config()) {
                        if c.quiet_owned {
                            c.quiet_owned = false;
                            let _ = c.save(&self.p.config());
                        }
                    }
                }
            }
            let was_quiet = self.quiet;
            self.quiet = q;
            self.running = u.running;
            if was_quiet && !q {
                self.schedule_reapply();
            }
        }
    }

    fn schedule_reapply(&mut self) {
        self.reapply_left = 3;
        self.add(Kind::Reapply, 3);
        if self.cfg.verbose {
            util::log(&self.p, "заморозка: проверка после включения профиля");
        }
    }

    fn reapply_frozen(&mut self) {
        self.reload();
        if self.user < 0 || self.quiet || !self.running {
            return;
        }
        let pkgs: Vec<(String, crate::config::Mode)> = self
            .cfg
            .apps
            .iter()
            .filter(|(p, a)| a.frozen && a.applied.unwrap_or(crate::config::Mode::Suspend).persistent() && !self.cfg.unfreeze_for(p))
            .map(|(p, a)| (p.clone(), a.applied.unwrap_or(crate::config::Mode::Suspend)))
            .collect();
        for (pkg, mode) in pkgs {
            let ok = match mode {
                crate::config::Mode::Disable => match sys::is_disabled(self.user, &pkg) {
                    Ok(false) => sys::disable(self.user, &pkg).is_ok(),
                    _ => false,
                },
                _ => match sys::is_suspended(self.user, &pkg) {
                    Ok(false) => sys::suspend(self.user, &pkg).is_ok(),
                    _ => false,
                },
            };
            if ok {
                let _ = sys::force_stop(self.user, &pkg);
                util::log(&self.p, &format!("заморозка восстановлена: {}", pkg));
            }
        }
    }

    fn setup_signals(&mut self) -> Result<(), String> {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGTERM);
            libc::sigaddset(&mut set, libc::SIGINT);
            libc::sigaddset(&mut set, libc::SIGHUP);
            libc::sigaddset(&mut set, libc::SIGCHLD);
            if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
                return Err("sigprocmask".into());
            }
            self.sfd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC);
            if self.sfd < 0 {
                return Err(format!("signalfd: {}", std::io::Error::last_os_error()));
            }
        }
        Ok(())
    }

    fn spawn_logcat(&mut self) {
        let mut cmd = Command::new("/system/bin/logcat");
        cmd.args(["-b", "events", "-v", "brief", "-T", "1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        unsafe {
            // Демона могут убить без штатного выхода; SIGPIPE в Rust игнорируется и наследуется,
            // поэтому без PDEATHSIG logcat остаётся сиротой.
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(c) => self.logcat = Some(c),
            Err(e) => {
                util::log(&self.p, &format!("logcat: {}", e));
                self.add(Kind::StartupRetry, 30);
            }
        }
    }

    fn logcat_fd(&self) -> i32 {
        self.logcat.as_ref().and_then(|c| c.stdout.as_ref()).map(|s| s.as_raw_fd()).unwrap_or(-1)
    }

    fn add(&mut self, kind: Kind, delay: u64) {
        self.timers.retain(|t| t.kind != kind);
        let at = util::now_boot_ns().saturating_add(delay.saturating_mul(1_000_000_000));
        self.timers.push(Timer { at, kind });
    }

    fn cancel(&mut self, kind: &Kind) {
        self.timers.retain(|t| &t.kind != kind);
    }

    fn cancel_all(&mut self) {
        self.timers.retain(|t| t.kind == Kind::LogcatRestart);
    }

    fn cancel_pkg(&mut self, pkg: &str) {
        self.timers
            .retain(|t| !matches!(&t.kind, Kind::Freeze(p) | Kind::AppScreen(p) if p == pkg));
    }

    fn arm(&self) {
        let mut its: libc::itimerspec = unsafe { std::mem::zeroed() };
        if let Some(t) = self.timers.iter().min_by_key(|t| t.at) {
            its.it_value.tv_sec = (t.at / 1_000_000_000) as i64;
            its.it_value.tv_nsec = (t.at % 1_000_000_000) as i64;
        }
        unsafe {
            libc::timerfd_settime(self.tfd, libc::TFD_TIMER_ABSTIME, &its, std::ptr::null_mut());
        }
    }

    fn schedule_idle_from_now(&mut self) {
        if !self.cfg.enabled || self.quiet || !self.running {
            return;
        }
        if !self.cfg.profile.inactive.on {
            return;
        }
        if self.last_resumed.is_some() {
            return;
        }
        self.add(Kind::ProfileInactive, self.cfg.profile.inactive.delay);
    }

    fn schedule_screen_rules(&mut self) {
        if !self.cfg.enabled || self.quiet {
            return;
        }
        if self.cfg.profile.screen.on {
            self.add(Kind::ProfileScreen, self.cfg.profile.screen.delay);
        }
        let pkgs: Vec<String> = self.cfg.apps.keys().cloned().collect();
        for pkg in pkgs {
            if let Some(d) = self.cfg.screen_rule(&pkg) {
                self.add(Kind::AppScreen(pkg), d);
            }
        }
    }

    fn loop_(&mut self) {
        loop {
            let mut fds = [
                libc::pollfd { fd: self.logcat_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.tfd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.sfd, events: libc::POLLIN, revents: 0 },
            ];
            self.arm();
            let r = unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
            if r < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                util::log(&self.p, &format!("poll: {}", std::io::Error::last_os_error()));
                break;
            }
            if fds[0].revents != 0 {
                self.read_logcat();
            }
            if fds[1].revents & libc::POLLIN != 0 {
                let mut exp: u64 = 0;
                unsafe { libc::read(self.tfd, &mut exp as *mut u64 as *mut libc::c_void, 8) };
                self.fire_due();
            }
            if fds[2].revents & libc::POLLIN != 0 {
                if !self.read_signals() {
                    break;
                }
            }
        }
    }

    fn read_signals(&mut self) -> bool {
        let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::signalfd_siginfo>();
        let n = unsafe { libc::read(self.sfd, &mut info as *mut _ as *mut libc::c_void, size) };
        if n != size as isize {
            return true;
        }
        match info.ssi_signo as i32 {
            libc::SIGTERM | libc::SIGINT => return false,
            libc::SIGHUP => {
                self.reload();
                self.cancel_all();
                if self.user < 0 || (self.cfg.profile_user > 0 && self.cfg.profile_user != self.user) {
                    if let Ok(u) = sys::find_profile(self.cfg.profile_user) {
                        self.user = u.id;
                        self.quiet = u.quiet;
                        self.running = u.running;
                        self.last_resumed = None;
                        self.prev_resumed = None;
                        actions::reconcile(&self.p, self.user);
                    }
                }
                self.refresh_profile();
                if self.screen_on {
                    self.schedule_idle_from_now();
                } else {
                    self.schedule_screen_rules();
                }
                util::log(&self.p, "настройки перезагружены");
            }
            libc::SIGCHLD => {
                let mut status: libc::c_int = 0;
                loop {
                    let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
                    if pid <= 0 {
                        break;
                    }
                    let is_logcat = self.logcat.as_ref().map(|c| c.id() as i32 == pid).unwrap_or(false);
                    if is_logcat {
                        self.logcat = None;
                        self.add(Kind::LogcatRestart, 1);
                    } else if self.cfg.verbose {
                        util::log(&self.p, &format!("завершился процесс {}", pid));
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn read_logcat(&mut self) {
        let fd = self.logcat_fd();
        if fd < 0 {
            return;
        }
        let mut buf = [0u8; 16384];
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n <= 0 {
            if let Some(mut c) = self.logcat.take() {
                let _ = c.wait();
            }
            self.add(Kind::LogcatRestart, 1);
            return;
        }
        self.pending.push_str(&String::from_utf8_lossy(&buf[..n as usize]));
        while let Some(pos) = self.pending.find('\n') {
            let line = self.pending[..pos].to_string();
            self.pending.drain(..=pos);
            self.handle_line(&line);
        }
        if self.pending.len() > 65536 {
            self.pending.clear();
        }
    }

    fn handle_line(&mut self, line: &str) {
        match parse_line(line) {
            Some(Ev::Screen(on)) => self.handle_screen(on),
            Some(Ev::Resume(user, token, comp)) => self.handle_resume(user, token, &comp),
            Some(Ev::Stop(user, token, comp)) => self.handle_stop(user, token, &comp),
            Some(Ev::Keyguard(showing, occluded)) => self.handle_keyguard(showing, occluded),
            None => {}
        }
    }

    fn handle_screen(&mut self, on: bool) {
        if on == self.screen_on {
            return;
        }
        self.screen_on = on;
        if self.cfg.verbose {
            util::log(&self.p, if on { "экран включён" } else { "экран выключен" });
        }
        if on {
            self.cancel_screen_timers();
            if !self.keyguard {
                self.unlock_actions();
            }
            self.refresh_profile();
            self.schedule_idle_from_now();
        } else {
            self.cancel(&Kind::ProfileInactive);
            self.cancel_screen_timers();
            self.refresh_profile();
            self.schedule_screen_rules();
        }
    }

    fn cancel_screen_timers(&mut self) {
        self.timers.retain(|t| !matches!(t.kind, Kind::AppScreen(_) | Kind::ProfileScreen));
    }

    fn handle_keyguard(&mut self, showing: bool, occluded: bool) {
        if showing {
            self.keyguard = true;
            return;
        }
        if occluded || !self.screen_on {
            return;
        }
        let was = self.keyguard;
        self.keyguard = false;
        if was {
            if self.cfg.verbose {
                util::log(&self.p, "устройство разблокировано");
            }
            self.unlock_actions();
        }
    }

    fn handle_resume(&mut self, user: i32, token: u64, component: &str) {
        if user != self.user {
            return;
        }
        let pkg = component.split('/').next().unwrap_or("").to_string();
        if pkg.is_empty() {
            return;
        }
        self.running = true;
        self.prev_resumed = self.last_resumed.take();
        self.last_resumed = Some((token, component.to_string(), pkg.clone()));
        self.cancel_pkg(&pkg);
        self.cancel(&Kind::ProfileInactive);
        if self.cfg.verbose {
            util::log(&self.p, &format!("на переднем плане: {}", pkg));
        }
        if self.quiet {
            self.refresh_profile();
        }
    }

    fn handle_stop(&mut self, user: i32, token: u64, component: &str) {
        if user != self.user {
            return;
        }
        let pkg = component.split('/').next().unwrap_or("").to_string();
        // Порядок событий не гарантирован: resume другой Activity может прийти раньше stop текущей,
        // поэтому годится и последняя, и предыдущая активная Activity.
        let last = self.last_resumed.take();
        let active = matches(&last, token, component);
        if !active {
            self.last_resumed = last;
        }
        let in_front = self.last_resumed.as_ref().map(|(_, _, p)| p == &pkg).unwrap_or(false);
        let prev = matches(&self.prev_resumed, token, component);
        if prev {
            self.prev_resumed = None;
        }
        if !(active || (prev && !in_front)) {
            return;
        }
        if !self.screen_on || self.quiet || !self.cfg.enabled {
            return;
        }
        if self.cfg.verbose {
            util::log(&self.p, &format!("приложение ушло в фон: {}", pkg));
        }
        if let Some(d) = self.cfg.exit_rule(&pkg) {
            self.add(Kind::Freeze(pkg.clone()), d);
        }
        if self.cfg.profile.inactive.on {
            self.add(Kind::ProfileInactive, self.cfg.profile.inactive.delay);
        }
    }

    fn unlock_actions(&mut self) {
        if self.user < 0 {
            return;
        }
        self.refresh_profile();
        if self.cfg.enabled && self.cfg.profile.auto_restore && self.quiet && self.cfg.quiet_owned {
            match actions::set_quiet(&self.p, self.user, false, false) {
                Ok(_) => {
                    self.quiet = false;
                    self.cfg.quiet_owned = false;
                    util::log(&self.p, "профиль включён при разблокировке");
                }
                Err(e) => util::log(&self.p, &format!("профиль не включён: {}", e)),
            }
        }
        if self.cfg.enabled {
            let pkgs: Vec<String> = self
                .cfg
                .apps
                .iter()
                .filter(|(p, a)| a.frozen && self.cfg.unfreeze_for(p))
                .map(|(p, _)| p.clone())
                .collect();
            for pkg in pkgs {
                match actions::unfreeze(&self.p, self.user, &pkg) {
                    Ok(true) => util::log(&self.p, &format!("разморожен при разблокировке: {}", pkg)),
                    Err(e) => util::log(&self.p, &format!("unfreeze {}: {}", pkg, e)),
                    _ => {}
                }
            }
        }
        self.reload();
        if !self.quiet && self.running {
            self.schedule_reapply();
        }
        if self.screen_on {
            self.schedule_idle_from_now();
        }
    }

    fn enable_quiet(&mut self) {
        if self.user < 0 || self.quiet {
            return;
        }
        match actions::set_quiet(&self.p, self.user, true, true) {
            Ok(_) => {
                self.quiet = true;
                self.cfg.quiet_owned = true;
                self.cancel_all();
                if self.cfg.verbose {
                    util::log(&self.p, "профиль выключен автоматически");
                }
            }
            Err(e) => util::log(&self.p, &format!("quiet: {}", e)),
        }
    }

    fn fire_due(&mut self) {
        let now = util::now_boot_ns();
        let mut due: Vec<Timer> = Vec::new();
        self.timers.retain(|t| {
            if t.at <= now {
                due.push(Timer { at: t.at, kind: t.kind.clone() });
                false
            } else {
                true
            }
        });
        due.sort_by_key(|t| t.at);
        let mut want_quiet = false;
        let mut freezes: Vec<(String, Why)> = Vec::new();
        let mut restart = false;
        for t in due {
            match t.kind {
                Kind::ProfileScreen => {
                    if self.cfg.enabled && self.cfg.profile.screen.on && !self.screen_on {
                        want_quiet = true;
                    }
                }
                Kind::ProfileInactive => {
                    if self.cfg.enabled && self.cfg.profile.inactive.on && self.screen_on {
                        want_quiet = true;
                    }
                }
                Kind::Freeze(pkg) => {
                    if self.cfg.enabled && !self.quiet && self.user > 0 {
                        freezes.push((pkg, Why::Exit));
                    }
                }
                Kind::AppScreen(pkg) => {
                    if self.cfg.enabled && !self.quiet && !self.screen_on && self.user > 0 {
                        freezes.push((pkg, Why::Screen));
                    }
                }
                Kind::Reapply => {
                    self.refresh_profile();
                    if self.cfg.verbose {
                        util::log(&self.p, &format!("reapply quiet={} running={} left={}", self.quiet, self.running, self.reapply_left));
                    }
                    if self.quiet {
                        self.reapply_left = 0;
                    } else if self.running {
                        self.reapply_frozen();
                        self.reapply_left = 0;
                    } else if self.reapply_left > 0 {
                        self.reapply_left -= 1;
                        self.add(Kind::Reapply, 3);
                    }
                }
                Kind::LogcatRestart => restart = true,
                Kind::StartupRetry => {
                    if self.user < 0 {
                        if let Ok(u) = sys::find_profile(self.cfg.profile_user) {
                            self.user = u.id;
                            self.quiet = u.quiet;
                            self.running = u.running;
                            self.last_resumed = None;
                            self.prev_resumed = None;
                            actions::reconcile(&self.p, self.user);
                            util::log(&self.p, &format!("профиль найден повторно: {}", self.user));
                            self.refresh_profile();
                            if self.screen_on {
                                self.schedule_idle_from_now();
                            } else {
                                self.schedule_screen_rules();
                            }
                        }
                    }
                    if self.logcat.is_none() {
                        self.spawn_logcat();
                    }
                    if self.user < 0 || self.logcat.is_none() {
                        self.add(Kind::StartupRetry, 30);
                    }
                }
            }
        }
        if restart {
            self.spawn_logcat();
        }
        if want_quiet {
            self.refresh_profile();
            if !self.quiet {
                self.enable_quiet();
            }
        }
        if !self.quiet {
            for (pkg, why) in freezes {
                if self.last_resumed.as_ref().map(|(_, _, p)| p == &pkg).unwrap_or(false) {
                    continue;
                }
                match actions::freeze(&self.p, self.user, &pkg, why) {
                    Ok(true) => util::log(&self.p, &format!("заморожен по таймеру: {}", pkg)),
                    Err(e) => util::log(&self.p, &format!("freeze {}: {}", pkg, e)),
                    _ => {}
                }
            }
        }
        self.reload();
    }
}

#[derive(Debug, PartialEq)]
enum Ev {
    Screen(bool),
    Resume(i32, u64, String),
    Stop(i32, u64, String),
    Keyguard(bool, bool),
}

fn parse_line(line: &str) -> Option<Ev> {
    let slash = line.find('/')?;
    let rest = &line[slash + 1..];
    let paren = rest.find('(')?;
    let tag = rest[..paren].trim();
    let close = rest.find("): ")?;
    let msg = rest[close + 3..].trim();
    match tag {
        "screen_toggled" => msg.parse::<i32>().ok().map(|v| Ev::Screen(v != 0)),
        "wm_resume_activity" => {
            let f = brackets(msg);
            if f.len() >= 4 {
                Some(Ev::Resume(f[0].parse().ok()?, f[1].parse().ok()?, f[3].to_string()))
            } else if f.len() == 3 {
                Some(Ev::Resume(f[0].parse().ok()?, f[1].parse().ok()?, f[2].to_string()))
            } else {
                None
            }
        }
        "wm_set_resumed_activity" => {
            let f = brackets(msg);
            if f.len() >= 3 {
                Some(Ev::Resume(f[0].parse().ok()?, 0, f[1].to_string()))
            } else {
                None
            }
        }
        "wm_stop_activity" => {
            let f = brackets(msg);
            if f.len() >= 3 {
                Some(Ev::Stop(f[0].parse().ok()?, f[1].parse().ok()?, f[2].to_string()))
            } else {
                None
            }
        }
        "wm_set_keyguard_shown" => {
            let f = brackets(msg);
            if f.len() >= 5 {
                let showing = f[1] == "1" || f[1] == "true";
                let occluded = f[4] == "1" || f[4] == "true";
                Some(Ev::Keyguard(showing, occluded))
            } else {
                None
            }
        }
        _ => None,
    }
}

// Активность совпала с запомненной: тот же token (если он известен) или тот же компонент.
fn matches(entry: &Option<(u64, String, String)>, token: u64, component: &str) -> bool {
    entry.as_ref().map(|(t, c, _)| (*t != 0 && *t == token) || c == component).unwrap_or(false)
}

fn brackets(msg: &str) -> Vec<&str> {
    let m = msg.trim();
    let m = m.strip_prefix('[').unwrap_or(m);
    let m = m.strip_suffix(']').unwrap_or(m);
    m.split(',').map(|s| s.trim()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_parsing() {
        assert_eq!(parse_line("I/screen_toggled( 665): 1"), Some(Ev::Screen(true)));
        assert_eq!(parse_line("I/screen_toggled( 665): 0"), Some(Ev::Screen(false)));
        assert_eq!(
            parse_line("I/wm_resume_activity( 1895): [14,213374847,20,com.avito.android/.Launcher]"),
            Some(Ev::Resume(14, 213374847, "com.avito.android/.Launcher".into()))
        );
        assert_eq!(
            parse_line("I/wm_stop_activity( 1895): [10,9606028,com.android.deskclock/.DeskClock]"),
            Some(Ev::Stop(10, 9606028, "com.android.deskclock/.DeskClock".into()))
        );
        assert_eq!(
            parse_line("I/wm_set_resumed_activity( 1895): [10,com.android.deskclock/.DeskClock,realStartActivityLocked - onActivityStateChanged]"),
            Some(Ev::Resume(10, 0, "com.android.deskclock/.DeskClock".into()))
        );
        assert_eq!(
            parse_line("I/wm_set_keyguard_shown( 665): [0,0,0,1,0,setKeyguardShown]"),
            Some(Ev::Keyguard(false, false))
        );
        assert_eq!(
            parse_line("I/wm_set_keyguard_shown( 665): [0,1,0,0,0,setKeyguardShown]"),
            Some(Ev::Keyguard(true, false))
        );
        assert_eq!(parse_line("I/auditd  ( 2879): unrelated"), None);
        assert_eq!(parse_line("garbage"), None);
    }

    #[test]
    fn brackets_trim() {
        assert_eq!(brackets(" [10, 20,com.a.b/.C] "), vec!["10", "20", "com.a.b/.C"]);
    }

    #[test]
    fn activity_match() {
        let e = Some((42u64, "com.a.b/.Main".to_string(), "com.a.b".to_string()));
        assert!(matches(&e, 42, "com.other/.X"));
        assert!(!matches(&e, 43, "com.other/.X"));
        let no_token = Some((0u64, "com.a.b/.Main".to_string(), "com.a.b".to_string()));
        assert!(matches(&no_token, 7, "com.a.b/.Main"));
        assert!(!matches(&None, 1, "com.a.b/.Main"));
    }
}
