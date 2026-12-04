use super::{
    chat_transport::{chat_body, image_body, Transport},
    credential,
    image_upload::{self, ImageLimits},
    AdapterFuture, ChatError, ChatRequest, Completion, ContextWindow, ImageRequest,
    ImageRequestError, ModelAdapter, Provider, WebSearch, UNKNOWN_ATTACHMENT_TEXT_BUDGET_BYTES,
    WEB_SEARCH_TOOL,
};
use reqwest::Url;
use serde_json::json;
use std::sync::Arc;

const ENDPOINT: &str = "https://api.deepseek.com/chat/completions";
const SEARCH_PATH: &str = "/v1/tools/search";
const DEFAULT_MODEL: &str = "deepseek-flash";
const LEGACY_FLASH_MODEL: &str = "deepseek-v4-flash";
const LEGACY_VISION_MODEL: &str = "deepseek-v4-flash-vision-exp";
const PRO_MODEL: &str = "deepseek-v4-pro";
const MAX_TOKENS: u32 = 8192;
const LARGE_IMAGE_BATCH: usize = 15;
const LARGE_IMAGE_BATCH_MAX_SIDE: u32 = 4096;
// Separate byte ceiling for loading local text attachments.
const ATTACHMENT_TEXT_BUDGET_BYTES: usize = 1_000_000;

pub(super) fn provider() -> Provider {
    provider_at(Url::parse(ENDPOINT).expect("built-in HTTPS endpoint"), true)
}

#[cfg(test)]
pub(super) fn test_provider(endpoint: Url) -> Provider {
    provider_at(endpoint, false)
}

fn provider_at(endpoint: Url, https_only: bool) -> Provider {
    let mut search_endpoint = endpoint.clone();
    search_endpoint.set_path(SEARCH_PATH);
    search_endpoint.set_query(None);
    Provider {
        name: "DeepSeek".into(),
        credential: credential::Item {
            service: "com.sansan.deskmon.deepseek",
            account: "api-key".into(),
        },
        default_chat_model: Some(DEFAULT_MODEL),
        default_screenshot_model: Some(DEFAULT_MODEL),
        connect: Arc::new(move |name| {
            Ok(Box::new(DeepSeek {
                transport: Transport::new(endpoint.clone(), name, https_only)?,
                search: WebSearch::new(search_endpoint.clone(), https_only)?,
            }))
        }),
    }
}

struct DeepSeek {
    transport: Transport,
    search: WebSearch,
}

fn image_limits() -> ImageLimits {
    ImageLimits {
        allow_webp: true,
        ..ImageLimits::default()
    }
}

impl ModelAdapter for DeepSeek {
    fn web_search(&self) -> Option<&WebSearch> {
        Some(&self.search)
    }

    fn attachment_image_limits(&self, model: &str, image_count: usize) -> Option<ImageLimits> {
        matches!(model, DEFAULT_MODEL | LEGACY_VISION_MODEL).then(|| {
            let mut limits = image_limits();
            if image_count >= LARGE_IMAGE_BATCH {
                limits.max_side = LARGE_IMAGE_BATCH_MAX_SIDE;
            }
            limits
        })
    }

    fn attachment_text_budget_bytes(&self, model: &str) -> usize {
        self.context_window(model)
            .map_or(UNKNOWN_ATTACHMENT_TEXT_BUDGET_BYTES, |_| {
                ATTACHMENT_TEXT_BUDGET_BYTES
            })
    }

    fn context_window(&self, model: &str) -> Option<ContextWindow> {
        matches!(
            model,
            DEFAULT_MODEL | LEGACY_FLASH_MODEL | LEGACY_VISION_MODEL | PRO_MODEL
        )
        .then_some(ContextWindow {
            tokens: 1_048_576,
            reply_tokens: MAX_TOKENS as usize,
            // DeepSeek resizes images before tokenizing them and caps each at 1024 tokens.
            image_tokens: 1024,
        })
    }

    fn complete<'a>(
        &'a self,
        model: &'a str,
        request: ChatRequest<'a>,
    ) -> AdapterFuture<'a, Completion, ChatError> {
        Box::pin(
            self.transport
                .complete(request, Some(WEB_SEARCH_TOOL), |request| {
                    let mut body = chat_body(model, request);
                    body["thinking"] = json!({"type":"disabled"});
                    body["stream_options"] = json!({"include_usage":true});
                    body["max_tokens"] = json!(MAX_TOKENS);
                    body
                }),
        )
    }

    fn complete_image_json<'a>(
        &'a self,
        model: &'a str,
        key: &'a str,
        request: ImageRequest<'a>,
    ) -> AdapterFuture<'a, String, ImageRequestError> {
        Box::pin(async move {
            let url = image_upload::data_url(request.image, image_limits()).await?;
            let mut body = image_body(
                model,
                request.system,
                request.instruction,
                json!({"url":url,"detail":"original"}),
            );
            body["thinking"] = json!({"type":"disabled"});
            body["max_tokens"] = json!(MAX_TOKENS);
            body["response_format"] = json!({"type":"json_object"});
            self.transport.complete_image(key, body).await
        })
    }
}
