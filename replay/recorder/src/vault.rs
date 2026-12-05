use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};

const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum VaultError {
    #[error("the token key must be 64 hex characters")]
    InvalidKey,
    #[error("a stored token could not be opened with this key")]
    Unreadable,
}

pub struct Vault {
    cipher: Aes256Gcm,
}

impl Vault {
    pub fn from_hex(key: &str) -> Result<Vault, VaultError> {
        let key = key.trim();
        if key.len() != KEY_BYTES * 2 || !key.is_ascii() {
            return Err(VaultError::InvalidKey);
        }
        let mut bytes = [0u8; KEY_BYTES];
        for (byte, pair) in bytes.iter_mut().zip(key.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).map_err(|_| VaultError::InvalidKey)?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| VaultError::InvalidKey)?;
        }
        Ok(Vault {
            cipher: Aes256Gcm::new(&bytes.into()),
        })
    }

    pub fn seal(&self, secret: &str) -> Result<Vec<u8>, VaultError> {
        let nonce: [u8; NONCE_BYTES] = rand::random();
        let sealed = self
            .cipher
            .encrypt(&Nonce::from(nonce), secret.as_bytes())
            .map_err(|_| VaultError::Unreadable)?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    pub fn open(&self, sealed: &[u8]) -> Result<String, VaultError> {
        let (nonce, sealed) = sealed
            .split_first_chunk::<NONCE_BYTES>()
            .ok_or(VaultError::Unreadable)?;
        let secret = self
            .cipher
            .decrypt(&Nonce::from(*nonce), sealed)
            .map_err(|_| VaultError::Unreadable)?;
        String::from_utf8(secret).map_err(|_| VaultError::Unreadable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const OTHER_KEY: &str = "ff0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    #[test]
    fn a_sealed_token_opens_only_with_its_key_and_untouched() {
        let vault = Vault::from_hex(KEY).unwrap();
        let sealed = vault.seal("refresh-token").unwrap();
        assert_ne!(sealed, vault.seal("refresh-token").unwrap());
        assert_eq!(vault.open(&sealed).as_deref(), Ok("refresh-token"));

        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(vault.open(&tampered), Err(VaultError::Unreadable));
        let other = Vault::from_hex(OTHER_KEY).unwrap();
        assert_eq!(other.open(&sealed), Err(VaultError::Unreadable));
        assert_eq!(vault.open(&[1, 2, 3]), Err(VaultError::Unreadable));
    }

    #[test]
    fn keys_must_be_32_bytes_of_hex() {
        assert!(Vault::from_hex("abc").is_err());
        assert!(Vault::from_hex(&"zz".repeat(32)).is_err());
    }
}
