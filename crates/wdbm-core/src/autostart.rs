//! Автозапуск вместе с Windows (модуль startup, ТЗ, раздел 12).
//!
//! Штатный механизм для обычного пользователя — значение в ключе
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Права
//! администратора не нужны. Здесь — логика без реестра: доступ к ключу
//! абстрагирован трейтом [`RunKey`] (реализация для Windows —
//! `wdbm-app/src/platform/autostart.rs`), поэтому всё проверяется тестами.
//!
//! Правила:
//! - запись одна: значение [`VALUE_NAME`] с командой
//!   `"<путь к EXE>" --minimized` (тот же формат пишет установщик);
//! - другие значения ключа, запускающие этот же EXE, считаются дублями и
//!   удаляются при включении и при проверке на старте;
//! - если запись указывает на несуществующий файл — программу переместили,
//!   путь обновляется на текущий;
//! - если запись указывает на другую существующую копию программы
//!   (установленная и переносная версии), она не трогается без явного
//!   включения автозапуска пользователем;
//! - каждая операция проверяется повторным чтением ключа.

/// Ключ автозапуска текущего пользователя.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Ключ, в котором «Диспетчер задач → Автозагрузка» хранит отключение
/// записей (недокументирован; только читается).
pub const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// Имя значения автозапуска (совпадает с установщиком).
pub const VALUE_NAME: &str = "WirelessDeviceBatteryMonitor";
/// Аргумент запуска из автозагрузки: окно не показывается, только значок в
/// трее.
pub const AUTOSTART_ARG: &str = "--minimized";

/// Доступ к ключу автозапуска.
pub trait RunKey {
    /// Все строковые значения ключа: (имя, данные).
    fn values(&self) -> Result<Vec<(String, String)>, String>;
    fn set(&mut self, name: &str, data: &str) -> Result<(), String>;
    /// Удаляет значение; отсутствие значения — не ошибка.
    fn delete(&mut self, name: &str) -> Result<(), String>;
}

/// Команда автозапуска для EXE.
pub fn command_line(exe: &str) -> String {
    format!("\"{exe}\" {AUTOSTART_ARG}")
}

/// Путь к программе из команды: в кавычках или без них (до `.exe`
/// включительно, иначе до первого пробела).
pub fn parse_exe(command: &str) -> Option<String> {
    let c = command.trim();
    if let Some(rest) = c.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = &rest[..end];
        return (!path.is_empty()).then(|| path.to_string());
    }
    let exe_end = (0..c.len()).find_map(|i| {
        c.get(i..i + 4)
            .filter(|s| s.eq_ignore_ascii_case(".exe"))
            .map(|_| i + 4)
    });
    let end = exe_end.unwrap_or_else(|| c.find(char::is_whitespace).unwrap_or(c.len()));
    let path = &c[..end];
    (!path.is_empty()).then(|| path.to_string())
}

/// Нормализованный путь для сравнения: пути Windows не различают регистр
/// и оба вида разделителей.
fn normalize(path: &str) -> String {
    path.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

pub fn same_path(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}

/// Состояние автозапуска для текущего EXE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Disabled,
    Enabled,
    /// Запись указывает на файл, которого нет (программу переместили).
    Stale {
        registered: String,
    },
    /// Запись указывает на другую существующую копию программы.
    OtherCopy {
        registered: String,
    },
}

/// Результат осмотра ключа.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub status: Status,
    /// Запись в точности в нужном формате.
    pub canonical: bool,
    /// Другие значения, запускающие этот же EXE.
    pub duplicates: Vec<String>,
}

/// Осматривает ключ. `exists` — существует ли файл по пути.
pub fn inspect(
    key: &dyn RunKey,
    exe: &str,
    exists: &dyn Fn(&str) -> bool,
) -> Result<Report, String> {
    let values = key.values()?;
    let ours = values
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(VALUE_NAME));
    let duplicates = values
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(VALUE_NAME))
        .filter(|(_, data)| parse_exe(data).is_some_and(|p| same_path(&p, exe)))
        .map(|(name, _)| name.clone())
        .collect();
    let (status, canonical) = match ours {
        None => (Status::Disabled, false),
        Some((_, data)) => match parse_exe(data) {
            Some(path) if same_path(&path, exe) => {
                (Status::Enabled, data.trim() == command_line(exe))
            }
            Some(path) if !exists(&path) => (Status::Stale { registered: path }, false),
            Some(path) => (Status::OtherCopy { registered: path }, false),
            // Нераспознаваемая команда под нашим именем: считаем записью
            // несуществующего файла и заменяем при включении.
            _ => (
                Status::Stale {
                    registered: data.clone(),
                },
                false,
            ),
        },
    };
    Ok(Report {
        status,
        canonical,
        duplicates,
    })
}

/// Включает автозапуск текущего EXE (заменяет запись другой копии, если
/// она была) и удаляет дубли. Результат проверяется повторным чтением.
pub fn enable(key: &mut dyn RunKey, exe: &str) -> Result<(), String> {
    let command = command_line(exe);
    key.set(VALUE_NAME, &command)?;
    let report = inspect(key, exe, &|_| true)?;
    for name in &report.duplicates {
        key.delete(name)?;
    }
    let values = key.values()?;
    let written = values
        .iter()
        .any(|(n, d)| n.eq_ignore_ascii_case(VALUE_NAME) && d.trim() == command);
    let dups_left = inspect(key, exe, &|_| true)?.duplicates.len();
    if !written {
        return Err("запись автозапуска не подтвердилась при проверке".into());
    }
    if dups_left > 0 {
        return Err(format!(
            "не удалось удалить повторяющиеся записи: {dups_left}"
        ));
    }
    Ok(())
}

/// Выключает автозапуск текущего EXE. Запись другой существующей копии
/// программы не удаляется. Результат проверяется повторным чтением.
pub fn disable(
    key: &mut dyn RunKey,
    exe: &str,
    exists: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let report = inspect(key, exe, exists)?;
    if matches!(report.status, Status::Enabled | Status::Stale { .. }) {
        key.delete(VALUE_NAME)?;
    }
    for name in &report.duplicates {
        key.delete(name)?;
    }
    let after = inspect(key, exe, exists)?;
    if matches!(after.status, Status::Enabled | Status::Stale { .. })
        || !after.duplicates.is_empty()
    {
        return Err("запись автозапуска осталась после удаления".into());
    }
    Ok(())
}

/// Что сделала проверка при запуске.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartupSync {
    /// Автозапуск включён для этой копии.
    pub enabled: bool,
    /// Автозапуск настроен для другой копии (путь).
    pub other_copy: Option<String>,
    /// Путь обновлён после перемещения программы.
    pub path_fixed: bool,
    /// Запись приведена к стандартному виду.
    pub normalized: bool,
    /// Удалено повторяющихся записей.
    pub duplicates_removed: usize,
}

/// Проверка при запуске программы: фактическое состояние берётся из
/// реестра, путь после перемещения обновляется, дубли удаляются.
pub fn sync_on_startup(
    key: &mut dyn RunKey,
    exe: &str,
    exists: &dyn Fn(&str) -> bool,
) -> Result<StartupSync, String> {
    let report = inspect(key, exe, exists)?;
    let mut sync = StartupSync {
        duplicates_removed: report.duplicates.len(),
        ..StartupSync::default()
    };
    match report.status {
        Status::Enabled => {
            sync.enabled = true;
            if !report.canonical || !report.duplicates.is_empty() {
                sync.normalized = !report.canonical;
                enable(key, exe)?;
            }
        }
        Status::Stale { .. } => {
            enable(key, exe)?;
            sync.enabled = true;
            sync.path_fixed = true;
        }
        Status::OtherCopy { registered } => {
            // Дубли этой копии всё равно лишние: запуск будет из записи
            // другой копии.
            for name in &report.duplicates {
                key.delete(name)?;
            }
            sync.other_copy = Some(registered);
        }
        Status::Disabled => {
            // Автозапуск этой копии есть, но под чужим именем: переносим
            // на стандартное имя.
            if !report.duplicates.is_empty() {
                enable(key, exe)?;
                sync.enabled = true;
                sync.normalized = true;
            }
        }
    }
    Ok(sync)
}

/// Отключена ли запись в «Диспетчер задач → Автозагрузка». Данные
/// значения в [`APPROVED_KEY`] — двоичные; нечётный первый байт означает
/// «отключено» (формат недокументирован, при сомнении считаем включённой).
pub fn approved_data_disabled(data: &[u8]) -> bool {
    data.first().is_some_and(|b| b & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ключ в памяти. Имена значений, как в реестре, без учёта регистра.
    #[derive(Default)]
    struct MemKey {
        values: Vec<(String, String)>,
        /// Запись «не сохраняется» (проверка подтверждения).
        lossy: bool,
        /// Запрет удаления (проверка подтверждения).
        sticky: bool,
    }

    impl RunKey for MemKey {
        fn values(&self) -> Result<Vec<(String, String)>, String> {
            Ok(self.values.clone())
        }
        fn set(&mut self, name: &str, data: &str) -> Result<(), String> {
            if self.lossy {
                return Ok(());
            }
            self.values.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
            self.values.push((name.into(), data.into()));
            Ok(())
        }
        fn delete(&mut self, name: &str) -> Result<(), String> {
            if !self.sticky {
                self.values.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
            }
            Ok(())
        }
    }

    const EXE: &str = r"C:\Users\Анна\AppData\Local\Programs\WDBM\WirelessDeviceBatteryMonitor.exe";
    const OLD: &str = r"D:\Tools\WDBM\WirelessDeviceBatteryMonitor.exe";

    fn key(values: &[(&str, &str)]) -> MemKey {
        MemKey {
            values: values
                .iter()
                .map(|(n, d)| (n.to_string(), d.to_string()))
                .collect(),
            ..MemKey::default()
        }
    }

    fn none_exist(_: &str) -> bool {
        false
    }
    fn all_exist(_: &str) -> bool {
        true
    }

    #[test]
    fn command_format_matches_installer() {
        assert_eq!(
            command_line(r"C:\Program Files\A\app.exe"),
            r#""C:\Program Files\A\app.exe" --minimized"#
        );
    }

    #[test]
    fn parse_quoted_and_unquoted() {
        assert_eq!(
            parse_exe(r#""C:\Program Files\A\app.exe" --minimized"#).as_deref(),
            Some(r"C:\Program Files\A\app.exe")
        );
        assert_eq!(
            parse_exe(r"C:\Program Files\A\App.EXE --x").as_deref(),
            Some(r"C:\Program Files\A\App.EXE")
        );
        assert_eq!(parse_exe(r"C:\tool\run").as_deref(), Some(r"C:\tool\run"));
        assert_eq!(parse_exe(r#""unterminated"#), None);
        assert_eq!(parse_exe("   "), None);
    }

    #[test]
    fn path_comparison_ignores_case_and_separators() {
        assert!(same_path(r"C:\A\App.exe", "c:/a/app.EXE"));
        assert!(!same_path(r"C:\A\App.exe", r"C:\B\App.exe"));
    }

    #[test]
    fn enable_writes_one_verified_entry() {
        let mut k = key(&[("OneDrive", r#""C:\OneDrive.exe" /background"#)]);
        enable(&mut k, EXE).unwrap();
        let r = inspect(&k, EXE, &all_exist).unwrap();
        assert_eq!(r.status, Status::Enabled);
        assert!(r.canonical);
        assert_eq!(k.values.len(), 2, "чужие записи не трогаются");
        // Повторное включение не создаёт дублей.
        enable(&mut k, EXE).unwrap();
        assert_eq!(k.values.len(), 2);
    }

    #[test]
    fn enable_removes_duplicates_of_same_exe() {
        let mut k = key(&[
            ("WDBM old", &format!("\"{EXE}\"")),
            (
                "wirelessdevicebatterymonitor",
                &format!("\"{EXE}\" --minimized"),
            ),
        ]);
        enable(&mut k, EXE).unwrap();
        assert_eq!(k.values.len(), 1);
        assert_eq!(k.values[0].0, VALUE_NAME);
    }

    #[test]
    fn enable_reports_unconfirmed_write() {
        let mut k = MemKey {
            lossy: true,
            ..MemKey::default()
        };
        assert!(enable(&mut k, EXE).is_err());
    }

    #[test]
    fn disable_removes_entry_and_verifies() {
        let mut k = key(&[(VALUE_NAME, &command_line(EXE))]);
        disable(&mut k, EXE, &all_exist).unwrap();
        assert_eq!(
            inspect(&k, EXE, &all_exist).unwrap().status,
            Status::Disabled
        );
        let mut sticky = key(&[(VALUE_NAME, &command_line(EXE))]);
        sticky.sticky = true;
        assert!(disable(&mut sticky, EXE, &all_exist).is_err());
    }

    #[test]
    fn disable_keeps_other_copy() {
        let mut k = key(&[(VALUE_NAME, &command_line(OLD))]);
        disable(&mut k, EXE, &all_exist).unwrap();
        assert_eq!(k.values.len(), 1, "запись другой копии не удаляется");
    }

    #[test]
    fn moved_exe_gets_path_updated_on_startup() {
        let mut k = key(&[(VALUE_NAME, &command_line(OLD))]);
        let s = sync_on_startup(&mut k, EXE, &none_exist).unwrap();
        assert!(s.enabled && s.path_fixed);
        assert_eq!(k.values, vec![(VALUE_NAME.to_string(), command_line(EXE))]);
    }

    #[test]
    fn other_existing_copy_is_left_alone() {
        let mut k = key(&[(VALUE_NAME, &command_line(OLD))]);
        let s = sync_on_startup(&mut k, EXE, &all_exist).unwrap();
        assert!(!s.enabled);
        assert_eq!(s.other_copy.as_deref(), Some(OLD));
        assert_eq!(k.values[0].1, command_line(OLD));
        assert_eq!(
            inspect(&k, EXE, &all_exist).unwrap().status,
            Status::OtherCopy {
                registered: OLD.to_string()
            }
        );
        // Явное включение забирает автозапуск себе.
        enable(&mut k, EXE).unwrap();
        assert_eq!(k.values[0].1, command_line(EXE));
    }

    #[test]
    fn startup_normalizes_and_deduplicates() {
        let mut k = key(&[
            (VALUE_NAME, &format!("\"{EXE}\"")),
            ("Copy", &command_line(EXE)),
        ]);
        let s = sync_on_startup(&mut k, EXE, &all_exist).unwrap();
        assert!(s.enabled && s.normalized);
        assert_eq!(s.duplicates_removed, 1);
        assert_eq!(k.values, vec![(VALUE_NAME.to_string(), command_line(EXE))]);
    }

    #[test]
    fn startup_adopts_entry_under_other_name() {
        let mut k = key(&[("My autostart", &command_line(EXE))]);
        let s = sync_on_startup(&mut k, EXE, &all_exist).unwrap();
        assert!(s.enabled);
        assert_eq!(k.values, vec![(VALUE_NAME.to_string(), command_line(EXE))]);
    }

    #[test]
    fn startup_without_entry_reports_disabled() {
        let mut k = key(&[]);
        let s = sync_on_startup(&mut k, EXE, &all_exist).unwrap();
        assert_eq!(s, StartupSync::default());
        assert!(k.values.is_empty(), "ничего не записано без согласия");
    }

    #[test]
    fn task_manager_flag() {
        assert!(!approved_data_disabled(&[0x02, 0, 0]));
        assert!(approved_data_disabled(&[0x03, 0, 0]));
        assert!(!approved_data_disabled(&[]));
    }
}
