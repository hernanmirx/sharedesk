use std::fmt;
use std::path::Path;
use std::str::FromStr;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Minimum and maximum values for a 9-digit ShareDesk device ID (100 000 000 ..= 999 999 999).
pub const DEVICE_ID_MIN: u32 = 100_000_000;
pub const DEVICE_ID_MAX: u32 = 999_999_999;

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("invalid device id '{0}': expected 9 digits (e.g. 482 910 374)")]
    InvalidDeviceId(String),
    #[error("invalid cryptographic key: {0}")]
    InvalidKey(String),
    #[error("signature verification failed")]
    InvalidSignature,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Unique 9-digit numeric identifier for a ShareDesk host/client (TeamViewer / RustDesk style).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeviceId(u32);

impl DeviceId {
    pub fn new(raw: u32) -> Result<Self, IdentityError> {
        if (DEVICE_ID_MIN..=DEVICE_ID_MAX).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(IdentityError::InvalidDeviceId(raw.to_string()))
        }
    }

    /// Deterministically derive a 9-digit ID from an Ed25519 public key.
    pub fn from_public_key(public_key: &[u8; 32]) -> Self {
        let digest = Sha256::digest(public_key);
        let n = u64::from_be_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
        let range = (DEVICE_ID_MAX - DEVICE_ID_MIN + 1) as u64;
        let id = DEVICE_ID_MIN + (n % range) as u32;
        Self(id)
    }

    pub fn raw(self) -> u32 {
        self.0
    }

    /// Format as spaced triplet string: `482 910 374`.
    pub fn formatted(self) -> String {
        let a = self.0 / 1_000_000;
        let b = (self.0 / 1_000) % 1_000;
        let c = self.0 % 1_000;
        format!("{a:03} {b:03} {c:03}")
    }

    /// Compact 9-digit string without spaces: `482910374`.
    pub fn compact(self) -> String {
        format!("{:09}", self.0)
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.formatted())
    }
}

impl FromStr for DeviceId {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() != 9 {
            return Err(IdentityError::InvalidDeviceId(s.to_string()));
        }
        let parsed = digits
            .parse::<u32>()
            .map_err(|_| IdentityError::InvalidDeviceId(s.to_string()))?;
        Self::new(parsed)
    }
}

/// Persistent Ed25519 identity stored on disk for a ShareDesk node.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredIdentity {
    device_id: DeviceId,
    secret_key_b64: String,
    unattended_password_hash: Option<String>,
}

#[derive(Clone)]
pub struct DeviceIdentity {
    device_id: DeviceId,
    signing_key: SigningKey,
    pub unattended_password_hash: Option<String>,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .field("public_key_b64", &self.public_key_b64())
            .finish()
    }
}

impl DeviceIdentity {
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        let pub_bytes = signing_key.verifying_key().to_bytes();
        let device_id = DeviceId::from_public_key(&pub_bytes);
        Self {
            device_id,
            signing_key,
            unattended_password_hash: None,
        }
    }

    pub fn load_or_create(path: &Path) -> Result<Self, IdentityError> {
        if path.exists() {
            let content = std::fs::read_to_string(path)?;
            let stored: StoredIdentity = serde_json::from_str(&content)?;
            let raw = B64
                .decode(&stored.secret_key_b64)
                .map_err(|e| IdentityError::InvalidKey(e.to_string()))?;
            let key_bytes: [u8; 32] = raw
                .try_into()
                .map_err(|_| IdentityError::InvalidKey("expected 32-byte Ed25519 key".into()))?;
            let signing_key = SigningKey::from_bytes(&key_bytes);
            Ok(Self {
                device_id: stored.device_id,
                signing_key,
                unattended_password_hash: stored.unattended_password_hash,
            })
        } else {
            let identity = Self::generate();
            identity.save(path)?;
            Ok(identity)
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), IdentityError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stored = StoredIdentity {
            device_id: self.device_id,
            secret_key_b64: B64.encode(self.signing_key.to_bytes()),
            unattended_password_hash: self.unattended_password_hash.clone(),
        };
        let json = serde_json::to_string_pretty(&stored)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn public_key_b64(&self) -> String {
        B64.encode(self.signing_key.verifying_key().to_bytes())
    }

    pub fn sign_challenge(&self, nonce_b64: &str) -> String {
        let sig: Signature = self.signing_key.sign(nonce_b64.as_bytes());
        B64.encode(sig.to_bytes())
    }
}

/// Verify an Ed25519 challenge signature sent by a connecting device.
pub fn verify_device_signature(
    public_key_b64: &str,
    nonce_b64: &str,
    signature_b64: &str,
) -> Result<DeviceId, IdentityError> {
    let pk_raw = B64
        .decode(public_key_b64)
        .map_err(|e| IdentityError::InvalidKey(e.to_string()))?;
    let pk_bytes: [u8; 32] = pk_raw
        .try_into()
        .map_err(|_| IdentityError::InvalidKey("expected 32-byte public key".into()))?;
    let verifying_key = VerifyingKey::from_bytes(&pk_bytes)
        .map_err(|e| IdentityError::InvalidKey(e.to_string()))?;

    let sig_raw = B64
        .decode(signature_b64)
        .map_err(|e| IdentityError::InvalidKey(e.to_string()))?;
    let sig_bytes: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| IdentityError::InvalidKey("expected 64-byte signature".into()))?;
    let signature = Signature::from_bytes(&sig_bytes);

    verifying_key
        .verify(nonce_b64.as_bytes(), &signature)
        .map_err(|_| IdentityError::InvalidSignature)?;

    Ok(DeviceId::from_public_key(&pk_bytes))
}

/// Generate a human-readable 6-character one-time access password (omitting ambiguous chars 0/O/1/I).
pub fn generate_temporary_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = OsRng;
    (0..6)
        .map(|_| {
            let idx = rng.gen_range(0..ALPHABET.len());
            ALPHABET[idx] as char
        })
        .collect()
}

/// Hash a host unattended password locally with SHA-256 + static domain separator.
pub fn hash_access_secret(secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sharedesk-access-v1:");
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_formatting_and_parsing() {
        let id = DeviceId::new(482_910_374).unwrap();
        assert_eq!(id.formatted(), "482 910 374");
        assert_eq!(id.compact(), "482910374");
        assert_eq!(DeviceId::from_str("482 910 374").unwrap(), id);
        assert_eq!(DeviceId::from_str("482-910-374").unwrap(), id);
        assert_eq!(DeviceId::from_str("482910374").unwrap(), id);
        assert!(DeviceId::from_str("12345").is_err());
        assert!(DeviceId::new(99_999_999).is_err());
    }

    #[test]
    fn identity_challenge_roundtrip() {
        let identity = DeviceIdentity::generate();
        let nonce = "dGVzdC1ub25jZS0xMjM0NTY=";
        let sig = identity.sign_challenge(nonce);
        let verified_id =
            verify_device_signature(&identity.public_key_b64(), nonce, &sig).unwrap();
        assert_eq!(verified_id, identity.device_id());
        assert!(verify_device_signature(&identity.public_key_b64(), "wrong", &sig).is_err());
    }
}

