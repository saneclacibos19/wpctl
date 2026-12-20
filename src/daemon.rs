use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use crate::actions::{self, Why};
use crate::config::{Config, MAIN, WORK};
use crate::sys;
use crate::util::{self, Paths};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Main,
    Work,
}

impl Role {
    const ALL: [Role; 2] = [Role::Main, Role::Work];

    fn name(self) -> &'static str {
        if self == Role::Work {
            WORK
        } else {
            MAIN
        }
    }
}

fn idx(role: Role) -> usize {
    if role == Role::Work {
        1
    } else {
        0
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Kind {
    Freeze(Role, String),
    AppScreen(Role, String),
    ProfileScreen,
    ProfileInactive,
    Reapply,
    LogcatRestart,
    StartupRetry,
    /// Вторая попытка выключить профиль, если первая не удалась.
    QuietRetry,
    /// Повтор автоматического включения профиля после разблокировки.
    RestoreRetry,
}

struct Timer {
    at: u64,
    kind: Kind,
}

/// Независимое состояние одного профиля.
struct PState {
    user: i32,
    quiet: bool,
    running: bool,
    last: Option<(u64, String, String)>,
    prev: Option<(u64, String, String)>,
}

impl PState {
    fn new(role: Role, users: &[sys::User]) -> PState {
        let u = sys::resolve(role.name(), users);
        PState {
            user: u.as_ref().map(|u| u.id).unwrap_or(-1),
            quiet: u.as_ref().map(|u| u.quiet).unwrap_or(false),
            running: u.as_ref().map(|u| u.running).unwrap_or(false),
            last: None,
            prev: None,
        }
    }
}

struct Daemon {
    p: Paths,
    cfg: Config,
    st: [PState; 2],
    screen_on: bool,
    /// Видели ли настоящее событие экрана: стартовое значение из dumpsys может быть неверным.
    screen_known: bool,
    keyguard: bool,
    timers: Vec<Timer>,
    tfd: i32,
    sfd: i32,
    logcat: Option<Child>,
    pending: String,
    reapply_left: u8,
    restore_left: u8,
    /// Почему закончился цикл: попадает в журнал перед выходом.
    stop: String,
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
    // Паника в release обрывает процесс; без этого хука причина не попадала бы в журнал.
    let hook_paths = p.clone();
    std::panic::set_hook(Box::new(move |info| {
        util::log(&hook_paths, &format!("паника: {}", info));
    }));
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
    let failed = d.loop_();
    // Причину остановки должен знать журнал: иначе супервизор перезапускает демон молча.
    util::log(p, &format!("демон остановлен: {:?}", d.stop));
    if let Some(mut c) = d.logcat.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    remove_pid(p);
    if failed {
        1
    } else {
        0
    }
}

impl Daemon {
    fn init(p: &Paths) -> Result<Daemon, String> {
        p.ensure()?;
        write_pid(p)?;
        let (cfg, err) = Config::load(&p.config())?;
        if let Some(e) = err {
            util::log(p, &format!("конфигурация: {}", e));
        }
        let mut d = Daemon {
            p: p.clone(),
            cfg,
            st: [PState::new(Role::Main, &[]), PState::new(Role::Work, &[])],
            screen_on: true,
            screen_known: false,
            keyguard: false,
            timers: Vec::new(),
            tfd: -1,
            sfd: -1,
            logcat: None,
            pending: String::new(),
            reapply_left: 0,
            restore_left: 2,
            stop: String::new(),
        };
        d.setup_signals()?;
        d.tfd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME_ALARM, libc::TFD_CLOEXEC) };
        if d.tfd < 0 {
            d.tfd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME, libc::TFD_CLOEXEC) };
        }
        if d.tfd < 0 {
            return Err(format!("timerfd: {}", std::io::Error::last_os_error()));
        }
        // Журнал запускаем до снимка состояния: разблокировка во время инициализации не потеряется.
        d.spawn_logcat();
        let users = sys::users().unwrap_or_default();
        let (screen_on, keyguard) = sys::screen_keyguard().unwrap_or((true, false));
        d.st = [PState::new(Role::Main, &users), PState::new(Role::Work, &users)];
        d.screen_on = screen_on;
        d.keyguard = keyguard;
        if let Some(u) = sys::resolve(Role::Work.name(), &users) {
            if let Err(e) = sys::quiet_verify(u.id, u.quiet) {
                util::log(p, &format!("Quiet Mode: {}", e));
            }
        }
        for role in Role::ALL {
            let user = d.st[idx(role)].user;
            if user >= 0 {
                actions::reconcile(&d.p, role.name(), user);
            }
        }
        d.reload();
        if let Some((u, token, pkg)) = sys::top_activity() {
            if let Some(role) = d.role_of_user(u) {
                d.st[idx(role)].last = Some((token, String::new(), pkg));
            }
        }
        if d.retry_needed() || d.logcat.is_none() {
            d.add(Kind::StartupRetry, 5);
        }
        util::log(
            p,
            &format!(
                "демон запущен: main={} work={} screen={} keyguard={}",
                d.st[0].user, d.st[1].user, screen_on, keyguard
            ),
        );
        if !d.screen_on {
            d.schedule_screen_rules();
        } else if !d.keyguard {
            d.unlock_actions();
        } else {
            d.schedule_idle_from_now();
        }
        d.arm();
        Ok(d)
    }

    fn role_of_user(&self, user: i32) -> Option<Role> {
        Role::ALL.iter().copied().find(|r| self.st[idx(*r)].user == user)
    }

    fn reload(&mut self) {
        if let Ok((c, err)) = Config::load(&self.p.config()) {
            if let Some(e) = err {
                util::log(&self.p, &format!("конфигурация: {}", e));
            }
            self.cfg = c;
        }
    }

    fn clear_quiet_owned(&mut self, role: Role) {
        self.cfg.block_mut(role.name()).quiet_owned = false;
        if let Ok(_l) = util::ConfigLock::take(&self.p) {
            if let Ok(mut c) = Config::load_required(&self.p.config()) {
                if c.block(role.name()).quiet_owned {
                    c.block_mut(role.name()).quiet_owned = false;
                    let _ = c.save(&self.p.config());
                }
            }
        }
    }

    /// Список пользователей читается один раз на событие: каждый вызов — отдельный
    /// процесс dumpsys, а событий экрана за день много.
    fn refresh_all(&mut self) {
        if let Ok(users) = sys::users() {
            for role in Role::ALL {
                self.refresh_profile(role, &users);
            }
        }
    }

    fn refresh(&mut self, role: Role) {
        if let Ok(users) = sys::users() {
            self.refresh_profile(role, &users);
        }
    }

    /// Нужно ли ещё ждать пропавший профиль: он выбран или в нём есть приложения.
    fn retry_needed(&self) -> bool {
        Role::ALL.iter().any(|r| {
            let i = idx(*r);
            self.st[i].user < 0
                && (self.cfg.selected == r.name() || !self.cfg.block(r.name()).apps.is_empty())
        })
    }

    fn refresh_profile(&mut self, role: Role, users: &[sys::User]) {
        let i = idx(role);
        let user = self.st[i].user;
        if user < 0 {
            return;
        }
        let Some(u) = users.iter().find(|u| u.id == user) else {
            // Профиль удалили: ждём, пока появится новый, и не трогаем старые отметки.
            self.st[i].user = -1;
            self.st[i].quiet = false;
            self.st[i].running = false;
            self.st[i].last = None;
            self.st[i].prev = None;
            if self.retry_needed() {
                self.add(Kind::StartupRetry, 30);
            }
            util::log(&self.p, &format!("профиль {} больше не найден", role.name()));
            return;
        };
        let was = self.st[i].quiet;
        self.st[i].quiet = u.quiet;
        self.st[i].running = u.running;
        if u.quiet {
            self.clear_warning();
        }
        if self.cfg.block(role.name()).quiet_owned && !u.quiet {
            self.clear_quiet_owned(role);
        }
        if was && !u.quiet {
            self.schedule_reapply();
        }
    }

    fn schedule_reapply(&mut self) {
        self.reapply_left = 3;
        self.add(Kind::Reapply, 3);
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
        self.timers.retain(|t| matches!(t.kind, Kind::LogcatRestart | Kind::RestoreRetry));
    }

    fn cancel_work_timers(&mut self) {
        self.timers.retain(|t| matches!(t.kind,
            Kind::Freeze(Role::Main, _) | Kind::AppScreen(Role::Main, _)
            | Kind::LogcatRestart | Kind::StartupRetry));
    }

    /// Модуль выключен в менеджере: вернуть приложения, которые держал модуль.
    fn unwind(&mut self) {
        util::log(&self.p, "модуль выключен: возвращаю состояние приложений");
        for role in Role::ALL {
            let user = self.st[idx(role)].user;
            if user >= 0 {
                let _ = actions::restore_all(&self.p, role.name(), user);
            }
        }
    }

    /// Перечитанный logcat не повторяет пропущенные события: состояние берём у системы.
    fn resync(&mut self) {
        let (was_on, was_locked) = (self.screen_on, self.keyguard);
        if let Ok((on, locked)) = sys::screen_keyguard() {
            self.screen_on = on;
            self.keyguard = locked;
            self.screen_known = true;
        }
        self.refresh_all();
        if !self.screen_on {
            if was_on {
                self.schedule_screen_rules();
            }
        } else if was_locked && !self.keyguard {
            self.unlock_actions();
        }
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

    fn schedule_idle_from_now(&mut self) {
        let i = idx(Role::Work);
        if !self.cfg.enabled || self.st[i].quiet || !self.st[i].running {
            return;
        }
        let (on, delay) = (self.cfg.block(WORK).profile.inactive.on, self.cfg.block(WORK).profile.inactive.delay);
        if !on {
            return;
        }
        if self.st[i].last.is_some() {
            return;
        }
        self.add(Kind::ProfileInactive, delay);
    }

    fn schedule_screen_rules(&mut self) {
        if !self.cfg.enabled {
            return;
        }
        let mut profile_after: Option<u64> = None;
        let mut app_rules: Vec<(Role, String, u64)> = Vec::new();
        for role in Role::ALL {
            let i = idx(role);
            if self.st[i].user < 0 || self.st[i].quiet {
                continue;
            }
            let b = self.cfg.block(role.name());
            if role == Role::Work && b.profile.screen.on {
                profile_after = Some(b.profile.screen.delay);
            }
            for pkg in b.apps.keys() {
                if let Some(d) = self.cfg.screen_rule(role.name(), pkg) {
                    app_rules.push((role, pkg.clone(), d));
                }
            }
        }
        if let Some(d) = profile_after {
            self.add(Kind::ProfileScreen, d);
        }
        for (role, pkg, d) in app_rules {
            self.add(Kind::AppScreen(role, pkg), d);
        }
        // OFF и ON могут прийти в одном чтении logcat, до следующего poll.
        let now = util::now_boot_ns();
        if self.timers.iter().any(|t| t.at <= now && matches!(t.kind, Kind::AppScreen(..) | Kind::ProfileScreen)) {
            self.fire_due();
        }
    }

    fn loop_(&mut self) -> bool {
        loop {
            // Модуль выключили в менеджере: снять всё, что модуль изменил, и выйти.
            if self.p.root.join("disable").exists() {
                self.unwind();
                self.stop = "модуль выключен".into();
                return false;
            }
            let mut fds = [
                libc::pollfd { fd: self.logcat_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.tfd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.sfd, events: libc::POLLIN, revents: 0 },
            ];
            self.arm();
            let r = unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
            if r < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                util::log(&self.p, &format!("poll: {}", e));
                self.stop = format!("poll: {}", e);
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
                let sig = self.read_signals();
                if sig == 0 {
                    self.stop = "SIGTERM".into();
                    break;
                }
                if sig > 0 {
                    self.stop = format!("SIG{}", sig);
                    break;
                }
            }
        }
        self.stop.starts_with("poll:")
    }

    /// 0 — сигнал на выход, -1 — обработка не требуется, иначе номер сигнала на выход.
    fn read_signals(&mut self) -> i32 {
        let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::signalfd_siginfo>();
        let n = unsafe { libc::read(self.sfd, &mut info as *mut _ as *mut libc::c_void, size) };
        if n != size as isize {
            return -1;
        }
        match info.ssi_signo as i32 {
            libc::SIGTERM | libc::SIGINT => return 0,
            libc::SIGHUP => {
                self.reload();
                self.cancel_all();
                let users = sys::users().unwrap_or_default();
                for role in Role::ALL {
                    let i = idx(role);
                    let fresh = sys::resolve(role.name(), &users);
                    let nid = fresh.as_ref().map(|u| u.id).unwrap_or(-1);
                    if self.st[i].user != nid {
                        self.st[i].user = nid;
                        self.st[i].quiet = fresh.as_ref().map(|u| u.quiet).unwrap_or(false);
                        self.st[i].running = fresh.as_ref().map(|u| u.running).unwrap_or(false);
                        self.st[i].last = None;
                        self.st[i].prev = None;
                        if nid >= 0 {
                            actions::reconcile(&self.p, role.name(), nid);
                        }
                    }
                }
                self.refresh_all();
                if self.retry_needed() {
                    // Рабочий профиль могут удалить и создать заново: ждём его появления.
                    self.add(Kind::StartupRetry, 30);
                }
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
        -1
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

    fn spawn_logcat(&mut self) {
        self.pending.clear();
        let mut cmd = Command::new("/system/bin/logcat");
        // Не воспроизводить старые блокировки и разблокировки после перезапуска.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        cmd.args(["-b", "events", "-v", "brief", "-T"])
            .arg(format!("{}.{:09}", now.as_secs(), now.subsec_nanos()))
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

    fn handle_line(&mut self, line: &str) {
        match parse_line(line) {
            Some(Ev::Screen(on)) => self.handle_screen(on),
            Some(Ev::Resume(user, token, comp)) => self.handle_resume(user, token, &comp),
            Some(Ev::Stop(user, token, comp)) => self.handle_stop(user, token, &comp),
            Some(Ev::Keyguard(showing, going_away, occluded)) => {
                self.handle_keyguard(showing, going_away, occluded)
            }
            None => {}
        }
    }

    fn handle_screen(&mut self, on: bool) {
        // Первое событие применяем всегда: стартовое значение из dumpsys бывает неверным.
        if on == self.screen_on && self.screen_known {
            return;
        }
        self.screen_on = on;
        self.screen_known = true;
        self.cancel(&Kind::QuietRetry);
        if self.cfg.verbose {
            util::log(&self.p, if on { "экран включён" } else { "экран выключен" });
        }
        if on {
            self.cancel_screen_timers();
            if self.keyguard {
                self.refresh_all();
            } else {
                // unlock_actions сам обновляет состояние обоих профилей.
                self.restore_left = 2;
                self.unlock_actions();
            }
            self.schedule_idle_from_now();
        } else {
            self.cancel(&Kind::ProfileInactive);
            self.cancel_screen_timers();
            self.refresh_all();
            self.schedule_screen_rules();
        }
    }

    fn cancel_screen_timers(&mut self) {
        self.timers.retain(|t| !matches!(t.kind, Kind::AppScreen(_, _) | Kind::ProfileScreen));
    }

    fn handle_keyguard(&mut self, showing: bool, going_away: bool, occluded: bool) {
        // Иногда первое событие уже содержит showing=0. Не ждём dumpsys и конца анимации.
        if self.screen_on && !occluded && (going_away || (!showing && self.keyguard)) {
            let _ = self.restore_profile(false);
        }
        if showing {
            self.keyguard = true;
            return;
        }
        if occluded {
            return;
        }
        let was = self.keyguard;
        self.keyguard = false;
        if !self.screen_on {
            return;
        }
        if was || going_away {
            self.restore_left = 2;
            if self.cfg.verbose {
                util::log(&self.p, "устройство разблокировано");
            }
            self.unlock_actions();
        }
    }

    fn handle_resume(&mut self, user: i32, token: u64, component: &str) {
        let Some(role) = self.role_of_user(user) else { return };
        let i = idx(role);
        let pkg = component.split('/').next().unwrap_or("").to_string();
        if pkg.is_empty() {
            return;
        }
        self.st[i].running = true;
        // Два тега resume одной Activity не должны вытеснять предыдущую Activity.
        if !matches(&self.st[i].last, token, component) {
            self.st[i].prev = self.st[i].last.take();
        }
        if token != 0 || self.st[i].last.is_none() {
            self.st[i].last = Some((token, component.to_string(), pkg.clone()));
        }
        self.cancel(&Kind::Freeze(role, pkg.clone()));
        if role == Role::Work {
            self.cancel(&Kind::ProfileInactive);
            if self.screen_on {
                self.cancel(&Kind::QuietRetry);
            }
        }
        if self.cfg.verbose {
            util::log(&self.p, &format!("на переднем плане: {} (u{})", pkg, user));
        }
        if self.st[i].quiet {
            self.refresh(role);
        }
    }

    fn handle_stop(&mut self, user: i32, token: u64, component: &str) {
        let Some(role) = self.role_of_user(user) else { return };
        let i = idx(role);
        let pkg = component.split('/').next().unwrap_or("").to_string();
        // Порядок событий не гарантирован: resume другой Activity может прийти раньше stop текущей,
        // поэтому годится и последняя, и предыдущая активная Activity.
        let last = self.st[i].last.take();
        let active = matches(&last, token, component);
        if !active {
            self.st[i].last = last;
        }
        let in_front = self.st[i].last.as_ref().map(|(_, _, p)| p == &pkg).unwrap_or(false);
        let prev = matches(&self.st[i].prev, token, component);
        if prev {
            self.st[i].prev = None;
        }
        if !(active || (prev && !in_front)) {
            return;
        }
        if !self.screen_on || self.st[i].quiet || !self.cfg.enabled {
            return;
        }
        if self.cfg.verbose {
            util::log(&self.p, &format!("приложение ушло в фон: {} (u{})", pkg, user));
        }
        if let Some(d) = self.cfg.exit_rule(role.name(), &pkg) {
            self.add(Kind::Freeze(role, pkg.clone()), d);
        }
        if role == Role::Work {
            self.schedule_idle_from_now();
        }
    }

    /// Включает профиль, выключенный автоматикой, без запроса пароля.
    /// true — включать нечего или получилось.
    fn restore_profile(&mut self, log_error: bool) -> bool {
        let wi = idx(Role::Work);
        if !self.cfg.enabled
            || !self.cfg.block(WORK).profile.auto_restore
            || !self.st[wi].quiet
            || !self.cfg.block(WORK).quiet_owned
            || self.st[wi].user < 0
        {
            return true;
        }
        match actions::set_quiet(&self.p, WORK, self.st[wi].user, false, false, true) {
            Ok(false) => {
                self.reload();
                true
            }
            Ok(true) => {
                self.st[wi].quiet = false;
                // Запрос возвращается уже после запуска пользователя.
                self.st[wi].running = true;
                self.cfg.block_mut(WORK).quiet_owned = false;
                util::log(&self.p, "профиль включён при разблокировке");
                true
            }
            Err(e) => {
                if log_error {
                    util::log(&self.p, &format!("профиль не включён: {}", e));
                }
                false
            }
        }
    }

    fn unlock_actions(&mut self) {
        self.refresh_all();
        // Ручная заморозка через WebUI не шлёт SIGHUP: отметки frozen читаем с диска.
        self.reload();
        let wi = idx(Role::Work);
        if !self.restore_profile(true) && self.restore_left > 0 {
            self.restore_left -= 1;
            self.add(Kind::RestoreRetry, 1);
        }
        if self.cfg.enabled {
            for role in Role::ALL {
                let i = idx(role);
                let user = self.st[i].user;
                // Профиль выключен: приложения в нём всё равно не работают, трогать их незачем.
                if user < 0 || self.st[i].quiet {
                    continue;
                }
                let pkgs: Vec<String> = self
                    .cfg
                    .block(role.name())
                    .apps
                    .iter()
                    .filter(|(p, a)| a.frozen && self.cfg.unfreeze_for(role.name(), p))
                    .map(|(p, _)| p.clone())
                    .collect();
                if pkgs.is_empty() {
                    continue;
                }
                let r = actions::unfreeze_many(&self.p, role.name(), user, &pkgs);
                if let Some(e) = r.error {
                    util::log(&self.p, &format!("разморозка: {}", e));
                }
                for pkg in &r.done {
                    util::log(&self.p, &format!("разморожен при разблокировке: {}", pkg));
                }
                for (pkg, e) in &r.failed {
                    util::log(&self.p, &format!("unfreeze {}: {}", pkg, e));
                }
            }
        }
        self.reload();
        if !self.st[wi].quiet && self.st[wi].running {
            self.schedule_reapply();
        }
        if self.screen_on {
            self.schedule_idle_from_now();
        }
    }

    /// Профиль всё ещё нужно выключать: правило включено и экран в нужном состоянии.
    fn profile_should_stop(&self) -> bool {
        let i = idx(Role::Work);
        if !self.cfg.enabled || self.st[i].quiet || self.st[i].user < 0 {
            return false;
        }
        let b = self.cfg.block(WORK);
        if self.screen_on {
            b.profile.inactive.on && self.st[i].last.is_none()
        } else {
            b.profile.screen.on
        }
    }

    /// Ошибку автоматики человек не увидит в журнале, поэтому она идёт ещё и в интерфейс.
    fn warn(&self, msg: &str) {
        util::log(&self.p, msg);
        let _ = util::write_atomic(&self.p.warning(), msg.as_bytes());
    }

    fn clear_warning(&self) {
        let _ = std::fs::remove_file(self.p.warning());
    }

    fn enable_quiet(&mut self, retry: bool) {
        let i = idx(Role::Work);
        let user = self.st[i].user;
        if user < 0 || self.st[i].quiet {
            return;
        }
        match actions::set_quiet(&self.p, WORK, user, true, true, false) {
            Ok(_) => {
                self.st[i].quiet = true;
                self.cfg.block_mut(WORK).quiet_owned = true;
                self.cancel_work_timers();
                self.clear_warning();
                if self.cfg.verbose {
                    util::log(&self.p, "профиль выключен автоматически");
                }
            }
            Err(e) => {
                util::log(&self.p, &format!("quiet: {}", e));
                if retry {
                    self.warn(&format!("Профиль не выключился: {}", e));
                } else {
                    self.add(Kind::QuietRetry, 5);
                }
            }
        }
    }

    fn reapply_frozen(&mut self) {
        // Не замораживать повторно приложение, которое параллельно вернули через WebUI.
        let Ok(_lock) = util::ConfigLock::take(&self.p) else { return };
        let Ok(cfg) = Config::load_required(&self.p.config()) else { return };
        self.cfg = cfg;
        let i = idx(Role::Work);
        let user = self.st[i].user;
        if user < 0 || self.st[i].quiet || !self.st[i].running {
            return;
        }
        let pkgs: Vec<(String, crate::config::Mode)> = self
            .cfg
            .block(WORK)
            .apps
            .iter()
            .filter(|(p, a)| a.frozen && a.applied.unwrap_or(crate::config::Mode::Suspend).persistent() && !self.cfg.unfreeze_for(WORK, p))
            .map(|(p, a)| (p.clone(), a.applied.unwrap_or(crate::config::Mode::Suspend)))
            .collect();
        // Одно чтение состояния на всех, а не запрос на каждое приложение.
        let names: Vec<String> = pkgs.iter().map(|(p, _)| p.clone()).collect();
        let states = sys::app_states(user, &names).unwrap_or_default();
        for (pkg, mode) in pkgs {
            let Some(st) = states.get(&pkg) else { continue };
            let ok = match mode {
                crate::config::Mode::Disable => st.enabled < 2 && sys::disable_cmd(user, &pkg).is_ok(),
                _ => !st.suspended && sys::suspend_cmd(user, &pkg).is_ok(),
            };
            if ok {
                let _ = sys::force_stop(user, &pkg);
                util::log(&self.p, &format!("заморозка восстановлена: {}", pkg));
            }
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
        let mut freezes: Vec<(Role, String, Why)> = Vec::new();
        let mut restart = false;
        for t in due {
            match t.kind {
                Kind::ProfileScreen => {
                    if self.cfg.enabled && self.cfg.block(WORK).profile.screen.on && !self.screen_on {
                        want_quiet = true;
                    }
                }
                Kind::ProfileInactive => {
                    if self.screen_on && self.profile_should_stop() {
                        want_quiet = true;
                    }
                }
                Kind::Freeze(role, pkg) => {
                    let i = idx(role);
                    if self.cfg.enabled && !self.st[i].quiet && self.st[i].user >= 0 {
                        freezes.push((role, pkg, Why::Exit));
                    }
                }
                Kind::AppScreen(role, pkg) => {
                    let i = idx(role);
                    if self.cfg.enabled && !self.st[i].quiet && !self.screen_on && self.st[i].user >= 0 {
                        freezes.push((role, pkg, Why::Screen));
                    }
                }
                Kind::Reapply => {
                    self.refresh(Role::Work);
                    let wi = idx(Role::Work);
                    if self.cfg.verbose {
                        util::log(
                            &self.p,
                            &format!("reapply quiet={} running={} left={}", self.st[wi].quiet, self.st[wi].running, self.reapply_left),
                        );
                    }
                    if self.st[wi].quiet {
                        self.reapply_left = 0;
                    } else if self.st[wi].running {
                        self.reapply_frozen();
                        self.reapply_left = 0;
                    } else if self.reapply_left > 0 {
                        self.reapply_left -= 1;
                        self.add(Kind::Reapply, 3);
                    }
                }
                Kind::QuietRetry => {
                    if self.profile_should_stop() {
                        self.enable_quiet(true);
                    }
                }
                Kind::RestoreRetry => {
                    if self.screen_on && !self.keyguard {
                        self.unlock_actions();
                    }
                }
                Kind::LogcatRestart => restart = true,
                Kind::StartupRetry => {
                    let users = sys::users().unwrap_or_default();
                    let mut found = false;
                    for role in Role::ALL {
                        let i = idx(role);
                        if self.st[i].user >= 0 {
                            continue;
                        }
                        let Some(u) = sys::resolve(role.name(), &users) else { continue };
                        self.st[i].user = u.id;
                        self.st[i].quiet = u.quiet;
                        self.st[i].running = u.running;
                        self.st[i].last = None;
                        self.st[i].prev = None;
                        actions::reconcile(&self.p, role.name(), u.id);
                        util::log(&self.p, &format!("профиль найден: {} = {}", role.name(), u.id));
                        found = true;
                    }
                    if self.logcat.is_none() {
                        self.spawn_logcat();
                        self.resync();
                    }
                    if found && self.screen_on && !self.keyguard {
                        self.restore_left = 2;
                        self.unlock_actions();
                    }
                    if self.retry_needed() || self.logcat.is_none() {
                        self.add(Kind::StartupRetry, 30);
                    }
                }
            }
        }
        if restart && self.logcat.is_none() {
            self.spawn_logcat();
            self.resync();
        }
        // Сохранить блокировки до Quiet Mode, иначе при включении пакеты снова доступны.
        for role in [Role::Work, Role::Main] {
            let i = idx(role);
            if self.st[i].quiet || self.st[i].user < 0 {
                continue;
            }
            // Приложение на переднем плане не морозим, только если экран включён:
            // при выключенном экране впереди остаётся последнее приложение, и его морозить нужно.
            let items: Vec<(String, Why)> = freezes
                .iter()
                .filter(|(r, _, _)| *r == role)
                .filter(|(_, pkg, why)| {
                    !(*why == Why::Exit
                        && self.screen_on
                        && self.st[i].last.as_ref().map(|(_, _, p)| p == pkg).unwrap_or(false))
                })
                .map(|(_, pkg, why)| (pkg.clone(), *why))
                .collect();
            if !items.is_empty() {
                self.freeze_due(role, &items);
            }
            if want_quiet && role == Role::Work {
                self.refresh(role);
                self.enable_quiet(false);
            }
        }
        self.reload();
    }

    fn freeze_due(&self, role: Role, items: &[(String, Why)]) {
        let r = actions::freeze_many(&self.p, role.name(), self.st[idx(role)].user, items);
        if let Some(e) = r.error {
            util::log(&self.p, &format!("заморозка: {}", e));
        }
        for pkg in &r.done {
            util::log(&self.p, &format!("заморожен по таймеру: {} ({})", pkg, role.name()));
        }
        for (pkg, e) in &r.failed {
            util::log(&self.p, &format!("freeze {}: {}", pkg, e));
        }
    }
}

#[derive(Debug, PartialEq)]
enum Ev {
    Screen(bool),
    Resume(i32, u64, String),
    Stop(i32, u64, String),
    Keyguard(bool, bool, bool),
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
            let flag = |s: &str| match s {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                _ => None,
            };
            // Android 12 — без displayId, Android 13 — без occluded.
            let fields = brackets(msg);
            let (show, aod, away, covered) = match fields.as_slice() {
                [s, a, g, _] => (s, a, g, false),
                ["0", s, a, g, _] => (s, a, g, false),
                ["0", s, a, g, o, ..] => (s, a, g, flag(o)?),
                _ => return None,
            };
            let (show, aod, away) = (flag(show)?, flag(aod)?, flag(away)?);
            Some(Ev::Keyguard(show || aod, away && !aod, covered))
        }
        _ => None,
    }
}

// Активность совпала с запомненной: тот же token (если он известен) или тот же компонент.
fn matches(entry: &Option<(u64, String, String)>, token: u64, component: &str) -> bool {
    entry.as_ref().map(|(t, c, _)| if *t != 0 && token != 0 { *t == token } else { c == component }).unwrap_or(false)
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
            Some(Ev::Keyguard(false, true, false))
        );
        assert_eq!(
            parse_line("I/wm_set_keyguard_shown( 665): [0,1,0,0,0,setKeyguardShown]"),
            Some(Ev::Keyguard(true, false, false))
        );
        assert_eq!(
            parse_line("I/wm_set_keyguard_shown( 665): [0,1,0,1,0,keyguardGoingAway]"),
            Some(Ev::Keyguard(true, true, false))
        );
        assert_eq!(parse_line("I/auditd  ( 2879): unrelated"), None);
        assert_eq!(parse_line("garbage"), None);
    }

    #[test]
    fn keyguard_formats_and_secondary_displays() {
        for msg in ["[1,0,1,keyguardGoingAway]", "[0,1,0,1,keyguardGoingAway]",
                    "[0,true,false,true,false,keyguardGoingAway]"] {
            assert_eq!(parse_line(&format!("I/wm_set_keyguard_shown( 665): {msg}")),
                       Some(Ev::Keyguard(true, true, false)));
        }
        for msg in ["[1,0,0,1,0,setKeyguardShown]", "[0,?,0,1,0,setKeyguardShown]"] {
            assert_eq!(parse_line(&format!("I/wm_set_keyguard_shown( 665): {msg}")), None);
        }
        assert_eq!(parse_line("I/wm_set_keyguard_shown( 665): [0,0,1,0,0,setKeyguardShown]"),
                   Some(Ev::Keyguard(true, false, false)));
    }

    #[test]
    fn brackets_trim() {
        assert_eq!(brackets(" [10, 20,com.a.b/.C] "), vec!["10", "20", "com.a.b/.C"]);
    }

    #[test]
    fn activity_match() {
        let e = Some((42u64, "com.a.b/.Main".to_string(), "com.a.b".to_string()));
        assert!(matches(&e, 42, "com.other/.X"));
        assert!(!matches(&e, 43, "com.foo.bar/.X"));
        assert!(!matches(&e, 43, "com.a.b/.Main"));
        let no_token = Some((0u64, "com.a.b/.Main".to_string(), "com.a.b".to_string()));
        assert!(matches(&no_token, 7, "com.a.b/.Main"));
        assert!(!matches(&None, 1, "com.a.b/.Main"));
    }

    fn test_daemon() -> Daemon {
        let mut d = Daemon {
            p: Paths::new(), cfg: Config::default(),
            st: [PState::new(Role::Main, &[]), PState::new(Role::Work, &[])],
            screen_on: true, screen_known: true, keyguard: false,
            timers: Vec::new(), tfd: -1, sfd: -1, logcat: None,
            pending: String::new(), reapply_left: 0, restore_left: 2, stop: String::new(),
        };
        d.st[1].user = 10;
        d.cfg.block_mut(WORK).profile.inactive.on = true;
        d
    }

    #[test]
    fn immediate_screen_rule_runs_before_wake_can_cancel_it() {
        let mut d = test_daemon();
        d.p.data = std::env::temp_dir().join(format!("wpctl-screen-{}", std::process::id()));
        d.screen_on = false;
        let b = d.cfg.block_mut(WORK);
        b.global.screen.on = true;
        b.profile.screen.on = true;
        b.profile.screen.delay = 60;
        b.apps.insert("com.example.app".into(), crate::config::App::from_global(&b.global));
        d.schedule_screen_rules();
        assert!(d.p.lock().exists());
        assert_eq!(d.timers.len(), 1);
        assert_eq!(d.timers[0].kind, Kind::ProfileScreen);
        d.cancel_screen_timers();
        assert!(d.timers.is_empty());
        std::fs::remove_dir_all(d.p.data).unwrap();
    }

    #[test]
    fn late_stop_does_not_disable_active_profile() {
        let mut d = test_daemon();
        d.handle_resume(10, 1, "com.a/.Main");
        d.handle_resume(10, 2, "com.b/.Main");
        d.handle_resume(10, 0, "com.b/.Main");
        assert!(matches(&d.st[1].prev, 1, "com.a/.Main"));
        d.handle_stop(10, 1, "com.a/.Main");
        assert!(d.timers.is_empty());
        d.handle_stop(10, 2, "com.b/.Main");
        assert_eq!(d.timers[0].kind, Kind::ProfileInactive);
        d.add(Kind::QuietRetry, 5);
        d.handle_resume(10, 3, "com.c/.Main");
        assert!(d.timers.is_empty());
    }

    #[test]
    fn quiet_keeps_main_timers_and_resume_keeps_screen_rule() {
        let mut d = test_daemon();
        d.screen_on = false;
        for role in Role::ALL {
            d.add(Kind::AppScreen(role, "com.a".into()), 10);
        }
        d.handle_resume(10, 1, "com.a/.Main");
        assert_eq!(d.timers.len(), 2);
        d.cancel_work_timers();
        assert_eq!(d.timers.len(), 1);
        assert_eq!(d.timers[0].kind, Kind::AppScreen(Role::Main, "com.a".into()));
    }

    #[test]
    fn roles_are_separate() {
        assert_eq!(idx(Role::Main), 0);
        assert_eq!(idx(Role::Work), 1);
        assert_ne!(Role::Main.name(), Role::Work.name());
    }
}
