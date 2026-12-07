use super::{passages, CollectionRoot};
use rusqlite::{params, Connection, OpenFlags, Transaction};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempPath;
use tokio_util::sync::CancellationToken;

const INDEX_DIRECTORY: &str = "document-collection";

#[derive(Clone)]
pub(in crate::assistant) struct Snapshot(Arc<PublishedIndex>);

struct PublishedIndex {
    root: CollectionRoot,
    database: TempPath,
    files: FileSummary,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileSummary {
    readable_count: usize,
    issues: Vec<FileIssue>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileIssue {
    relative_path: String,
    reason: String,
    kind: FileIssueKind,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
enum FileIssueKind {
    Partial,
    Failed,
}

#[derive(Clone)]
pub(super) struct Match {
    pub(super) id: i64,
    pub(super) relative_path: String,
    pub(super) location: passages::Location,
    pub(super) excerpt: String,
}

impl Snapshot {
    pub(in crate::assistant) fn build(
        root: CollectionRoot,
        app_data: &Path,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let directory = app_data.join(INDEX_DIRECTORY);
        fs::create_dir_all(&directory).map_err(index_error)?;
        let database = tempfile::Builder::new()
            .prefix("index-")
            .suffix(".sqlite3")
            .tempfile_in(directory)
            .map_err(index_error)?
            .into_temp_path();
        let mut connection = Connection::open(&database).map_err(index_error)?;
        let transaction = connection.transaction().map_err(index_error)?;
        transaction
            .execute_batch(
                "CREATE TABLE files (
                    relative_path TEXT PRIMARY KEY NOT NULL,
                    failure TEXT,
                    missing TEXT
                 );
                 CREATE TABLE passages (
                    id INTEGER PRIMARY KEY,
                    relative_path TEXT NOT NULL REFERENCES files(relative_path),
                    location TEXT NOT NULL,
                    excerpt TEXT NOT NULL
                 );
                 CREATE VIRTUAL TABLE passage_terms USING fts5(terms, tokenize='unicode61');",
            )
            .map_err(index_error)?;

        let mut files = FileSummary::default();
        root.visit(cancel, passages::supports, |path, file| {
            let relative = path.to_string_lossy();
            let parsed = file
                .map_err(|error| format!("无法打开：{error}"))
                .and_then(|file| passages::parse(path, file));
            match parsed {
                Ok(parsed) => {
                    insert_file(&transaction, &relative, None, parsed.missing.as_deref())?;
                    for passage in parsed.passages {
                        insert_passage(&transaction, &relative, passage)?;
                    }
                    files.readable_count += 1;
                    if let Some(reason) = parsed.missing {
                        files.issues.push(FileIssue {
                            relative_path: relative.into_owned(),
                            reason,
                            kind: FileIssueKind::Partial,
                        });
                    }
                }
                Err(reason) => {
                    insert_file(&transaction, &relative, Some(&reason), None)?;
                    files.issues.push(FileIssue {
                        relative_path: relative.into_owned(),
                        reason,
                        kind: FileIssueKind::Failed,
                    });
                }
            }
            Ok(())
        })
        .map_err(|error| format!("无法建立资料集索引：{error}"))?;
        transaction.commit().map_err(index_error)?;
        files
            .issues
            .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(Self(Arc::new(PublishedIndex {
            root,
            database,
            files,
        })))
    }

    pub(super) fn files(&self) -> &FileSummary {
        &self.0.files
    }

    pub(super) fn root(&self) -> &CollectionRoot {
        &self.0.root
    }

    pub(super) fn search(&self, queries: &[String], limit: usize) -> Result<Vec<Match>, String> {
        let connection = Connection::open_with_flags(
            &self.0.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(search_error)?;
        let mut statement = connection
            .prepare(
                "SELECT passages.id, relative_path, location, excerpt
                   FROM passage_terms JOIN passages ON passages.id = passage_terms.rowid
                  WHERE passage_terms MATCH ?1 ORDER BY rank, passages.id LIMIT ?2",
            )
            .map_err(search_error)?;

        // Interleave independent fact queries so one common term cannot fill the entire result.
        let mut per_query = Vec::new();
        for query in queries {
            let mut seen = HashSet::new();
            let expression = terms(query, false)
                .into_iter()
                .filter(|term| seen.insert(term.clone()))
                .map(|term| format!("\"{term}\""))
                .collect::<Vec<_>>()
                .join(" OR ");
            if expression.is_empty() {
                continue;
            }
            let matches = statement
                .query_map(params![expression, limit as i64], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(search_error)?
                .map(|row| {
                    let (id, relative_path, location, excerpt) = row.map_err(search_error)?;
                    let location = serde_json::from_str(&location).map_err(search_error)?;
                    Ok(Match {
                        id,
                        relative_path,
                        location,
                        excerpt,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            per_query.push(matches.into_iter());
        }
        let mut seen = HashSet::new();
        let mut hits = Vec::new();
        while hits.len() < limit {
            let mut has_more = false;
            for hit in per_query.iter_mut().filter_map(Iterator::next) {
                has_more = true;
                if seen.insert(hit.id) {
                    hits.push(hit);
                    if hits.len() == limit {
                        break;
                    }
                }
            }
            if !has_more {
                break;
            }
        }
        Ok(hits)
    }
}

fn insert_file(
    transaction: &Transaction<'_>,
    relative: &str,
    failure: Option<&str>,
    missing: Option<&str>,
) -> Result<(), String> {
    transaction
        .execute(
            "INSERT INTO files VALUES (?1, ?2, ?3)",
            params![relative, failure, missing],
        )
        .map_err(index_error)?;
    Ok(())
}

fn insert_passage(
    transaction: &Transaction<'_>,
    relative: &str,
    passage: passages::Passage,
) -> Result<(), String> {
    let location = serde_json::to_string(&passage.location).map_err(index_error)?;
    let mut searchable_terms = terms(&passage.excerpt, true);
    if let Some(heading) = passage.location.heading() {
        searchable_terms.extend(terms(heading, true));
    }
    let name = PathBuf::from(relative);
    if let Some(stem) = name.file_stem().and_then(|stem| stem.to_str()) {
        searchable_terms.extend(terms(stem, true));
    }
    transaction
        .execute(
            "INSERT INTO passages (relative_path, location, excerpt) VALUES (?1, ?2, ?3)",
            params![relative, location, passage.excerpt],
        )
        .map_err(index_error)?;
    transaction
        .execute(
            "INSERT INTO passage_terms (rowid, terms) VALUES (?1, ?2)",
            params![transaction.last_insert_rowid(), searchable_terms.join(" ")],
        )
        .map_err(index_error)?;
    Ok(())
}

fn index_error(error: impl std::fmt::Display) -> String {
    format!("无法建立资料集索引：{error}")
}

fn search_error(_: impl std::fmt::Display) -> String {
    "资料集暂时无法检索，请稍后重试".into()
}

fn is_han(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af)
}

fn terms(text: &str, indexing: bool) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut previous_han = None;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if is_han(ch) {
            if !word.is_empty() {
                tokens.push(format!("w{word}"));
                word.clear();
            }
            if indexing || (previous_han.is_none() && !chars.peek().copied().is_some_and(is_han)) {
                tokens.push(format!("u{:x}", ch as u32));
            }
            if let Some(previous) = previous_han {
                tokens.push(format!("g{previous:x}z{:x}", ch as u32));
            }
            previous_han = Some(ch as u32);
        } else {
            previous_han = None;
            if ch.is_alphanumeric() {
                word.push(ch);
            } else if !word.is_empty() {
                tokens.push(format!("w{word}"));
                word.clear();
            }
        }
    }
    if !word.is_empty() {
        tokens.push(format!("w{word}"));
    }
    tokens
}
