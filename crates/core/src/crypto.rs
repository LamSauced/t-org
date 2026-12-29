//! Password hashing, opaque tokens, and at-rest encryption of secrets.

use std::path::Path;
use std::sync::OnceLock;

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{Error, Result};

// ---------------------------------------------------------------- passwords

pub const MIN_PASSWORD_LEN: usize = 8;
const MAX_PASSWORD_LEN: usize = 1024;

pub fn validate_password(pw: &str) -> Result<()> {
    let n = pw.chars().count();
    if n < MIN_PASSWORD_LEN {
        return Err(Error::invalid(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if pw.len() > MAX_PASSWORD_LEN {
        return Err(Error::invalid("password is too long"));
    }
    Ok(())
}

/// Hash a password with Argon2id (CPU-heavy: runs on the blocking pool).
pub async fn hash_password(pw: String) -> Result<String> {
    let pw = Zeroizing::new(pw);
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(pw.as_bytes())
            .map(|h| h.to_string())
            .map_err(|e| Error::Internal(anyhow::anyhow!("password hashing failed: {e}")))
    })
    .await
    .map_err(|e| Error::Internal(e.into()))?
}

/// Verify a password. With `hash == None` a dummy hash is checked so that
/// unknown usernames take the same time as wrong passwords.
pub async fn verify_password(pw: String, hash: Option<String>) -> Result<bool> {
    let pw = Zeroizing::new(pw);
    tokio::task::spawn_blocking(move || {
        let (hash, real) = match hash {
            Some(h) => (h, true),
            None => (dummy_hash().to_owned(), false),
        };
        let parsed = PasswordHash::new(&hash)
            .map_err(|e| Error::Internal(anyhow::anyhow!("stored password hash invalid: {e}")))?;
        let ok = Argon2::default()
            .verify_password(pw.as_bytes(), &parsed)
            .is_ok();
        Ok(ok && real)
    })
    .await
    .map_err(|e| Error::Internal(e.into()))?
}

fn dummy_hash() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| {
        Argon2::default()
            .hash_password(b"t-org dummy password")
            .expect("hashing a constant cannot fail")
            .to_string()
    })
}

// ------------------------------------------------------------------ tokens

/// Generate a random opaque token like `tos_<43 chars>` (256 bits of entropy).
pub fn new_token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    format!("{prefix}_{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// Tokens are stored only as SHA-256 hashes; a DB leak doesn't leak usable tokens.
pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Generate a human-typeable random password (used by the CLI).
pub fn generate_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 20];
    rand::fill(&mut bytes);
    // 256 % 56 != 0 introduces a tiny bias; irrelevant at 20 chars (~115 bits).
    bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}

// ----------------------------------------------------------------- secrets

const SECRET_VERSION: u8 = 1;
const NONCE_LEN: usize = 24;

/// Encrypts small secrets (API keys, OAuth refresh tokens) with XChaCha20-Poly1305.
///
/// Ciphertext layout: `version(1) || nonce(24) || ciphertext+tag`. The `context`
/// string is bound as associated data, so a ciphertext copied to another row or
/// column fails to decrypt (e.g. `"provider:<id>:api_key"`).
pub struct SecretBox {
    cipher: XChaCha20Poly1305,
}

impl SecretBox {
    pub fn from_key(key: &[u8; 32]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(&(*key).into()),
        }
    }

    /// Parse a base64-encoded 32-byte key (e.g. from `T_ORG_MASTER_KEY`).
    pub fn from_base64(s: &str) -> Result<Self> {
        let bytes = Zeroizing::new(
            STANDARD
                .decode(s.trim())
                .or_else(|_| URL_SAFE_NO_PAD.decode(s.trim()))
                .map_err(|_| Error::invalid("master key is not valid base64"))?,
        );
        let key: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error::invalid("master key must be 32 bytes"))?;
        let key = Zeroizing::new(key);
        Ok(Self::from_key(&key))
    }

    /// Load the key file at `path`, creating it (mode 0600 on unix) if missing.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::from_base64(&s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut key = Zeroizing::new([0u8; 32]);
                rand::fill(&mut key[..]);
                let encoded = Zeroizing::new(STANDARD.encode(&key[..]));
                write_private_file(path, encoded.as_bytes())?;
                tracing::info!(path = %path.display(), "generated new master key; back it up");
                Ok(Self::from_key(&key))
            }
            Err(e) => Err(Error::Internal(
                anyhow::Error::new(e).context(format!("reading {}", path.display())),
            )),
        }
    }

    pub fn encrypt(&self, context: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::fill(&mut nonce);
        let ct = self
            .cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plaintext,
                    aad: context.as_bytes(),
                },
            )
            .map_err(|_| Error::Internal(anyhow::anyhow!("encryption failed")))?;
        let mut out = Vec::with_capacity(1 + NONCE_LEN + ct.len());
        out.push(SECRET_VERSION);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn decrypt(&self, context: &str, data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let bad = || {
            Error::Internal(anyhow::anyhow!(
                "secret could not be decrypted (wrong master key?)"
            ))
        };
        if data.len() < 1 + NONCE_LEN || data[0] != SECRET_VERSION {
            return Err(bad());
        }
        let nonce: [u8; NONCE_LEN] = data[1..1 + NONCE_LEN].try_into().map_err(|_| bad())?;
        self.cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &data[1 + NONCE_LEN..],
                    aad: context.as_bytes(),
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| bad())
    }

    pub fn encrypt_str(&self, context: &str, plaintext: &str) -> Result<Vec<u8>> {
        self.encrypt(context, plaintext.as_bytes())
    }

    pub fn decrypt_str(&self, context: &str, data: &[u8]) -> Result<Zeroizing<String>> {
        let bytes = self.decrypt(context, data)?;
        String::from_utf8(bytes.to_vec())
            .map(Zeroizing::new)
            .map_err(|_| Error::Internal(anyhow::anyhow!("decrypted secret is not UTF-8")))
    }
}

fn write_private_file(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::Internal(e.into()))?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).map_err(|e| {
        Error::Internal(anyhow::Error::new(e).context(format!("creating {}", path.display())))
    })?;
    f.write_all(contents)
        .map_err(|e| Error::Internal(e.into()))?;
    f.sync_all().map_err(|e| Error::Internal(e.into()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_roundtrip_and_context_binding() {
        let sb = SecretBox::from_key(&[7u8; 32]);
        let ct = sb.encrypt_str("provider:1:api_key", "sk-test").unwrap();
        assert_eq!(
            &*sb.decrypt_str("provider:1:api_key", &ct).unwrap(),
            "sk-test"
        );
        assert!(sb.decrypt("provider:2:api_key", &ct).is_err());
        let other = SecretBox::from_key(&[8u8; 32]);
        assert!(other.decrypt("provider:1:api_key", &ct).is_err());
    }

    #[test]
    fn key_file_is_created_then_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        let a = SecretBox::load_or_create(&path).unwrap();
        let ct = a.encrypt("x", b"hello").unwrap();
        let b = SecretBox::load_or_create(&path).unwrap();
        assert_eq!(&b.decrypt("x", &ct).unwrap()[..], b"hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn password_hash_verify() {
        let h = hash_password("correct horse".into()).await.unwrap();
        assert!(
            verify_password("correct horse".into(), Some(h.clone()))
                .await
                .unwrap()
        );
        assert!(
            !verify_password("wrong horse".into(), Some(h))
                .await
                .unwrap()
        );
        assert!(!verify_password("anything".into(), None).await.unwrap());
    }

    #[test]
    fn tokens_are_unique_and_prefixed() {
        let a = new_token("tos");
        assert!(a.starts_with("tos_"));
        assert_ne!(a, new_token("tos"));
        assert_eq!(hash_token(&a).len(), 32);
    }
}
