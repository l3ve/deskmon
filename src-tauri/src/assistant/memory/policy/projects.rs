use super::{contains_any, field, folded, ProposalScope, ScopeHint, MAX_PROJECT_PATH, MAX_TERM};
use crate::assistant::memory::{Scope, ScopeTarget, Snapshot};
use std::{collections::HashSet, path::Path};

pub(super) fn scope_id(scope: &Scope) -> Option<u64> {
    match scope {
        Scope::Global => None,
        Scope::Project { id, .. } => Some(*id),
    }
}

enum ProjectMatch {
    None,
    Known(u64),
    New(ScopeTarget),
    Ambiguous,
}

pub(crate) fn select_project(snapshot: &Snapshot, current: &str, recent: &[String]) -> Option<u64> {
    match recent_project(snapshot, current, recent) {
        ProjectMatch::Known(id) => Some(id),
        _ => None,
    }
}

pub(crate) fn discover_project(
    snapshot: &Snapshot,
    current: &str,
    recent: &[String],
) -> Option<ScopeTarget> {
    match recent_project(snapshot, current, recent) {
        ProjectMatch::New(target) => Some(target),
        _ => None,
    }
}

fn recent_project(snapshot: &Snapshot, current: &str, recent: &[String]) -> ProjectMatch {
    for text in std::iter::once(current).chain(recent.iter().rev().map(String::as_str)) {
        match match_project(snapshot, text) {
            ProjectMatch::None => {}
            found => return found,
        }
    }
    ProjectMatch::None
}

fn match_project(snapshot: &Snapshot, text: &str) -> ProjectMatch {
    let mut selected = HashSet::new();
    let mut discovered = Vec::new();
    let mut compared = HashSet::new();
    let mut unrecognized_target = false;
    for clause in text
        .split("\x60\x60\x60")
        .step_by(2)
        .flat_map(str::lines)
        .filter(|line| !line.trim_start().starts_with('>'))
        .flat_map(|line| line.split(['。', '！', '？', '；', ',', '，', ';']))
    {
        let original = clause;
        let clause = folded(original);
        if clause.is_empty() {
            continue;
        }
        let matches = mentioned_projects(snapshot, &clause);
        let multiple = contains_any(
            &clause,
            &[
                " 和 ", " 与 ", "以及", "、", " and ", " or ", " versus ", " vs ",
            ],
        );
        if is_incidental(&clause) {
            if contains_any(&clause, &["比较", "对比", "compare", " versus ", " vs "]) {
                if multiple {
                    return ProjectMatch::Ambiguous;
                }
                for scope in snapshot
                    .scopes
                    .iter()
                    .filter(|scope| scope_id(scope).is_some_and(|id| matches.contains(&id)))
                {
                    if let Scope::Project { name, path, .. } = scope {
                        let target = path
                            .as_ref()
                            .filter(|path| path_appears(&clause, &path.to_lowercase()));
                        compared.insert(target.unwrap_or(name).to_lowercase());
                    }
                }
            }
            continue;
        }
        if multiple && switching_target(&clause) {
            return ProjectMatch::Ambiguous;
        }
        if matches.is_empty() && switching_target(&clause) {
            if let Some(target) = named_project(original) {
                if !discovered.contains(&target) {
                    discovered.push(target);
                }
            } else {
                unrecognized_target = true;
            }
        } else if let Some(target) = named_project(original) {
            let known_name = matches.iter().any(|id| snapshot.scopes.iter().any(|scope| {
                matches!((scope, &target),
                    (Scope::Project { id: known, name, .. }, ScopeTarget::NewProject { name: new, .. })
                    if id == known && folded(name) == folded(new))
            }));
            if !known_name && !discovered.contains(&target) {
                discovered.push(target);
            }
        }
        selected.extend(matches);
    }
    if unrecognized_target || selected.len() + discovered.len() > 1 {
        return ProjectMatch::Ambiguous;
    }
    if selected.len() == 1 {
        return ProjectMatch::Known(*selected.iter().next().unwrap());
    }
    if let Some(target) = discovered.pop() {
        return ProjectMatch::New(target);
    }
    if compared.len() > 1 {
        return ProjectMatch::Ambiguous;
    }
    ProjectMatch::None
}

fn named_project(clause: &str) -> Option<ScopeTarget> {
    const LEADS: &[&str] = &[
        "接下来处理",
        "现在处理",
        "开始处理",
        "正在处理",
        "接下来改",
        "接下来做",
        "切换到",
        "换到",
        "切到",
        "现在做",
        "在处理",
        "再处理",
        "处理",
        "work on the ",
        "working on the ",
        "work on ",
        "working on ",
        "switch to ",
        "now handling ",
        "project ",
        "repo ",
    ];
    let clause = clause.trim();
    let lowercase = clause.to_lowercase();
    let (target, project_lead) = LEADS
        .iter()
        .find_map(|lead| {
            lowercase
                .strip_prefix(lead)
                .map(|_| (&clause[lead.len()..], *lead))
        })
        .unwrap_or((clause, ""));
    let target = target.trim();
    let target = target
        .strip_prefix("新项目")
        .or_else(|| target.strip_prefix("新仓库"))
        .unwrap_or(target)
        .trim();
    let markers = [" 项目", "项目", " 仓库", "仓库", " project", " repo"];
    let end = markers
        .iter()
        .filter_map(|marker| target.to_lowercase().find(marker))
        .min();
    let raw = match end {
        Some(end) => &target[..end],
        None if !project_lead.is_empty()
            && (target.starts_with('/') || project_lead.ends_with(' ')) =>
        {
            target.split_whitespace().next()?
        }
        None => return None,
    };
    let raw = raw.trim().trim_matches(['`', '「', '」', '"', '“', '”']);
    let name = if raw.starts_with('/') {
        let path = field(raw, MAX_PROJECT_PATH)?;
        let name = Path::new(raw).file_name()?.to_str()?.to_owned();
        return Some(ScopeTarget::NewProject {
            name,
            path: Some(path),
        });
    } else {
        field(raw, MAX_TERM)?
    };
    if !name.chars().any(char::is_alphabetic)
        || name
            .chars()
            .any(|ch| !(ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.')))
        || contains_any(
            &name,
            &[
                "和",
                "以及",
                "另一个",
                "这个",
                "那个",
                "当前",
                "此项目",
                "两个",
                "多个",
            ],
        )
        || [
            "本", "此", "新", "该", "the", "this", "that", "another", "new", "current",
        ]
        .contains(&name.to_lowercase().as_str())
    {
        return None;
    }
    // Unmarked Chinese fragments often describe a task rather than name a project.
    if project_lead.is_empty() && !name.chars().any(|ch| ch.is_ascii_alphabetic()) && raw == clause
    {
        return None;
    }
    Some(ScopeTarget::NewProject { name, path: None })
}

fn mentioned_projects(snapshot: &Snapshot, clause: &str) -> Vec<u64> {
    let mentioned_paths: Vec<_> = snapshot
        .scopes
        .iter()
        .filter_map(|scope| match scope {
            Scope::Project {
                id,
                name,
                path: Some(path),
            } if path_appears(clause, &path.to_lowercase()) => Some((*id, name, path)),
            _ => None,
        })
        .collect();
    let distinct_paths: Vec<_> = mentioned_paths
        .iter()
        .filter(|(_, _, path)| {
            !mentioned_paths.iter().any(|(_, _, child)| {
                child.len() > path.len()
                    && child.starts_with(&format!("{}/", path.trim_end_matches('/')))
            })
        })
        .collect();
    let mut ids = distinct_paths
        .iter()
        .map(|(id, _, _)| *id)
        .collect::<Vec<_>>();
    for scope in &snapshot.scopes {
        if let Scope::Project { id, name, .. } = scope {
            if project_name_appears(clause, &name.to_lowercase())
                && !distinct_paths
                    .iter()
                    .any(|(_, exact_name, _)| exact_name.eq_ignore_ascii_case(name))
                && !mentioned_paths
                    .iter()
                    .any(|(exact_id, _, _)| exact_id == id)
            {
                ids.push(*id);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn project_name_appears(clause: &str, name: &str) -> bool {
    clause.match_indices(name).any(|(start, part)| {
        let end = start + part.len();
        if clause[..start].ends_with('/') || clause[end..].starts_with('/') {
            return false;
        }
        let before = clause[..start]
            .char_indices()
            .next_back()
            .map_or(start, |(i, _)| i);
        let after = end + clause[end..].chars().next().map_or(0, char::len_utf8);
        word_appears(&clause[before..after], name)
    })
}

fn is_incidental(clause: &str) -> bool {
    contains_any(
        clause,
        &[
            "比如",
            "例如",
            "举例",
            "为例",
            "做参考",
            "作为参考",
            "对比",
            "比较",
            "compare ",
            "for example",
            "such as",
            " versus ",
            " vs ",
        ],
    )
}

fn switching_target(clause: &str) -> bool {
    contains_any(
        clause,
        &[
            "切换到",
            "换到",
            "切到",
            "另一个项目",
            "新项目",
            "新仓库",
            "switch to",
            "new project",
        ],
    ) || (contains_any(
        clause,
        &["接下来处理", "现在处理", "开始处理", "接下来改", "接下来做"],
    ) && contains_any(clause, &["项目", "仓库"])
        && !contains_any(
            clause,
            &[
                "这个项目",
                "当前项目",
                "本项目",
                "这个仓库",
                "当前仓库",
                "本仓库",
            ],
        ))
}

pub(super) fn word_appears(text: &str, word: &str) -> bool {
    !word.is_empty()
        && text.match_indices(word).any(|(start, part)| {
            let before = text[..start].chars().next_back();
            let after = text[start + part.len()..].chars().next();
            let identifier = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
            let starts_ascii = word.starts_with(identifier);
            let ends_ascii = word.ends_with(identifier);
            (!starts_ascii || !before.is_some_and(identifier))
                && (!ends_ascii || !after.is_some_and(identifier))
        })
}

fn path_appears(text: &str, path: &str) -> bool {
    let path = path.trim_end_matches('/');
    !path.is_empty()
        && text.match_indices(path).any(|(start, part)| {
            let before = text[..start].chars().next_back();
            let after = text[start + part.len()..].chars().next();
            let segment =
                |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~');
            !before.is_some_and(|ch| segment(ch) || ch == '/') && !after.is_some_and(segment)
        })
}

pub(super) fn proposal_scope(
    hint: ScopeHint<'_>,
    snapshot: &Snapshot,
    statement: &str,
    project: Option<u64>,
    discovered: Option<&ScopeTarget>,
) -> Option<ScopeTarget> {
    let original = statement;
    let statement = folded(original);
    if contains_any(
        &statement,
        &[
            "我常住",
            "我住在",
            "我居住",
            "我的常住地",
            "我叫",
            "我的母语",
            "我长期",
            "我的家乡",
            "我来自",
            "我姓",
            "我出生",
            "我的职业",
            "我从事",
            "i live in ",
            "i am based in ",
            "i'm based in ",
            "i grew up in ",
            "my name is ",
            "my native language",
            "所有项目",
            "任何项目",
            "全局",
            "across projects",
            "all projects",
        ],
    ) {
        return Some(ScopeTarget::Global);
    }
    let limited = matches!(hint.scope, ProposalScope::Project)
        || contains_any(
            &statement,
            &[
                "这个项目",
                "本项目",
                "此项目",
                "本仓库",
                "这个仓库",
                "this project",
                "this repo",
            ],
        );
    match match_project(snapshot, original) {
        ProjectMatch::Known(id) => {
            let named_target = snapshot.scopes.iter().any(|scope| {
                matches!(scope, Scope::Project { id: scope_id, name, path }
                    if *scope_id == id && (bound_to_name(&statement, &name.to_lowercase())
                        || path.as_deref().is_some_and(|path| path_appears(&statement, &path.to_lowercase()))))
            });
            if !matches!(hint.scope, ProposalScope::Global) || limited || named_target {
                return Some(ScopeTarget::Project { id });
            }
        }
        ProjectMatch::New(scope) => return Some(scope),
        ProjectMatch::Ambiguous => return None,
        _ => {}
    }
    if matches!(hint.scope, ProposalScope::Global) && !limited {
        return Some(ScopeTarget::Global);
    }
    if let Some(ScopeTarget::NewProject { name, path }) = discovered {
        let consistent_name = hint
            .project_name
            .is_none_or(|hint| folded(hint) == folded(name));
        let consistent_path = hint
            .project_path
            .is_none_or(|hint| path.as_deref() == Some(hint.trim()));
        if consistent_name && consistent_path {
            return discovered.cloned();
        }
        return None;
    }
    if limited {
        if let Some(path) = hint
            .project_path
            .filter(|path| field(path, MAX_PROJECT_PATH).is_some())
        {
            let path = path.trim();
            if !Path::new(path).is_absolute() || !path_appears(&statement, &folded(path)) {
                return None;
            }
            let name = Path::new(path).file_name()?.to_str()?.to_owned();
            return Some(ScopeTarget::NewProject {
                name,
                path: Some(path.into()),
            });
        }
        if let Some(name) = hint.project_name.and_then(|n| field(n, MAX_TERM)) {
            let hinted = name.to_lowercase();
            if word_appears(&statement, &hinted)
                && !is_incidental(&statement)
                && (contains_any(&statement, &["项目", "仓库", "project", "repo"])
                    || statement.contains(&format!("{hinted} 的"))
                    || statement.contains(&format!("{hinted}的"))
                    || statement.contains(&format!("{hinted}'s")))
            {
                return Some(ScopeTarget::NewProject { name, path: None });
            }
            let consistent = snapshot.scopes.iter().find_map(|scope| match scope {
                Scope::Project { id, name, .. }
                    if Some(*id) == project && name.eq_ignore_ascii_case(&hinted) =>
                {
                    Some(*id)
                }
                _ => None,
            });
            return consistent.map(|id| ScopeTarget::Project { id });
        }
        return project.map(|id| ScopeTarget::Project { id });
    }
    Some(project.map_or(ScopeTarget::Global, |id| ScopeTarget::Project { id }))
}

fn bound_to_name(statement: &str, name: &str) -> bool {
    ["项目", "仓库", "的", "repo", "project", "'s"]
        .into_iter()
        .any(|suffix| {
            statement.contains(&format!("{name}{suffix}"))
                || statement.contains(&format!("{name} {suffix}"))
        })
        || ["在", "对", "针对", "for "].into_iter().any(|prefix| {
            statement.contains(&format!("{prefix}{name}"))
                || statement.contains(&format!("{prefix} {name}"))
        })
}
