use super::{
    index::{File, Keywords, Match},
    turn::validate_queries,
    Snapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fmt::Write, sync::Arc};

const MAX_BATCH_ITEMS: usize = 6;
const MAX_BATCH_BYTES: usize = 5_000;
const MAX_TURN_BYTES: usize = 48_000;
const MAX_REPORTED_PATHS: usize = 8;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Arguments {
    directory: String,
    filename_contains: String,
    queries: Vec<String>,
    full_document: bool,
}

#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    directory: String,
    filename_contains: String,
}

pub(super) struct Plan {
    scope: Scope,
    keywords: Option<Keywords>,
}

impl Plan {
    pub(super) fn parse(arguments: &str) -> Result<Option<Self>, String> {
        let args: Arguments = serde_json::from_str(arguments)
            .map_err(|_| "请提供核对关键词 queries，继续下一批时传入 {}")?;
        if args.directory.trim_start().starts_with('/') {
            return Err("请用资料集内的相对目录和文件名筛选条件".into());
        }
        let scope = Scope {
            directory: args.directory.trim().trim_end_matches('/').to_owned(),
            filename_contains: args.filename_contains.trim().to_owned(),
        };
        if scope.directory.len() > 768
            || scope.filename_contains.len() > 255
            || scope.directory.contains('\0')
            || scope.filename_contains.contains('\0')
            || (!scope.directory.is_empty()
                && scope
                    .directory
                    .split('/')
                    .any(|part| matches!(part, "" | "." | "..")))
            || scope.filename_contains.contains('/')
        {
            return Err("请用资料集内的相对目录和文件名筛选条件".into());
        }
        if args.full_document && args.queries.is_empty() {
            return Ok(Some(Self {
                scope,
                keywords: None,
            }));
        }
        if !args.full_document && args.queries.is_empty() && scope == Scope::default() {
            return Ok(None);
        }
        if args.full_document {
            return Err("请按关键词核对，或在用户明确要求全文时核对全文".into());
        }
        validate_queries(&args.queries)?;
        let keywords = Keywords::new(&args.queries).ok_or("请提供包含文字或数字的核对关键词")?;
        Ok(Some(Self {
            scope,
            keywords: Some(keywords),
        }))
    }
}

#[derive(Clone)]
pub(super) struct Coverage {
    scope: Scope,
    keywords: Option<Keywords>,
    files: Arc<[File]>,
    unreadable: usize,
    position: Position,
    confirmed: Position,
    remaining_bytes: usize,
    pub(super) open: bool,
}

#[derive(Clone, Copy, Default)]
struct Position {
    file: usize,
    after: i64,
    checked: usize,
    partial: usize,
}

impl Position {
    fn advance(self, file: &File, after: i64, complete: bool) -> Self {
        if !complete {
            return Self { after, ..self };
        }
        Self {
            file: self.file + 1,
            after: 0,
            checked: self.checked + usize::from(file.failure.is_none() && file.missing.is_none()),
            partial: self.partial + usize::from(file.missing.is_some()),
        }
    }
}

#[derive(Serialize)]
struct Counts {
    total: usize,
    checked: usize,
    partial: usize,
    unreadable: usize,
    unchecked: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileBatch<'a> {
    relative_path: &'a str,
    missing: &'a Option<String>,
    failure: &'a Option<String>,
    complete: bool,
    evidence: Vec<Value>,
}

impl Coverage {
    pub(super) fn matches_plan(&self, plan: &Plan) -> bool {
        self.scope == plan.scope && self.keywords == plan.keywords
    }

    pub(super) fn new(snapshot: &Snapshot, plan: Plan) -> Result<Self, String> {
        let Plan { scope, keywords } = plan;
        let files: Arc<[File]> = snapshot
            .manifest(&scope.directory, &scope.filename_contains.to_lowercase())?
            .into();
        let unreadable = files.iter().filter(|file| file.failure.is_some()).count();
        Ok(Self {
            scope,
            keywords,
            files,
            unreadable,
            position: Position::default(),
            confirmed: Position::default(),
            remaining_bytes: MAX_TURN_BYTES,
            open: true,
        })
    }

    pub(super) fn read_batch(
        &mut self,
        snapshot: &Snapshot,
        first_citation: usize,
        room: usize,
        has_more_calls: bool,
    ) -> Result<(String, Vec<Match>), String> {
        let room = room.min(MAX_BATCH_BYTES).min(self.remaining_bytes);
        let mut position = self.position;
        let mut files: Vec<FileBatch<'_>> = Vec::new();
        let mut cited = Vec::new();
        let mut last_file = None;
        let mut output = self.output(&files, position, false);
        if output.len() > room {
            self.open = false;
            return Err("本轮上下文没有足够容量核对更多文件".into());
        }
        for _ in 0..MAX_BATCH_ITEMS {
            let Some(file) = self.files.get(position.file) else {
                break;
            };
            let passages = if file.failure.is_some() {
                Vec::new()
            } else {
                snapshot.file_passages(
                    &file.relative_path,
                    position.after,
                    2,
                    self.keywords.as_ref(),
                )?
            };
            let complete = passages.len() < 2;
            let passage = passages.into_iter().next();
            let after = passage.as_ref().map_or(position.after, |hit| hit.id);
            let next = position.advance(file, after, complete);
            let mut candidate = files.clone();
            if last_file != Some(position.file) {
                candidate.push(FileBatch {
                    relative_path: &file.relative_path,
                    missing: &file.missing,
                    failure: &file.failure,
                    complete,
                    evidence: Vec::new(),
                });
            }
            let batch_file = candidate.last_mut().expect("file was added to the batch");
            batch_file.complete = complete;
            if let Some(hit) = &passage {
                batch_file.evidence.push(json!({
                    "marker": format!("[资料{}]", first_citation + cited.len()),
                    "location": hit.location,
                    "excerpt": hit.excerpt,
                }));
            }
            let response = self.output(&candidate, next, false);
            if response.len() > room {
                break;
            }
            last_file = Some(position.file);
            files = candidate;
            position = next;
            output = response;
            cited.extend(passage);
        }
        self.open = has_more_calls
            && last_file.is_some()
            && position.file < self.files.len()
            && self.remaining_bytes.saturating_sub(output.len()) >= 256;
        if self.open {
            output = self.output(&files, position, true);
        }
        self.remaining_bytes -= output.len();
        self.position = position;
        Ok((output, cited))
    }

    pub(super) fn confirm(&mut self) {
        self.confirmed = self.position;
    }

    fn counts(&self, position: Position) -> Counts {
        let total = self.files.len();
        let partial = position.partial + usize::from(position.after != 0);
        Counts {
            total,
            checked: position.checked,
            partial,
            unreadable: self.unreadable,
            unchecked: total - position.checked - partial - self.unreadable,
        }
    }

    fn output(&self, files: &[FileBatch<'_>], position: Position, can_continue: bool) -> String {
        json!({
            "scope": self.scope,
            "mode": if self.keywords.is_some() { "focused" } else { "fullDocument" },
            "coverage": self.counts(position),
            "canContinue": can_continue,
            "files": files,
        })
        .to_string()
    }

    pub(super) fn report(&self) -> String {
        let position = self.confirmed;
        let counts = self.counts(position);
        let mut report = format!(
            "**Deskmon 资料集核对记录**

已核对 {} / {} 份；部分核对 {} 份；无法读取 {} 份；尚未核对 {} 份。",
            counts.checked, counts.total, counts.partial, counts.unreadable, counts.unchecked,
        );
        if !self.scope.directory.is_empty() {
            let _ = write!(report, " 目录为 {}。", inline_code(&self.scope.directory));
        }
        if !self.scope.filename_contains.is_empty() {
            let _ = write!(
                report,
                " 文件名含 {}。",
                inline_code(&self.scope.filename_contains)
            );
        }
        if self.scope == Scope::default() {
            report.push_str(" 范围为整个资料集。");
        }
        if self.keywords.is_some() {
            report.push_str(" 按关键词核对各文件的匹配片段。");
        }
        append_paths(
            &mut report,
            "无法读取",
            counts.unreadable,
            self.files.iter().filter_map(|file| {
                file.failure
                    .as_deref()
                    .map(|reason| (&*file.relative_path, Some(reason)))
            }),
        );
        append_paths(
            &mut report,
            "部分核对",
            counts.partial,
            self.files[..position.file]
                .iter()
                .filter_map(|file| {
                    file.missing
                        .as_deref()
                        .map(|reason| (&*file.relative_path, Some(reason)))
                })
                .chain(
                    self.files
                        .get(position.file)
                        .filter(|_| position.after != 0)
                        .map(|file| (&*file.relative_path, Some("还有原文未核对"))),
                ),
        );
        let unchecked_start = position.file + usize::from(position.after != 0);
        append_paths(
            &mut report,
            "尚未核对",
            counts.unchecked,
            self.files[unchecked_start..]
                .iter()
                .filter(|file| file.failure.is_none())
                .map(|file| (&*file.relative_path, None)),
        );
        report
    }
}

fn append_paths<'a>(
    report: &mut String,
    label: &str,
    count: usize,
    files: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) {
    if count == 0 {
        return;
    }
    let _ = write!(report, "\n\n{label} ");
    for (index, (path, reason)) in files.take(MAX_REPORTED_PATHS).enumerate() {
        if index > 0 {
            report.push_str("；");
        }
        report.push_str(&inline_code(path));
        if let Some(reason) = reason {
            let _ = write!(report, "（{}）", inline_code(reason));
        }
    }
    if count > MAX_REPORTED_PATHS {
        let _ = write!(report, " 等共 {count} 份");
    }
    report.push('。');
}

fn inline_code(text: &str) -> String {
    let fence = "`".repeat(text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0) + 1);
    format!("{fence} {text} {fence}")
}
