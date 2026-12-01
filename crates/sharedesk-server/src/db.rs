use std::path::Path;
use std::sync::{Arc, Mutex};

use argon2::password_hash::SaltString;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use chrono::{DateTime, Utc};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use sharedesk_proto::{AccountProfile, DeviceId, DeviceRecord, PlatformOs};

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("email already registered")]
    EmailExists,
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("unauthorized")]
    Unauthorized,
    #[error("device id conflict with different public key")]
    DeviceKeyMismatch,
    #[error("internal crypto error: {0}")]
    Crypto(String),
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let conn = Connection::open(path)?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<(), DbError> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS users (
                id TEXT PRIMARY KEY,
                email TEXT NOT NULL UNIQUE COLLATE NOCASE,
                display_name TEXT NOT NULL,
                password_hash TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS auth_tokens (
                token_hash TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS devices (
                device_id INTEGER PRIMARY KEY,
                public_key_b64 TEXT NOT NULL UNIQUE,
                owner_user_id TEXT,
                alias TEXT NOT NULL,
                os TEXT NOT NULL,
                last_seen TEXT,
                FOREIGN KEY (owner_user_id) REFERENCES users(id) ON DELETE SET NULL
            );
            ",
        )?;
        Ok(())
    }

    pub fn register_account(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
    ) -> Result<(String, AccountProfile), DbError> {
        let email_norm = email.trim().to_lowercase();
        let salt = SaltString::generate(&mut OsRng);
        let password_hash = Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| DbError::Crypto(e.to_string()))?
            .to_string();

        let user_id = Uuid::new_v4();
        let now = Utc::now();

        let conn = self.conn.lock().unwrap();
        let res = conn.execute(
            "INSERT INTO users (id, email, display_name, password_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                user_id.to_string(),
                email_norm,
                display_name.trim(),
                password_hash,
                now.to_rfc3339()
            ],
        );
        if let Err(rusqlite::Error::SqliteFailure(err, _)) = res {
            if err.extended_code == 2067 || err.extended_code == 1555 {
                return Err(DbError::EmailExists);
            }
            return Err(DbError::Sql(rusqlite::Error::SqliteFailure(err, None)));
        } else {
            res?;
        }

        let token = Self::issue_token_locked(&conn, user_id)?;
        let profile = AccountProfile {
            user_id,
            email: email_norm,
            display_name: display_name.trim().to_string(),
            created_at: now,
        };
        Ok((token, profile))
    }

    pub fn login(&self, email: &str, password: &str) -> Result<(String, AccountProfile), DbError> {
        let email_norm = email.trim().to_lowercase();
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, String, String, String, String)> = conn
            .query_row(
                "SELECT id, email, display_name, password_hash, created_at FROM users WHERE email = ?1",
                params![email_norm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        let (id_str, email_db, display_name, hash_str, created_str) =
            row.ok_or(DbError::InvalidCredentials)?;

        let parsed_hash = PasswordHash::new(&hash_str)
            .map_err(|e| DbError::Crypto(e.to_string()))?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed_hash)
            .map_err(|_| DbError::InvalidCredentials)?;

        let user_id = Uuid::parse_str(&id_str).map_err(|e| DbError::Crypto(e.to_string()))?;
        let created_at = DateTime::parse_from_rfc3339(&created_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        let token = Self::issue_token_locked(&conn, user_id)?;
        Ok((
            token,
            AccountProfile {
                user_id,
                email: email_db,
                display_name,
                created_at,
            },
        ))
    }

    pub fn authenticate_token(&self, token: &str) -> Result<AccountProfile, DbError> {
        let token_hash = hash_token(token);
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, String, String, String)> = conn
            .query_row(
                "SELECT u.id, u.email, u.display_name, u.created_at
                 FROM auth_tokens t
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token_hash = ?1",
                params![token_hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;

        let (id_str, email, display_name, created_str) = row.ok_or(DbError::Unauthorized)?;
        let user_id = Uuid::parse_str(&id_str).map_err(|e| DbError::Crypto(e.to_string()))?;
        let created_at = DateTime::parse_from_rfc3339(&created_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        Ok(AccountProfile {
            user_id,
            email,
            display_name,
            created_at,
        })
    }

    /// Upsert a verified device on WebSocket registration; rejects public-key spoofing.
    pub fn upsert_verified_device(
        &self,
        device_id: DeviceId,
        public_key_b64: &str,
        hostname: &str,
        os: PlatformOs,
        owner_user_id: Option<Uuid>,
    ) -> Result<(), DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let existing_pk: Option<String> = conn
            .query_row(
                "SELECT public_key_b64 FROM devices WHERE device_id = ?1",
                params![device_id.raw()],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(pk) = existing_pk {
            if pk != public_key_b64 {
                return Err(DbError::DeviceKeyMismatch);
            }
            if let Some(uid) = owner_user_id {
                conn.execute(
                    "UPDATE devices SET last_seen = ?1, os = ?2, owner_user_id = COALESCE(owner_user_id, ?3)
                     WHERE device_id = ?4",
                    params![now, os.as_str(), uid.to_string(), device_id.raw()],
                )?;
            } else {
                conn.execute(
                    "UPDATE devices SET last_seen = ?1, os = ?2 WHERE device_id = ?3",
                    params![now, os.as_str(), device_id.raw()],
                )?;
            }
        } else {
            conn.execute(
                "INSERT INTO devices (device_id, public_key_b64, owner_user_id, alias, os, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    device_id.raw(),
                    public_key_b64,
                    owner_user_id.map(|u| u.to_string()),
                    hostname,
                    os.as_str(),
                    now
                ],
            )?;
        }
        Ok(())
    }

    pub fn bind_device(
        &self,
        user_id: Uuid,
        device_id: DeviceId,
        public_key_b64: &str,
        alias: &str,
        os: PlatformOs,
    ) -> Result<(), DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let existing_pk: Option<String> = conn
            .query_row(
                "SELECT public_key_b64 FROM devices WHERE device_id = ?1",
                params![device_id.raw()],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(pk) = existing_pk {
            if pk != public_key_b64 {
                return Err(DbError::DeviceKeyMismatch);
            }
            conn.execute(
                "UPDATE devices SET owner_user_id = ?1, alias = ?2, os = ?3, last_seen = ?4
                 WHERE device_id = ?5",
                params![
                    user_id.to_string(),
                    alias.trim(),
                    os.as_str(),
                    now,
                    device_id.raw()
                ],
            )?;
        } else {
            conn.execute(
                "INSERT INTO devices (device_id, public_key_b64, owner_user_id, alias, os, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    device_id.raw(),
                    public_key_b64,
                    user_id.to_string(),
                    alias.trim(),
                    os.as_str(),
                    now
                ],
            )?;
        }
        Ok(())
    }

    pub fn unbind_device(&self, user_id: Uuid, device_id: DeviceId) -> Result<(), DbError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE devices SET owner_user_id = NULL WHERE device_id = ?1 AND owner_user_id = ?2",
            params![device_id.raw(), user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn list_user_devices(&self, user_id: Uuid) -> Result<Vec<DeviceRecord>, DbError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT device_id, alias, os, last_seen FROM devices
             WHERE owner_user_id = ?1 ORDER BY alias ASC",
        )?;
        let rows = stmt.query_map(params![user_id.to_string()], |r| {
            let raw_id: u32 = r.get(0)?;
            let alias: String = r.get(1)?;
            let os_str: String = r.get(2)?;
            let last_seen_str: Option<String> = r.get(3)?;
            Ok((raw_id, alias, os_str, last_seen_str))
        })?;

        let mut list = Vec::new();
        for row in rows {
            let (raw_id, alias, os_str, last_seen_str) = row?;
            if let Ok(device_id) = DeviceId::new(raw_id) {
                let os = match os_str.as_str() {
                    "Linux" => PlatformOs::Linux,
                    "Windows" => PlatformOs::Windows,
                    "macOS" => PlatformOs::MacOs,
                    _ => PlatformOs::Other,
                };
                let last_seen = last_seen_str.and_then(|s| {
                    DateTime::parse_from_rfc3339(&s)
                        .ok()
                        .map(|d| d.with_timezone(&Utc))
                });
                list.push(DeviceRecord {
                    device_id,
                    alias,
                    os,
                    online: false, // Filled by live presence map
                    last_seen,
                });
            }
        }
        Ok(list)
    }

    fn issue_token_locked(conn: &Connection, user_id: Uuid) -> Result<String, DbError> {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let token = hex::encode(raw);
        let token_hash = hash_token(&token);
        conn.execute(
            "INSERT INTO auth_tokens (token_hash, user_id, created_at) VALUES (?1, ?2, ?3)",
            params![token_hash, user_id.to_string(), Utc::now().to_rfc3339()],
        )?;
        Ok(token)
    }
}

fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sharedesk-token-v1:");
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

