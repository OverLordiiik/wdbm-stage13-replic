//! Загрузка EXE обновления с докачкой и проверкой.
//!
//! - Данные пишутся в `<папка>/<версия>-<сумма>.part`. После отмены или
//!   обрыва файл остаётся, следующая загрузка продолжает его с того же места
//!   (`Range: bytes=N-`). Если сервер не поддерживает докачку, файл
//!   загружается заново.
//! - После загрузки проверяются размер и SHA-256 из подписанного манифеста.
//!   Только проверенный файл переименовывается в `<версия>-<сумма>.exe`.
//!   Файл с неверной суммой удаляется.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::UpdateError;
use crate::hash;
use crate::manifest::Release;
use crate::transport::Transport;

/// Пути загрузки для релиза.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staging {
    pub part: PathBuf,
    pub ready: PathBuf,
}

impl Staging {
    pub fn new(dir: &Path, release: &Release) -> Staging {
        let tag = release.file_tag();
        Staging {
            part: dir.join(format!("{tag}.part")),
            ready: dir.join(format!("{tag}.exe")),
        }
    }

    /// Сколько байт уже загружено (для «Продолжить»).
    pub fn partial_len(&self) -> u64 {
        fs::metadata(&self.part).map(|m| m.len()).unwrap_or(0)
    }

    /// Загруженный файл существует и совпадает с манифестом.
    pub fn ready_verified(&self, release: &Release) -> bool {
        matches!(hash::sha256_file(&self.ready), Ok((h, n)) if h == release.sha256 && n == release.size)
    }

    /// Удаляет загруженное для этого релиза.
    pub fn discard(&self) {
        let _ = fs::remove_file(&self.part);
        let _ = fs::remove_file(&self.ready);
    }
}

/// Удаляет из папки загрузок всё, кроме файлов `keep`.
pub fn clean_dir(dir: &Path, keep: Option<&Staging>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let kept = keep.is_some_and(|k| p == k.part || p == k.ready);
        if !kept && p.is_file() {
            let _ = fs::remove_file(&p);
        }
    }
}

const CHUNK: usize = 64 * 1024;

/// Загружает файл релиза. `progress(загружено, всего)` вызывается после
/// каждого блока. При отмене возвращается [`UpdateError::Cancelled`],
/// загруженная часть сохраняется.
pub fn download(
    transport: &dyn Transport,
    release: &Release,
    staging: &Staging,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), UpdateError> {
    if let Some(dir) = staging.part.parent() {
        fs::create_dir_all(dir).map_err(|e| UpdateError::io(&e))?;
    }
    let size = release.size;
    let mut restarted = false;
    loop {
        let mut have = staging.partial_len();
        if have > size {
            remove(&staging.part);
            have = 0;
        }
        progress(have, size);
        if have < size {
            match fetch(transport, release, staging, have, cancel, progress)? {
                Fetch::Done => {}
                Fetch::Restart if !restarted => {
                    restarted = true;
                    remove(&staging.part);
                    continue;
                }
                Fetch::Restart => {
                    return Err(UpdateError::Network(
                        "сервер не поддерживает докачку".into(),
                    ))
                }
            }
        }
        return verify_and_promote(release, staging);
    }
}

enum Fetch {
    Done,
    /// Ответ сервера не согласуется с загруженной частью: начать заново.
    Restart,
}

fn fetch(
    transport: &dyn Transport,
    release: &Release,
    staging: &Staging,
    have: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Fetch, UpdateError> {
    let size = release.size;
    let resp = transport
        .get(&release.url, (have > 0).then_some(have))
        .map_err(UpdateError::Network)?;
    let mut file = match resp.status {
        206 if have > 0 => {
            if resp.content_length.is_some_and(|n| have + n != size) {
                return Ok(Fetch::Restart);
            }
            OpenOptions::new()
                .append(true)
                .open(&staging.part)
                .map_err(|e| UpdateError::io(&e))?
        }
        200 => {
            if resp.content_length.is_some_and(|n| n != size) {
                return Err(UpdateError::SizeMismatch {
                    expected: size,
                    actual: resp.content_length.unwrap_or(0),
                });
            }
            File::create(&staging.part).map_err(|e| UpdateError::io(&e))?
        }
        416 => return Ok(Fetch::Restart),
        code => return Err(UpdateError::Http(code)),
    };
    let mut done = if resp.status == 200 { 0 } else { have };
    let mut body = resp.body;
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = file.flush();
            return Err(UpdateError::Cancelled);
        }
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = file.flush();
                return Err(UpdateError::Network(e.to_string()));
            }
        };
        if done + n as u64 > size {
            drop(file);
            remove(&staging.part);
            return Err(UpdateError::SizeMismatch {
                expected: size,
                actual: done + n as u64,
            });
        }
        file.write_all(&buf[..n]).map_err(|e| UpdateError::io(&e))?;
        done += n as u64;
        progress(done, size);
    }
    file.flush().map_err(|e| UpdateError::io(&e))?;
    if done < size {
        // Соединение закрыто раньше времени — часть сохранена для докачки.
        return Err(UpdateError::Network("соединение прервано".into()));
    }
    Ok(Fetch::Done)
}

fn verify_and_promote(release: &Release, staging: &Staging) -> Result<(), UpdateError> {
    let (sum, len) = hash::sha256_file(&staging.part).map_err(|e| UpdateError::io(&e))?;
    if len != release.size {
        remove(&staging.part);
        return Err(UpdateError::SizeMismatch {
            expected: release.size,
            actual: len,
        });
    }
    if sum != release.sha256 {
        remove(&staging.part);
        return Err(UpdateError::HashMismatch);
    }
    fs::rename(&staging.part, &staging.ready).map_err(|e| UpdateError::io(&e))
}

fn remove(p: &Path) {
    let _ = fs::remove_file(p);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::tests_support::temp_dir;
    use crate::manifest::tests::release;
    use crate::transport::mock::{Behavior, MockTransport};

    const EXE_URL: &str = "https://example.com/app.exe";

    fn data() -> Vec<u8> {
        (0..300_000u32).map(|i| (i % 253) as u8).collect()
    }

    fn run(t: &MockTransport, r: &Release, s: &Staging) -> Result<(), UpdateError> {
        download(t, r, s, &AtomicBool::new(false), &mut |_, _| {})
    }

    #[test]
    fn full_download_is_verified_and_promoted() {
        let dir = temp_dir("dl-full");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        let t = MockTransport::with(EXE_URL, &d);
        let mut seen = Vec::new();
        download(&t, &r, &s, &AtomicBool::new(false), &mut |a, b| {
            seen.push((a, b))
        })
        .unwrap();
        assert!(!s.part.exists());
        assert!(s.ready_verified(&r));
        assert_eq!(seen.first(), Some(&(0, d.len() as u64)));
        assert_eq!(seen.last(), Some(&(d.len() as u64, d.len() as u64)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn interrupted_download_resumes_with_range() {
        let dir = temp_dir("dl-resume");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        let t = MockTransport::with(EXE_URL, &d);
        t.set(Behavior {
            cut_after: Some(100_000),
            ..Behavior::default()
        });
        assert!(matches!(run(&t, &r, &s), Err(UpdateError::Network(_))));
        assert_eq!(s.partial_len(), 100_000);

        t.set(Behavior::default());
        run(&t, &r, &s).unwrap();
        assert!(s.ready_verified(&r));
        let reqs = t.requests.lock().unwrap();
        assert_eq!(reqs[1].1, Some(100_000), "вторая попытка с Range");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancel_keeps_partial_file() {
        let dir = temp_dir("dl-cancel");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        let t = MockTransport::with(EXE_URL, &d);
        let cancel = AtomicBool::new(false);
        let res = download(&t, &r, &s, &cancel, &mut |done, _| {
            if done >= 128 * 1024 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(res, Err(UpdateError::Cancelled));
        assert!(s.partial_len() >= 128 * 1024);
        assert!(!s.ready.exists());
        // Продолжение после отмены.
        run(&t, &r, &s).unwrap();
        assert!(s.ready_verified(&r));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn server_without_range_support_restarts_from_zero() {
        let dir = temp_dir("dl-norange");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        fs::create_dir_all(&dir).unwrap();
        fs::write(&s.part, &d[..5000]).unwrap();
        let t = MockTransport::with(EXE_URL, &d);
        t.set(Behavior {
            ignore_range: true,
            ..Behavior::default()
        });
        run(&t, &r, &s).unwrap();
        assert!(s.ready_verified(&r));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_partial_is_detected_and_deleted() {
        let dir = temp_dir("dl-corrupt");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        fs::create_dir_all(&dir).unwrap();
        // Испорченное начало: докачка допишет хвост, сумма не совпадёт.
        fs::write(&s.part, vec![0xEE; 5000]).unwrap();
        let t = MockTransport::with(EXE_URL, &d);
        assert_eq!(run(&t, &r, &s), Err(UpdateError::HashMismatch));
        assert!(!s.part.exists() && !s.ready.exists());
        // Следующая попытка загружает заново и проходит.
        run(&t, &r, &s).unwrap();
        assert!(s.ready_verified(&r));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn substituted_file_fails_hash_check() {
        let dir = temp_dir("dl-evil");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        let mut evil = d.clone();
        evil[1234] ^= 0xFF;
        let t = MockTransport::with(EXE_URL, &evil);
        assert_eq!(run(&t, &r, &s), Err(UpdateError::HashMismatch));
        assert!(!s.ready.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn wrong_size_is_rejected_without_full_download() {
        let dir = temp_dir("dl-size");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        let mut bigger = d.clone();
        bigger.extend_from_slice(b"tail");
        let t = MockTransport::with(EXE_URL, &bigger);
        assert!(matches!(
            run(&t, &r, &s),
            Err(UpdateError::SizeMismatch { .. })
        ));
        assert!(!s.ready.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn http_error_and_full_partial() {
        let dir = temp_dir("dl-http");
        let d = data();
        let r = release("0.10.0", &d);
        let s = Staging::new(&dir, &r);
        let t = MockTransport::with(EXE_URL, &d);
        t.set(Behavior {
            status: Some(503),
            ..Behavior::default()
        });
        assert_eq!(run(&t, &r, &s), Err(UpdateError::Http(503)));
        // Полностью загруженная часть проверяется без новых запросов.
        fs::create_dir_all(&dir).unwrap();
        fs::write(&s.part, &d).unwrap();
        let before = t.requests.lock().unwrap().len();
        run(&t, &r, &s).unwrap();
        assert_eq!(t.requests.lock().unwrap().len(), before);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clean_dir_keeps_only_current_release() {
        let dir = temp_dir("dl-clean");
        fs::create_dir_all(&dir).unwrap();
        let r = release("0.10.0", b"abc");
        let s = Staging::new(&dir, &r);
        fs::write(&s.part, b"a").unwrap();
        fs::write(dir.join("0.9.5-0000.exe"), b"old").unwrap();
        clean_dir(&dir, Some(&s));
        assert!(s.part.exists());
        assert!(!dir.join("0.9.5-0000.exe").exists());
        clean_dir(&dir, None);
        assert!(!s.part.exists());
        let _ = fs::remove_dir_all(dir);
    }
}
