use crate::{
    assistant::{session::Session, tools, turn},
    model::{ChatClient, ChatMessage, ToolCall, ToolDefinition},
};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Mutex, time::Duration};
use tokio_util::sync::CancellationToken;

const FILE_TOOLS: [&str; 3] = ["read_file", "edit_file", "search_file"];

#[derive(Default)]
pub(in crate::assistant) struct Sample {
    pub(super) input: String,
    pub(super) materials: String,
    pub(super) files: BTreeMap<String, String>,
    pub(super) searches: BTreeMap<String, String>,
    pub(super) local_time: Option<chrono::NaiveDateTime>,
}

pub(in crate::assistant) struct Output {
    pub(super) text: String,
    pub(in crate::assistant) files: BTreeMap<String, String>,
    pub(super) tokens: Option<u64>,
}

#[derive(Debug)]
pub(in crate::assistant) enum Failure {
    Data(String),
    Capability(String),
    Execution(String),
}

impl Failure {
    fn description(&self) -> &str {
        match self {
            Self::Data(reason) | Self::Capability(reason) | Self::Execution(reason) => reason,
        }
    }
}

struct Workspace {
    _directory: tempfile::TempDir,
    files: BTreeMap<String, PathBuf>,
}

impl Sample {
    #[cfg(test)]
    pub(in crate::assistant) fn document(input: String, path: String, contents: String) -> Self {
        Self {
            input,
            files: BTreeMap::from([(path, contents)]),
            ..Self::default()
        }
    }

    pub(in crate::assistant) async fn run(
        &self,
        client: &ChatClient,
        key: &str,
        instructions: &str,
    ) -> Result<Output, Failure> {
        let environment = Workspace::new(&self.files).map_err(Failure::Capability)?;
        let mut context = Session::default().begin_reply_with_draft(
            self.input.clone(),
            format!(
                "你正在根据固定样本运行 Skill。按用户目标交付。样本只供参考，工具限于本次验证环境。\n\nSkill\n{instructions}"
            ),
            Vec::new(),
        ).map_err(Failure::Data)?;
        if let Some(time) = self.local_time {
            context.clock.local = time;
        }
        if !self.materials.is_empty() {
            context.user_content = Some(ChatMessage::User(format!(
                "{}\n\n本次固定材料：\n{}",
                self.input, self.materials
            )));
        }
        context.replay_tools = Some(self.definitions());
        let cancel = context.cancel.clone();
        let missing = Mutex::new(None);
        let missing = &missing;
        let environment = &environment;
        let result = tokio::time::timeout(
            Duration::from_secs(75),
            turn::run(
                context,
                std::future::ready(Ok((client, key.to_owned()))),
                |_| {},
                |call, cancel, _| async move {
                    match environment.execute(&self.searches, &call, &cancel) {
                        Ok(result) => Ok(result),
                        Err(error) => {
                            let mut first = missing
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let reason = error.description().to_owned();
                            first.get_or_insert(error);
                            Err(reason)
                        }
                    }
                },
            ),
        )
        .await;
        let result = match result {
            Ok(result) => result.map_err(|error| Failure::Capability(error.to_string()))?,
            Err(_) => {
                cancel.cancel();
                return Err(Failure::Capability("后台试跑超时".into()));
            }
        };
        if let Some(reason) = missing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            return Err(reason);
        }
        if result
            .messages
            .iter()
            .any(|message| matches!(message, ChatMessage::ToolResult { failed: true, .. }))
        {
            return Err(Failure::Capability("样本环境不提供候选请求的工具".into()));
        }
        let text = result
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ChatMessage::Assistant(text) => Some(text.clone()),
                _ => None,
            })
            .ok_or_else(|| Failure::Execution("试跑缺少最终回答".into()))?;
        Ok(Output {
            text,
            files: environment.contents().map_err(Failure::Capability)?,
            tokens: result.total_tokens,
        })
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = if self.files.is_empty() {
            Vec::new()
        } else {
            tools::definitions()
                .into_iter()
                .filter(|tool| FILE_TOOLS.contains(&tool.name))
                .collect()
        };
        if !self.searches.is_empty() {
            definitions.push(tools::web_search::definition());
        }
        definitions
    }
}

impl Workspace {
    fn new(files: &BTreeMap<String, String>) -> Result<Self, String> {
        let directory = tempfile::tempdir().map_err(|_| "无法创建文档验证工作区")?;
        let mut copied = BTreeMap::new();
        for (index, (path, contents)) in files.iter().enumerate() {
            let target = directory.path().join(format!("document-{index}.txt"));
            fs::write(&target, contents).map_err(|_| "无法准备文档验证副本")?;
            copied.insert(path.clone(), target);
        }
        Ok(Self {
            _directory: directory,
            files: copied,
        })
    }

    fn contents(&self) -> Result<BTreeMap<String, String>, String> {
        self.files
            .iter()
            .map(|(path, sample)| {
                fs::read_to_string(sample)
                    .map(|contents| (path.clone(), contents))
                    .map_err(|_| "无法读取验证副本".into())
            })
            .collect()
    }

    fn execute(
        &self,
        searches: &BTreeMap<String, String>,
        call: &ToolCall,
        cancel: &CancellationToken,
    ) -> Result<String, Failure> {
        if cancel.is_cancelled() {
            return Err(Failure::Capability(tools::CANCELLED.into()));
        }
        let mut arguments: Value = serde_json::from_str(&call.arguments)
            .map_err(|_| Failure::Execution("验证工具参数无效".into()))?;
        if call.name == tools::web_search::NAME {
            let query = arguments["query"]
                .as_str()
                .ok_or_else(|| Failure::Execution("验证查询缺少关键词".into()))?
                .trim();
            return searches
                .get(query)
                .cloned()
                .ok_or_else(|| Failure::Data("缺少该查询的历史搜索结果".into()));
        }
        if !FILE_TOOLS.contains(&call.name.as_str()) {
            return Err(Failure::Capability("验证环境不提供此工具".into()));
        }
        let requested = arguments["path"]
            .as_str()
            .ok_or_else(|| Failure::Execution("验证操作缺少样本文件路径".into()))?;
        let sample = self
            .files
            .get(requested)
            .ok_or_else(|| Failure::Data("找不到该路径的文档样本".into()))?;
        arguments["path"] = Value::String(
            sample
                .to_str()
                .ok_or_else(|| Failure::Capability("验证路径无效".into()))?
                .to_owned(),
        );
        tools::execute_sample_file(&self._directory, &call.name, &arguments.to_string(), cancel)
            .map_err(|reason| Failure::Execution(reason.to_owned()))
    }
}

#[derive(Default)]
pub(in crate::assistant) struct Input {
    pub(in crate::assistant) request: String,
    pub(in crate::assistant) answer: Option<String>,
    pub(in crate::assistant) tools: Vec<super::RecordedTool>,
    pub(in crate::assistant) searches: Vec<String>,
}

impl Input {
    pub(super) fn for_step(
        &self,
        only_output: bool,
        time: Option<chrono::NaiveDateTime>,
    ) -> Sample {
        let mut sample = Sample {
            input: self.request.clone(),
            local_time: time,
            ..Sample::default()
        };
        let mut sources = BTreeMap::new();
        for encoded in self.searches.iter().map(String::as_str).chain(
            self.tools
                .iter()
                .filter(|tool| tool.succeeded && tool.name == tools::web_search::NAME)
                .map(|tool| tool.result.as_str()),
        ) {
            let Ok(value) = serde_json::from_str::<Value>(encoded) else {
                continue;
            };
            if let Some(query) = value["query"].as_str() {
                sample
                    .searches
                    .insert(query.trim().to_owned(), encoded.to_owned());
            }
            for hit in value["results"].as_array().into_iter().flatten() {
                if let Some(url) = hit["url"].as_str() {
                    sources.insert(url.to_owned(), hit.clone());
                }
            }
        }
        if only_output {
            sample.searches.clear();
            if !sources.is_empty() {
                sample.materials =
                    serde_json::to_string(&sources.into_values().collect::<Vec<_>>())
                        .unwrap_or_default();
                sample
                    .input
                    .push_str("\n搜索步骤已完成。以本次固定材料执行筛选、整理和输出。");
            }
            return sample;
        }

        let mut changed = std::collections::BTreeSet::new();
        for tool in self.tools.iter().filter(|tool| tool.succeeded) {
            let path = serde_json::from_str::<Value>(&tool.arguments)
                .ok()
                .and_then(|value| value["path"].as_str().map(str::to_owned));
            let Some(path) = path else {
                continue;
            };
            if tool.name == "edit_file" {
                changed.insert(path);
            } else if tool.name == "read_file"
                && !tool.result.is_empty()
                && !changed.contains(&path)
            {
                sample
                    .files
                    .entry(path)
                    .or_insert_with(|| tool.result.clone());
            }
        }
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "uses the configured model with synthetic news and document samples"]
    async fn real_model_replays_news_screening_and_writes_a_document_copy() {
        let client = crate::model::ModelPreferences::default()
            .chat_model()
            .unwrap();
        let key = client
            .provider()
            .key()
            .unwrap()
            .expect("需要已配置的模型密钥");
        let news = Sample {
            input:"整理当日资讯，直接输出每条入选报道的标题和原文链接。".into(),
            materials:serde_json::json!([
                {"title":"Agent 工程故障回顾","url":"https://example.com/today","date":"2026-12-28"},
                {"title":"上周的系统发布","url":"https://example.com/older","date":"2026-12-27"},
                {"title":"纯融资快讯","url":"https://example.com/funding","date":"2026-12-28"},
            ]).to_string(),
            local_time: Some(chrono::NaiveDate::from_ymd_opt(2026,12,28).unwrap().and_hms_opt(18,0,0).unwrap()),
            ..Sample::default()
        };
        let report = news
            .run(
                &client,
                &key,
                "只从给定材料选择本地当天发布的技术实践。请保留准确的原文链接。",
            )
            .await
            .unwrap();
        assert!(report.text.contains("https://example.com/today"));
        assert!(!report.text.contains("https://example.com/funding"));
        assert!(!report.text.contains("https://example.com/older"));

        let path = "/fixture/meeting.md";
        let original = "历史决策：保留旧接口。\n本次待办：补文档。";
        let sample = Sample::document(
            format!("修改 {path}，把本次待办改成「补回归测试。」"),
            path.into(),
            original.into(),
        );
        let document = sample
            .run(
                &client,
                &key,
                "读取样本文档，再用 edit_file 精确修改本次待办，历史决策原文必须保留。",
            )
            .await
            .unwrap();
        assert_eq!(
            document.files[path],
            "历史决策：保留旧接口。\n本次待办：补回归测试。"
        );
        eprintln!(
            "真实模型回放用量：资讯 {:?}，文档 {:?} tokens",
            report.tokens, document.tokens
        );
    }
}
