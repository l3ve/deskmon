use super::archive;
use chrono::{Local, Months, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{fs, path::Path};

pub(super) struct Store(Connection);

pub(super) struct ArchivedCompaction {
    pub(super) title: Option<String>,
    pub(super) expires_at: i64,
    pub(super) pending: bool,
    pub(super) error: Option<String>,
    pub(super) summary: Option<Vec<u8>>,
    pub(super) payload: Vec<u8>,
    pub(super) compression: Option<archive::Compression>,
}

pub(super) struct Current {
    pub(super) id: u64,
    pub(super) started: Option<i64>,
    pub(super) payload: Vec<u8>,
}

pub(super) struct Checkpoint<'a> {
    pub(super) id: u64,
    pub(super) started: Option<i64>,
    pub(super) payload: &'a [u8],
    pub(super) previous: Option<&'a [u8]>,
}

pub(super) fn now() -> i64 {
    Utc::now().timestamp_millis()
}

fn storage_error(error: impl std::fmt::Display) -> String {
    format!("对话存储失败：{error}")
}

impl Store {
    pub(super) fn open(directory: &Path) -> Result<Self, String> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(directory).map_err(storage_error)?;
        let mut connection =
            Connection::open(directory.join("conversations.sqlite3")).map_err(storage_error)?;
        connection
            .execute_batch("PRAGMA foreign_keys = ON; PRAGMA secure_delete = ON;")
            .map_err(storage_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let version: i64 = transaction
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(storage_error)?;
        if !(0..=4).contains(&version) {
            return Err("对话存储由更新版本创建，当前版本无法读取".into());
        }
        if version == 0 {
            transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS conversation (
                 id INTEGER PRIMARY KEY, started INTEGER, ended INTEGER, expires INTEGER,
                 payload BLOB NOT NULL
             );
             CREATE UNIQUE INDEX IF NOT EXISTS current_conversation ON conversation ((1)) WHERE ended IS NULL;
             CREATE TABLE IF NOT EXISTS screenshot (
                 conversation INTEGER REFERENCES conversation(id) ON DELETE CASCADE,
                 id INTEGER, png BLOB NOT NULL, PRIMARY KEY (conversation, id)
             );
             CREATE TABLE IF NOT EXISTS tool_record (
                 conversation INTEGER REFERENCES conversation(id) ON DELETE CASCADE,
                 position INTEGER, payload BLOB NOT NULL, PRIMARY KEY (conversation, position)
             );"
            ).map_err(storage_error)?;
        }
        if version == 1 {
            transaction
                .execute("DELETE FROM conversation", [])
                .map_err(storage_error)?;
        }
        if version < 3 {
            transaction
                .execute_batch(
                    "CREATE TABLE IF NOT EXISTS archive_compaction (
                     conversation INTEGER PRIMARY KEY REFERENCES conversation(id) ON DELETE CASCADE,
                     title TEXT, summary BLOB, error TEXT
                 );",
                )
                .map_err(storage_error)?;
        }
        if version < 4 {
            transaction
                .execute_batch(
                    "ALTER TABLE archive_compaction ADD COLUMN before_tokens INTEGER;
                     ALTER TABLE archive_compaction ADD COLUMN after_tokens INTEGER;",
                )
                .map_err(storage_error)?;
            transaction
                .pragma_update(None, "user_version", 4)
                .map_err(storage_error)?;
        }
        transaction.commit().map_err(storage_error)?;
        Ok(Self(connection))
    }

    pub(super) fn restore(
        &self,
        load: impl FnOnce(Current) -> Result<(), String>,
    ) -> Result<(), String> {
        let transaction = self.0.unchecked_transaction().map_err(storage_error)?;
        let current = transaction
            .query_row(
                "SELECT id, started, payload FROM conversation WHERE ended IS NULL",
                [],
                |row| {
                    Ok(Current {
                        id: row.get::<_, i64>(0)? as u64,
                        started: row.get(1)?,
                        payload: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(storage_error)?;
        if let Some(current) = current {
            load(current)?;
        }
        transaction.commit().map_err(storage_error)
    }

    pub(super) fn save(
        &self,
        checkpoint: Checkpoint<'_>,
        screenshots: impl Iterator<Item = (u64, std::path::PathBuf)>,
        records: &super::tool_history::Archive,
    ) -> Result<(), String> {
        let transaction = self.0.unchecked_transaction().map_err(storage_error)?;
        let Checkpoint {
            id,
            started,
            payload,
            previous,
        } = checkpoint;
        let id = id as i64;
        let written = match previous {
            Some(previous) => transaction.execute(
                "UPDATE conversation SET started = ?2, payload = ?3 WHERE id = ?1 AND ended IS NULL AND payload = ?4",
                params![id, started, payload, previous],
            ),
            None => transaction.execute(
                "INSERT INTO conversation (id, started, payload) VALUES (?1, ?2, ?3)", params![id, started, payload],
            ),
        }.map_err(storage_error)?;
        if written != 1 {
            return Err("当前对话的存档已变化，请重新打开 Deskmon".into());
        }
        let mut previous_assets = {
            let mut statement = transaction
                .prepare("SELECT id FROM screenshot WHERE conversation = ?1")
                .map_err(storage_error)?;
            let rows = statement
                .query_map([id], |row| row.get::<_, i64>(0))
                .map_err(storage_error)?;
            rows.collect::<Result<std::collections::HashSet<_>, _>>()
                .map_err(storage_error)?
        };
        for (asset_id, path) in screenshots {
            if !previous_assets.remove(&(asset_id as i64)) {
                let png = fs::read(path).map_err(storage_error)?;
                transaction
                    .execute(
                        "INSERT INTO screenshot VALUES (?1, ?2, ?3)",
                        params![id, asset_id as i64, png],
                    )
                    .map_err(storage_error)?;
            }
        }
        for asset_id in previous_assets {
            transaction
                .execute(
                    "DELETE FROM screenshot WHERE conversation = ?1 AND id = ?2",
                    params![id, asset_id],
                )
                .map_err(storage_error)?;
        }
        let offset = transaction
            .query_row(
                "SELECT count(*) FROM tool_record WHERE conversation = ?1",
                [id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(storage_error)? as usize;
        append_tool_records(
            &transaction,
            id,
            offset,
            records.encoded_from(offset).map_err(storage_error)?,
        )?;
        transaction.commit().map_err(storage_error)
    }

    pub(super) fn screenshot(&self, conversation: u64, id: u64) -> Result<Vec<u8>, String> {
        self.0
            .query_row(
                "SELECT png FROM screenshot WHERE conversation = ?1 AND id = ?2",
                params![conversation as i64, id as i64],
                |row| row.get(0),
            )
            .map_err(storage_error)
    }

    pub(super) fn tool_records(&self, id: u64) -> Result<Vec<Vec<u8>>, String> {
        let mut statement = self
            .0
            .prepare("SELECT payload FROM tool_record WHERE conversation = ?1 ORDER BY position")
            .map_err(storage_error)?;
        let rows = statement
            .query_map([id as i64], |row| row.get(0))
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    pub(super) fn tool_record(&self, id: u64, position: usize) -> Result<Vec<u8>, String> {
        self.0
            .query_row(
                "SELECT payload FROM tool_record WHERE conversation = ?1 AND position = ?2",
                params![id as i64, position as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| "归档中没有这条工具记录".into())
    }

    pub(super) fn end(
        &self,
        old: Checkpoint<'_>,
        next_payload: &[u8],
        now: i64,
        unsent_screenshots: impl Iterator<Item = u64>,
        final_tool_records: (usize, Vec<Vec<u8>>),
    ) -> Result<(), String> {
        let expires = Local
            .timestamp_millis_opt(now)
            .single()
            .and_then(|time| time.fixed_offset().checked_add_months(Months::new(3)))
            .ok_or("无法计算归档到期时间")?
            .timestamp_millis();
        let transaction = self.0.unchecked_transaction().map_err(storage_error)?;
        let changed = if old.started.is_none() {
            transaction.execute("DELETE FROM conversation WHERE id = ?1 AND ended IS NULL AND payload = ?2", params![old.id as i64, old.previous])
        } else {
            transaction.execute("UPDATE conversation SET ended = ?2, expires = ?3, payload = ?4 WHERE id = ?1 AND ended IS NULL AND payload = ?5", params![old.id as i64, now, expires, old.payload, old.previous])
        }.map_err(storage_error)?;
        if changed != 1 {
            return Err("当前对话的存档已变化，请重新打开 Deskmon".into());
        }
        if old.started.is_some() {
            transaction
                .execute(
                    "INSERT INTO archive_compaction (conversation) VALUES (?1)",
                    [old.id as i64],
                )
                .map_err(storage_error)?;
            let (offset, records) = final_tool_records;
            append_tool_records(&transaction, old.id as i64, offset, records)?;
        }
        for asset in unsent_screenshots {
            transaction
                .execute(
                    "DELETE FROM screenshot WHERE conversation = ?1 AND id = ?2",
                    params![old.id as i64, asset as i64],
                )
                .map_err(storage_error)?;
        }
        transaction
            .execute(
                "INSERT INTO conversation (id, payload) VALUES (?1, ?2)",
                params![old.id as i64 + 1, next_payload],
            )
            .map_err(storage_error)?;
        transaction.commit().map_err(storage_error)
    }

    pub(super) fn archives(&self, now: i64) -> Result<Vec<archive::Entry>, String> {
        let mut statement = self
            .0
            .prepare(
                "SELECT c.id, c.started, c.ended, a.conversation IS NOT NULL, a.title, a.error,
                        a.before_tokens, a.after_tokens
             FROM conversation c LEFT JOIN archive_compaction a ON a.conversation = c.id
             WHERE c.expires > ?1 ORDER BY c.ended DESC, c.id DESC",
            )
            .map_err(storage_error)?;
        let rows = statement
            .query_map([now], |row| {
                let tracked: bool = row.get(3)?;
                let title: Option<String> = row.get(4)?;
                let error: Option<String> = row.get(5)?;
                let status = if title.is_some() {
                    archive::Status::Ready
                } else if error.is_some() {
                    archive::Status::Failed
                } else if tracked {
                    archive::Status::Pending
                } else {
                    archive::Status::Unavailable
                };
                Ok(archive::Entry {
                    id: row.get::<_, i64>(0)? as u64,
                    started_at: row.get(1)?,
                    ended_at: row.get(2)?,
                    title,
                    error,
                    status,
                    compression: Self::archive_compression(row, 6, 7)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    pub(super) fn pending_archive(&self, now: i64) -> Result<Option<(u64, Vec<u8>)>, String> {
        self.0.query_row(
            "SELECT c.id, c.payload FROM archive_compaction a JOIN conversation c ON c.id = a.conversation
             WHERE a.title IS NULL AND a.error IS NULL AND c.expires > ?1 ORDER BY c.id LIMIT 1",
            [now], |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?)),
        ).optional().map_err(storage_error)
    }

    pub(super) fn finish_archive(
        &self,
        id: u64,
        now: i64,
        result: Result<archive::Prepared, String>,
    ) -> Result<bool, String> {
        let (title, summary, error, compression) = match result {
            Ok(prepared) => (
                Some(prepared.title),
                Some(serde_json::to_vec(&prepared.summary).map_err(storage_error)?),
                None,
                Some(prepared.compression),
            ),
            Err(error) => (None, None, Some(error), None),
        };
        self.0
            .execute(
                "UPDATE archive_compaction
                 SET title = ?3, summary = ?4, error = ?5, before_tokens = ?6, after_tokens = ?7
             WHERE conversation = ?1 AND title IS NULL AND error IS NULL
               AND EXISTS (SELECT 1 FROM conversation WHERE id = ?1 AND expires > ?2)",
                params![
                    id as i64,
                    now,
                    title,
                    summary,
                    error,
                    compression.map(|value| value.before_tokens as i64),
                    compression.map(|value| value.after_tokens as i64),
                ],
            )
            .map(|changed| changed != 0)
            .map_err(storage_error)
    }

    pub(super) fn retry_archive(&self, id: u64, now: i64) -> Result<(), String> {
        let changed = self.0.execute(
            "UPDATE archive_compaction SET error = NULL WHERE conversation = ?1 AND error IS NOT NULL
               AND EXISTS (SELECT 1 FROM conversation WHERE id = ?1 AND expires > ?2)",
            params![id as i64, now],
        ).map_err(storage_error)?;
        (changed == 1)
            .then_some(())
            .ok_or_else(|| "这条归档已失效或无需重试".into())
    }

    pub(super) fn archive_summary(
        &self,
        id: u64,
        now: i64,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        self.0.query_row(
            "SELECT a.title, a.summary FROM archive_compaction a JOIN conversation c ON c.id = a.conversation
             WHERE c.id = ?1 AND c.expires > ?2 AND a.title IS NOT NULL",
            params![id as i64, now], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(storage_error)
    }

    pub(super) fn archived_compaction(
        &self,
        id: u64,
        now: i64,
    ) -> Result<Option<ArchivedCompaction>, String> {
        self.0.query_row(
            "SELECT a.title, c.expires, a.conversation IS NOT NULL AND a.title IS NULL AND a.error IS NULL,
                    a.error, a.summary, c.payload, a.before_tokens, a.after_tokens
             FROM conversation c LEFT JOIN archive_compaction a ON a.conversation = c.id
             WHERE c.id = ?1 AND c.ended IS NOT NULL AND c.expires > ?2",
            params![id as i64, now],
            |row| Ok(ArchivedCompaction {
                title: row.get(0)?, expires_at: row.get(1)?, pending: row.get(2)?,
                error: row.get(3)?, summary: row.get(4)?, payload: row.get(5)?,
                compression: Self::archive_compression(row, 6, 7)?,
            }),
        ).optional().map_err(storage_error)
    }

    pub(super) fn save_archive_compression(
        &self,
        id: u64,
        now: i64,
        compression: archive::Compression,
    ) -> Result<(), String> {
        self.0
            .execute(
                "UPDATE archive_compaction SET before_tokens = ?3, after_tokens = ?4
                 WHERE conversation = ?1 AND title IS NOT NULL
                   AND (before_tokens IS NULL OR after_tokens IS NULL)
                   AND EXISTS (SELECT 1 FROM conversation WHERE id = ?1 AND expires > ?2)",
                params![
                    id as i64,
                    now,
                    compression.before_tokens as i64,
                    compression.after_tokens as i64,
                ],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    fn archive_compression(
        row: &rusqlite::Row<'_>,
        before: usize,
        after: usize,
    ) -> rusqlite::Result<Option<archive::Compression>> {
        let before_tokens: Option<i64> = row.get(before)?;
        let after_tokens: Option<i64> = row.get(after)?;
        Ok(before_tokens.zip(after_tokens).and_then(|(before, after)| {
            Some(archive::Compression {
                before_tokens: usize::try_from(before).ok()?,
                after_tokens: usize::try_from(after).ok()?,
            })
        }))
    }

    pub(super) fn archive_payload(&self, id: u64, now: i64) -> Result<Vec<u8>, String> {
        self.0
            .query_row(
                "SELECT payload FROM conversation WHERE id = ?1 AND expires > ?2",
                params![id as i64, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| archive::UNAVAILABLE.into())
    }

    pub(super) fn archive_available(&self, id: u64, now: i64) -> Result<bool, String> {
        self.0.query_row(
            "SELECT EXISTS (SELECT 1 FROM archive_compaction a JOIN conversation c ON c.id = a.conversation
              WHERE c.id = ?1 AND c.expires > ?2 AND a.title IS NOT NULL)",
            params![id as i64, now], |row| row.get(0),
        ).map_err(storage_error)
    }

    pub(super) fn delete(&self, id: u64) -> Result<(), String> {
        let count = self
            .0
            .execute(
                "DELETE FROM conversation WHERE id = ?1 AND ended IS NOT NULL",
                [id as i64],
            )
            .map_err(storage_error)?;
        if count == 0 {
            return Err("归档已不存在".into());
        }
        Ok(())
    }

    pub(super) fn clean_expired(&self, now: i64) -> Result<bool, String> {
        self.0
            .execute("DELETE FROM conversation WHERE expires <= ?1", [now])
            .map(|changed| changed > 0)
            .map_err(storage_error)
    }
}

fn append_tool_records(
    transaction: &rusqlite::Transaction<'_>,
    conversation: i64,
    offset: usize,
    records: Vec<Vec<u8>>,
) -> Result<(), String> {
    for (position, record) in records.into_iter().enumerate() {
        transaction
            .execute(
                "INSERT INTO tool_record VALUES (?1, ?2, ?3)",
                params![conversation, (offset + position) as i64, record],
            )
            .map_err(storage_error)?;
    }
    Ok(())
}
