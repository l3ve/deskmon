use super::{
    index::check_cancel,
    semantic_model::{Embedding, EmbeddingModel, EMBEDDING_DIM},
};
use rusqlite::{params, Connection, Transaction};
use sha2::{Digest, Sha256};
use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashMap, HashSet},
};
use tokio_util::sync::CancellationToken;

const VECTOR_BYTES: usize = EMBEDDING_DIM * size_of::<f32>();
type DigestBytes = [u8; 32];

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS semantic_publication (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        revision INTEGER NOT NULL,
        model TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS semantic_embeddings (
        model TEXT NOT NULL,
        digest BLOB NOT NULL,
        vector BLOB NOT NULL,
        PRIMARY KEY (model, digest)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS semantic_passages (
        passage_id INTEGER PRIMARY KEY,
        digest BLOB NOT NULL
    );
    CREATE INDEX IF NOT EXISTS semantic_passages_by_digest ON semantic_passages(digest);";

pub(super) const SELECTION_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS active_semantic_model (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        version TEXT NOT NULL
    );";

pub(super) fn select_model(connection: &Connection, version: &str) -> Result<(), String> {
    connection
        .execute(
            "INSERT OR REPLACE INTO active_semantic_model (id, version) VALUES (1, ?1)",
            [version],
        )
        .map_err(index_error)?;
    Ok(())
}

pub(super) const CLEAR: &str = "
    DELETE FROM semantic_publication;
    DELETE FROM semantic_passages;
    DELETE FROM semantic_embeddings;";

pub(super) struct Inputs {
    passages: Vec<(i64, DigestBytes)>,
    missing: HashMap<DigestBytes, String>,
}

impl Inputs {
    pub(super) fn read(
        reader: &Connection,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let mut cached = reader
            .prepare("SELECT digest FROM semantic_embeddings WHERE model = ?1")
            .map_err(index_error)?;
        let cached = cached
            .query_map([model], |row| row.get::<_, DigestBytes>(0))
            .map_err(index_error)?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(index_error)?;
        let mut passages = Vec::new();
        let mut missing = HashMap::new();
        let mut statement = reader
            .prepare("SELECT id, excerpt FROM passages ORDER BY id")
            .map_err(index_error)?;
        let mut rows = statement.query([]).map_err(index_error)?;
        while let Some(row) = rows.next().map_err(index_error)? {
            check_cancel(cancel)?;
            let excerpt: String = row.get(1).map_err(index_error)?;
            // The fingerprint covers the exact text passed to this encoder. Row IDs
            // and source locations can change during a keyword update or be reused.
            let digest: DigestBytes = Sha256::digest(excerpt.as_bytes()).into();
            if !cached.contains(&digest) {
                missing.entry(digest).or_insert(excerpt);
            }
            passages.push((row.get(0).map_err(index_error)?, digest));
        }
        Ok(Self { passages, missing })
    }

    pub(super) fn encode(
        self,
        encoder: &dyn EmbeddingModel,
        cancel: &CancellationToken,
        progress: impl Fn(usize, usize),
    ) -> Result<Built, String> {
        let total = self.missing.len();
        let mut vectors = Vec::with_capacity(total);
        progress(0, total);
        for (digest, text) in self.missing {
            check_cancel(cancel)?;
            // Encoding a single passage makes its output independent of a
            // batch's padding and content when the same vector is reused.
            let mut values = encoder.encode_passages(&[&text])?;
            let vector = values
                .pop()
                .ok_or_else(|| index_error("缺少资料片段向量"))?;
            let bytes: Vec<u8> = vector
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            vectors.push((digest, bytes));
            let completed = vectors.len();
            if completed == total || completed % (total / 100).max(1) == 0 {
                progress(completed, total);
            }
        }
        Ok(Built {
            passages: self.passages,
            vectors,
        })
    }
}

pub(super) struct Built {
    passages: Vec<(i64, DigestBytes)>,
    vectors: Vec<(DigestBytes, Vec<u8>)>,
}

impl Built {
    pub(super) fn write(
        self,
        transaction: &Transaction<'_>,
        revision: i64,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        transaction
            .execute("DELETE FROM semantic_passages", [])
            .map_err(index_error)?;
        let mut insert_vector = transaction
            .prepare(
                "INSERT INTO semantic_embeddings (model, digest, vector) VALUES (?1, ?2, ?3)
                      ON CONFLICT (model, digest) DO UPDATE SET vector = excluded.vector",
            )
            .map_err(index_error)?;
        for (digest, vector) in self.vectors {
            check_cancel(cancel)?;
            insert_vector
                .execute(params![model, digest, vector])
                .map_err(index_error)?;
        }
        let mut bind_passage = transaction
            .prepare("INSERT INTO semantic_passages (passage_id, digest) VALUES (?1, ?2)")
            .map_err(index_error)?;
        for (id, digest) in self.passages {
            check_cancel(cancel)?;
            bind_passage
                .execute(params![id, digest])
                .map_err(index_error)?;
        }
        transaction
            .execute(
                "DELETE FROM semantic_embeddings
                  WHERE model <> ?1 OR NOT EXISTS (
                    SELECT 1 FROM semantic_passages WHERE digest = semantic_embeddings.digest
                  )",
                [model],
            )
            .map_err(index_error)?;
        transaction
            .execute(
                "INSERT OR REPLACE INTO semantic_publication (id, revision, model) VALUES (1, ?1, ?2)",
                params![revision, model],
            )
            .map_err(index_error)?;
        Ok(())
    }
}

struct Score {
    id: i64,
    similarity: f32,
}

impl PartialEq for Score {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Score {}

impl PartialOrd for Score {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Score {
    fn cmp(&self, other: &Self) -> Ordering {
        self.similarity
            .total_cmp(&other.similarity)
            .then_with(|| other.id.cmp(&self.id))
    }
}

pub(super) fn nearest(
    reader: &Connection,
    model: &str,
    query: &Embedding,
    limit: usize,
) -> Result<Vec<i64>, String> {
    let mut statement = reader
        .prepare_cached(
            "SELECT passage_id, vector FROM semantic_passages AS p
             JOIN semantic_embeddings AS e ON e.model = ?1 AND e.digest = p.digest",
        )
        .map_err(index_error)?;
    let mut rows = statement.query([model]).map_err(index_error)?;
    let mut top = BinaryHeap::<Reverse<Score>>::with_capacity(limit);
    while let Some(row) = rows.next().map_err(index_error)? {
        let bytes = row
            .get_ref(1)
            .map_err(index_error)?
            .as_blob()
            .map_err(index_error)?;
        if bytes.len() != VECTOR_BYTES {
            return Err(index_error("资料片段向量格式不兼容"));
        }
        let similarity = query
            .iter()
            .zip(bytes.chunks_exact(size_of::<f32>()))
            .map(|(left, right)| left * f32::from_le_bytes(right.try_into().unwrap()))
            .sum::<f32>();
        if !similarity.is_finite() {
            return Err(index_error("资料片段向量无效"));
        }
        let score = Score {
            id: row.get(0).map_err(index_error)?,
            similarity,
        };
        if top.len() < limit {
            top.push(Reverse(score));
        } else if let Some(mut worst) = top.peek_mut() {
            if score > worst.0 {
                *worst = Reverse(score);
            }
        }
    }
    Ok(top
        .into_sorted_vec()
        .into_iter()
        .map(|score| score.0.id)
        .collect())
}

fn index_error(error: impl std::fmt::Display) -> String {
    format!("无法使用资料集语义索引：{error}")
}
