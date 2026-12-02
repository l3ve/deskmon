mod chat_transport;
mod credential;
mod deepseek;
mod image_upload;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio_util::sync::CancellationToken;

const INVALID_SETTINGS: &str = "模型服务配置无效，请检查 settings.json 中的 model 设置";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct ModelPreferences(Value);

#[derive(Deserialize)]
#[serde(
    tag = "provider",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum ProviderPreferences {
    DeepSeek {
        chat_model: Option<String>,
        screenshot_model: Option<String>,
    },
    ChatCompletions {
        endpoint: String,
        chat_model: Option<String>,
        screenshot_model: Option<String>,
    },
}

impl Default for ModelPreferences {
    fn default() -> Self {
        Self(json!({"provider":"deepSeek"}))
    }
}

#[derive(Clone, Copy)]
enum Capability {
    Chat,
    Screenshot,
}

/// The caller owns trace persistence and redacts credentials.
type ChatTrace<'a> = dyn Fn(&'static str, &dyn Fn() -> Value) + Send + Sync + 'a;

struct ChatRequest<'a> {
    key: &'a str,
    messages: &'a [ChatMessage],
    tools: &'a [ToolDefinition],
    cancel: &'a CancellationToken,
    trace: Option<&'a ChatTrace<'a>>,
    on_text: &'a mut (dyn FnMut(&str) + Send),
}

type AdapterFuture<'a, T, E = String> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

trait ModelAdapter: Send + Sync {
    fn complete<'a>(
        &'a self,
        model: &'a str,
        request: ChatRequest<'a>,
    ) -> AdapterFuture<'a, Completion>;

    fn complete_image_json<'a>(
        &'a self,
        model: &'a str,
        key: &'a str,
        request: ImageRequest<'a>,
    ) -> AdapterFuture<'a, String, ImageRequestError>;
}

pub(crate) struct PngImage {
    pub(crate) bytes: Arc<Vec<u8>>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

pub(crate) struct ImageRequest<'a> {
    pub(crate) image: PngImage,
    pub(crate) system: &'a str,
    pub(crate) instruction: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ImageRequestError {
    Request(String),
    Preparation,
    Dimensions,
    Bytes,
    Rejected,
    Truncated,
    Filtered,
    Malformed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatMessage {
    System(String),
    User(String),
    Assistant(String),
    AssistantToolCalls {
        content: String,
        calls: Vec<ToolCall>,
    },
    ToolResult {
        call_id: String,
        content: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

pub(crate) struct ToolDefinition {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) parameters: Value,
}

#[derive(Debug)]
pub(crate) enum Completion {
    Text {
        content: String,
        total_tokens: Option<u64>,
    },
    ToolCalls {
        content: String,
        calls: Vec<ToolCall>,
        total_tokens: Option<u64>,
    },
}

impl Completion {
    pub(crate) fn total_tokens(&self) -> Option<u64> {
        match self {
            Self::Text { total_tokens, .. } | Self::ToolCalls { total_tokens, .. } => *total_tokens,
        }
    }

    pub(crate) fn message(&self) -> ChatMessage {
        match self {
            Self::Text { content, .. } => ChatMessage::Assistant(content.clone()),
            Self::ToolCalls { content, calls, .. } => ChatMessage::AssistantToolCalls {
                content: content.clone(),
                calls: calls.clone(),
            },
        }
    }
}

type Connect = dyn Fn(&str) -> Result<Box<dyn ModelAdapter>, String> + Send + Sync;

#[derive(Clone)]
pub(crate) struct Provider {
    name: String,
    credential: credential::Item,
    default_chat_model: Option<&'static str>,
    default_screenshot_model: Option<&'static str>,
    connect: Arc<Connect>,
}

struct Route {
    provider: Provider,
    model: String,
}

pub(crate) struct ChatClient {
    route: Route,
    adapter: Box<dyn ModelAdapter>,
}

pub(crate) struct ScreenshotModel(Route);

impl ModelPreferences {
    fn parsed(&self) -> Result<ProviderPreferences, String> {
        // Preserve settings from future versions even when validation fails here.
        ProviderPreferences::deserialize(&self.0).map_err(|_| INVALID_SETTINGS.into())
    }

    pub(crate) fn provider(&self) -> Result<Provider, String> {
        self.parsed()?.provider()
    }

    fn route(&self, capability: Capability) -> Result<Route, String> {
        let preferences = self.parsed()?;
        preferences.route(preferences.provider()?, capability)
    }

    pub(crate) fn chat_model(&self) -> Result<ChatClient, String> {
        ChatClient::new(self.route(Capability::Chat)?)
    }

    pub(crate) fn screenshot_model(&self) -> Result<ScreenshotModel, String> {
        Ok(ScreenshotModel(self.route(Capability::Screenshot)?))
    }

    #[cfg(test)]
    fn compatible_for_test() -> Self {
        Self(json!({
            "provider": "chatCompletions",
            "endpoint": "https://provider.example/v1/chat/completions",
            "chatModel": "configured-chat",
            "screenshotModel": "configured-vision",
        }))
    }

    #[cfg(test)]
    fn test_route(&self, endpoint: &str, capability: Capability) -> Result<Route, String> {
        let preferences = self.parsed()?;
        let endpoint = reqwest::Url::parse(endpoint).unwrap();
        let provider = match &preferences {
            ProviderPreferences::DeepSeek { .. } => deepseek::test_provider(endpoint),
            ProviderPreferences::ChatCompletions {
                endpoint: configured,
                ..
            } => chat_transport::test_provider(configured, endpoint)?,
        };
        preferences.route(provider, capability)
    }
}

impl ProviderPreferences {
    fn provider(&self) -> Result<Provider, String> {
        match self {
            Self::DeepSeek { .. } => Ok(deepseek::provider()),
            Self::ChatCompletions { endpoint, .. } => chat_transport::provider(endpoint),
        }
    }

    fn route(&self, provider: Provider, capability: Capability) -> Result<Route, String> {
        let (chat, screenshot) = match self {
            Self::DeepSeek {
                chat_model,
                screenshot_model,
            }
            | Self::ChatCompletions {
                chat_model,
                screenshot_model,
                ..
            } => (chat_model.as_deref(), screenshot_model.as_deref()),
        };
        let (configured, default, label) = match capability {
            Capability::Chat => (chat, provider.default_chat_model, "AI 对话"),
            Capability::Screenshot => (screenshot, provider.default_screenshot_model, "截图识别"),
        };
        let model = configured
            .or(default)
            .map(str::trim)
            .filter(|model| !model.is_empty() && !model.chars().any(char::is_control))
            .ok_or_else(|| format!("请为 {} 配置有效的{label}模型", provider.name()))?;
        Ok(Route {
            provider,
            model: model.into(),
        })
    }
}

impl Provider {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn key(&self) -> Result<Option<String>, String> {
        credential::get(&self.credential, self.name())
    }

    pub(crate) fn missing_key_message(&self) -> String {
        format!("请先在偏好设置配置 {} API Key", self.name())
    }

    pub(crate) fn save_key(&self, key: &str) -> Result<(), String> {
        credential::save(&self.credential, self.name(), key)
    }

    pub(crate) fn clear_key(&self) -> Result<(), String> {
        credential::clear(&self.credential, self.name())
    }

    fn connect(&self) -> Result<Box<dyn ModelAdapter>, String> {
        (self.connect)(self.name())
    }
}

impl ChatClient {
    fn new(route: Route) -> Result<Self, String> {
        let adapter = route.provider.connect()?;
        Ok(Self { route, adapter })
    }

    pub(crate) fn provider(&self) -> &Provider {
        &self.route.provider
    }

    pub(crate) async fn complete(
        &self,
        key: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        cancel: &CancellationToken,
        trace: Option<&ChatTrace<'_>>,
        mut on_text: impl FnMut(&str) + Send,
    ) -> Result<Completion, String> {
        self.adapter
            .complete(
                &self.route.model,
                ChatRequest {
                    key,
                    messages,
                    tools,
                    cancel,
                    trace,
                    on_text: &mut on_text,
                },
            )
            .await
    }

    #[cfg(test)]
    pub(crate) fn for_test(endpoint: String) -> Result<Self, String> {
        Self::new(ModelPreferences::default().test_route(&endpoint, Capability::Chat)?)
    }

    #[cfg(test)]
    pub(crate) fn for_compatible_test(endpoint: String) -> Result<Self, String> {
        Self::new(ModelPreferences::compatible_for_test().test_route(&endpoint, Capability::Chat)?)
    }
}

impl ScreenshotModel {
    pub(crate) fn provider_name(&self) -> &str {
        self.0.provider.name()
    }

    pub(crate) async fn complete_image_json(
        &self,
        request: ImageRequest<'_>,
    ) -> Result<String, ImageRequestError> {
        let provider = self.0.provider.clone();
        let key = tauri::async_runtime::spawn_blocking(move || {
            provider
                .key()?
                .ok_or_else(|| provider.missing_key_message())
        })
        .await
        .map_err(|_| ImageRequestError::Request("暂时无法读取钥匙串".into()))?
        .map_err(ImageRequestError::Request)?;

        self.complete_image_json_with_key(&key, request).await
    }

    async fn complete_image_json_with_key(
        &self,
        key: &str,
        request: ImageRequest<'_>,
    ) -> Result<String, ImageRequestError> {
        self.0
            .provider
            .connect()
            .map_err(ImageRequestError::Request)?
            .complete_image_json(&self.0.model, key, request)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use serde_json::{json, to_value};

    #[test]
    fn compatible_credential_is_bound_to_the_full_normalized_endpoint() {
        let compatible = |endpoint: &str| {
            ModelPreferences(json!({"provider":"chatCompletions","endpoint":endpoint}))
                .provider()
                .unwrap()
                .credential
        };
        let first = compatible("  HTTPS://EXAMPLE.COM:443/v1/chat/completions  ");
        let same = compatible("https://example.com/v1/chat/completions");
        let other_path = compatible("https://example.com/v2/chat/completions");
        let other_port = compatible("https://example.com:8443/v1/chat/completions");
        let same_endpoint_as_deepseek = compatible("https://api.deepseek.com/chat/completions");
        let deepseek = ModelPreferences::default().provider().unwrap().credential;
        assert_eq!(first.account, "https://example.com/v1/chat/completions");
        assert_eq!(first, same);
        assert_ne!(first, other_path);
        assert_ne!(first, other_port);
        assert_ne!(same_endpoint_as_deepseek, deepseek);
        assert_eq!(deepseek.service, "com.sansan.deskmon.deepseek");
        assert_eq!(deepseek.account, "api-key");
    }

    #[test]
    fn legacy_settings_default_to_the_original_deepseek_route() {
        let mut stored = to_value(Settings::default()).unwrap();
        stored.as_object_mut().unwrap().remove("model");
        let settings: Settings = serde_json::from_value(stored).unwrap();
        let chat = settings.model.route(Capability::Chat).unwrap();
        let screenshot = settings.model.route(Capability::Screenshot).unwrap();
        assert_eq!(chat.provider.name(), "DeepSeek");
        assert_eq!(chat.model, "deepseek-flash");
        assert_eq!(screenshot.provider.name(), "DeepSeek");
        assert_eq!(screenshot.model, "deepseek-flash");
    }

    #[test]
    fn stored_deepseek_chat_model_override_preserves_the_default_image_model() {
        let mut stored = to_value(Settings::default()).unwrap();
        stored["model"] = json!({"provider":"deepSeek","chatModel":"alternate-chat"});
        let settings: Settings = serde_json::from_value(stored).unwrap();
        assert_eq!(
            settings.model.route(Capability::Chat).unwrap().model,
            "alternate-chat"
        );
        assert_eq!(
            settings.model.route(Capability::Screenshot).unwrap().model,
            "deepseek-flash"
        );
    }

    #[test]
    fn invalid_provider_configuration_keeps_other_preferences_and_fails_closed() {
        let mut stored = to_value(Settings::default()).unwrap();
        stored["assistantSystemPrompt"] = json!("保留的提示词");
        for invalid in [
            json!({"provider":"future-provider","other":{"list":[1,2,3]}}),
            json!({"provider":"chatCompletions","endpoint":82,"chatModel":"retain-me"}),
        ] {
            stored["model"] = invalid.clone();
            let settings: Settings = serde_json::from_value(stored.clone()).unwrap();
            assert!(settings.model.route(Capability::Chat).is_err());
            assert!(settings.model.route(Capability::Screenshot).is_err());
            let serialized = to_value(settings).unwrap();
            assert_eq!(serialized["assistantSystemPrompt"], "保留的提示词");
            assert_eq!(serialized["model"], invalid);
        }
    }

    #[test]
    fn refuses_insecure_endpoints_and_url_components_that_could_carry_credentials() {
        for endpoint in [
            "http://example.com/v1/chat/completions",
            "https:///example.com/v1/chat/completions",
            "https://example.com/",
            "https://person:my-key@example.com/v1/chat/completions",
            "https://@example.com/v1/chat/completions",
            "https://example.com/v1/chat/completions?token=my-key",
            "https://example.com/v1/chat/completions#my-key",
            "https://example.com/v1/cha\tt/completions",
        ] {
            let settings = ModelPreferences(json!({
                "provider": "chatCompletions",
                "endpoint": endpoint,
            }));
            assert!(settings.provider().is_err(), "{endpoint}");
        }
    }
}
