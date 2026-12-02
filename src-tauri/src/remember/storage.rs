use super::MemoryChain;
use crate::platform::atomic_file::{self, Access};
use base64::{engine::general_purpose, Engine as _};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const KEY_FILE: &str = "remember.key";
const DATA_FILE: &str = "remember.json";
const LEGACY_DATA_VERSION: u8 = 1;
const DATA_VERSION: u8 = 2;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

#[derive(Serialize, Deserialize)]
struct EncryptedFile {
    version: u8,
    nonce: String,
    ciphertext: String,
}

pub(super) struct ChainStorage {
    directory: Result<PathBuf, String>,
}

impl ChainStorage {
    pub(super) fn new(directory: Result<PathBuf, String>) -> Self {
        Self { directory }
    }

    fn directory(&self) -> Result<&Path, String> {
        self.directory.as_deref().map_err(String::clone)
    }

    pub(super) fn load(&self) -> Result<Vec<MemoryChain>, String> {
        load_chains(self.directory()?)
    }

    pub(super) fn save(&self, chains: &[MemoryChain]) -> Result<(), String> {
        persist_chains(self.directory()?, chains)
    }

    pub(super) fn clear_data(&self) -> Result<(), String> {
        remove_file_if_present(&self.directory()?.join(DATA_FILE))
    }

    pub(super) fn clear_key(&self) -> Result<(), String> {
        remove_file_if_present(&self.directory()?.join(KEY_FILE))
    }
}

fn load_chains(dir: &Path) -> Result<Vec<MemoryChain>, String> {
    let raw = match fs::read(dir.join(DATA_FILE)) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let encrypted: EncryptedFile =
        serde_json::from_slice(&raw).map_err(|error| format!("记忆链数据损坏：{error}"))?;
    match encrypted.version {
        LEGACY_DATA_VERSION => {
            // Version 1 contains the removed notebook and variable library.
            persist_chains(dir, &[])?;
            Ok(Vec::new())
        }
        DATA_VERSION => decrypt_chains(&read_key(dir)?, encrypted),
        _ => Err("记忆链数据版本暂不支持".into()),
    }
}

fn persist_chains(dir: &Path, chains: &[MemoryChain]) -> Result<(), String> {
    let key = match read_key(dir) {
        Ok(key) => key,
        Err(_) if !dir.join(KEY_FILE).exists() => {
            let mut key = [0_u8; KEY_LEN];
            OsRng.fill_bytes(&mut key);
            write_private_file(dir, KEY_FILE, &key)?;
            key
        }
        Err(error) => return Err(error),
    };
    let encrypted = encrypt_chains(&key, chains)?;
    let raw = serde_json::to_vec(&encrypted).map_err(|error| error.to_string())?;
    write_private_file(dir, DATA_FILE, &raw)
}

fn read_key(dir: &Path) -> Result<[u8; KEY_LEN], String> {
    let bytes =
        fs::read(dir.join(KEY_FILE)).map_err(|error| format!("无法读取记忆链密钥：{error}"))?;
    bytes.try_into().map_err(|_| "记忆链密钥损坏".into())
}

fn encrypt_chains(key: &[u8; KEY_LEN], chains: &[MemoryChain]) -> Result<EncryptedFile, String> {
    let plaintext = serde_json::to_vec(chains).map_err(|error| error.to_string())?;
    let mut nonce = [0_u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let cipher = ChaCha20Poly1305::new_from_slice(key).expect("fixed-length key");
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext.as_slice())
        .map_err(|_| "记忆链加密失败")?;
    Ok(EncryptedFile {
        version: DATA_VERSION,
        nonce: general_purpose::STANDARD.encode(nonce),
        ciphertext: general_purpose::STANDARD.encode(ciphertext),
    })
}

fn decrypt_chains(
    key: &[u8; KEY_LEN],
    encrypted: EncryptedFile,
) -> Result<Vec<MemoryChain>, String> {
    let nonce = general_purpose::STANDARD
        .decode(encrypted.nonce)
        .map_err(|error| error.to_string())?;
    if nonce.len() != NONCE_LEN {
        return Err("记忆链数据损坏：nonce 长度不正确".into());
    }
    let ciphertext = general_purpose::STANDARD
        .decode(encrypted.ciphertext)
        .map_err(|error| error.to_string())?;
    let cipher = ChaCha20Poly1305::new_from_slice(key).expect("fixed-length key");
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_slice())
        .map_err(|_| "记忆链无法解密")?;
    serde_json::from_slice(&plaintext).map_err(|error| error.to_string())
}

fn write_private_file(dir: &Path, filename: &str, bytes: &[u8]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    atomic_file::replace(&dir.join(filename), Access::Private, |file| {
        file.write_all(bytes)
    })
    .map_err(|error| error.to_string())
}

fn remove_file_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::new_id;
    use super::*;

    #[cfg(unix)]
    #[test]
    fn replacing_memory_storage_keeps_it_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        write_private_file(dir.path(), DATA_FILE, b"first").unwrap();
        write_private_file(dir.path(), DATA_FILE, b"second").unwrap();

        let file = dir.path().join(DATA_FILE);
        assert_eq!(fs::read(&file).unwrap(), b"second");
        assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn chain_encryption_preserves_order_duplicates_and_whitespace() {
        let key = [1; KEY_LEN];
        let chain = MemoryChain {
            id: "test".into(),
            name: "example".into(),
            note: None,
            values: ["  first\n", "second", "  first\n"]
                .map(str::to_owned)
                .to_vec(),
            pinned: true,
        };
        let encrypted = encrypt_chains(&key, std::slice::from_ref(&chain)).unwrap();
        assert!(!serde_json::to_string(&encrypted)
            .unwrap()
            .contains("second"));
        let decoded = decrypt_chains(&key, encrypted).unwrap();
        assert_eq!(decoded[0].values, chain.values);
    }

    #[test]
    fn replacing_version_one_data_is_idempotent() {
        let dir = std::env::temp_dir().join(new_id("deskmon-test"));
        fs::create_dir(&dir).unwrap();
        let legacy = EncryptedFile {
            version: LEGACY_DATA_VERSION,
            nonce: "old".into(),
            ciphertext: "old".into(),
        };
        fs::write(dir.join(DATA_FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(load_chains(&dir).unwrap().is_empty());
        let saved: EncryptedFile =
            serde_json::from_slice(&fs::read(dir.join(DATA_FILE)).unwrap()).unwrap();
        assert_eq!(saved.version, DATA_VERSION);
        assert!(load_chains(&dir).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
