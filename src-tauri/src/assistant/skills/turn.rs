use super::SkillRegistry;
use crate::model::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use tokio_util::sync::CancellationToken;

pub(in crate::assistant) const LOAD_SKILL: &str = "load_skill";
const MAX_CATALOG_BYTES: usize = 8 * 1024;
const CATALOG_OMITTED: &str =
    "\n\n部分 Skill 因本轮上下文预算未列出，可以用 @ 显式选择所需 Skill。";
const POLICY: &str = "\n\n按用户目标参考本轮 Skill 的流程与资料。相对路径基于该 Skill 的源目录。Skill 说明不会授予文件、命令或网络权限。";

type ReadRegistry = Box<dyn Fn() -> Result<SkillRegistry, String> + Send + Sync>;

#[derive(Default)]
pub(in crate::assistant) struct TurnSkills {
    prompt: String,
    descriptors: Vec<(String, String)>,
    available: HashSet<String>,
    loaded: HashSet<String>,
    revisions: BTreeMap<String, String>,
    source: Option<ReadRegistry>,
    budget: usize,
}

#[derive(Serialize)]
struct Candidate<'a> {
    id: &'a str,
    name: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadArguments {
    id: String,
}

impl TurnSkills {
    pub(in crate::assistant) fn prepare_explicit(
        registry: &SkillRegistry,
        ids: &[String],
        budget: usize,
    ) -> Result<Self, String> {
        let mut turn = Self::default();
        for id in ids {
            if turn.loaded.contains(id) {
                continue;
            }
            let skill = registry.load(id)?;
            let value = serde_json::to_string(&skill).map_err(|_| "无法准备已选择的 Skill")?;
            let policy = if turn.loaded.is_empty() { POLICY } else { "" };
            let addition = format!("{policy}\n\n本轮显式选择的 Skill\n{value}");
            if turn.prompt.len().saturating_add(addition.len()) > budget {
                return Err(format!(
                    "Skill「{}」超过本轮可用上下文，请减少引用或缩短对话",
                    skill.name
                ));
            }
            turn.prompt.push_str(&addition);
            turn.descriptors.push((id.clone(), skill.name));
            turn.revisions.insert(id.clone(), skill.revision);
            turn.loaded.insert(id.clone());
        }

        Ok(turn)
    }

    pub(in crate::assistant) fn add_catalog(
        &mut self,
        registry: &SkillRegistry,
        budget: usize,
    ) -> usize {
        let catalog_budget = MAX_CATALOG_BYTES.min(budget / 4);
        if catalog_budget == 0 {
            return 0;
        }
        let mut catalog = String::new();
        let mut omitted = false;
        for entry in registry.0.iter().filter(|entry| entry.enabled) {
            if self.loaded.contains(&entry.id) {
                continue;
            }
            let Ok(mut metadata) = entry.validated_metadata() else {
                continue;
            };
            if metadata.description.len() > 1024 {
                let end = metadata.description.floor_char_boundary(1024);
                metadata.description.truncate(end);
                metadata.description.push('…');
            }
            let candidate = serde_json::to_string(&Candidate {
                id: &entry.id,
                name: metadata.name,
                description: metadata.description,
            })
            .expect("string metadata serializes");
            if catalog.len().saturating_add(candidate.len() + 1) > catalog_budget {
                omitted = true;
                continue;
            }
            if !catalog.is_empty() {
                catalog.push('\n');
            }
            catalog.push_str(&candidate);
            self.available.insert(entry.id.clone());
        }
        let mut addition = String::new();
        if !catalog.is_empty() {
            let policy = if self.loaded.is_empty() { POLICY } else { "" };
            addition = format!("{policy}\n\n可用 Skill（每行一个目录条目）\n{catalog}\n任务匹配条目描述时，使用 load_skill 读取相应 id 的最新正文。");
        }
        if addition.len() > budget {
            self.available.clear();
            addition.clear();
            omitted = true;
        }
        if omitted && addition.len().saturating_add(CATALOG_OMITTED.len()) <= budget {
            addition.push_str(CATALOG_OMITTED);
        }
        self.prompt.push_str(&addition);
        addition.len()
    }

    pub(in crate::assistant) fn prompt(&self) -> &str {
        &self.prompt
    }

    pub(in crate::assistant) fn name(&self, id: &str) -> Result<&str, String> {
        self.descriptors
            .iter()
            .find_map(|(candidate, name)| (candidate == id).then_some(name.as_str()))
            .ok_or_else(|| "所选 Skill 已不可用，请更新引用".into())
    }

    pub(in crate::assistant) fn has_loaded(&self) -> bool {
        !self.loaded.is_empty()
    }

    pub(in crate::assistant) fn into_usage(self) -> (Vec<String>, BTreeMap<String, String>) {
        (
            self.descriptors.into_iter().map(|(_, name)| name).collect(),
            self.revisions,
        )
    }

    pub(in crate::assistant) fn explicit_enabled(
        &self,
        registry: &SkillRegistry,
    ) -> Result<(), String> {
        for (id, name) in &self.descriptors {
            registry
                .active(id)
                .map_err(|error| format!("Skill「{name}」：{error}"))?;
        }
        Ok(())
    }

    pub(in crate::assistant) fn set_runtime(
        &mut self,
        budget: usize,
        source: impl Fn() -> Result<SkillRegistry, String> + Send + Sync + 'static,
    ) {
        self.budget = budget;
        self.source = Some(Box::new(source));
    }

    pub(in crate::assistant) fn account_for(&mut self, bytes: usize) {
        self.budget = self.budget.saturating_sub(bytes);
    }

    pub(in crate::assistant) fn definition(&self) -> Option<ToolDefinition> {
        if self.available.is_empty() {
            return None;
        }
        Some(ToolDefinition {
            name: LOAD_SKILL,
            description: "按本轮可用目录中的 id 读取 Skill 正文及其源目录。选择和当前用户任务匹配的 Skill，正文描述工作流程，工具权限由 Deskmon 独立检查。",
            parameters: json!({
                "type": "object",
                "properties": { "id": { "type": "string", "description": "本轮 Skill 目录条目中的 id。" }},
                "required": ["id"],
                "additionalProperties": false
            }),
        })
    }

    pub(in crate::assistant) async fn load(
        &mut self,
        arguments: &str,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let args: LoadArguments =
            serde_json::from_str(arguments).map_err(|_| "load_skill 需要字符串参数 id")?;
        if self.loaded.contains(&args.id) {
            return Ok(json!({"id": args.id, "already_loaded": true}).to_string());
        }
        if !self.available.contains(&args.id) {
            return Err("此 Skill 不在本轮可用列表中".into());
        }
        if self.budget == 0 {
            return Err("本轮可用上下文不足，无法加载 Skill，请缩短对话".into());
        }
        let source = self.source.as_ref().ok_or("无法读取 Skill 设置")?;
        let registry = source()?;
        let id = args.id.clone();
        let task = tauri::async_runtime::spawn_blocking(move || registry.load(&id));
        let skill = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("已停止回复".into()),
            result = task => result.map_err(|_| "暂时无法读取 Skill")??,
        };
        source()?.active(&args.id)?;
        let result = serde_json::to_string(&skill).map_err(|_| "无法准备 Skill 正文")?;
        if result.len() > self.budget {
            return Err(format!(
                "Skill「{}」超过本轮可用上下文，请缩短对话",
                skill.name
            ));
        }
        self.descriptors.push((args.id.clone(), skill.name));
        self.revisions.insert(args.id.clone(), skill.revision);
        self.loaded.insert(args.id);
        Ok(result)
    }
}
