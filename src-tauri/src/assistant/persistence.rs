use chrono::{Local, Months, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::{fs, path::Path};

pub(super) struct Store(Connection);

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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ArchiveEntry {
    id: u64,
    started_at: i64,
    ended_at: i64,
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
        if !(0..=2).contains(&version) {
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
        if version < 2 {
            transaction
                .pragma_update(None, "user_version", 2)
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
        for (position, record) in records
            .encoded_from(offset)
            .map_err(storage_error)?
            .into_iter()
            .enumerate()
        {
            transaction
                .execute(
                    "INSERT INTO tool_record VALUES (?1, ?2, ?3)",
                    params![id, (offset + position) as i64, record],
                )
                .map_err(storage_error)?;
        }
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

    pub(super) fn end(
        &self,
        old: Checkpoint<'_>,
        next_payload: &[u8],
        now: i64,
        unsent_screenshots: impl Iterator<Item = u64>,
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

    pub(super) fn archives(&self) -> Result<Vec<ArchiveEntry>, String> {
        let mut statement = self.0.prepare("SELECT id, started, ended FROM conversation WHERE ended IS NOT NULL ORDER BY ended DESC, id DESC").map_err(storage_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok(ArchiveEntry {
                    id: row.get::<_, i64>(0)? as u64,
                    started_at: row.get(1)?,
                    ended_at: row.get(2)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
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

    pub(super) fn clean_expired(&self, now: i64) -> Result<(), String> {
        self.0
            .execute("DELETE FROM conversation WHERE expires <= ?1", [now])
            .map_err(storage_error)?;
        Ok(())
    }
}
