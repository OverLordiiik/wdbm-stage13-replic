//! Проверка подписи Ed25519 (крейт `ed25519-dalek`, строгая проверка
//! `verify_strict`: отклоняются неканонические подписи и ключи малого
//! порядка).
//!
//! Публичный ключ вшивается в EXE при сборке. Приватный ключ хранится только
//! у разработчика (секрет GitHub) и в программу не попадает.

use ed25519_dalek::{Signature, VerifyingKey};

use crate::hex;

/// Проверка подписи. Трейт позволяет подставить в тестах логики заглушку.
pub trait Verifier {
    fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool;
}

/// Публичный ключ Ed25519.
#[derive(Clone)]
pub struct Ed25519Verifier(VerifyingKey);

impl Ed25519Verifier {
    pub fn from_bytes(key: &[u8; 32]) -> Result<Ed25519Verifier, String> {
        VerifyingKey::from_bytes(key)
            .map(Ed25519Verifier)
            .map_err(|_| "неверный публичный ключ Ed25519".to_string())
    }

    /// Ключ из 64 шестнадцатеричных цифр.
    pub fn from_hex(s: &str) -> Result<Ed25519Verifier, String> {
        let bytes = hex::decode_array::<32>(s)
            .ok_or_else(|| "публичный ключ должен состоять из 64 hex-цифр".to_string())?;
        Self::from_bytes(&bytes)
    }
}

impl Verifier for Ed25519Verifier {
    fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        let sig = Signature::from_bytes(signature);
        self.0.verify_strict(message, &sig).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8032, раздел 7.1, TEST 1 и TEST 2.
    const RFC1_PK: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    const RFC1_SIG: &str = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";
    const RFC2_PK: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    const RFC2_SIG: &str = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";

    fn sig(s: &str) -> [u8; 64] {
        hex::decode_array::<64>(s).unwrap()
    }

    #[test]
    fn rfc8032_vectors() {
        let k1 = Ed25519Verifier::from_hex(RFC1_PK).unwrap();
        assert!(k1.verify(b"", &sig(RFC1_SIG)));
        let k2 = Ed25519Verifier::from_hex(RFC2_PK).unwrap();
        assert!(k2.verify(&[0x72], &sig(RFC2_SIG)));
    }

    #[test]
    fn rejects_wrong_message_key_or_signature() {
        let k1 = Ed25519Verifier::from_hex(RFC1_PK).unwrap();
        let k2 = Ed25519Verifier::from_hex(RFC2_PK).unwrap();
        assert!(!k1.verify(b"x", &sig(RFC1_SIG)));
        assert!(!k2.verify(b"", &sig(RFC1_SIG)));
        let mut bad = sig(RFC1_SIG);
        bad[10] ^= 1;
        assert!(!k1.verify(b"", &bad));
    }

    #[test]
    fn rejects_malformed_keys() {
        assert!(Ed25519Verifier::from_hex("00").is_err());
        assert!(Ed25519Verifier::from_hex(&"zz".repeat(32)).is_err());
    }

    /// Манифест, подписанный тестовым ключом (сгенерирован отдельно, к
    /// настоящим релизам отношения не имеет).
    #[test]
    fn signed_manifest_fixture() {
        use crate::manifest::{split_signed, tests::FIXTURE, tests::FIXTURE_PK};
        let k = Ed25519Verifier::from_hex(FIXTURE_PK).unwrap();
        let (payload, signature) = split_signed(FIXTURE.as_bytes()).unwrap();
        assert!(k.verify(payload, &signature));
        let tampered = FIXTURE.replace("size = 3", "size = 4");
        let (payload, signature) = split_signed(tampered.as_bytes()).unwrap();
        assert!(!k.verify(payload, &signature));
    }
}
