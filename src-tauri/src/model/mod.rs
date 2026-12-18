mod chat_transport;
mod credential;
mod deepseek;
mod image_upload;
mod web_search;

pub(crate) use web_search::{
    WebSearch, WebSearchHit, MAX_QUERY_CHARS, TOOL_NAME as WEB_SEARCH_TOOL,
};

use image_upload::ImageLimits;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio_util::sync::CancellationToken;

const INVALID_SETTINGS: &str = "模型服务配置无效，请检查 settings.json 中的 model 设置";
const UNKNOWN_ATTACHMENT_TEXT_BUDGET_BYTES: usize = 16 * 1024;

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
    required_tool: Option<&'a str>,
    cancel: &'a CancellationToken,
    trace: Option<&'a ChatTrace<'a>>,
    on_text: &'a mut (dyn FnMut(&str) + Send),
}

type AdapterFuture<'a, T, E = String> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

trait ModelAdapter: Send + Sync {
    fn web_search(&self) -> Option<&WebSearch> {
        None
    }

    fn attachment_image_limits(&self, model: &str, image_count: usize) -> Option<ImageLimits>;

    fn attachment_text_budget_bytes(&self, _model: &str) -> usize {
        UNKNOWN_ATTACHMENT_TEXT_BUDGET_BYTES
    }

    fn context_window(&self, _model: &str) -> Option<ContextWindow> {
        None
    }

    fn complete<'a>(
        &'a self,
        model: &'a str,
        request: ChatRequest<'a>,
    ) -> AdapterFuture<'a, Completion, ChatError>;

    fn complete_image_json<'a>(
        &'a self,
        model: &'a str,
        key: &'a str,
        request: ImageRequest<'a>,
    ) -> AdapterFuture<'a, String, ImageRequestError>;
}

#[derive(Clone, Copy)]
pub(crate) struct ContextWindow {
    pub(crate) tokens: usize,
    pub(crate) reply_tokens: usize,
    pub(crate) image_tokens: usize,
}

#[derive(Debug)]
pub(crate) enum ChatError {
    ContextLimit,
    Request(String),
}

impl From<String> for ChatError {
    fn from(message: String) -> Self {
        Self::Request(message)
    }
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ContextLimit => f.write_str("模型报告对话上下文超过容量"),
            Self::Request(message) => f.write_str(message),
        }
    }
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

#[derive(Debug)]
pub(crate) struct AttachmentImageError {
    pub(crate) message: String,
    pub(crate) invalid_file: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) enum ChatMessage {
    System(String),
    User(String),
    UserWithImages {
        content: String,
        images: Vec<ChatImage>,
    },
    Assistant(String),
    AssistantToolCalls {
        content: String,
        calls: Vec<ToolCall>,
    },
    ToolResult {
        call_id: String,
        content: String,
        failed: bool,
    },
    ToolHistory {
        content: String,
        private: bool,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct ChatImage {
    pub(crate) label: String,
    pub(crate) data_url: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct ToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

#[derive(Clone)]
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
                screenshot_model,
                ..
            } => chat_transport::test_provider(configured, screenshot_model.as_deref(), endpoint)?,
        };
        preferences.route(provider, capability)
    }
}

impl ProviderPreferences {
    fn provider(&self) -> Result<Provider, String> {
        match self {
            Self::DeepSeek { .. } => Ok(deepseek::provider()),
            Self::ChatCompletions {
                endpoint,
                screenshot_model,
                ..
            } => chat_transport::provider(endpoint, screenshot_model.as_deref()),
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

    pub(crate) fn model(&self) -> &str {
        &self.route.model
    }

    pub(crate) fn web_search(&self) -> Option<&WebSearch> {
        self.adapter.web_search()
    }

    pub(crate) fn supports_web_search(&self) -> bool {
        self.web_search().is_some()
    }

    pub(crate) fn context_window(&self) -> Option<ContextWindow> {
        self.adapter.context_window(self.model())
    }

    fn attachment_image_limits(&self, image_count: usize) -> Option<ImageLimits> {
        self.adapter
            .attachment_image_limits(&self.route.model, image_count)
    }

    pub(crate) fn supports_attachment_images(&self) -> bool {
        self.attachment_image_limits(1).is_some()
    }

    pub(crate) fn attachment_text_budget_bytes(&self) -> usize {
        self.adapter.attachment_text_budget_bytes(&self.route.model)
    }

    pub(crate) async fn prepare_attachment_image(
        &self,
        bytes: Vec<u8>,
        image_count: usize,
    ) -> Result<String, AttachmentImageError> {
        let limits =
            self.attachment_image_limits(image_count)
                .ok_or_else(|| AttachmentImageError {
                    message: "当前对话模型不支持图片".into(),
                    invalid_file: false,
                })?;
        image_upload::attachment_data_url(bytes, limits)
            .await
            .map_err(|error| AttachmentImageError {
                invalid_file: error == ImageRequestError::Preparation,
                message: match error {
                    ImageRequestError::Dimensions => format!(
                        "图片尺寸或解码内存过大，最长边上限为 {} 像素",
                        limits.max_side
                    ),
                    ImageRequestError::Bytes => {
                        format!("图片大小超过 {} MiB", limits.max_bytes / (1024 * 1024))
                    }
                    _ => "无法读取图片，请确认文件是完整的 PNG 或 JPEG 图片".into(),
                },
            })
    }

    pub(crate) async fn complete(
        &self,
        key: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        cancel: &CancellationToken,
        trace: Option<&ChatTrace<'_>>,
        on_text: impl FnMut(&str) + Send,
    ) -> Result<Completion, String> {
        self.complete_with_context(key, messages, tools, cancel, trace, on_text)
            .await
            .map_err(|error| error.to_string())
    }

    pub(crate) async fn complete_with_context(
        &self,
        key: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        cancel: &CancellationToken,
        trace: Option<&ChatTrace<'_>>,
        mut on_text: impl FnMut(&str) + Send,
    ) -> Result<Completion, ChatError> {
        self.adapter
            .complete(
                &self.route.model,
                ChatRequest {
                    key,
                    messages,
                    tools,
                    required_tool: None,
                    cancel,
                    trace,
                    on_text: &mut on_text,
                },
            )
            .await
    }

    pub(crate) async fn complete_required_tool(
        &self,
        key: &str,
        messages: &[ChatMessage],
        tool: &ToolDefinition,
        cancel: &CancellationToken,
    ) -> Result<Completion, ChatError> {
        self.adapter
            .complete(
                &self.route.model,
                ChatRequest {
                    key,
                    messages,
                    tools: std::slice::from_ref(tool),
                    required_tool: Some(tool.name),
                    cancel,
                    trace: None,
                    on_text: &mut |_| {},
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
    fn chat_attachment_capability_comes_from_the_selected_chat_model() {
        for (preferences, expected) in [
            (json!({"provider":"deepSeek"}), true),
            (
                json!({"provider":"deepSeek","chatModel":"deepseek-v4-pro","screenshotModel":"deepseek-v4-pro"}),
                false,
            ),
            (
                json!({"provider":"deepSeek","chatModel":"deepseek-v4-flash-vision-exp"}),
                true,
            ),
            (
                json!({"provider":"chatCompletions","endpoint":"https://provider.example/v1/chat/completions","chatModel":"configured-vision"}),
                false,
            ),
            (ModelPreferences::compatible_for_test().0, false),
            (
                json!({"provider":"chatCompletions","endpoint":"https://provider.example/v1/chat/completions","chatModel":"configured-vision","screenshotModel":" configured-vision "}),
                true,
            ),
        ] {
            let client = ModelPreferences(preferences.clone()).chat_model().unwrap();
            assert_eq!(
                client.supports_attachment_images(),
                expected,
                "{preferences}"
            );
        }
    }

    #[test]
    fn attachment_text_budget_uses_the_selected_models_context_information() {
        let flash = ModelPreferences::default().chat_model().unwrap();
        let pro = ModelPreferences(json!({"provider":"deepSeek","chatModel":"deepseek-v4-pro"}))
            .chat_model()
            .unwrap();
        let unknown = ModelPreferences(json!({"provider":"deepSeek","chatModel":"alternate"}))
            .chat_model()
            .unwrap();
        let compatible = ModelPreferences::compatible_for_test()
            .chat_model()
            .unwrap();
        assert_eq!(flash.attachment_text_budget_bytes(), 1_000_000);
        assert_eq!(pro.attachment_text_budget_bytes(), 1_000_000);
        assert_eq!(unknown.attachment_text_budget_bytes(), 16 * 1024);
        assert_eq!(compatible.attachment_text_budget_bytes(), 16 * 1024);
    }

    #[tokio::test]
    async fn prepares_decodable_jpeg_and_rejects_corrupt_image_data() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use image::{codecs::jpeg::JpegEncoder, ExtendedColorType};

        let client = ModelPreferences::default().chat_model().unwrap();
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg)
            .encode(&[30, 60, 90], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let url = client
            .prepare_attachment_image(jpeg.clone(), 1)
            .await
            .unwrap();
        assert_eq!(
            url,
            format!("data:image/jpeg;base64,{}", STANDARD.encode(&jpeg))
        );
        jpeg.truncate(16);
        assert!(client.prepare_attachment_image(jpeg, 1).await.is_err());
    }

    #[tokio::test]
    async fn observes_deepseek_dimension_limit_for_many_images() {
        use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};

        let client = ModelPreferences::default().chat_model().unwrap();
        let width = 4097;
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&vec![0; width as usize], width, 1, ExtendedColorType::L8)
            .unwrap();
        assert!(client
            .prepare_attachment_image(png.clone(), 14)
            .await
            .is_ok());
        assert!(client.prepare_attachment_image(png, 15).await.is_err());
    }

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
