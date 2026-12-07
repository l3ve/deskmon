use super::{
    index::{search_error, terms, Match},
    passages::Location,
    semantic_index,
    semantic_model::Embedding,
};
use rusqlite::{params, Connection, Rows};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

const RRF_K: f64 = 60.0;

pub(super) fn retrieve(
    reader: &Connection,
    queries: &[String],
    semantic: Option<(&str, &[Option<Embedding>])>,
    limit: usize,
) -> Result<Vec<Match>, String> {
    let mut per_query = Vec::new();
    for (index, query) in queries.iter().enumerate() {
        let expression = keyword_expression(query);
        let keywords = keywords(reader, &expression, limit)?;
        let neighbors = semantic.and_then(|(version, vectors)| {
            semantic_index::nearest(reader, version, vectors.get(index)?.as_ref()?, limit).ok()
        });
        let ranked = match neighbors {
            Some(neighbors) => fuse(neighbors, &keywords),
            None => keywords,
        };
        let mut precise = precise_hits(reader, query, &expression, limit)?;
        let protected: HashSet<_> = precise.iter().copied().collect();
        precise.extend(ranked.into_iter().filter(|id| !protected.contains(id)));
        per_query.push(precise.into_iter());
    }

    // Interleave independent fact queries so one common term cannot fill the entire result.
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    let mut statement = reader
        .prepare_cached("SELECT id, relative_path, location, excerpt FROM passages WHERE id = ?1")
        .map_err(search_error)?;
    while hits.len() < limit {
        let mut has_more = false;
        for id in per_query.iter_mut().filter_map(Iterator::next) {
            has_more = true;
            if seen.insert(id) {
                let mut row = statement.query([id]).map_err(search_error)?;
                if let Some(hit) = read_match(&mut row)? {
                    hits.push(hit);
                }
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

fn keyword_expression(query: &str) -> String {
    let mut seen = HashSet::new();
    terms(query, false)
        .into_iter()
        .filter(|term| seen.insert(term.clone()))
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn keywords(reader: &Connection, expression: &str, limit: usize) -> Result<Vec<i64>, String> {
    if expression.is_empty() {
        return Ok(Vec::new());
    }
    reader
        .prepare_cached(
            "SELECT rowid FROM passage_terms WHERE passage_terms MATCH ?1 ORDER BY rank, rowid LIMIT ?2",
        )
        .map_err(search_error)?
        .query_map(params![expression, limit as i64], |row| row.get(0))
        .map_err(search_error)?
        .collect::<Result<_, _>>()
        .map_err(search_error)
}

fn fuse(neighbors: Vec<i64>, keywords: &[i64]) -> Vec<i64> {
    let mut scores = HashMap::new();
    for ranked in [&neighbors[..], keywords] {
        for (offset, &id) in ranked.iter().enumerate() {
            let insertion_order = scores.len();
            let (score, _) = scores.entry(id).or_insert((0.0, insertion_order));
            *score += 1.0 / (RRF_K + (offset + 1) as f64);
        }
    }
    let mut ranked: Vec<_> = scores.into_iter().collect();
    // At equal rank, the semantic hit can supply a fact BM25 would miss.
    ranked.sort_unstable_by(|(_, (left, earlier)), (_, (right, later))| {
        right.total_cmp(left).then_with(|| earlier.cmp(later))
    });
    ranked.into_iter().map(|(id, _)| id).collect()
}

fn precise_hits(
    reader: &Connection,
    query: &str,
    expression: &str,
    limit: usize,
) -> Result<Vec<i64>, String> {
    let query = query.to_lowercase();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    if query.contains('.') {
        let mut passage = reader
            .prepare_cached(
                "SELECT COALESCE(
                    (SELECT id FROM passage_terms JOIN passages ON id = passage_terms.rowid
                      WHERE passage_terms MATCH ?2 AND relative_path = ?1 ORDER BY rank, id LIMIT 1),
                    (SELECT id FROM passages WHERE relative_path = ?1 ORDER BY id LIMIT 1)
                )",
            )
            .map_err(search_error)?;
        for path in named_files(reader, &query)? {
            if let Some(id) = passage
                .query_row(params![path, expression], |row| {
                    row.get::<_, Option<i64>>(0)
                })
                .map_err(search_error)?
            {
                seen.insert(id);
                ids.push(id);
                if ids.len() == limit {
                    return Ok(ids);
                }
            }
        }
    }
    let mut statement = reader
        .prepare_cached(
            "SELECT id, relative_path, location, excerpt
               FROM passage_terms JOIN passages ON id = passage_terms.rowid
              WHERE passage_terms MATCH ?1 ORDER BY rank, id",
        )
        .map_err(search_error)?;
    let tokens = query
        .split(|ch| !is_identifier_char(ch))
        .map(|token| token.trim_matches(['.', '-', '_']))
        .filter(|token| {
            let contains_number = token.bytes().any(|ch| ch.is_ascii_digit());
            let contains_letters = token.bytes().any(|ch| ch.is_ascii_alphabetic());
            let is_number = token.len() >= 3 && token.bytes().all(|ch| ch.is_ascii_digit());
            contains_number && (contains_letters || is_number)
        });
    let mut examined = HashSet::new();
    for token in tokens.filter(|token| examined.insert(*token)) {
        let phrase = format!("\"{}\"", terms(token, false).join(" "));
        // FTS finds the words efficiently. The original text is authoritative
        // for punctuation and token boundaries, including Chinese adjacency.
        let mut rows = statement.query([phrase]).map_err(search_error)?;
        while let Some(hit) = read_match(&mut rows)? {
            let heading = hit.location.heading().unwrap_or_default();
            if mention_spans(&hit.excerpt.to_lowercase(), token)
                .next()
                .is_some()
                || mention_spans(&heading.to_lowercase(), token)
                    .next()
                    .is_some()
            {
                if seen.insert(hit.id) {
                    ids.push(hit.id);
                    if ids.len() == limit {
                        return Ok(ids);
                    }
                }
                break;
            }
        }
    }
    Ok(ids)
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')
}

fn named_files(reader: &Connection, query: &str) -> Result<Vec<String>, String> {
    let mut files = reader
        .prepare_cached("SELECT relative_path FROM files ORDER BY relative_path")
        .map_err(search_error)?;
    let paths = files
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(search_error)?;
    let mut names = Vec::new();
    for path in paths {
        let path = path.map_err(search_error)?;
        let filename = path.to_lowercase();
        let basename = filename.rsplit('/').next().unwrap_or_default();
        let span = mention_spans(query, &filename)
            .next()
            .or_else(|| mention_spans(query, basename).next());
        if let Some(span) = span {
            names.push((span, path));
        }
    }
    // Chinese words can abut a filename without spaces. Prefer its full name
    // over a suffix that also happens to name another file.
    names.sort_by_key(|(span, _)| span.start);
    Ok(names
        .iter()
        .filter(|(span, _)| {
            !names.iter().any(|(other, _)| {
                other.len() > span.len() && other.start <= span.start && other.end >= span.end
            })
        })
        .map(|(_, path)| path.clone())
        .collect())
}

fn mention_spans<'a>(text: &'a str, value: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    text.match_indices(value).filter_map(|(start, matched)| {
        let end = start + matched.len();
        let before = text[..start].chars().next_back();
        let mut after = text[end..].chars();
        let suffix = after.next();
        let trailing_period = suffix == Some('.') && !after.next().is_some_and(is_identifier_char);
        (!matched.is_empty()
            && !before.is_some_and(is_identifier_char)
            && (trailing_period || !suffix.is_some_and(is_identifier_char)))
        .then_some(start..end)
    })
}

fn read_match(rows: &mut Rows<'_>) -> Result<Option<Match>, String> {
    let Some(row) = rows.next().map_err(search_error)? else {
        return Ok(None);
    };
    let location: String = row.get(2).map_err(search_error)?;
    Ok(Some(Match {
        id: row.get(0).map_err(search_error)?,
        relative_path: row.get(1).map_err(search_error)?,
        location: serde_json::from_str::<Location>(&location).map_err(search_error)?,
        excerpt: row.get(3).map_err(search_error)?,
    }))
}
