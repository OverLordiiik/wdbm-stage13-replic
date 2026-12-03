//! Установка обновления: резервная копия, замена EXE, подтверждение запуска
//! и откат.
//!
//! Порядок ([`swap`]):
//! 1. проверенный файл копируется в папку программы как `<exe>.new`
//!    (тот же том — переименование атомарно), SHA-256 копии проверяется ещё
//!    раз;
//! 2. текущий EXE переименовывается в `<exe>.bak` (Windows разрешает
//!    переименовать запущенный EXE);
//! 3. `<exe>.new` переименовывается в `<exe>`; при ошибке резервная копия
//!    сразу возвращается на место;
//! 4. в файл состояния записывается `pending`.
//!
//! Затем старый процесс закрывает окно и трей и запускает новую версию
//! ([`handoff`]). Новая версия подтверждает успешный запуск ([`confirm`]).
//! Если она завершилась до подтверждения или не ответила за отведённое
//! время, старый процесс возвращает резервную копию ([`rollback`]) и
//! запускает прежнюю версию. Если старого процесса уже нет (например,
//! компьютер выключили), новая версия после [`MAX_ATTEMPTS`] запусков без
//! подтверждения откатывается сама ([`on_startup`]).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::UpdateError;
use crate::hash;
use crate::manifest::Release;

/// Сколько запусков новой версии без подтверждения допускается.
pub const MAX_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// EXE заменён, новая версия ещё не подтвердила запуск.
    Pending,
    /// Новая версия работает.
    Confirmed,
    /// Выполнен откат к прежней версии.
    RolledBack,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Pending => "pending",
            Phase::Confirmed => "confirmed",
            Phase::RolledBack => "rolled-back",
        }
    }

    fn parse(s: &str) -> Option<Phase> {
        match s {
            "pending" => Some(Phase::Pending),
            "confirmed" => Some(Phase::Confirmed),
            "rolled-back" => Some(Phase::RolledBack),
            _ => None,
        }
    }
}

/// Файл состояния обновления (`update-state.txt` в папке данных).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    pub from: String,
    pub to: String,
    pub exe: PathBuf,
    pub backup: PathBuf,
    pub attempts: u32,
    /// Причина отката.
    pub reason: Option<String>,
}

impl State {
    fn to_text(&self) -> String {
        let mut s = format!(
            "phase = {}\nfrom = {}\nto = {}\nexe = {}\nbackup = {}\nattempts = {}\n",
            self.phase.as_str(),
            self.from,
            self.to,
            self.exe.display(),
            self.backup.display(),
            self.attempts
        );
        if let Some(r) = &self.reason {
            s.push_str(&format!("reason = {}\n", r.replace('\n', " ")));
        }
        s
    }

    fn parse(text: &str) -> Option<State> {
        let get = |k: &str| {
            text.lines()
                .filter_map(|l| l.split_once(" = "))
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.trim_end_matches('\r').to_string())
        };
        Some(State {
            phase: Phase::parse(&get("phase")?)?,
            from: get("from")?,
            to: get("to")?,
            exe: PathBuf::from(get("exe")?),
            backup: PathBuf::from(get("backup")?),
            attempts: get("attempts")?.parse().ok()?,
            reason: get("reason"),
        })
    }

    /// `Ok(None)` — файла нет; повреждённый файл тоже даёт `None`.
    pub fn load(path: &Path) -> io::Result<Option<State>> {
        match fs::read_to_string(path) {
            Ok(t) => Ok(State::parse(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = suffixed(path, ".tmp");
        fs::write(&tmp, self.to_text())?;
        fs::rename(&tmp, path)
    }
}

/// `path` + суффикс: `app.exe` → `app.exe.bak`.
pub fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

pub fn backup_path(exe: &Path) -> PathBuf {
    suffixed(exe, ".bak")
}

fn new_path(exe: &Path) -> PathBuf {
    suffixed(exe, ".new")
}

fn failed_path(exe: &Path) -> PathBuf {
    suffixed(exe, ".failed")
}

/// Удаляет следы прошлых обновлений (`.new`, `.failed`). Резервная копия
/// `.bak` остаётся до следующего обновления.
pub fn cleanup_leftovers(exe: &Path) {
    let _ = fs::remove_file(new_path(exe));
    let _ = fs::remove_file(failed_path(exe));
}

/// Заменяет `exe` проверенным файлом `staged`.
pub fn swap(
    staged: &Path,
    exe: &Path,
    release: &Release,
    current_version: &str,
    state_path: &Path,
) -> Result<State, UpdateError> {
    let io_err = |e: io::Error| UpdateError::io(&e);
    let new = new_path(exe);
    let backup = backup_path(exe);

    // 1. Копия рядом с EXE и повторная проверка суммы.
    let _ = fs::remove_file(&new);
    fs::copy(staged, &new).map_err(io_err)?;
    match hash::sha256_file(&new) {
        Ok((sum, len)) if sum == release.sha256 && len == release.size => {}
        Ok(_) => {
            let _ = fs::remove_file(&new);
            return Err(UpdateError::HashMismatch);
        }
        Err(e) => {
            let _ = fs::remove_file(&new);
            return Err(io_err(e));
        }
    }

    // 2. Резервная копия текущего EXE.
    match fs::remove_file(&backup) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            let _ = fs::remove_file(&new);
            return Err(io_err(e));
        }
    }
    if let Err(e) = fs::rename(exe, &backup) {
        let _ = fs::remove_file(&new);
        return Err(io_err(e));
    }

    // 3. Новая версия на место прежней.
    if let Err(e) = fs::rename(&new, exe) {
        let _ = fs::rename(&backup, exe);
        let _ = fs::remove_file(&new);
        return Err(io_err(e));
    }

    // 4. Состояние для подтверждения или отката.
    let state = State {
        phase: Phase::Pending,
        from: current_version.to_string(),
        to: release.version.to_string(),
        exe: exe.to_path_buf(),
        backup,
        attempts: 0,
        reason: None,
    };
    if let Err(e) = state.save(state_path) {
        // Без файла состояния откат был бы невозможен — возвращаем всё.
        let _ = fs::rename(exe, failed_path(exe));
        let _ = fs::rename(&state.backup, exe);
        return Err(io_err(e));
    }
    Ok(state)
}

/// Возвращает резервную копию на место. Неудачный EXE сохраняется как
/// `<exe>.failed` и удаляется при следующем запуске.
pub fn rollback(state: &State, state_path: &Path, reason: &str) -> Result<(), UpdateError> {
    let io_err = |e: io::Error| UpdateError::io(&e);
    if !state.backup.is_file() {
        return Err(UpdateError::Io("резервная копия не найдена".into()));
    }
    let failed = failed_path(&state.exe);
    let _ = fs::remove_file(&failed);
    if state.exe.exists() {
        fs::rename(&state.exe, &failed).map_err(io_err)?;
    }
    if let Err(e) = fs::rename(&state.backup, &state.exe) {
        // Вернуть хотя бы новую версию, чтобы не остаться без EXE.
        let _ = fs::rename(&failed, &state.exe);
        return Err(io_err(e));
    }
    let rolled = State {
        phase: Phase::RolledBack,
        reason: Some(reason.to_string()),
        ..state.clone()
    };
    rolled.save(state_path).map_err(io_err)
}

/// Что делать при запуске программы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupAction {
    /// Обновления не было.
    Nothing,
    /// Эта версия только что установлена и ещё не подтверждена.
    Updated { from: String, attempt: u32 },
    /// Эта версия уже запускалась без подтверждения слишком много раз —
    /// нужен откат.
    RollbackNeeded(State),
    /// Обновление до `to` не удалось, работает прежняя версия.
    RolledBack { to: String, reason: String },
    /// Прошлое обновление подтверждено — можно удалить загрузки.
    Finished,
}

pub fn on_startup(state_path: &Path, current_version: &str) -> StartupAction {
    let state = match State::load(state_path) {
        Ok(Some(s)) => s,
        Ok(None) => {
            // Повреждённый файл не должен мешать.
            let _ = fs::remove_file(state_path);
            return StartupAction::Nothing;
        }
        Err(_) => return StartupAction::Nothing,
    };
    match state.phase {
        Phase::Pending if state.to == current_version => {
            let attempts = state.attempts + 1;
            if attempts > MAX_ATTEMPTS {
                return StartupAction::RollbackNeeded(state);
            }
            let updated = State {
                attempts,
                ..state.clone()
            };
            let _ = updated.save(state_path);
            StartupAction::Updated {
                from: state.from,
                attempt: attempts,
            }
        }
        Phase::RolledBack if state.from == current_version => {
            let _ = fs::remove_file(state_path);
            StartupAction::RolledBack {
                to: state.to,
                reason: state.reason.unwrap_or_default(),
            }
        }
        Phase::Confirmed => {
            let _ = fs::remove_file(state_path);
            StartupAction::Finished
        }
        // Состояние относится к другой версии (например, EXE заменили
        // вручную) — больше не актуально.
        _ => {
            let _ = fs::remove_file(state_path);
            StartupAction::Nothing
        }
    }
}

/// Новая версия подтверждает успешный запуск. `true` — подтверждение
/// записано.
pub fn confirm(state_path: &Path, current_version: &str) -> bool {
    match State::load(state_path) {
        Ok(Some(s)) if s.phase == Phase::Pending && s.to == current_version => State {
            phase: Phase::Confirmed,
            ..s
        }
        .save(state_path)
        .is_ok(),
        _ => false,
    }
}

/// Запущенный процесс.
pub trait ChildProcess {
    /// `Some(код)` — процесс завершился.
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    fn kill(&mut self) -> io::Result<()>;
}

/// Запуск программы (в тестах — заглушка).
pub trait Launcher {
    fn launch(&self, exe: &Path) -> io::Result<Box<dyn ChildProcess>>;
}

/// Запуск через `std::process::Command` без аргументов и консоли.
pub struct StdLauncher;

impl ChildProcess for std::process::Child {
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        std::process::Child::try_wait(self).map(|s| s.map(|s| s.code().unwrap_or(-1)))
    }

    fn kill(&mut self) -> io::Result<()> {
        std::process::Child::kill(self)
    }
}

impl Launcher for StdLauncher {
    fn launch(&self, exe: &Path) -> io::Result<Box<dyn ChildProcess>> {
        let child = std::process::Command::new(exe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        Ok(Box::new(child))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffOutcome {
    /// Новая версия подтвердила запуск.
    Confirmed,
    /// Новая версия не запустилась, прежняя восстановлена и запущена.
    RolledBack(String),
    /// Откат не удался (сообщение для журнала).
    RollbackFailed(String),
}

/// Запускает новую версию и ждёт подтверждения. Вызывается старым
/// процессом после закрытия окна, трея и освобождения мьютекса
/// единственного экземпляра.
pub fn handoff(
    launcher: &dyn Launcher,
    state_path: &Path,
    state: &State,
    poll: Duration,
    timeout: Duration,
) -> HandoffOutcome {
    let confirmed =
        || matches!(State::load(state_path), Ok(Some(s)) if s.phase == Phase::Confirmed);
    let reason = match launcher.launch(&state.exe) {
        Err(e) => format!("новая версия не запустилась: {e}"),
        Ok(mut child) => {
            let start = Instant::now();
            loop {
                if confirmed() {
                    return HandoffOutcome::Confirmed;
                }
                match child.try_wait() {
                    Ok(Some(code)) => {
                        if confirmed() {
                            return HandoffOutcome::Confirmed;
                        }
                        break format!("новая версия завершилась с кодом {code} до подтверждения");
                    }
                    Ok(None) => {}
                    Err(e) => break format!("состояние процесса неизвестно: {e}"),
                }
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    // Короткое ожидание завершения, чтобы освободить файл.
                    let until = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < until {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            break;
                        }
                        std::thread::sleep(poll);
                    }
                    if confirmed() {
                        return HandoffOutcome::Confirmed;
                    }
                    break format!(
                        "новая версия не подтвердила запуск за {} с",
                        timeout.as_secs()
                    );
                }
                std::thread::sleep(poll);
            }
        }
    };
    match rollback(state, state_path, &reason) {
        Ok(()) => {
            let _ = launcher.launch(&state.exe);
            HandoffOutcome::RolledBack(reason)
        }
        Err(e) => HandoffOutcome::RollbackFailed(format!("{reason}; откат: {e}")),
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Уникальная временная папка для теста.
    pub fn temp_dir(name: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("wdbm-updater-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::tests::release;
    use std::cell::RefCell;
    use std::rc::Rc;
    use tests_support::temp_dir;

    struct Env {
        dir: PathBuf,
        exe: PathBuf,
        staged: PathBuf,
        state: PathBuf,
        release: Release,
    }

    fn env(name: &str) -> Env {
        let dir = temp_dir(name);
        let app = dir.join("app");
        fs::create_dir_all(&app).unwrap();
        let exe = app.join("WirelessDeviceBatteryMonitor.exe");
        fs::write(&exe, b"old version").unwrap();
        let staged = dir.join("staged.exe");
        fs::write(&staged, b"new version").unwrap();
        Env {
            exe,
            staged,
            state: dir.join("data").join("update-state.txt"),
            release: release("0.10.0", b"new version"),
            dir,
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn read(p: &Path) -> Vec<u8> {
        fs::read(p).unwrap()
    }

    #[test]
    fn swap_replaces_exe_and_keeps_backup() {
        let e = env("swap");
        let st = swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        assert_eq!(read(&e.exe), b"new version");
        assert_eq!(read(&backup_path(&e.exe)), b"old version");
        assert!(!new_path(&e.exe).exists());
        assert_eq!(st.phase, Phase::Pending);
        assert_eq!(State::load(&e.state).unwrap(), Some(st));
    }

    #[test]
    fn swap_refuses_tampered_staged_file() {
        let e = env("swap-tamper");
        fs::write(&e.staged, b"evil version").unwrap();
        assert_eq!(
            swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state),
            Err(UpdateError::HashMismatch)
        );
        assert_eq!(read(&e.exe), b"old version", "EXE не тронут");
        assert!(!backup_path(&e.exe).exists());
        assert!(!new_path(&e.exe).exists());
        assert!(!e.state.exists());
    }

    #[test]
    fn swap_replaces_previous_backup() {
        let e = env("swap-oldbak");
        fs::write(backup_path(&e.exe), b"very old").unwrap();
        swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        assert_eq!(read(&backup_path(&e.exe)), b"old version");
    }

    #[test]
    fn startup_confirm_and_finish() {
        let e = env("confirm");
        swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        assert_eq!(
            on_startup(&e.state, "0.10.0"),
            StartupAction::Updated {
                from: "0.9.0".into(),
                attempt: 1
            }
        );
        assert!(!confirm(&e.state, "0.9.0"), "чужая версия не подтверждает");
        assert!(confirm(&e.state, "0.10.0"));
        assert_eq!(on_startup(&e.state, "0.10.0"), StartupAction::Finished);
        assert!(!e.state.exists());
        assert_eq!(on_startup(&e.state, "0.10.0"), StartupAction::Nothing);
    }

    #[test]
    fn repeated_unconfirmed_starts_trigger_self_rollback() {
        let e = env("attempts");
        swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        for i in 1..=MAX_ATTEMPTS {
            assert_eq!(
                on_startup(&e.state, "0.10.0"),
                StartupAction::Updated {
                    from: "0.9.0".into(),
                    attempt: i
                }
            );
        }
        let StartupAction::RollbackNeeded(st) = on_startup(&e.state, "0.10.0") else {
            panic!("ожидался откат");
        };
        rollback(&st, &e.state, "не подтверждено").unwrap();
        assert_eq!(read(&e.exe), b"old version");
        assert_eq!(read(&failed_path(&e.exe)), b"new version");
        assert_eq!(
            on_startup(&e.state, "0.9.0"),
            StartupAction::RolledBack {
                to: "0.10.0".into(),
                reason: "не подтверждено".into()
            }
        );
        cleanup_leftovers(&e.exe);
        assert!(!failed_path(&e.exe).exists());
    }

    #[test]
    fn stale_or_corrupt_state_is_discarded() {
        let e = env("stale");
        swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        // Запущена версия, о которой состояние ничего не знает.
        assert_eq!(on_startup(&e.state, "0.11.0"), StartupAction::Nothing);
        assert!(!e.state.exists());
        fs::write(&e.state, "мусор").unwrap();
        assert_eq!(on_startup(&e.state, "0.10.0"), StartupAction::Nothing);
        assert!(!e.state.exists());
    }

    #[test]
    fn rollback_without_backup_fails_safely() {
        let e = env("nobak");
        let st = swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        fs::remove_file(&st.backup).unwrap();
        assert!(rollback(&st, &e.state, "x").is_err());
        assert_eq!(read(&e.exe), b"new version", "EXE на месте");
    }

    #[test]
    fn state_text_round_trip() {
        let st = State {
            phase: Phase::RolledBack,
            from: "0.9.0".into(),
            to: "0.10.0".into(),
            exe: PathBuf::from(r"C:\Program Files\App\app.exe"),
            backup: PathBuf::from(r"C:\Program Files\App\app.exe.bak"),
            attempts: 2,
            reason: Some("код 3\nвторая строка".into()),
        };
        let parsed = State::parse(&st.to_text()).unwrap();
        assert_eq!(parsed.reason.as_deref(), Some("код 3 вторая строка"));
        assert_eq!(
            State {
                reason: st.reason.clone().map(|r| r.replace('\n', " ")),
                ..st
            },
            parsed
        );
    }

    // --- Передача управления новой версии ---

    #[derive(Clone, Copy)]
    enum Behave {
        /// Подтверждает запуск при первой проверке.
        Confirm,
        /// Завершается с ошибкой.
        Crash,
        /// Зависает.
        Hang,
    }

    struct FakeChild {
        behave: Behave,
        state: PathBuf,
        version: String,
        killed: Rc<RefCell<bool>>,
    }

    impl ChildProcess for FakeChild {
        fn try_wait(&mut self) -> io::Result<Option<i32>> {
            match self.behave {
                Behave::Confirm => {
                    confirm(&self.state, &self.version);
                    Ok(None)
                }
                Behave::Crash => Ok(Some(101)),
                Behave::Hang => Ok(if *self.killed.borrow() { Some(1) } else { None }),
            }
        }

        fn kill(&mut self) -> io::Result<()> {
            *self.killed.borrow_mut() = true;
            Ok(())
        }
    }

    struct FakeLauncher {
        behave: Behave,
        state: PathBuf,
        launched: RefCell<Vec<Vec<u8>>>,
        killed: Rc<RefCell<bool>>,
        fail: bool,
    }

    impl FakeLauncher {
        fn new(behave: Behave, state: &Path) -> FakeLauncher {
            FakeLauncher {
                behave,
                state: state.to_path_buf(),
                launched: RefCell::new(Vec::new()),
                killed: Rc::new(RefCell::new(false)),
                fail: false,
            }
        }
    }

    impl Launcher for FakeLauncher {
        fn launch(&self, exe: &Path) -> io::Result<Box<dyn ChildProcess>> {
            // Запоминаем, какая версия запускалась.
            let content = fs::read(exe)?;
            let first = self.launched.borrow().is_empty();
            self.launched.borrow_mut().push(content);
            if self.fail && first {
                return Err(io::Error::other("плохой образ"));
            }
            Ok(Box::new(FakeChild {
                behave: self.behave,
                state: self.state.clone(),
                version: "0.10.0".into(),
                killed: Rc::clone(&self.killed),
            }))
        }
    }

    const POLL: Duration = Duration::from_millis(5);
    const TIMEOUT: Duration = Duration::from_millis(100);

    #[test]
    fn handoff_confirmed() {
        let e = env("ho-ok");
        let st = swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        let l = FakeLauncher::new(Behave::Confirm, &e.state);
        assert_eq!(
            handoff(&l, &e.state, &st, POLL, TIMEOUT),
            HandoffOutcome::Confirmed
        );
        assert_eq!(read(&e.exe), b"new version");
        assert_eq!(l.launched.borrow().len(), 1);
    }

    #[test]
    fn handoff_crash_rolls_back_and_restarts_old() {
        let e = env("ho-crash");
        let st = swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        let l = FakeLauncher::new(Behave::Crash, &e.state);
        let out = handoff(&l, &e.state, &st, POLL, TIMEOUT);
        assert!(
            matches!(out, HandoffOutcome::RolledBack(ref r) if r.contains("101")),
            "{out:?}"
        );
        assert_eq!(read(&e.exe), b"old version");
        let launched = l.launched.borrow();
        assert_eq!(launched[0], b"new version");
        assert_eq!(launched[1], b"old version", "прежняя версия запущена снова");
        assert_eq!(
            State::load(&e.state).unwrap().unwrap().phase,
            Phase::RolledBack
        );
    }

    #[test]
    fn handoff_hang_times_out_and_rolls_back() {
        let e = env("ho-hang");
        let st = swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        let l = FakeLauncher::new(Behave::Hang, &e.state);
        let out = handoff(&l, &e.state, &st, POLL, TIMEOUT);
        assert!(matches!(out, HandoffOutcome::RolledBack(_)), "{out:?}");
        assert!(*l.killed.borrow(), "зависшая версия завершена");
        assert_eq!(read(&e.exe), b"old version");
    }

    #[test]
    fn handoff_launch_failure_rolls_back() {
        let e = env("ho-fail");
        let st = swap(&e.staged, &e.exe, &e.release, "0.9.0", &e.state).unwrap();
        let mut l = FakeLauncher::new(Behave::Confirm, &e.state);
        l.fail = true;
        assert!(matches!(
            handoff(&l, &e.state, &st, POLL, TIMEOUT),
            HandoffOutcome::RolledBack(_)
        ));
        assert_eq!(read(&e.exe), b"old version");
    }
}
