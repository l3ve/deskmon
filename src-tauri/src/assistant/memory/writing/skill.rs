use crate::assistant::{skills, trace::TraceContext};
use serde_json::json;
use std::{borrow::Cow, path::Path, sync::OnceLock};

const BUNDLED_SKILL: &[u8] = include_bytes!("memory/SKILL.md");

pub(in crate::assistant::memory) struct ExtractionSkill {
    pub(in crate::assistant::memory) instructions: Cow<'static, str>,
    pub(in crate::assistant::memory) included_in_prompt: bool,
    fallback: Option<&'static str>,
}

impl ExtractionSkill {
    pub(in crate::assistant::memory) fn select(app_data: Option<&Path>, budget: usize) -> Self {
        let fits = |body: &str| body.len() + 2 <= budget;
        let fallback = match local_instructions(app_data) {
            Ok(Some(body)) if body.trim().is_empty() => "override_invalid",
            Ok(Some(body)) if fits(&body) => {
                return Self {
                    instructions: Cow::Owned(body),
                    included_in_prompt: true,
                    fallback: None,
                };
            }
            Ok(Some(_)) => "override_over_budget",
            Ok(None) => "override_missing",
            Err(reason) => reason,
        };
        let instructions = bundled_instructions();
        Self {
            instructions: Cow::Borrowed(instructions),
            included_in_prompt: fits(instructions),
            fallback: Some(fallback),
        }
    }

    pub(in crate::assistant::memory) fn record(&self, trace: &TraceContext) {
        trace.record("memory_skill", || {
            json!({
                "source": if self.fallback.is_some() { "bundled" } else { "local" },
                "includedInPrompt": self.included_in_prompt,
                "notIncludedReason": (!self.included_in_prompt).then_some("budget"),
                "fallbackReason": self.fallback,
            })
        });
    }
}

fn local_instructions(app_data: Option<&Path>) -> Result<Option<String>, &'static str> {
    let directory = app_data
        .ok_or("app_data_unavailable")?
        .canonicalize()
        .map_err(|_| "app_data_unavailable")?;
    skills::read_optional_instructions(&directory.join("skills").join("memory"))
        .map_err(|_| "override_invalid")
}

fn bundled_instructions() -> &'static str {
    static INSTRUCTIONS: OnceLock<String> = OnceLock::new();
    INSTRUCTIONS.get_or_init(|| {
        let body = skills::parse_instructions(BUNDLED_SKILL.to_vec())
            .expect("the bundled Memory Skill must be a valid Skill document");
        assert!(
            !body.trim().is_empty(),
            "the bundled Memory Skill must have a body"
        );
        body
    })
}
