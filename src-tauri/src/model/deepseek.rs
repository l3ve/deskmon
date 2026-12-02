use super::{
    chat_transport::{chat_body, image_body, Transport},
    credential,
    image_upload::{self, ImageLimits},
    AdapterFuture, ChatRequest, Completion, ImageRequest, ImageRequestError, ModelAdapter,
    Provider,
};
use reqwest::Url;
use serde_json::json;
use std::sync::Arc;

const ENDPOINT: &str = "https://api.deepseek.com/chat/completions";
const DEFAULT_MODEL: &str = "deepseek-flash";
const MAX_TOKENS: u32 = 8192;

pub(super) fn provider() -> Provider {
    provider_at(Url::parse(ENDPOINT).expect("built-in HTTPS endpoint"), true)
}

#[cfg(test)]
pub(super) fn test_provider(endpoint: Url) -> Provider {
    provider_at(endpoint, false)
}

fn provider_at(endpoint: Url, https_only: bool) -> Provider {
    Provider {
        name: "DeepSeek".into(),
        credential: credential::Item {
            service: "com.sansan.deskmon.deepseek",
            account: "api-key".into(),
        },
        default_chat_model: Some(DEFAULT_MODEL),
        default_screenshot_model: Some(DEFAULT_MODEL),
        connect: Arc::new(move |name| {
            Ok(Box::new(DeepSeek(Transport::new(
                endpoint.clone(),
                name,
                https_only,
            )?)))
        }),
    }
}

struct DeepSeek(Transport);

impl ModelAdapter for DeepSeek {
    fn complete<'a>(
        &'a self,
        model: &'a str,
        request: ChatRequest<'a>,
    ) -> AdapterFuture<'a, Completion> {
        Box::pin(self.0.complete(request, |request| {
            let mut body = chat_body(model, request);
            body["thinking"] = json!({"type":"disabled"});
            body["stream_options"] = json!({"include_usage":true});
            body["max_tokens"] = json!(MAX_TOKENS);
            body
        }))
    }

    fn complete_image_json<'a>(
        &'a self,
        model: &'a str,
        key: &'a str,
        request: ImageRequest<'a>,
    ) -> AdapterFuture<'a, String, ImageRequestError> {
        Box::pin(async move {
            let limits = ImageLimits {
                allow_webp: true,
                ..ImageLimits::default()
            };
            let url = image_upload::data_url(request.image, limits).await?;
            let mut body = image_body(
                model,
                request.system,
                request.instruction,
                json!({"url":url,"detail":"original"}),
            );
            body["thinking"] = json!({"type":"disabled"});
            body["max_tokens"] = json!(MAX_TOKENS);
            body["response_format"] = json!({"type":"json_object"});
            self.0.complete_image(key, body).await
        })
    }
}
