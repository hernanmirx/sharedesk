use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sharedesk_proto::DeviceId;

const KEY_FILE: &str = "recents.key";
const STORE_FILE: &str = "recents.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentConnection {
    pub target_id: DeviceId,
    pub alias: String,
    pub password: String,
    pub last_used_unix: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct EncryptedBlob {
    version: u32,
    nonce_b64: String,
    data_b64: String,
}

#[derive(Clone)]
pub struct RecentsStore {
    store_path: PathBuf,
    key: [u8; 32],
}

impl RecentsStore {
    pub fn open(config_dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(config_dir);
        let key_path = config_dir.join(KEY_FILE);
        let store_path = config_dir.join(STORE_FILE);
        let key = Self::load_or_create_key(&key_path);
        Self { store_path, key }
    }

    fn load_or_create_key(path: &Path) -> [u8; 32] {
        if let Ok(raw) = std::fs::read(path) {
            if let Ok(key) = <[u8; 32]>::try_from(raw.as_slice()) {
                return key;
            }
        }
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        if let Err(err) = Self::write_private(path, &key) {
            tracing::warn!(path = %path.display(), "failed to persist recents key: {err}");
        }
        key
    }

    fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
        std::fs::write(path, data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    pub fn load(&self) -> Vec<RecentConnection> {
        let Ok(text) = std::fs::read_to_string(&self.store_path) else {
            return Vec::new();
        };
        let Ok(blob) = serde_json::from_str::<EncryptedBlob>(&text) else {
            tracing::warn!(path = %self.store_path.display(), "ignoring unreadable recents store");
            return Vec::new();
        };
        if blob.version != 1 {
            return Vec::new();
        }
        let Ok(nonce_raw) = B64.decode(&blob.nonce_b64) else {
            return Vec::new();
        };
        if nonce_raw.len() != 12 {
            return Vec::new();
        }
        let Ok(ciphertext) = B64.decode(&blob.data_b64) else {
            return Vec::new();
        };
        let Ok(cipher) = Aes256Gcm::new_from_slice(&self.key) else {
            return Vec::new();
        };
        let nonce = Nonce::from_slice(&nonce_raw);
        let Ok(plaintext) = cipher.decrypt(nonce, ciphertext.as_ref()) else {
            tracing::warn!("failed to decrypt recents store (identity/key changed?)");
            return Vec::new();
        };
        let Ok(mut recents) = serde_json::from_slice::<Vec<RecentConnection>>(&plaintext) else {
            return Vec::new();
        };
        recents.sort_by(|a, b| b.last_used_unix.cmp(&a.last_used_unix));
        recents
    }

    pub fn save(&self, recents: &[RecentConnection]) {
        let Ok(plaintext) = serde_json::to_vec(recents) else {
            return;
        };
        let Ok(cipher) = Aes256Gcm::new_from_slice(&self.key) else {
            return;
        };
        let mut nonce_raw = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_raw);
        let nonce = Nonce::from_slice(&nonce_raw);
        let Ok(ciphertext) = cipher.encrypt(nonce, plaintext.as_ref()) else {
            tracing::warn!("failed to encrypt recents store");
            return;
        };
        let blob = EncryptedBlob {
            version: 1,
            nonce_b64: B64.encode(nonce_raw),
            data_b64: B64.encode(ciphertext),
        };
        let Ok(json) = serde_json::to_string_pretty(&blob) else {
            return;
        };
        if let Err(err) = Self::write_private(&self.store_path, json.as_bytes()) {
            tracing::warn!(path = %self.store_path.display(), "failed to save recents store: {err}");
        }
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recents_roundtrip_is_encrypted() {
        let dir = std::env::temp_dir().join(format!("sharedesk-recents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = RecentsStore::open(&dir);
        let entry = RecentConnection {
            target_id: DeviceId::new(123_456_789).unwrap(),
            alias: "PC".into(),
            password: "secret".into(),
            last_used_unix: 42,
        };
        store.save(std::slice::from_ref(&entry));
        let raw = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap();
        assert!(!raw.contains("secret"));
        let loaded = store.load();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].password, "secret");
        let reopened = RecentsStore::open(&dir);
        assert_eq!(reopened.load()[0].password, "secret");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
