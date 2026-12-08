use super::{
    passages, search, semantic_index,
    semantic_model::{self, EmbeddingModel},
    CollectionRoot, RetrievalMode, STORAGE_DIRECTORY,
};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const DATABASE_NAME: &str = "collection.sqlite3";

#[derive(Clone)]
pub(in crate::assistant) struct Snapshot {
    published: Arc<PublishedIndex>,
    encoder: Option<Arc<dyn EmbeddingModel>>,
    mode: RetrievalMode,
}

struct PublishedIndex {
    index: Index,
    revision: i64,
    semantic_version: Option<String>,
    reader: Mutex<Connection>,
    files: FileSummary,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileSummary {
    readable_count: usize,
    issues: Vec<FileIssue>,
    unreadable_directories: Vec<DirectoryIssue>,
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DirectoryIssue {
    pub(super) relative_path: PathBuf,
    pub(super) reason: String,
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

pub(super) struct SearchIndex<'a>(&'a Connection);

impl SearchIndex<'_> {
    pub(super) fn keyword_ids(&self, query: &str, limit: usize) -> Result<Vec<i64>, String> {
        let expression = keyword_expression(query);
        if expression.is_empty() {
            return Ok(Vec::new());
        }
        self.0
            .prepare_cached(
                "SELECT rowid FROM passage_terms WHERE passage_terms MATCH ?1 ORDER BY rank, rowid LIMIT ?2",
            )
            .map_err(search_error)?
            .query_map(params![expression, limit as i64], |row| row.get(0))
            .map_err(search_error)?
            .collect::<Result<_, _>>()
            .map_err(search_error)
    }

    pub(super) fn neighbor_ids(
        &self,
        model: &str,
        query: &semantic_model::Embedding,
        limit: usize,
    ) -> Result<Vec<i64>, String> {
        semantic_index::nearest(self.0, model, query, limit)
    }

    pub(super) fn file_paths(&self) -> Result<Vec<String>, String> {
        self.0
            .prepare_cached("SELECT relative_path FROM files ORDER BY relative_path")
            .map_err(search_error)?
            .query_map([], |row| row.get(0))
            .map_err(search_error)?
            .collect::<Result<_, _>>()
            .map_err(search_error)
    }

    pub(super) fn best_file_passage(&self, path: &str, query: &str) -> Result<Option<i64>, String> {
        self.0
            .prepare_cached(
                "SELECT COALESCE(
                    (SELECT id FROM passage_terms JOIN passages ON id = passage_terms.rowid
                      WHERE passage_terms MATCH ?2 AND relative_path = ?1 ORDER BY rank, id LIMIT 1),
                    (SELECT id FROM passages WHERE relative_path = ?1 ORDER BY id LIMIT 1)
                )",
            )
            .map_err(search_error)?
            .query_row(params![path, keyword_expression(query)], |row| row.get(0))
            .map_err(search_error)
    }

    pub(super) fn identifier_ids(
        &self,
        token: &str,
        limit: usize,
        mut is_exact: impl FnMut(&Match) -> bool,
    ) -> Result<Vec<i64>, String> {
        // FTS narrows the scan. Ranking verifies the punctuation and boundaries
        // against the original excerpt or heading.
        let phrase = format!("\"{}\"", terms(token, false).join(" "));
        let mut statement = self
            .0
            .prepare_cached(
                "SELECT id, relative_path, location, excerpt
                   FROM passage_terms JOIN passages ON id = passage_terms.rowid
                  WHERE passage_terms MATCH ?1 ORDER BY rank, id",
            )
            .map_err(search_error)?;
        let mut rows = statement.query([phrase]).map_err(search_error)?;
        let mut ids = Vec::new();
        while ids.len() < limit {
            let Some(row) = rows.next().map_err(search_error)? else {
                break;
            };
            let hit = read_match(row)?;
            if is_exact(&hit) {
                ids.push(hit.id);
            }
        }
        Ok(ids)
    }

    pub(super) fn passage(&self, id: i64) -> Result<Option<Match>, String> {
        let mut statement = self
            .0
            .prepare_cached(
                "SELECT id, relative_path, location, excerpt FROM passages WHERE id = ?1",
            )
            .map_err(search_error)?;
        let mut rows = statement.query([id]).map_err(search_error)?;
        rows.next()
            .map_err(search_error)?
            .map(read_match)
            .transpose()
    }
}

fn read_match(row: &Row<'_>) -> Result<Match, String> {
    let location: String = row.get(2).map_err(search_error)?;
    Ok(Match {
        id: row.get(0).map_err(search_error)?,
        relative_path: row.get(1).map_err(search_error)?,
        location: serde_json::from_str(&location).map_err(search_error)?,
        excerpt: row.get(3).map_err(search_error)?,
    })
}

fn keyword_expression(query: &str) -> String {
    let mut seen = HashSet::new();
    terms(query, false)
        .into_iter()
        .filter(|term| seen.insert(term.clone()))
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub(super) struct File {
    pub(super) relative_path: String,
    pub(super) failure: Option<String>,
    pub(super) missing: Option<String>,
}

#[derive(Clone, PartialEq)]
pub(super) struct Keywords {
    groups: Vec<Vec<String>>,
    expression: String,
}

impl Keywords {
    pub(super) fn new(queries: &[String]) -> Option<Self> {
        let mut groups: Vec<_> = queries
            .iter()
            .map(|query| {
                let mut tokens = terms(query, false);
                for token in &mut tokens {
                    *token = token.to_lowercase();
                }
                tokens.sort_unstable();
                tokens.dedup();
                tokens
            })
            .filter(|tokens| !tokens.is_empty())
            .collect();
        if groups.is_empty() {
            return None;
        }
        groups.sort_unstable();
        groups.dedup();
        let expression = groups
            .iter()
            .map(|tokens| {
                let phrase = tokens
                    .iter()
                    .map(|term| format!("\"{term}\""))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                format!("({phrase})")
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        Some(Self { groups, expression })
    }

    fn matches_passage(&self, excerpt: &str, heading: Option<&str>) -> bool {
        let available: HashSet<_> = terms(excerpt, true)
            .into_iter()
            .chain(heading.into_iter().flat_map(|heading| terms(heading, true)))
            .map(|term| term.to_lowercase())
            .collect();
        self.groups
            .iter()
            .any(|group| group.iter().all(|term| available.contains(term)))
    }
}

#[derive(Clone)]
pub(super) struct Index {
    root: CollectionRoot,
    database: PathBuf,
}

pub(super) struct Staged<'a> {
    index: &'a Index,
    transaction: Transaction<'a>,
}

pub(super) struct Committed<'a>(&'a Index);

impl<'a> Staged<'a> {
    pub(super) fn commit_model(self, version: &str) -> Result<Committed<'a>, String> {
        semantic_index::select_model(&self.transaction, version)?;
        self.commit()
    }

    pub(super) fn commit(self) -> Result<Committed<'a>, String> {
        self.transaction.commit().map_err(index_error)?;
        Ok(Committed(self.index))
    }
}

impl Committed<'_> {
    pub(super) fn open(self) -> Result<Snapshot, String> {
        self.0.snapshot()?.ok_or_else(|| index_error("未发布索引"))
    }
}

struct Change {
    path: String,
    document: Option<(String, Result<passages::Parsed, String>)>,
}

impl Index {
    pub(super) fn watch_exclusions(root: &CollectionRoot, app_data: &Path) -> Vec<PathBuf> {
        let directory = app_data.join(STORAGE_DIRECTORY);
        if directory != root.path() {
            return vec![directory];
        }
        vec![
            directory.join(DATABASE_NAME),
            directory.join(format!("{DATABASE_NAME}-wal")),
            directory.join(format!("{DATABASE_NAME}-shm")),
            semantic_model::cache_directory(app_data),
        ]
    }

    pub(super) fn open(root: CollectionRoot, app_data: &Path) -> Result<Self, String> {
        let index = Self {
            root,
            database: Self::prepare_database(app_data)?,
        };
        let mut connection = index.writer()?;
        connection
            .execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(index_error)?;
        let schema = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(index_error)?;
        schema
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS publication (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    root TEXT NOT NULL,
                    revision INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS files (
                    relative_path TEXT PRIMARY KEY NOT NULL,
                    stamp TEXT NOT NULL,
                    failure TEXT,
                    missing TEXT
                 );
                 CREATE TABLE IF NOT EXISTS directory_issues (
                    relative_path TEXT PRIMARY KEY NOT NULL,
                    reason TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS passages (
                    id INTEGER PRIMARY KEY,
                    relative_path TEXT NOT NULL REFERENCES files(relative_path),
                    location TEXT NOT NULL,
                    excerpt TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS passages_by_file ON passages(relative_path);
                 CREATE VIRTUAL TABLE IF NOT EXISTS passage_terms USING fts5(terms, tokenize='unicode61');",
            )
            .map_err(index_error)?;
        schema
            .execute_batch(semantic_index::SCHEMA)
            .map_err(index_error)?;
        schema
            .execute_batch(semantic_index::SELECTION_SCHEMA)
            .map_err(index_error)?;
        let has_revision: bool = schema
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('publication') WHERE name = 'revision')",
                [],
                |row| row.get(0),
            )
            .map_err(index_error)?;
        if !has_revision {
            schema
                .execute_batch(
                    "ALTER TABLE publication ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;",
                )
                .map_err(index_error)?;
        }
        let has_missing: bool = schema
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('files') WHERE name = 'missing')",
                [],
                |row| row.get(0),
            )
            .map_err(index_error)?;
        if !has_missing {
            schema
                .execute_batch("ALTER TABLE files ADD COLUMN missing TEXT;")
                .map_err(index_error)?;
        }
        schema.commit().map_err(index_error)?;
        Ok(index)
    }

    fn prepare_database(app_data: &Path) -> Result<PathBuf, String> {
        let directory = app_data.join(STORAGE_DIRECTORY);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(index_error)?;
        let database = directory.join(DATABASE_NAME);
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&database)
            .map_err(index_error)?;
        Ok(database)
    }

    pub(super) fn selected_semantic_model(app_data: &Path) -> Result<Option<String>, String> {
        let database = app_data.join(STORAGE_DIRECTORY).join(DATABASE_NAME);
        if !database.try_exists().map_err(index_error)? {
            return Ok(None);
        }
        let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(index_error)?;
        let has_selection: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'active_semantic_model')",
                [],
                |row| row.get(0),
            )
            .map_err(index_error)?;
        if !has_selection {
            return Ok(None);
        }
        connection
            .query_row(
                "SELECT version FROM active_semantic_model WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(index_error)
    }

    pub(super) fn remember_first_semantic_model(
        app_data: &Path,
        version: &str,
    ) -> Result<(), String> {
        let database = Self::prepare_database(app_data)?;
        let mut connection = Connection::open(database).map_err(index_error)?;
        let transaction = connection.transaction().map_err(index_error)?;
        transaction
            .execute_batch(semantic_index::SELECTION_SCHEMA)
            .map_err(index_error)?;
        semantic_index::select_model(&transaction, version)?;
        transaction.commit().map_err(index_error)
    }

    fn writer(&self) -> Result<Connection, String> {
        Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(index_error)
    }

    pub(super) fn snapshot(&self) -> Result<Option<Snapshot>, String> {
        let reader = Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(index_error)?;
        reader.execute_batch("BEGIN").map_err(index_error)?;
        // The first read pins the same WAL view for the manifest and every query in a turn.
        let publication = reader
            .query_row(
                "SELECT root, revision, (SELECT model FROM semantic_publication
                  WHERE id = 1 AND revision = publication.revision)
                 FROM publication WHERE id = 1",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(index_error)?;
        let Some((root, revision, semantic_version)) = publication else {
            return Ok(None);
        };
        if root != serde_json::to_string(&self.root).map_err(index_error)? {
            return Ok(None);
        }
        let files = summarize(&reader)?;
        Ok(Some(Snapshot {
            published: Arc::new(PublishedIndex {
                index: self.clone(),
                revision,
                semantic_version,
                reader: Mutex::new(reader),
                files,
            }),
            encoder: None,
            mode: RetrievalMode::Bm25,
        }))
    }

    pub(super) fn refresh(
        &self,
        previous: Option<&Snapshot>,
        scopes: &[PathBuf],
        cancel: &CancellationToken,
        publish: impl FnOnce(Option<Staged<'_>>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut changes = Vec::new();
        let previous_directories = previous.map_or(&[][..], |snapshot| {
            snapshot.files().unreadable_directories.as_slice()
        });
        let mut directories: BTreeMap<_, _> = previous_directories
            .iter()
            .map(|issue| (issue.relative_path.clone(), issue.reason.clone()))
            .collect();
        // An event inside a previously inaccessible directory can make the
        // rest of that subtree visible again.
        let dirty: HashSet<_> = scopes
            .iter()
            .map(PathBuf::as_path)
            .chain(
                previous_directories
                    .iter()
                    .map(|issue| issue.relative_path.as_path())
                    .filter(|directory| scopes.iter().any(|scope| scope.starts_with(directory))),
            )
            .collect();
        // Reconcile each subtree once while rereading files explicitly named by an event.
        for scope in dirty.iter().filter(|scope| {
            !scope
                .ancestors()
                .skip(1)
                .any(|parent| dirty.contains(parent))
        }) {
            let mut prior =
                previous.map_or_else(|| Ok(HashMap::new()), |snapshot| snapshot.stamps(scope))?;
            let inaccessible =
                self.root
                    .visit(scope, cancel, passages::supports, |path, file| {
                        let path_key = path.to_string_lossy();
                        let prior = prior.remove(path_key.as_ref());
                        let stamp = file.stamp.clone();
                        if dirty.contains(path) || prior.as_ref() != Some(&stamp) {
                            let document = file.read(|file| passages::parse(path, file))?;
                            // Re-enter through the selected root in case a held directory moved during parsing.
                            self.root.verify_stamp(path, &stamp)?;
                            changes.push(Change {
                                path: path_key.into_owned(),
                                document: Some((stamp, document)),
                            });
                        }
                        Ok(())
                    })?;
            directories.retain(|path, _| !path.starts_with(scope));
            for (path, reason) in inaccessible {
                if let Some(snapshot) = previous.filter(|_| !path.starts_with(scope)) {
                    // Descendant events can reveal that an ancestor is inaccessible.
                    prior.extend(snapshot.stamps(&path)?);
                }
                directories.retain(|known, _| !known.starts_with(&path));
                directories.insert(path, reason);
            }
            changes.extend(prior.into_keys().map(|path| Change {
                path,
                document: None,
            }));
        }
        self.root.validate()?;
        check_cancel(cancel)?;
        let directories: Vec<_> = directories
            .into_iter()
            .map(|(relative_path, reason)| DirectoryIssue {
                relative_path,
                reason,
            })
            .collect();
        if changes.is_empty() && previous.is_some() && directories == previous_directories {
            return publish(None);
        }

        let mut connection = self.writer()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(index_error)?;
        if previous.is_none() {
            transaction
                .execute_batch(
                    "DELETE FROM passage_terms; DELETE FROM passages; DELETE FROM files;",
                )
                .map_err(index_error)?;
            transaction
                .execute_batch(semantic_index::CLEAR)
                .map_err(index_error)?;
        }
        transaction
            .execute(
                "INSERT INTO publication (id, root, revision) VALUES (1, ?1, 1)
                 ON CONFLICT (id) DO UPDATE SET root = excluded.root, revision = publication.revision + 1",
                [serde_json::to_string(&self.root).map_err(index_error)?],
            )
            .map_err(index_error)?;
        for change in changes {
            check_cancel(cancel)?;
            apply_change(&transaction, change)?;
        }
        if previous.is_none() || directories != previous_directories {
            transaction
                .execute("DELETE FROM directory_issues", [])
                .map_err(index_error)?;
            for issue in directories {
                check_cancel(cancel)?;
                transaction
                    .execute(
                        "INSERT INTO directory_issues (relative_path, reason) VALUES (?1, ?2)",
                        params![issue.relative_path.to_string_lossy(), issue.reason],
                    )
                    .map_err(index_error)?;
            }
        }
        self.root.validate()?;
        check_cancel(cancel)?;
        publish(Some(Staged {
            index: self,
            transaction,
        }))
    }
}

impl Snapshot {
    #[cfg(test)]
    pub(in crate::assistant) fn build(
        root: CollectionRoot,
        app_data: &Path,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let index = Index::open(root, app_data)?;
        let previous = index.snapshot()?;
        index.refresh(previous.as_ref(), &[PathBuf::new()], cancel, |staged| {
            staged.map_or(Ok(()), |staged| staged.commit().map(drop))
        })?;
        index.snapshot()?.ok_or_else(|| index_error("未发布索引"))
    }

    pub(super) fn revision(&self) -> i64 {
        self.published.revision
    }

    pub(super) fn has_semantic(&self, model: &str) -> bool {
        self.published.semantic_version.as_deref() == Some(model)
    }

    pub(super) fn with_retrieval(
        mut self,
        mode: RetrievalMode,
        encoder: Option<Arc<dyn EmbeddingModel>>,
    ) -> Self {
        self.encoder = encoder.filter(|encoder| self.has_semantic(encoder.version()));
        self.mode = mode;
        self
    }

    pub(super) fn build_semantic(
        &self,
        encoder: &dyn EmbeddingModel,
        cancel: &CancellationToken,
        progress: impl Fn(usize, usize),
        publish: impl FnOnce(Staged<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        let index = &self.published.index;
        check_cancel(cancel)?;
        let inputs = {
            // Give background work its own read transaction so hashing a large
            // collection does not hold the reader shared by ongoing turns.
            let snapshot = index
                .snapshot()?
                .filter(|snapshot| snapshot.revision() == self.revision())
                .ok_or("资料集已更新，需要为新版建立语义索引")?;
            let reader = snapshot.published.reader.lock().map_err(index_error)?;
            semantic_index::Inputs::read(&reader, encoder.version(), cancel)?
        };
        let built = inputs.encode(encoder, cancel, progress)?;
        check_cancel(cancel)?;
        index.root.validate()?;
        let mut writer = index.writer()?;
        let transaction = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(index_error)?;
        let current = transaction
            .query_row(
                "SELECT root, revision FROM publication WHERE id = 1",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .map_err(index_error)?;
        if current.1 != self.revision()
            || current.0 != serde_json::to_string(self.root()).map_err(index_error)?
        {
            return Err("资料集已更新，需要为新版建立语义索引".into());
        }
        built.write(&transaction, self.revision(), encoder.version(), cancel)?;
        index.root.validate()?;
        check_cancel(cancel)?;
        publish(Staged { index, transaction })
    }

    fn stamps(&self, scope: &Path) -> Result<HashMap<String, String>, String> {
        let reader = self.published.reader.lock().map_err(index_error)?;
        let all =
            "SELECT relative_path, CASE WHEN failure IS NULL THEN stamp ELSE '' END FROM files";
        let statement = if scope.as_os_str().is_empty() {
            all
        } else {
            "SELECT relative_path, CASE WHEN failure IS NULL THEN stamp ELSE '' END FROM files WHERE relative_path = ?1
             UNION ALL SELECT relative_path, CASE WHEN failure IS NULL THEN stamp ELSE '' END FROM files
              WHERE relative_path >= ?2 AND relative_path < ?3"
        };
        let mut statement = reader.prepare(statement).map_err(index_error)?;
        let scope = scope.to_string_lossy();
        let bounds = [scope.to_string(), format!("{scope}/"), format!("{scope}0")];
        let args = if scope.is_empty() {
            &bounds[..0]
        } else {
            &bounds
        };
        let rows = statement
            .query_map(rusqlite::params_from_iter(args), |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(index_error)?;
        rows.collect::<Result<_, _>>().map_err(index_error)
    }

    pub(super) fn files(&self) -> &FileSummary {
        &self.published.files
    }

    pub(super) fn inaccessible_directories(&self, scope: &Path) -> Vec<DirectoryIssue> {
        self.files()
            .unreadable_directories
            .iter()
            .filter(|issue| {
                issue.relative_path.starts_with(scope) || scope.starts_with(&issue.relative_path)
            })
            .cloned()
            .collect()
    }

    pub(super) fn root(&self) -> &CollectionRoot {
        &self.published.index.root
    }

    pub(super) fn manifest(&self, directory: &str, filename: &str) -> Result<Vec<File>, String> {
        let connection = self.published.reader.lock().map_err(search_error)?;
        let prefix = format!("{directory}/");
        let mut statement = connection
            .prepare(
                "SELECT relative_path, failure, missing FROM files
                  WHERE (?1 = '' OR (relative_path >= ?2 AND relative_path < ?3))
                  ORDER BY relative_path",
            )
            .map_err(search_error)?;
        let rows = statement
            .query_map(params![directory, prefix, format!("{directory}0")], |row| {
                Ok(File {
                    relative_path: row.get(0)?,
                    failure: row.get(1)?,
                    missing: row.get(2)?,
                })
            })
            .map_err(search_error)?;
        rows.filter_map(|file| match file {
            Ok(file)
                if !file
                    .relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains(filename) =>
            {
                None
            }
            file => Some(file.map_err(search_error)),
        })
        .collect()
    }

    pub(super) fn file_passages(
        &self,
        relative_path: &str,
        after: i64,
        limit: usize,
        keywords: Option<&Keywords>,
    ) -> Result<Vec<Match>, String> {
        let connection = self.published.reader.lock().map_err(search_error)?;
        let sql = if keywords.is_some() {
            "SELECT id, relative_path, location, excerpt
               FROM passage_terms JOIN passages ON id = passage_terms.rowid
               WHERE relative_path = ?1 AND id > ?2 AND passage_terms MATCH ?3 ORDER BY id"
        } else {
            "SELECT id, relative_path, location, excerpt FROM passages
               WHERE relative_path = ?1 AND id > ?2 ORDER BY id"
        };
        let mut statement = connection.prepare_cached(sql).map_err(search_error)?;
        statement
            .raw_bind_parameter(1, relative_path)
            .map_err(search_error)?;
        statement
            .raw_bind_parameter(2, after)
            .map_err(search_error)?;
        if let Some(keywords) = keywords {
            statement
                .raw_bind_parameter(3, &keywords.expression)
                .map_err(search_error)?;
        }
        let mut rows = statement.raw_query();
        let mut hits = Vec::new();
        while hits.len() < limit {
            let Some(row) = rows.next().map_err(search_error)? else {
                break;
            };
            let hit = read_match(row)?;
            // The section heading can label a bare value. A filename match or a
            // heading with no accompanying content is not focused evidence.
            if keywords.is_some_and(|keywords| {
                hit.location.is_heading_only(&hit.excerpt)
                    || !keywords.matches_passage(&hit.excerpt, hit.location.heading())
            }) {
                continue;
            }
            hits.push(hit);
        }
        Ok(hits)
    }

    pub(super) fn search_for_prefetch(
        &self,
        query: String,
        limit: usize,
    ) -> Result<Vec<Match>, String> {
        self.retrieve(&[query], limit, true)
    }

    pub(super) fn search(&self, queries: &[String], limit: usize) -> Result<Vec<Match>, String> {
        self.retrieve(queries, limit, false)
    }

    fn retrieve(
        &self,
        queries: &[String],
        limit: usize,
        diversify_sections: bool,
    ) -> Result<Vec<Match>, String> {
        // Query encoding can take the ONNX lock. Keep it outside SQLite and
        // hold only the turn's frozen model and database view.
        let encoded = self.encoder.as_ref().map(|model| {
            let vectors: Vec<_> = queries
                .iter()
                .map(|query| model.encode_query(query).ok())
                .collect();
            (model.version(), vectors)
        });
        let reader = self.published.reader.lock().map_err(search_error)?;
        search::retrieve(
            SearchIndex(&reader),
            queries,
            self.mode,
            encoded
                .as_ref()
                .map(|(model, vectors)| (*model, vectors.as_slice())),
            limit,
            diversify_sections,
        )
    }
}

fn summarize(reader: &Connection) -> Result<FileSummary, String> {
    let readable_count = reader
        .query_row(
            "SELECT COUNT(*) FROM files WHERE failure IS NULL",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(index_error)? as usize;
    let mut statement = reader
        .prepare(
            "SELECT relative_path, COALESCE(failure, missing), failure IS NOT NULL
           FROM files WHERE failure IS NOT NULL OR missing IS NOT NULL ORDER BY relative_path",
        )
        .map_err(index_error)?;
    let issues = statement
        .query_map([], |row| {
            Ok(FileIssue {
                relative_path: row.get(0)?,
                reason: row.get(1)?,
                kind: if row.get(2)? {
                    FileIssueKind::Failed
                } else {
                    FileIssueKind::Partial
                },
            })
        })
        .map_err(index_error)?
        .collect::<Result<_, _>>()
        .map_err(index_error)?;
    let unreadable_directories = reader
        .prepare("SELECT relative_path, reason FROM directory_issues ORDER BY relative_path")
        .map_err(index_error)?
        .query_map([], |row| {
            Ok(DirectoryIssue {
                relative_path: PathBuf::from(row.get::<_, String>(0)?),
                reason: row.get(1)?,
            })
        })
        .map_err(index_error)?
        .collect::<Result<_, _>>()
        .map_err(index_error)?;
    Ok(FileSummary {
        readable_count,
        issues,
        unreadable_directories,
    })
}

fn apply_change(transaction: &Transaction<'_>, change: Change) -> Result<(), String> {
    let path = change.path;
    transaction.execute(
        "DELETE FROM passage_terms WHERE rowid IN (SELECT id FROM passages WHERE relative_path = ?1)",
        [&path],
    ).map_err(index_error)?;
    transaction
        .execute("DELETE FROM passages WHERE relative_path = ?1", [&path])
        .map_err(index_error)?;
    transaction
        .execute("DELETE FROM files WHERE relative_path = ?1", [&path])
        .map_err(index_error)?;
    if let Some((stamp, parsed)) = change.document {
        let missing = parsed
            .as_ref()
            .ok()
            .and_then(|document| document.missing.as_deref());
        transaction
            .execute(
                "INSERT INTO files (relative_path, stamp, failure, missing) VALUES (?1, ?2, ?3, ?4)",
                params![path, stamp, parsed.as_ref().err(), missing],
            )
            .map_err(index_error)?;
        if let Ok(document) = parsed {
            for passage in document.passages {
                insert_passage(transaction, &path, passage)?;
            }
        }
    }
    Ok(())
}

pub(super) fn check_cancel(cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err("资料集索引更新已取消".into());
    }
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

pub(super) fn index_error(error: impl std::fmt::Display) -> String {
    format!("无法建立资料集索引：{error}")
}

pub(super) fn search_error(_: impl std::fmt::Display) -> String {
    "资料集暂时无法检索，请稍后重试".into()
}

fn is_han(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af)
}

pub(super) fn terms(text: &str, indexing: bool) -> Vec<String> {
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
