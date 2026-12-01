use super::{
    chat_transport::{chat_body, screenshot_body, Transport},
    credential, AdapterFuture, ChatRequest, Completion, ImageLimits, ModelAdapter, Provider,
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
        image_limits: ImageLimits {
            allow_webp: true,
            ..ImageLimits::default()
        },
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

    fn extract_screenshot_text<'a>(
        &'a self,
        model: &'a str,
        key: &'a str,
        image_url: String,
    ) -> AdapterFuture<'a, Option<String>> {
        let mut body = screenshot_body(model, json!({"url":image_url,"detail":"original"}));
        body["thinking"] = json!({"type":"disabled"});
        body["max_tokens"] = json!(MAX_TOKENS);
        body["response_format"] = json!({"type":"json_object"});
        Box::pin(self.0.extract_screenshot_text(key, body))
    }
}
