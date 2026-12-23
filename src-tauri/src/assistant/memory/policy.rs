use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[path = "policy/context.rs"]
mod context;

pub(crate) use context::history_prompt_with_ids;
pub(super) use context::shared_term;

pub(crate) const TOOL_NAME: &str = "propose_memory";
const MAX_PROPOSALS: usize = 12;
const MAX_ARGUMENTS: usize = 32 * 1024;
pub(super) const MAX_TEXT: usize = 2 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposals<P> {
    proposals: Vec<P>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ParseError {
    ArgumentsTooLarge,
    InvalidArguments,
    TooManyProposals,
}

pub(crate) fn parse_proposals<P: DeserializeOwned>(raw: &str) -> Result<Vec<P>, ParseError> {
    let batch = parse_proposal_batch(raw, |batch: &Proposals<P>| batch.proposals.len())?;
    Ok(batch.proposals)
}

pub(super) fn parse_proposal_batch<B: DeserializeOwned>(
    raw: &str,
    count: impl FnOnce(&B) -> usize,
) -> Result<B, ParseError> {
    if raw.len() > MAX_ARGUMENTS {
        return Err(ParseError::ArgumentsTooLarge);
    }
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("\x60\x60\x60json")
        .or_else(|| raw.strip_prefix("\x60\x60\x60"))
        .and_then(|body| body.strip_suffix("\x60\x60\x60"))
        .unwrap_or(raw);
    let batch = serde_json::from_str(raw).map_err(|_| ParseError::InvalidArguments)?;
    if count(&batch) > MAX_PROPOSALS {
        return Err(ParseError::TooManyProposals);
    }
    Ok(batch)
}

pub(super) fn field(value: &str, limit: usize) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > limit
        || value
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return None;
    }
    Some(value.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub(super) fn contains_credential(text: &str) -> bool {
    let text = text.to_lowercase();
    const PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "akia",
        "glpat-",
    ];
    if PREFIXES.iter().any(|prefix| {
        text.match_indices(prefix).any(|(start, found)| {
            text[start + found.len()..]
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
                .take(12)
                .count()
                == 12
        })
    }) || contains_any(
        &text,
        &[
            "-----begin private key-----",
            "-----begin openssh private key-----",
        ],
    ) {
        return true;
    }
    [
        "密码",
        "口令",
        "api key",
        "api_key",
        "password",
        "access token",
        "secret key",
    ]
    .into_iter()
    .any(|key| {
        text.match_indices(key).any(|(start, found)| {
            let rest = text[start + found.len()..].trim_start();
            rest.strip_prefix(['：', ':', '=', '是', '为'])
                .is_some_and(|value| {
                    value
                        .trim_start_matches(|ch: char| {
                            ch.is_whitespace() || matches!(ch, '"' | '\'' | '「' | '\x60')
                        })
                        .chars()
                        .take(4)
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
                        && value.trim().chars().count() >= 4
                })
        })
    })
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}
