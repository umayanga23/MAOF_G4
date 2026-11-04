//! API keys for model providers. They live only in the OS credential store (Windows
//! Credential Manager), never in the workspace database, commands, events or the UI.
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

/// Where provider keys are kept. Tests and the UI test bridge use [`MemoryStore`].
pub trait SecretStore: Send + Sync {
    fn get(&self, provider_id: &str) -> Result<Option<String>, String>;
    fn set(&self, provider_id: &str, key: &str) -> Result<(), String>;
    fn delete(&self, provider_id: &str) -> Result<(), String>;
}

const SERVICE: &str = "lk.research.orchestrationlab";

pub struct KeyringStore;
impl KeyringStore {
    fn entry(provider_id: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, &format!("provider:{provider_id}"))
            .map_err(|e| format!("Credential store unavailable: {e}"))
    }
}
impl SecretStore for KeyringStore {
    fn get(&self, provider_id: &str) -> Result<Option<String>, String> {
        match Self::entry(provider_id)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("Could not read the API key: {e}")),
        }
    }
    fn set(&self, provider_id: &str, key: &str) -> Result<(), String> {
        Self::entry(provider_id)?
            .set_password(key)
            .map_err(|e| format!("Could not save the API key: {e}"))
    }
    fn delete(&self, provider_id: &str) -> Result<(), String> {
        match Self::entry(provider_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("Could not remove the API key: {e}")),
        }
    }
}

/// In-process keys for tests; nothing is written to the OS.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);
impl SecretStore for MemoryStore {
    fn get(&self, provider_id: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(provider_id).cloned())
    }
    fn set(&self, provider_id: &str, key: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(provider_id.into(), key.into());
        Ok(())
    }
    fn delete(&self, provider_id: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(provider_id);
        Ok(())
    }
}

static STORE: OnceLock<Box<dyn SecretStore>> = OnceLock::new();

/// Chooses the key store once at startup; without this the OS credential store is used.
pub fn install(store: Box<dyn SecretStore>) -> Result<(), String> {
    STORE
        .set(store)
        .map_err(|_| "The key store is already initialised.".to_string())
}
pub fn store() -> &'static dyn SecretStore {
    STORE.get_or_init(|| Box::new(KeyringStore)).as_ref()
}

/// Rejects obviously wrong input before it reaches the credential store.
pub fn validate_key(key: &str) -> Result<(), String> {
    if !(8..=512).contains(&key.len()) || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Paste the API key exactly as issued (8–512 characters, no spaces).".into());
    }
    Ok(())
}
