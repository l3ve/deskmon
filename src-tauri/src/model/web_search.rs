use reqwest::{redirect::Policy, StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(crate) const TOOL_NAME: &str = "web_search";
pub(crate) const MAX_QUERY_CHARS: usize = 128;
const RESULT_COUNT: usize = 5;
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_TITLE_CHARS: usize = 512;
const MAX_SUMMARY_CHARS: usize = 4_096;
const MAX_URL_BYTES: usize = 8_192;

#[derive(Clone)]
pub(crate) struct WebSearch {
    http: reqwest::Client,
    endpoint: Url,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct WebSearchHit {
    pub(crate) title: String,
    pub(crate) url: String,
    summary: String,
    pub(crate) date: Option<String>,
}

impl WebSearchHit {
    fn into_safe_hit(mut self) -> Option<Self> {
        if self.url.len() > MAX_URL_BYTES {
            return None;
        }
        let url = Url::parse(&self.url).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        bound_chars(&mut self.title, MAX_TITLE_CHARS);
        bound_chars(&mut self.summary, MAX_SUMMARY_CHARS);
        self.date = self.date.filter(|date| date.len() <= 64);
        Some(self)
    }
}

fn bound_chars(text: &mut String, count: usize) {
    if let Some((end, _)) = text.char_indices().nth(count) {
        text.truncate(end);
    }
}

#[derive(Deserialize)]
struct Response {
    results: Vec<WebSearchHit>,
}

#[derive(Serialize)]
struct Request<'a> {
    query: &'a str,
    count: usize,
}

impl WebSearch {
    pub(super) fn new(endpoint: Url, https_only: bool) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .https_only(https_only)
            .redirect(Policy::none())
            // Each approved operation may send one request to the search service.
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "无法初始化 DeepSeek 网页搜索连接")?;
        Ok(Self { http, endpoint })
    }

    pub(crate) async fn search(
        &self,
        key: &str,
        query: &str,
    ) -> Result<Vec<WebSearchHit>, &'static str> {
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .bearer_auth(key)
            .json(&Request {
                query,
                count: RESULT_COUNT,
            })
            .send()
            .await
            .map_err(network_error)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err("DeepSeek 网页搜索凭据无效，请检查 API Key"),
            StatusCode::PAYMENT_REQUIRED => return Err("DeepSeek 网页搜索余额不足"),
            StatusCode::TOO_MANY_REQUESTS => return Err("DeepSeek 网页搜索已限流"),
            StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
                return Err("DeepSeek 网页搜索超时");
            }
            _ => return Err("DeepSeek 网页搜索失败"),
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if chunk.len() > MAX_RESPONSE_BYTES - data.len() {
                return Err("DeepSeek 网页搜索结果超过大小限制");
            }
            data.extend_from_slice(&chunk);
        }
        let response: Response =
            serde_json::from_slice(&data).map_err(|_| "DeepSeek 返回了无法识别的网页搜索结果")?;
        Ok(response
            .results
            .into_iter()
            .filter_map(WebSearchHit::into_safe_hit)
            .take(RESULT_COUNT)
            .collect())
    }
}

fn network_error(error: reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "DeepSeek 网页搜索超时"
    } else {
        "无法完成 DeepSeek 网页搜索，请检查网络"
    }
}
