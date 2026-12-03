//! Безопасная работа с файлами: атомарная запись с резервной копией.
//!
//! Порядок записи `atomic_write`:
//! 1. данные пишутся во временный файл `<имя>.tmp` рядом с целевым;
//! 2. временный файл сбрасывается на диск (`sync_all`);
//! 3. текущий файл (если есть) копируется в `<имя>.bak`;
//! 4. временный файл переименовывается поверх целевого (на Windows
//!    `std::fs::rename` использует `MoveFileExW` с заменой — операция атомарна
//!    в пределах тома).
//!
//! При сбое на любом шаге целевой файл остаётся прежним.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Путь с добавленным суффиксом: `settings.json` → `settings.json.bak`.
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Путь резервной копии.
pub fn backup_path(path: &Path) -> PathBuf {
    with_suffix(path, ".bak")
}

/// Атомарно записывает `data` в `path`, предварительно сохранив резервную
/// копию прежнего содержимого.
pub fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = with_suffix(path, ".tmp");
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        if path.exists() {
            fs::copy(path, backup_path(path))?;
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Переименовывает повреждённый файл, чтобы не потерять его содержимое для
/// диагностики: `settings.json` → `settings.json.corrupt-<unix>`.
pub fn quarantine(path: &Path, unix_secs: u64) -> io::Result<PathBuf> {
    let target = with_suffix(path, &format!(".corrupt-{unix_secs}"));
    fs::rename(path, &target)?;
    Ok(target)
}

/// Читает файл, если он существует (`Ok(None)` — файла нет).
pub fn read_if_exists(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Создаёт пустой файл, если его нет (используется журналом).
pub fn touch(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(test)]
pub(crate) mod testdir {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Временный каталог, удаляемый при выходе из области видимости.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "wdbm-test-{}-{}-{}",
                tag,
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testdir::TempDir;
    use super::*;

    #[test]
    fn writes_new_file_without_backup() {
        let dir = TempDir::new("fsx-new");
        let p = dir.path().join("sub").join("a.json");
        atomic_write(&p, b"one").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"one");
        assert!(!backup_path(&p).exists());
        assert!(!with_suffix(&p, ".tmp").exists());
    }

    #[test]
    fn overwrite_keeps_backup_of_previous() {
        let dir = TempDir::new("fsx-bak");
        let p = dir.path().join("a.json");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(fs::read(backup_path(&p)).unwrap(), b"one");
    }

    #[test]
    fn quarantine_moves_file() {
        let dir = TempDir::new("fsx-q");
        let p = dir.path().join("a.json");
        fs::write(&p, b"{broken").unwrap();
        let q = quarantine(&p, 42).unwrap();
        assert!(!p.exists());
        assert_eq!(fs::read(q).unwrap(), b"{broken");
    }

    #[test]
    fn read_missing_is_none() {
        let dir = TempDir::new("fsx-r");
        assert_eq!(read_if_exists(&dir.path().join("none")).unwrap(), None);
    }
}
