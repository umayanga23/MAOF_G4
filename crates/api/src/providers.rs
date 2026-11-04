//! API keys for model providers. These calls go straight to the OS credential store,
//! never through engine commands, so a key cannot reach the database, events or snapshots.
use crate::desktop::Service;
use domain::prototype::ModelProvider;
use llm::secrets;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct ProviderStatus {
    pub id: String,
    pub has_key: bool,
}

impl Service {
    async fn provider(&self, id: &str) -> Result<ModelProvider, String> {
        self.snapshot()
            .await
            .workspace
            .settings
            .providers
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("Model provider '{id}' is not configured in Settings."))
    }
    /// Which configured providers have a saved key; the keys themselves are never returned.
    pub async fn provider_keys(&self) -> Result<Vec<ProviderStatus>, String> {
        let providers = self.snapshot().await.workspace.settings.providers;
        providers
            .into_iter()
            .map(|p| {
                Ok(ProviderStatus {
                    has_key: secrets::store().get(&p.id)?.is_some(),
                    id: p.id,
                })
            })
            .collect()
    }
    pub async fn set_provider_key(&self, id: &str, key: &str) -> Result<(), String> {
        self.provider(id).await?;
        let key = key.trim();
        secrets::validate_key(key)?;
        secrets::store().set(id, key)
    }
    /// Also allowed after the provider was removed, so stale keys can be cleaned up.
    pub async fn delete_provider_key(&self, id: &str) -> Result<(), String> {
        secrets::store().delete(id)
    }
    /// Lists the provider's models with the saved key; spends no tokens.
    pub async fn test_provider(&self, id: &str) -> Result<Vec<String>, String> {
        let provider = self.provider(id).await?;
        let key = secrets::store().get(id)?.ok_or_else(|| {
            format!(
                "No API key is saved for {}. Add it before testing.",
                provider.name
            )
        })?;
        llm::providers::list_models(&provider, &key).await
    }
}

#[cfg(test)]
mod tests {
    use crate::desktop::{Command, Service};
    use domain::prototype::{ModelProvider, ProviderKind};
    use std::sync::Arc;

    const KEY: &str = "sk-provider-test-secret-42";

    fn open() -> (std::path::PathBuf, Arc<Service>) {
        static KEYS: std::sync::Once = std::sync::Once::new();
        KEYS.call_once(|| {
            let _ = llm::secrets::install(Box::new(llm::secrets::MemoryStore::default()));
        });
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache/provider-tests")
            .join(uuid::Uuid::new_v4().to_string());
        (path.clone(), Service::open(&path).unwrap())
    }
    async fn add_provider(service: &Service, id: &str) {
        let mut settings = service.snapshot().await.workspace.settings;
        settings.providers.push(ModelProvider {
            id: id.into(),
            name: "Groq".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://api.groq.com/openai/v1".into(),
        });
        service
            .command(Command::SaveSettings { settings })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn keys_are_saved_outside_the_workspace_and_only_reported_as_present() {
        let (path, service) = open();
        assert!(service.set_provider_key("groq-a", KEY).await.is_err());
        add_provider(&service, "groq-a").await;
        assert!(service
            .set_provider_key("groq-a", "has space")
            .await
            .is_err());
        service.set_provider_key("groq-a", KEY).await.unwrap();
        let status = service.provider_keys().await.unwrap();
        assert!(status.iter().any(|s| s.id == "groq-a" && s.has_key));
        let snapshot = serde_json::to_string(&service.snapshot().await).unwrap();
        assert!(!snapshot.contains(KEY));
        for file in ["workspace.db", "workspace.db-wal"] {
            if let Ok(bytes) = std::fs::read(path.join(file)) {
                assert!(!String::from_utf8_lossy(&bytes).contains(KEY));
            }
        }
        service.delete_provider_key("groq-a").await.unwrap();
        assert!(!service.provider_keys().await.unwrap()[0].has_key);
    }

    #[tokio::test]
    async fn agents_must_reference_configured_providers() {
        let (_path, service) = open();
        let mut agent = service.snapshot().await.workspace.agents[0].clone();
        agent.provider_id = Some("groq-b".into());
        let missing = service
            .command(Command::SaveAgent {
                agent: agent.clone(),
            })
            .await
            .unwrap_err();
        assert!(missing.contains("not configured"));
        add_provider(&service, "groq-b").await;
        service.command(Command::SaveAgent { agent }).await.unwrap();
        // A provider in use cannot be removed from Settings.
        let mut settings = service.snapshot().await.workspace.settings;
        settings.providers.clear();
        assert!(service
            .command(Command::SaveSettings { settings })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn plain_http_is_only_accepted_for_local_services() {
        let (_path, service) = open();
        let mut settings = service.snapshot().await.workspace.settings;
        settings.providers.push(ModelProvider {
            id: "insecure".into(),
            name: "Insecure".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://api.example.com/v1".into(),
        });
        assert!(service
            .command(Command::SaveSettings {
                settings: settings.clone()
            })
            .await
            .is_err());
        settings.providers[0].base_url = "http://127.0.0.1:1234/v1".into();
        service
            .command(Command::SaveSettings { settings })
            .await
            .unwrap();
    }
}
