//! Обновления в приложении: тексты вкладки «Обновления» и операции в
//! фоновом потоке (проверка, загрузка, установка). Логика — в крейте
//! `wdbm-updater`; сеть — `platform::http` (WinHTTP).
//!
//! Модуль не зависит от Slint и Windows API и проверяется тестами.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wdbm_core::i18n::Catalog;
use wdbm_core::settings::UpdateSettings;
use wdbm_core::time::Timestamp;
use wdbm_updater::check::{self, CheckOutcome};
use wdbm_updater::download::{self, Staging};
use wdbm_updater::install::{self, State};
use wdbm_updater::manifest::Release;
use wdbm_updater::session::{Phase, Session};
use wdbm_updater::signature::Verifier;
use wdbm_updater::transport::Transport;
use wdbm_updater::version::Version;
use wdbm_updater::UpdateError;

/// Автоматическая проверка — не чаще раза в сутки.
pub const AUTO_CHECK_PERIOD_SECS: u64 = 24 * 3600;

/// Коды кнопок вкладки «Обновления» (те же числа в `app.slint`).
pub mod action {
    pub const CHECK: i32 = 1;
    /// «Загрузить» и «Продолжить».
    pub const DOWNLOAD: i32 = 2;
    pub const CANCEL: i32 = 3;
    pub const INSTALL: i32 = 4;
    pub const SKIP: i32 = 5;
    pub const DISCARD: i32 = 6;
}

/// Код состояния для `app.slint`.
pub fn phase_code(p: Phase) -> i32 {
    match p {
        Phase::Idle => 0,
        Phase::Checking => 1,
        Phase::UpToDate => 2,
        Phase::Available => 3,
        Phase::Downloading => 4,
        Phase::Paused => 5,
        Phase::Ready => 6,
        Phase::Installing => 7,
        Phase::Failed => 8,
    }
}

/// Адрес манифеста и ключ проверки подписи (вшиваются при сборке).
pub struct UpdateConfig {
    pub manifest_url: String,
    /// Имя сервера для пояснения пользователю.
    pub host: String,
    pub verifier: Arc<dyn Verifier + Send + Sync>,
}

/// Данные вкладки «Обновления».
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateView {
    pub phase: i32,
    pub has_release: bool,
    pub status: String,
    pub last_check: String,
    pub new_version: String,
    pub release_info: String,
    pub notes: String,
    pub progress: f32,
    pub progress_text: String,
    pub cancelling: bool,
}

pub fn build_view(
    session: &Session,
    settings: &UpdateSettings,
    c: &Catalog,
    utc_offset: i64,
) -> UpdateView {
    let phase = session.phase();
    let error = session
        .error()
        .map(|e| error_text(e, c))
        .unwrap_or_default();
    let status = match phase {
        Phase::Idle => String::new(),
        Phase::Checking => c.t("update.checking"),
        Phase::UpToDate => c.t("update.up_to_date"),
        Phase::Available => String::new(),
        Phase::Downloading if session.cancelling() => c.t("update.cancelling"),
        Phase::Downloading => c.t("update.downloading"),
        Phase::Paused if error.is_empty() => c.t("update.paused"),
        Phase::Paused => format!("{error} {}", c.t("update.paused")),
        Phase::Ready => c.t("update.ready"),
        Phase::Installing => c.t("update.installing"),
        Phase::Failed => error,
    };
    let last_check = match settings.last_check_unix {
        Some(t) => c.tf(
            "update.last_check",
            &[("time", &Timestamp(t).format_date_hm(utc_offset))],
        ),
        None => c.t("update.never_checked"),
    };
    let mut v = UpdateView {
        phase: phase_code(phase),
        has_release: session.release().is_some(),
        status,
        last_check,
        cancelling: session.cancelling(),
        ..UpdateView::default()
    };
    if let Some(r) = session.release() {
        v.new_version = c.tf("update.available", &[("version", &r.version.to_string())]);
        let size = format_mb(r.size, c);
        v.release_info = match &r.published {
            Some(date) => c.tf(
                "update.release_info_date",
                &[("size", &size), ("date", date)],
            ),
            None => c.tf("update.release_info", &[("size", &size)]),
        };
        v.notes = r.notes.clone();
        if r.size > 0 {
            let done = session.downloaded().min(r.size);
            v.progress = (done as f64 / r.size as f64) as f32;
            v.progress_text = c.tf(
                "update.progress",
                &[("done", &format_mb(done, c)), ("total", &size)],
            );
        }
    }
    v
}

/// Текст ошибки для пользователя.
pub fn error_text(e: &UpdateError, c: &Catalog) -> String {
    match e {
        UpdateError::Network(m) => c.tf("update.err.network", &[("error", m)]),
        UpdateError::Http(404) => c.t("update.err.http404"),
        UpdateError::Http(code) => c.tf("update.err.http", &[("code", &code.to_string())]),
        UpdateError::BadManifest(m) => c.tf("update.err.manifest", &[("error", m)]),
        UpdateError::BadSignature => c.t("update.err.signature"),
        UpdateError::HashMismatch => c.t("update.err.hash"),
        UpdateError::SizeMismatch { .. } => c.t("update.err.size"),
        UpdateError::Cancelled => String::new(),
        UpdateError::NoPermission => c.t("update.err.permission"),
        UpdateError::Io(m) => c.tf("update.err.io", &[("error", m)]),
    }
}

/// Размер в мегабайтах с одним знаком после запятой.
pub fn format_mb(bytes: u64, c: &Catalog) -> String {
    let tenths = (bytes * 10 + 524_288) / 1_048_576;
    let n = format!("{}{}{}", tenths / 10, c.t("update.decimal"), tenths % 10);
    c.tf("update.mb", &[("n", &n)])
}

/// Пора ли выполнить автоматическую проверку.
pub fn auto_check_due(s: &UpdateSettings, now: u64) -> bool {
    if !s.check_enabled {
        return false;
    }
    match s.last_check_unix {
        None => true,
        // Часы переведены назад — проверяем, чтобы не ждать долго.
        Some(last) if last > now + 3600 => true,
        Some(last) => now - last.min(now) >= AUTO_CHECK_PERIOD_SECS,
    }
}

/// Результаты фоновых операций.
#[derive(Debug)]
pub enum UpdateEvent {
    Checked {
        op: u64,
        result: Result<CheckOutcome, UpdateError>,
    },
    Progress {
        op: u64,
        done: u64,
    },
    Downloaded {
        op: u64,
        result: Result<(), UpdateError>,
    },
    Installed {
        op: u64,
        result: Result<State, UpdateError>,
    },
}

type Deliver = Arc<dyn Fn(UpdateEvent) + Send + Sync>;

/// Фоновые операции обновления. Каждая операция — отдельный поток; одна
/// операция за раз (это обеспечивает [`Session`]).
pub struct Operations {
    config: Arc<UpdateConfig>,
    transport: Arc<dyn Transport>,
    /// Папка загрузок (`<данные>\updates`).
    pub staging_dir: PathBuf,
    /// Файл состояния обновления.
    pub state_path: PathBuf,
    current: Version,
    cancel: Arc<AtomicBool>,
    deliver: Deliver,
}

impl Operations {
    pub fn new(
        config: Arc<UpdateConfig>,
        transport: Arc<dyn Transport>,
        data_dir: &Path,
        current_version: &str,
        deliver: impl Fn(UpdateEvent) + Send + Sync + 'static,
    ) -> Option<Operations> {
        Some(Operations {
            config,
            transport,
            staging_dir: data_dir.join("updates"),
            state_path: state_path(data_dir),
            current: Version::parse(current_version)?,
            cancel: Arc::new(AtomicBool::new(false)),
            deliver: Arc::new(deliver),
        })
    }

    pub fn host(&self) -> &str {
        &self.config.host
    }

    pub fn staging(&self, release: &Release) -> Staging {
        Staging::new(&self.staging_dir, release)
    }

    fn spawn(&self, name: &str, job: impl FnOnce() + Send + 'static) -> bool {
        match std::thread::Builder::new()
            .name(format!("wdbm-update-{name}"))
            .spawn(job)
        {
            Ok(_) => true,
            Err(e) => {
                wdbm_core::log_warn!("обновление: поток не запущен: {e}");
                false
            }
        }
    }

    pub fn check(&self, op: u64) -> bool {
        let config = Arc::clone(&self.config);
        let transport = Arc::clone(&self.transport);
        let current = self.current.clone();
        let deliver = Arc::clone(&self.deliver);
        self.spawn("check", move || {
            let result = check::check(
                &*transport,
                &config.manifest_url,
                &*config.verifier,
                &current,
            );
            deliver(UpdateEvent::Checked { op, result });
        })
    }

    pub fn download(&self, op: u64, release: Release) -> bool {
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        let transport = Arc::clone(&self.transport);
        let deliver = Arc::clone(&self.deliver);
        let staging = self.staging(&release);
        let dir = self.staging_dir.clone();
        self.spawn("download", move || {
            // Старые загрузки других версий больше не нужны.
            download::clean_dir(&dir, Some(&staging));
            let mut last = Instant::now() - Duration::from_secs(1);
            let size = release.size;
            let result =
                download::download(&*transport, &release, &staging, &cancel, &mut |done, _| {
                    // Не чаще 10 раз в секунду, последний блок — всегда.
                    if done == size || last.elapsed() >= Duration::from_millis(100) {
                        last = Instant::now();
                        deliver(UpdateEvent::Progress { op, done });
                    }
                });
            deliver(UpdateEvent::Downloaded { op, result });
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn install(
        &self,
        op: u64,
        release: Release,
        exe: PathBuf,
        current_version: String,
    ) -> bool {
        let staging = self.staging(&release);
        let state_path = self.state_path.clone();
        let deliver = Arc::clone(&self.deliver);
        self.spawn("install", move || {
            let result = if staging.ready_verified(&release) {
                install::swap(
                    &staging.ready,
                    &exe,
                    &release,
                    &current_version,
                    &state_path,
                )
            } else {
                staging.discard();
                Err(UpdateError::HashMismatch)
            };
            deliver(UpdateEvent::Installed { op, result });
        })
    }
}

/// Файл состояния обновления в папке данных.
pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("update-state.txt")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::i18n::Lang;
    use wdbm_updater::check::CheckOutcome;

    fn catalog(lang: Lang) -> Catalog {
        Catalog::load(lang)
    }

    fn release(size: u64) -> Release {
        Release {
            version: Version::parse("0.10.0").unwrap(),
            url: "https://example.com/app.exe".into(),
            size,
            sha256: [0; 32],
            published: Some("2026-12-01".into()),
            notes: "Новое".into(),
        }
    }

    fn available(size: u64) -> Session {
        let mut s = Session::new();
        let op = s.begin_check(true).unwrap();
        s.finish_check(op, Ok(CheckOutcome::Available(release(size))), None);
        s
    }

    #[test]
    fn phase_codes_are_distinct() {
        let all = [
            Phase::Idle,
            Phase::Checking,
            Phase::UpToDate,
            Phase::Available,
            Phase::Downloading,
            Phase::Paused,
            Phase::Ready,
            Phase::Installing,
            Phase::Failed,
        ];
        let mut codes: Vec<i32> = all.iter().map(|p| phase_code(*p)).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
    }

    #[test]
    fn view_for_available_release_and_progress() {
        let c = catalog(Lang::Ru);
        let mut s = available(10 * 1_048_576);
        let v = build_view(&s, &UpdateSettings::default(), &c, 0);
        assert_eq!(v.phase, 3);
        assert!(v.has_release);
        assert_eq!(v.new_version, "Доступна версия 0.10.0");
        assert!(v.release_info.contains("10,0 МБ"), "{}", v.release_info);
        assert!(v.release_info.contains("2026-12-01"));
        assert_eq!(v.notes, "Новое");

        let (op, _) = s.begin_download().unwrap();
        s.progress(op, 5 * 1_048_576);
        let v = build_view(&s, &UpdateSettings::default(), &c, 0);
        assert_eq!(v.phase, 4);
        assert!((v.progress - 0.5).abs() < 1e-6);
        assert_eq!(v.progress_text, "5,0 МБ из 10,0 МБ");
        s.cancel();
        let v = build_view(&s, &UpdateSettings::default(), &c, 0);
        assert!(v.cancelling);
        assert!(!v.status.is_empty());
    }

    #[test]
    fn view_errors_and_last_check() {
        let c = catalog(Lang::En);
        let mut s = Session::new();
        let op = s.begin_check(true).unwrap();
        s.finish_check(op, Err(UpdateError::BadSignature), None);
        let settings = UpdateSettings {
            last_check_unix: Some(0),
            ..UpdateSettings::default()
        };
        let v = build_view(&s, &settings, &c, 0);
        assert_eq!(v.phase, 8);
        assert!(!v.has_release);
        assert_eq!(v.status, c.t("update.err.signature"));
        assert!(
            v.last_check.contains("1970-01-01 00:00"),
            "{}",
            v.last_check
        );
        let v = build_view(&Session::new(), &UpdateSettings::default(), &c, 0);
        assert_eq!(v.last_check, c.t("update.never_checked"));
    }

    #[test]
    fn every_error_has_text_in_every_language() {
        let errors = [
            UpdateError::Network("timeout".into()),
            UpdateError::Http(404),
            UpdateError::Http(500),
            UpdateError::BadManifest("x".into()),
            UpdateError::BadSignature,
            UpdateError::HashMismatch,
            UpdateError::SizeMismatch {
                expected: 1,
                actual: 2,
            },
            UpdateError::NoPermission,
            UpdateError::Io("x".into()),
        ];
        for lang in [Lang::Ru, Lang::En, Lang::Zh] {
            let c = catalog(lang);
            for e in &errors {
                let t = error_text(e, &c);
                assert!(
                    !t.is_empty() && !t.contains("update."),
                    "{lang:?} {e:?}: {t}"
                );
                assert!(!t.contains('{'), "{lang:?} {e:?}: {t}");
            }
            assert_eq!(error_text(&UpdateError::Cancelled, &c), "");
        }
    }

    #[test]
    fn megabytes_rounding() {
        let ru = catalog(Lang::Ru);
        let en = catalog(Lang::En);
        assert_eq!(format_mb(0, &ru), "0,0 МБ");
        assert_eq!(format_mb(1_572_864, &ru), "1,5 МБ");
        assert_eq!(format_mb(1_572_864, &en), "1.5 MB");
        assert_eq!(format_mb(12_345_678, &en), "11.8 MB");
    }

    #[test]
    fn auto_check_schedule() {
        let mut s = UpdateSettings::default();
        assert!(!auto_check_due(&s, 1_000_000), "выключено по умолчанию");
        s.check_enabled = true;
        assert!(auto_check_due(&s, 1_000_000), "ещё не проверялось");
        s.last_check_unix = Some(1_000_000);
        assert!(!auto_check_due(&s, 1_000_000 + AUTO_CHECK_PERIOD_SECS - 1));
        assert!(auto_check_due(&s, 1_000_000 + AUTO_CHECK_PERIOD_SECS));
        assert!(auto_check_due(&s, 1_000_000 - 7200), "часы ушли назад");
    }

    #[test]
    fn operations_check_and_download_through_mock() {
        use std::sync::mpsc;

        struct Server(Vec<u8>);
        impl Transport for Server {
            fn get(
                &self,
                _url: &str,
                _range: Option<u64>,
            ) -> Result<wdbm_updater::transport::Response, String> {
                Ok(wdbm_updater::transport::Response {
                    status: 200,
                    content_length: Some(self.0.len() as u64),
                    body: Box::new(std::io::Cursor::new(self.0.clone())),
                })
            }
        }
        struct Reject;
        impl Verifier for Reject {
            fn verify(&self, _: &[u8], _: &[u8; 64]) -> bool {
                false
            }
        }

        let dir = std::env::temp_dir().join(format!("wdbm-app-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = b"new exe".to_vec();
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let ops = Operations::new(
            Arc::new(UpdateConfig {
                manifest_url: "https://example.com/m.txt".into(),
                host: "example.com".into(),
                verifier: Arc::new(Reject),
            }),
            Arc::new(Server(data.clone())),
            &dir,
            "0.9.0",
            move |e| {
                let _ = tx.lock().unwrap().send(e);
            },
        )
        .unwrap();

        // Неподписанный ответ отклоняется.
        assert!(ops.check(1));
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            UpdateEvent::Checked { op: 1, result } => {
                assert!(result.is_err(), "{result:?}");
            }
            other => panic!("{other:?}"),
        }

        let mut r = release(data.len() as u64);
        r.sha256 = wdbm_updater::hash::sha256(&data);
        assert!(ops.download(2, r.clone()));
        let mut finished = None;
        while finished.is_none() {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                UpdateEvent::Progress { op: 2, .. } => {}
                UpdateEvent::Downloaded { op: 2, result } => finished = Some(result),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(finished, Some(Ok(())));
        assert!(ops.staging(&r).ready_verified(&r));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
