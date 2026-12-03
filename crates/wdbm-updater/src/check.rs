//! Проверка новой версии: загрузка манифеста, проверка подписи, сравнение
//! версий. В запросе нет никаких сведений о компьютере и устройствах.

use std::io::Read;

use crate::error::UpdateError;
use crate::manifest::{self, Release};
use crate::signature::Verifier;
use crate::transport::Transport;
use crate::version::Version;
use crate::MAX_MANIFEST_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Установлена последняя версия.
    UpToDate { latest: Version },
    /// Есть более новая версия.
    Available(Release),
}

pub fn check(
    transport: &dyn Transport,
    manifest_url: &str,
    verifier: &dyn Verifier,
    current: &Version,
) -> Result<CheckOutcome, UpdateError> {
    let bytes = fetch_manifest(transport, manifest_url)?;
    let release = manifest::verify_and_parse(&bytes, verifier)?;
    if release.version > *current {
        Ok(CheckOutcome::Available(release))
    } else {
        Ok(CheckOutcome::UpToDate {
            latest: release.version,
        })
    }
}

fn fetch_manifest(transport: &dyn Transport, url: &str) -> Result<Vec<u8>, UpdateError> {
    let resp = transport.get(url, None).map_err(UpdateError::Network)?;
    if resp.status != 200 {
        return Err(UpdateError::Http(resp.status));
    }
    if resp
        .content_length
        .is_some_and(|n| n > MAX_MANIFEST_BYTES as u64)
    {
        return Err(UpdateError::BadManifest("слишком большой".into()));
    }
    let mut bytes = Vec::new();
    resp.body
        .take(MAX_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::BadManifest("слишком большой".into()));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::tests::{release, signed, FakeVerifier};
    use crate::transport::mock::{Behavior, MockTransport};

    const URL: &str = "https://example.com/wdbm-update.txt";

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn newer_version_is_available() {
        let r = release("0.10.0", b"exe");
        let t = MockTransport::with(URL, &signed(&r));
        assert_eq!(
            check(&t, URL, &FakeVerifier, &v("0.9.0")),
            Ok(CheckOutcome::Available(r))
        );
        assert_eq!(t.requests.lock().unwrap()[0], (URL.to_string(), None));
    }

    #[test]
    fn same_or_older_is_up_to_date() {
        let t = MockTransport::with(URL, &signed(&release("0.9.0", b"exe")));
        for cur in ["0.9.0", "0.9.1", "1.0.0"] {
            assert!(matches!(
                check(&t, URL, &FakeVerifier, &v(cur)),
                Ok(CheckOutcome::UpToDate { .. })
            ));
        }
        // Предварительная версия 0.9.0-beta обновляется до 0.9.0.
        assert!(matches!(
            check(&t, URL, &FakeVerifier, &v("0.9.0-beta.1")),
            Ok(CheckOutcome::Available(_))
        ));
    }

    #[test]
    fn unsigned_or_tampered_manifest_is_rejected() {
        let r = release("9.0.0", b"evil");
        let mut bytes = signed(&r);
        let n = bytes.len();
        bytes[n - 3] = if bytes[n - 3] == b'0' { b'1' } else { b'0' };
        let t = MockTransport::with(URL, &bytes);
        assert_eq!(
            check(&t, URL, &FakeVerifier, &v("0.9.0")),
            Err(UpdateError::BadSignature)
        );
    }

    #[test]
    fn http_and_network_errors() {
        let t = MockTransport::default();
        assert_eq!(
            check(&t, URL, &FakeVerifier, &v("0.9.0")),
            Err(UpdateError::Http(404))
        );
        t.set(Behavior {
            fail: Some("нет сети".into()),
            ..Behavior::default()
        });
        assert_eq!(
            check(&t, URL, &FakeVerifier, &v("0.9.0")),
            Err(UpdateError::Network("нет сети".into()))
        );
    }

    #[test]
    fn oversized_manifest_is_rejected() {
        let t = MockTransport::with(URL, &vec![b'a'; MAX_MANIFEST_BYTES + 10]);
        assert!(matches!(
            check(&t, URL, &FakeVerifier, &v("0.9.0")),
            Err(UpdateError::BadManifest(_))
        ));
    }
}
