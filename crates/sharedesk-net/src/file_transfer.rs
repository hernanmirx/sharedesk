use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use directories::UserDirs;
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use uuid::Uuid;
use webrtc::data_channel::RTCDataChannel;

use sharedesk_proto::{FileTransferMessage, FILE_CHUNK_BYTES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Sending,
    Receiving,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStatus {
    InProgress,
    Completed {
        saved_path: Option<String>,
        verified: bool,
    },
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TransferRecord {
    pub transfer_id: Uuid,
    pub file_name: String,
    pub direction: TransferDirection,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub status: TransferStatus,
}

struct IncomingFile {
    file_name: String,
    part_path: PathBuf,
    final_path: PathBuf,
    file: File,
    hasher: Sha256,
    expected_sha256: String,
    bytes_done: u64,
    total_bytes: u64,
}

pub struct FileTransferState {
    pub download_dir: PathBuf,
    incoming: HashMap<Uuid, IncomingFile>,
    pub records: Vec<TransferRecord>,
}

impl FileTransferState {
    pub fn new(download_dir: Option<PathBuf>) -> Self {
        let dir = download_dir.unwrap_or_else(default_download_dir);
        Self {
            download_dir: dir,
            incoming: HashMap::new(),
            records: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> Vec<TransferRecord> {
        self.records.clone()
    }

    fn upsert_record(&mut self, rec: TransferRecord) {
        if let Some(existing) = self
            .records
            .iter_mut()
            .find(|r| r.transfer_id == rec.transfer_id)
        {
            *existing = rec;
        } else {
            self.records.push(rec);
        }
    }
}

pub fn default_download_dir() -> PathBuf {
    if let Some(user_dirs) = UserDirs::new() {
        if let Some(dl) = user_dirs.download_dir() {
            return dl.join("ShareDesk");
        }
    }
    PathBuf::from("ShareDesk-Downloads")
}

/// Strictly sanitize a peer-supplied filename to prevent path traversal (`../`, absolute paths).
pub fn sanitize_file_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("received_file");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || c == '/' || c == '\\' || c == ':' {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "received_file".into()
    } else {
        cleaned
    }
}

fn unique_dest_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(file_name)
        .extension()
        .and_then(|s| s.to_str());
    for n in 1..10_000 {
        let next_name = match ext {
            Some(e) => format!("{stem}_{n}.{e}"),
            None => format!("{stem}_{n}"),
        };
        let p = dir.join(next_name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{}_{}", Uuid::new_v4(), file_name))
}

/// Stream a local file over the dedicated `sharedesk-files` WebRTC DataChannel with SHA-256 verification.
pub async fn send_file_over_dc(
    dc: Arc<RTCDataChannel>,
    state: Arc<Mutex<FileTransferState>>,
    path: PathBuf,
) -> Result<Uuid> {
    if !path.is_file() {
        bail!("file does not exist: {}", path.display());
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(sanitize_file_name)
        .unwrap_or_else(|| "file.bin".into());

    let metadata = fs::metadata(&path).with_context(|| format!("stat {}", path.display()))?;
    let total_bytes = metadata.len();

    // Pre-compute SHA-256 in a blocking task so we never stall Tokio reactor
    let hash_path = path.clone();
    let sha256_hex = tokio::task::spawn_blocking(move || -> Result<String> {
        let mut f = File::open(&hash_path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hex::encode(hasher.finalize()))
    })
    .await??;

    let transfer_id = Uuid::new_v4();
    {
        let mut st = state.lock().unwrap();
        st.upsert_record(TransferRecord {
            transfer_id,
            file_name: file_name.clone(),
            direction: TransferDirection::Sending,
            bytes_done: 0,
            total_bytes,
            status: TransferStatus::InProgress,
        });
    }

    let offer = FileTransferMessage::Offer {
        transfer_id,
        file_name: file_name.clone(),
        total_bytes,
        sha256_hex,
    };
    dc.send(&Bytes::from(offer.to_bytes()?)).await?;

    let mut file = File::open(&path)?;
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut offset = 0u64;

    loop {
        // Gentle backpressure so huge transfers stay smooth over SCTP
        while dc.buffered_amount().await > 512 * 1024 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = FileTransferMessage::Chunk {
            transfer_id,
            offset,
            data: buf[..n].to_vec(),
        };
        dc.send(&Bytes::from(chunk.to_bytes()?)).await?;
        offset += n as u64;

        if let Ok(mut st) = state.lock() {
            if let Some(rec) = st
                .records
                .iter_mut()
                .find(|r| r.transfer_id == transfer_id)
            {
                rec.bytes_done = offset;
            }
        }
    }

    let complete = FileTransferMessage::Complete { transfer_id };
    dc.send(&Bytes::from(complete.to_bytes()?)).await?;
    info!(%transfer_id, %file_name, total_bytes, "file transfer sent, awaiting peer SHA-256 ack");
    Ok(transfer_id)
}

/// Process an incoming message received on the `sharedesk-files` DataChannel.
pub async fn handle_incoming_file_msg(
    dc: Arc<RTCDataChannel>,
    state: Arc<Mutex<FileTransferState>>,
    raw: &[u8],
) {
    let Ok(msg) = FileTransferMessage::from_bytes(raw) else {
        warn!("failed to decode FileTransferMessage");
        return;
    };

    match msg {
        FileTransferMessage::Offer {
            transfer_id,
            file_name,
            total_bytes,
            sha256_hex,
        } => {
            let safe_name = sanitize_file_name(&file_name);
            let setup_res = {
                let mut st = state.lock().unwrap();
                let dir = st.download_dir.clone();
                fs::create_dir_all(&dir).and_then(|_| {
                    let final_path = unique_dest_path(&dir, &safe_name);
                    let part_path = dir.join(format!(".{}.{}.part", transfer_id, safe_name));
                    let file = File::create(&part_path)?;
                    st.incoming.insert(
                        transfer_id,
                        IncomingFile {
                            file_name: safe_name.clone(),
                            part_path,
                            final_path,
                            file,
                            hasher: Sha256::new(),
                            expected_sha256: sha256_hex,
                            bytes_done: 0,
                            total_bytes,
                        },
                    );
                    st.upsert_record(TransferRecord {
                        transfer_id,
                        file_name: safe_name.clone(),
                        direction: TransferDirection::Receiving,
                        bytes_done: 0,
                        total_bytes,
                        status: TransferStatus::InProgress,
                    });
                    Ok(())
                })
            };

            if let Err(err) = setup_res {
                let err_msg = FileTransferMessage::Error {
                    transfer_id,
                    message: format!("cannot create destination file: {err}"),
                };
                if let Ok(bytes) = err_msg.to_bytes() {
                    let _ = dc.send(&Bytes::from(bytes)).await;
                }
            }
        }

        FileTransferMessage::Chunk {
            transfer_id,
            offset: _,
            data,
        } => {
            let write_err = {
                let mut st = state.lock().unwrap();
                if let Some(inc) = st.incoming.get_mut(&transfer_id) {
                    match inc.file.write_all(&data) {
                        Ok(()) => {
                            inc.hasher.update(&data);
                            inc.bytes_done += data.len() as u64;
                            let done = inc.bytes_done;
                            if let Some(rec) = st
                                .records
                                .iter_mut()
                                .find(|r| r.transfer_id == transfer_id)
                            {
                                rec.bytes_done = done;
                            }
                            None
                        }
                        Err(err) => Some(err.to_string()),
                    }
                } else {
                    Some("unknown transfer_id".into())
                }
            };

            if let Some(message) = write_err {
                let err_msg = FileTransferMessage::Error {
                    transfer_id,
                    message,
                };
                if let Ok(bytes) = err_msg.to_bytes() {
                    let _ = dc.send(&Bytes::from(bytes)).await;
                }
            }
        }

        FileTransferMessage::Complete { transfer_id } => {
            let reply = {
                let mut st = state.lock().unwrap();
                if let Some(mut inc) = st.incoming.remove(&transfer_id) {
                    let _ = inc.file.flush();
                    drop(inc.file);
                    let actual_hash = hex::encode(inc.hasher.finalize());
                    let verified = actual_hash.eq_ignore_ascii_case(&inc.expected_sha256);

                    if verified {
                        match fs::rename(&inc.part_path, &inc.final_path) {
                            Ok(()) => {
                                let saved = inc.final_path.display().to_string();
                                info!(%transfer_id, saved_path = %saved, "file received and SHA-256 verified");
                                st.upsert_record(TransferRecord {
                                    transfer_id,
                                    file_name: inc.file_name,
                                    direction: TransferDirection::Receiving,
                                    bytes_done: inc.bytes_done,
                                    total_bytes: inc.total_bytes,
                                    status: TransferStatus::Completed {
                                        saved_path: Some(saved.clone()),
                                        verified: true,
                                    },
                                });
                                FileTransferMessage::Ack {
                                    transfer_id,
                                    saved_path: saved,
                                    verified: true,
                                }
                            }
                            Err(err) => {
                                let _ = fs::remove_file(&inc.part_path);
                                FileTransferMessage::Error {
                                    transfer_id,
                                    message: format!("rename failed: {err}"),
                                }
                            }
                        }
                    } else {
                        let _ = fs::remove_file(&inc.part_path);
                        let msg = format!(
                            "SHA-256 mismatch (expected {}, got {})",
                            inc.expected_sha256, actual_hash
                        );
                        st.upsert_record(TransferRecord {
                            transfer_id,
                            file_name: inc.file_name,
                            direction: TransferDirection::Receiving,
                            bytes_done: inc.bytes_done,
                            total_bytes: inc.total_bytes,
                            status: TransferStatus::Failed(msg.clone()),
                        });
                        FileTransferMessage::Error {
                            transfer_id,
                            message: msg,
                        }
                    }
                } else {
                    FileTransferMessage::Error {
                        transfer_id,
                        message: "transfer not found".into(),
                    }
                }
            };

            if let Ok(bytes) = reply.to_bytes() {
                let _ = dc.send(&Bytes::from(bytes)).await;
            }
        }

        FileTransferMessage::Ack {
            transfer_id,
            saved_path,
            verified,
        } => {
            if let Ok(mut st) = state.lock() {
                if let Some(rec) = st
                    .records
                    .iter_mut()
                    .find(|r| r.transfer_id == transfer_id)
                {
                    rec.bytes_done = rec.total_bytes;
                    rec.status = TransferStatus::Completed {
                        saved_path: Some(saved_path),
                        verified,
                    };
                }
            }
        }

        FileTransferMessage::Error {
            transfer_id,
            message,
        } => {
            warn!(%transfer_id, %message, "file transfer error from peer");
            if let Ok(mut st) = state.lock() {
                st.incoming.remove(&transfer_id);
                if let Some(rec) = st
                    .records
                    .iter_mut()
                    .find(|r| r.transfer_id == transfer_id)
                {
                    rec.status = TransferStatus::Failed(message);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_path_traversal_filenames() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("/tmp/hello world.txt"), "hello world.txt");
        assert_eq!(sanitize_file_name(".."), "received_file");
    }
}

