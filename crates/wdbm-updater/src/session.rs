//! Состояние процесса обновления для окна программы. Сеть и файлы здесь не
//! используются: приложение запускает операции в фоновом потоке и сообщает
//! результаты. У каждой операции свой номер, поэтому запоздавший ответ
//! старой операции не меняет состояние.

use crate::check::CheckOutcome;
use crate::error::UpdateError;
use crate::manifest::Release;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Проверка не выполнялась.
    Idle,
    Checking,
    /// Установлена последняя версия.
    UpToDate,
    /// Найдена новая версия, загрузка не начата.
    Available,
    Downloading,
    /// Загрузка отменена или прервана, часть файла сохранена.
    Paused,
    /// Файл загружен и проверен.
    Ready,
    Installing,
    /// Ошибка (текст — в [`Session::error`]).
    Failed,
}

/// Что сделать приложению после результата проверки.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CheckEffect {
    /// Показать уведомление о новой версии (автоматическая проверка).
    pub notify: bool,
}

#[derive(Debug, Clone)]
pub struct Session {
    phase: Phase,
    release: Option<Release>,
    done: u64,
    op: u64,
    manual: bool,
    cancelling: bool,
    error: Option<UpdateError>,
}

impl Default for Session {
    fn default() -> Self {
        Session::new()
    }
}

impl Session {
    pub fn new() -> Session {
        Session {
            phase: Phase::Idle,
            release: None,
            done: 0,
            op: 0,
            manual: false,
            cancelling: false,
            error: None,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn release(&self) -> Option<&Release> {
        self.release.as_ref()
    }

    /// Загружено байт.
    pub fn downloaded(&self) -> u64 {
        self.done
    }

    pub fn error(&self) -> Option<&UpdateError> {
        self.error.as_ref()
    }

    /// Пользователь нажал «Отмена», ждём остановки загрузки.
    pub fn cancelling(&self) -> bool {
        self.cancelling
    }

    /// Идёт сетевая или файловая операция.
    pub fn busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Checking | Phase::Downloading | Phase::Installing
        )
    }

    fn next_op(&mut self) -> u64 {
        self.op += 1;
        self.op
    }

    /// Начать проверку. `None` — сейчас нельзя (идёт другая операция или
    /// загрузка уже начата).
    pub fn begin_check(&mut self, manual: bool) -> Option<u64> {
        if self.busy() || matches!(self.phase, Phase::Paused | Phase::Ready) {
            return None;
        }
        self.phase = Phase::Checking;
        self.manual = manual;
        self.error = None;
        Some(self.next_op())
    }

    /// Результат проверки. `skipped` — версия, которую пользователь решил
    /// пропустить: при автоматической проверке о ней не напоминаем.
    pub fn finish_check(
        &mut self,
        op: u64,
        result: Result<CheckOutcome, UpdateError>,
        skipped: Option<&str>,
    ) -> CheckEffect {
        if op != self.op || self.phase != Phase::Checking {
            return CheckEffect::default();
        }
        match result {
            Ok(CheckOutcome::UpToDate { .. }) => {
                self.phase = Phase::UpToDate;
                self.release = None;
                CheckEffect::default()
            }
            Ok(CheckOutcome::Available(r)) => {
                let is_skipped = skipped == Some(r.version.to_string().as_str());
                if is_skipped && !self.manual {
                    self.phase = Phase::Idle;
                    self.release = None;
                    return CheckEffect::default();
                }
                let notify = !self.manual;
                self.release = Some(r);
                self.done = 0;
                self.phase = Phase::Available;
                CheckEffect { notify }
            }
            Err(e) => {
                self.phase = Phase::Failed;
                self.release = None;
                self.error = Some(e);
                CheckEffect::default()
            }
        }
    }

    /// Найдена ранее загруженная часть (`done` байт) или готовый файл.
    pub fn restore_download(&mut self, done: u64, ready: bool) {
        if self.phase != Phase::Available {
            return;
        }
        if ready {
            self.phase = Phase::Ready;
        } else if done > 0 {
            self.done = done;
            self.phase = Phase::Paused;
        }
    }

    /// Начать или продолжить загрузку.
    pub fn begin_download(&mut self) -> Option<(u64, Release)> {
        let allowed = matches!(self.phase, Phase::Available | Phase::Paused)
            || (self.phase == Phase::Failed && self.release.is_some());
        let release = self.release.clone()?;
        if !allowed {
            return None;
        }
        self.phase = Phase::Downloading;
        self.cancelling = false;
        self.error = None;
        Some((self.next_op(), release))
    }

    pub fn progress(&mut self, op: u64, done: u64) {
        if op == self.op && self.phase == Phase::Downloading {
            self.done = done;
        }
    }

    /// Отменить загрузку. Состояние меняется, когда поток загрузки
    /// остановится и сообщит результат.
    pub fn cancel(&mut self) -> bool {
        if self.phase == Phase::Downloading && !self.cancelling {
            self.cancelling = true;
            return true;
        }
        false
    }

    pub fn finish_download(&mut self, op: u64, result: Result<(), UpdateError>) {
        if op != self.op || self.phase != Phase::Downloading {
            return;
        }
        self.cancelling = false;
        match result {
            Ok(()) => {
                self.phase = Phase::Ready;
                if let Some(r) = &self.release {
                    self.done = r.size;
                }
            }
            Err(UpdateError::Cancelled) => self.phase = Phase::Paused,
            Err(e @ UpdateError::Network(_)) | Err(e @ UpdateError::Http(_)) => {
                // Загруженная часть сохранена — можно продолжить.
                self.phase = if self.done > 0 {
                    Phase::Paused
                } else {
                    Phase::Failed
                };
                self.error = Some(e);
            }
            Err(e) => {
                // Неверный размер или сумма: файл удалён, загрузка заново.
                self.done = 0;
                self.phase = Phase::Failed;
                self.error = Some(e);
            }
        }
    }

    /// Пропустить найденную версию. Возвращает её номер для сохранения в
    /// настройках.
    pub fn skip(&mut self) -> Option<String> {
        if self.busy() {
            return None;
        }
        let r = self.release.take()?;
        self.phase = Phase::Idle;
        self.done = 0;
        self.error = None;
        Some(r.version.to_string())
    }

    /// Удалить загруженную часть и вернуться к найденной версии.
    pub fn discard(&mut self) -> bool {
        if matches!(self.phase, Phase::Paused | Phase::Ready) {
            self.phase = Phase::Available;
            self.done = 0;
            self.error = None;
            return true;
        }
        false
    }

    pub fn begin_install(&mut self) -> Option<(u64, Release)> {
        if self.phase != Phase::Ready {
            return None;
        }
        let r = self.release.clone()?;
        self.phase = Phase::Installing;
        self.error = None;
        Some((self.next_op(), r))
    }

    /// Ошибка установки (при успехе программа перезапускается).
    pub fn install_failed(&mut self, op: u64, error: UpdateError) {
        if op != self.op || self.phase != Phase::Installing {
            return;
        }
        self.error = Some(error.clone());
        // Если файл испорчен — загрузить заново, иначе можно повторить.
        self.phase = match error {
            UpdateError::HashMismatch => {
                self.done = 0;
                Phase::Failed
            }
            _ => Phase::Ready,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::tests::release;
    use crate::version::Version;

    fn available(s: &mut Session, manual: bool) -> CheckEffect {
        let op = s.begin_check(manual).unwrap();
        s.finish_check(
            op,
            Ok(CheckOutcome::Available(release("0.10.0", b"exe"))),
            None,
        )
    }

    #[test]
    fn check_up_to_date_and_error() {
        let mut s = Session::new();
        let op = s.begin_check(true).unwrap();
        assert!(s.begin_check(true).is_none(), "одна проверка за раз");
        s.finish_check(
            op,
            Ok(CheckOutcome::UpToDate {
                latest: Version::parse("0.9.0").unwrap(),
            }),
            None,
        );
        assert_eq!(s.phase(), Phase::UpToDate);
        let op = s.begin_check(true).unwrap();
        s.finish_check(op, Err(UpdateError::Http(404)), None);
        assert_eq!(s.phase(), Phase::Failed);
        assert_eq!(s.error(), Some(&UpdateError::Http(404)));
        // Повторная проверка после ошибки разрешена.
        assert!(s.begin_check(true).is_some());
    }

    #[test]
    fn notify_only_for_automatic_check() {
        assert!(available(&mut Session::new(), false).notify);
        assert!(!available(&mut Session::new(), true).notify);
    }

    #[test]
    fn skipped_version_is_silent_only_for_automatic_check() {
        let mut s = Session::new();
        let op = s.begin_check(false).unwrap();
        s.finish_check(
            op,
            Ok(CheckOutcome::Available(release("0.10.0", b"exe"))),
            Some("0.10.0"),
        );
        assert_eq!(s.phase(), Phase::Idle);
        let op = s.begin_check(true).unwrap();
        s.finish_check(
            op,
            Ok(CheckOutcome::Available(release("0.10.0", b"exe"))),
            Some("0.10.0"),
        );
        assert_eq!(s.phase(), Phase::Available);
    }

    #[test]
    fn download_cancel_resume_ready_install() {
        let mut s = Session::new();
        available(&mut s, true);
        let (op, r) = s.begin_download().unwrap();
        assert_eq!(r.version.to_string(), "0.10.0");
        assert!(s.begin_check(true).is_none());
        s.progress(op, 2);
        assert!(s.cancel());
        assert!(!s.cancel(), "повторная отмена ничего не делает");
        assert!(s.cancelling());
        assert_eq!(s.phase(), Phase::Downloading, "ждём остановки потока");
        s.finish_download(op, Err(UpdateError::Cancelled));
        assert_eq!((s.phase(), s.downloaded()), (Phase::Paused, 2));

        let (op2, _) = s.begin_download().unwrap();
        s.finish_download(op, Ok(())); // запоздавший ответ старой операции
        assert_eq!(s.phase(), Phase::Downloading);
        s.finish_download(op2, Ok(()));
        assert_eq!(s.phase(), Phase::Ready);
        assert_eq!(s.downloaded(), 3);

        let (iop, _) = s.begin_install().unwrap();
        s.install_failed(iop, UpdateError::NoPermission);
        assert_eq!(s.phase(), Phase::Ready, "можно повторить");
        assert_eq!(s.error(), Some(&UpdateError::NoPermission));
        let (iop, _) = s.begin_install().unwrap();
        s.install_failed(iop, UpdateError::HashMismatch);
        assert_eq!(s.phase(), Phase::Failed);
        assert!(s.begin_download().is_some(), "загрузка заново");
    }

    #[test]
    fn network_error_with_partial_data_allows_resume() {
        let mut s = Session::new();
        available(&mut s, true);
        let (op, _) = s.begin_download().unwrap();
        s.progress(op, 1);
        s.finish_download(op, Err(UpdateError::Network("обрыв".into())));
        assert_eq!(s.phase(), Phase::Paused);
        assert!(s.error().is_some());

        let (op, _) = s.begin_download().unwrap();
        s.finish_download(op, Err(UpdateError::HashMismatch));
        assert_eq!((s.phase(), s.downloaded()), (Phase::Failed, 0));
    }

    #[test]
    fn restore_skip_and_discard() {
        let mut s = Session::new();
        available(&mut s, true);
        s.restore_download(100, false);
        assert_eq!((s.phase(), s.downloaded()), (Phase::Paused, 100));
        assert!(s.discard());
        assert_eq!(s.phase(), Phase::Available);
        s.restore_download(0, true);
        assert_eq!(s.phase(), Phase::Ready);
        assert_eq!(s.skip().as_deref(), Some("0.10.0"));
        assert_eq!(s.phase(), Phase::Idle);
        assert!(s.release().is_none());
        assert!(s.skip().is_none());
    }

    #[test]
    fn actions_in_wrong_phase_are_ignored() {
        let mut s = Session::new();
        assert!(s.begin_download().is_none());
        assert!(s.begin_install().is_none());
        assert!(!s.cancel());
        assert!(!s.discard());
        s.progress(5, 10);
        s.finish_download(5, Ok(()));
        assert_eq!(s.phase(), Phase::Idle);
    }
}
