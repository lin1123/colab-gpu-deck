use crate::core::models::AppConfig;
use directories::ProjectDirs;
use rand::Rng;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

const KEYRING_SERVICE: &str = "ColabGPUDeck";
const KEY_LOCAL_API: &str = "local_api_key";
const KEY_HF_TOKEN: &str = "hf_token";
const KEY_GCS_ACCESS: &str = "gcs_hmac_access_key";
const KEY_GCS_SECRET: &str = "gcs_hmac_secret_key";
const KEY_GDRIVE_REFRESH_TOKEN: &str = "gdrive_oauth_refresh_token";
const KEY_SSH_PRIVATE: &str = "ssh_ed25519_private_key";

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Keyring error: {0}")]
    Keyring(String),
}

pub struct Vault {
    config_path: PathBuf,
    /// Windows Credential Manager is sensitive to overlapping concurrent writes on the same entry.
    keyring_lock: Mutex<()>,
}

impl Vault {
    pub fn new() -> Result<Self, VaultError> {
        let dir = ProjectDirs::from("com", "colabgpudeck", "ColabGPUDeck")
            .map(|p| p.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".colab-gpu-deck"));
        Self::with_dir(dir)
    }

    pub fn with_dir(dir: PathBuf) -> Result<Self, VaultError> {
        fs::create_dir_all(&dir)?;
        Ok(Self {
            config_path: dir.join("config.json"),
            keyring_lock: Mutex::new(()),
        })
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn load_config(&self) -> Result<AppConfig, VaultError> {
        if !self.config_path.exists() {
            let cfg = AppConfig::default();
            self.save_config(&cfg)?;
            return Ok(cfg);
        }
        let raw = fs::read_to_string(&self.config_path)?;
        let cfg: AppConfig = serde_json::from_str(&raw)?;
        Ok(cfg)
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<(), VaultError> {
        let tmp_path = self.config_path.with_extension("json.tmp");
        let pretty = serde_json::to_string_pretty(config)?;
        fs::write(&tmp_path, pretty)?;
        if self.config_path.exists() {
            let _ = fs::remove_file(&self.config_path);
        }
        fs::rename(&tmp_path, &self.config_path)?;
        Ok(())
    }

    pub fn set_secret(&self, key: &str, value: &str) -> Result<(), VaultError> {
        let _guard = self
            .keyring_lock
            .lock()
            .map_err(|_| VaultError::Keyring("lock poisoned".to_string()))?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, key)
            .map_err(|e| VaultError::Keyring(e.to_string()))?;
        entry
            .set_password(value)
            .map_err(|e| VaultError::Keyring(e.to_string()))
    }

    pub fn get_secret(&self, key: &str) -> Result<Option<String>, VaultError> {
        let _guard = self
            .keyring_lock
            .lock()
            .map_err(|_| VaultError::Keyring("lock poisoned".to_string()))?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, key)
            .map_err(|e| VaultError::Keyring(e.to_string()))?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(VaultError::Keyring(e.to_string())),
        }
    }

    pub fn delete_secret(&self, key: &str) -> Result<(), VaultError> {
        let _guard = self
            .keyring_lock
            .lock()
            .map_err(|_| VaultError::Keyring("lock poisoned".to_string()))?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, key)
            .map_err(|e| VaultError::Keyring(e.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(VaultError::Keyring(e.to_string())),
        }
    }

    pub fn account_token_key(account_id: &str) -> String {
        format!("oauth_refresh_token:{account_id}")
    }

    pub fn set_account_refresh_token(
        &self,
        account_id: &str,
        refresh_token: &str,
    ) -> Result<(), VaultError> {
        self.set_secret(&Self::account_token_key(account_id), refresh_token)
    }

    pub fn get_account_refresh_token(
        &self,
        account_id: &str,
    ) -> Result<Option<String>, VaultError> {
        self.get_secret(&Self::account_token_key(account_id))
    }

    pub fn delete_account_refresh_token(&self, account_id: &str) -> Result<(), VaultError> {
        self.delete_secret(&Self::account_token_key(account_id))
    }

    pub fn set_hf_token(&self, token: &str) -> Result<(), VaultError> {
        self.set_secret(KEY_HF_TOKEN, token)
    }

    pub fn get_hf_token(&self) -> Result<Option<String>, VaultError> {
        self.get_secret(KEY_HF_TOKEN)
    }

    pub fn set_gcs_hmac(&self, access_key: &str, secret_key: &str) -> Result<(), VaultError> {
        self.set_secret(KEY_GCS_ACCESS, access_key)?;
        self.set_secret(KEY_GCS_SECRET, secret_key)
    }

    pub fn get_gcs_hmac(&self) -> Result<Option<(String, String)>, VaultError> {
        let access = self.get_secret(KEY_GCS_ACCESS)?;
        let secret = self.get_secret(KEY_GCS_SECRET)?;
        match (access, secret) {
            (Some(a), Some(s)) if !a.is_empty() && !s.is_empty() => Ok(Some((a, s))),
            _ => Ok(None),
        }
    }

    pub fn get_or_create_local_api_key(&self) -> String {
        if let Ok(Some(existing)) = self.get_secret(KEY_LOCAL_API) {
            if !existing.is_empty() {
                return existing;
            }
        }
        let generated = generate_local_api_key();
        let _ = self.set_secret(KEY_LOCAL_API, &generated);
        generated
    }

    pub fn get_ssh_private_key(&self) -> Result<Option<String>, VaultError> {
        self.get_secret(KEY_SSH_PRIVATE)
    }

    pub fn set_ssh_private_key(&self, pem: &str) -> Result<(), VaultError> {
        self.set_secret(KEY_SSH_PRIVATE, pem)
    }

    pub fn set_gdrive_refresh_token(&self, refresh_token: &str) -> Result<(), VaultError> {
        self.set_secret(KEY_GDRIVE_REFRESH_TOKEN, refresh_token)
    }

    pub fn get_gdrive_refresh_token(&self) -> Result<Option<String>, VaultError> {
        self.get_secret(KEY_GDRIVE_REFRESH_TOKEN)
    }

    pub fn delete_gdrive_refresh_token(&self) -> Result<(), VaultError> {
        self.delete_secret(KEY_GDRIVE_REFRESH_TOKEN)
    }
}

pub fn generate_local_api_key() -> String {
    const CHARSET: &[u8] = b"0123456789abcdef";
    let mut rng = rand::thread_rng();
    let suffix: String = (0..24)
        .map(|_| {
            let idx = rng.gen_range(0..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect();
    format!("sk-colab-{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_prefixed_api_key() {
        let key = generate_local_api_key();
        assert!(key.starts_with("sk-colab-"));
        assert_eq!(key.len(), "sk-colab-".len() + 24);
    }

    #[test]
    fn saves_and_reloads_config_atomically() {
        let dir = std::env::temp_dir().join(format!("colab_deck_test_{}", uuid::Uuid::new_v4()));
        let vault = Vault::with_dir(dir.clone()).expect("create vault");
        let mut cfg = vault.load_config().expect("load default");
        assert_eq!(cfg.models.len(), 3);
        cfg.gcs.bucket = "gs://colab-models-test".to_string();
        vault.save_config(&cfg).expect("save");
        let reloaded = vault.load_config().expect("reload");
        assert_eq!(reloaded.gcs.bucket, "gs://colab-models-test");
        let _ = fs::remove_dir_all(dir);
    }
}
