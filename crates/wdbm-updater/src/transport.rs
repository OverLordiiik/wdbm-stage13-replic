//! Сетевой доступ. Реализация для Windows (WinHTTP) — в приложении,
//! в тестах — [`mock::MockTransport`].

use std::io::Read;

/// Ответ сервера.
pub struct Response {
    pub status: u16,
    /// Заголовок `Content-Length`, если сервер его прислал.
    pub content_length: Option<u64>,
    pub body: Box<dyn Read + Send>,
}

/// HTTPS-запрос GET. `range_from` — докачка с указанного байта
/// (заголовок `Range: bytes=N-`).
pub trait Transport: Send + Sync {
    fn get(&self, url: &str, range_from: Option<u64>) -> Result<Response, String>;
}

/// Тестовый сервер в памяти.
#[cfg(test)]
pub mod mock {
    use std::collections::HashMap;
    use std::io::{self, Read};
    use std::sync::Mutex;

    use super::{Response, Transport};

    #[derive(Clone, Default)]
    pub struct Behavior {
        /// Отвечать 200 и игнорировать `Range`.
        pub ignore_range: bool,
        /// Оборвать соединение после стольких байт тела.
        pub cut_after: Option<usize>,
        /// Ответить этим кодом без тела.
        pub status: Option<u16>,
        /// Ошибка соединения.
        pub fail: Option<String>,
    }

    #[derive(Default)]
    pub struct MockTransport {
        pub files: HashMap<String, Vec<u8>>,
        pub behavior: Mutex<Behavior>,
        /// Журнал запросов: (адрес, range_from).
        pub requests: Mutex<Vec<(String, Option<u64>)>>,
    }

    impl MockTransport {
        pub fn with(url: &str, data: &[u8]) -> MockTransport {
            let mut t = MockTransport::default();
            t.files.insert(url.to_string(), data.to_vec());
            t
        }

        pub fn set(&self, b: Behavior) {
            *self.behavior.lock().unwrap() = b;
        }
    }

    struct Cut {
        data: io::Cursor<Vec<u8>>,
        left: Option<usize>,
    }

    impl Read for Cut {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.left {
                Some(0) => Err(io::Error::new(io::ErrorKind::ConnectionReset, "обрыв")),
                Some(left) => {
                    let n = buf.len().min(left);
                    let n = self.data.read(&mut buf[..n])?;
                    self.left = Some(left - n);
                    Ok(n)
                }
                None => self.data.read(buf),
            }
        }
    }

    impl Transport for MockTransport {
        fn get(&self, url: &str, range_from: Option<u64>) -> Result<Response, String> {
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), range_from));
            let b = self.behavior.lock().unwrap().clone();
            if let Some(e) = b.fail {
                return Err(e);
            }
            if let Some(status) = b.status {
                return Ok(Response {
                    status,
                    content_length: Some(0),
                    body: Box::new(io::empty()),
                });
            }
            let Some(data) = self.files.get(url) else {
                return Ok(Response {
                    status: 404,
                    content_length: Some(0),
                    body: Box::new(io::empty()),
                });
            };
            let (status, body) = match range_from {
                Some(from) if !b.ignore_range => {
                    let from = from as usize;
                    if from >= data.len() {
                        return Ok(Response {
                            status: 416,
                            content_length: Some(0),
                            body: Box::new(io::empty()),
                        });
                    }
                    (206, data[from..].to_vec())
                }
                _ => (200, data.clone()),
            };
            Ok(Response {
                status,
                content_length: Some(body.len() as u64),
                body: Box::new(Cut {
                    data: io::Cursor::new(body),
                    left: b.cut_after,
                }),
            })
        }
    }
}
