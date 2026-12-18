use std::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    aead::{Aead, KeyInit, OsRng, Payload},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::{CoreError, Result};
use crate::model::NoteMetadata;

pub const ENVELOPE_MAGIC_VAULT: [u8; 4] = *b"SNV1";
pub const ENVELOPE_MAGIC_LOCKED: [u8; 4] = *b"SNL1";

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SecretKeyBytes(pub [u8; 32]);

impl SecretKeyBytes {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SecretKeyBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKeyBytes([REDACTED])")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedBlob {
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultEnvelope {
    pub magic: [u8; 4],
    pub version: u8,
    pub id: Uuid,
    pub payload: EncryptedBlob,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedNoteEnvelope {
    pub magic: [u8; 4],
    pub version: u8,
    pub header: NoteMetadata,
    pub salt: [u8; 16],
    pub verifier: [u8; 32],
    pub payload: EncryptedBlob,
}

pub fn generate_salt() -> [u8; 16] {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    salt
}

pub fn generate_random_secret_32() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

/// Derives a 256-bit key using Argon2id (OWASP recommended baseline: 19 MiB, 2 iterations, p=1).
pub fn derive_key(password: &[u8], salt: &[u8; 16]) -> Result<SecretKeyBytes> {
    let params = Params::new(19_456, 2, 1, Some(32))
        .map_err(|e| CoreError::Crypto(format!("Argon2 params error: {e}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; 32];
    argon2
        .hash_password_into(password, salt, &mut out)
        .map_err(|e| CoreError::Crypto(format!("Argon2 derivation failed: {e}")))?;
    Ok(SecretKeyBytes(out))
}

pub fn compute_verifier(key: &SecretKeyBytes) -> [u8; 32] {
    *blake3::keyed_hash(key.as_bytes(), b"shardnote-key-verifier-v1").as_bytes()
}

pub fn verify_key(key: &SecretKeyBytes, expected: &[u8; 32]) -> bool {
    let actual = compute_verifier(key);
    let mut diff = 0u8;
    for (a, b) in actual.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub fn encrypt(key: &SecretKeyBytes, plaintext: &[u8], aad: &[u8]) -> Result<EncryptedBlob> {
    let cipher = XChaCha20Poly1305::new(key.as_bytes().into());
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|e| CoreError::Crypto(format!("Encryption failed: {e}")))?;
    Ok(EncryptedBlob { nonce, ciphertext })
}

pub fn decrypt(
    key: &SecretKeyBytes,
    blob: &EncryptedBlob,
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let cipher = XChaCha20Poly1305::new(key.as_bytes().into());
    let plaintext = cipher
        .decrypt(
            XNonce::from_slice(&blob.nonce),
            Payload {
                msg: &blob.ciphertext,
                aad,
            },
        )
        .map_err(|_| CoreError::InvalidPassword)?;
    Ok(Zeroizing::new(plaintext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_encrypt_decrypt_and_aad_check() {
        let salt = generate_salt();
        let key = derive_key(b"correct horse battery staple", &salt).unwrap();
        let verifier = compute_verifier(&key);
        assert!(verify_key(&key, &verifier));

        let wrong_key = derive_key(b"wrong password", &salt).unwrap();
        assert!(!verify_key(&wrong_key, &verifier));

        let aad = b"note-uuid-123";
        let secret_msg = b"Private ShardNote payload";
        let blob = encrypt(&key, secret_msg, aad).unwrap();

        let decrypted = decrypt(&key, &blob, aad).unwrap();
        assert_eq!(&*decrypted, secret_msg);

        assert!(decrypt(&wrong_key, &blob, aad).is_err());
        assert!(decrypt(&key, &blob, b"tampered-aad").is_err());
    }
}
