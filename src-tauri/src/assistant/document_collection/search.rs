use super::{
    index::{Match, SearchIndex},
    semantic_model::Embedding,
    RetrievalMode,
};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

const RRF_K: f64 = 60.0;

pub(super) fn retrieve(
    index: SearchIndex<'_>,
    queries: &[String],
    mode: RetrievalMode,
    semantic: Option<(&str, &[Option<Embedding>])>,
    limit: usize,
    diversify_sections: bool,
) -> Result<Vec<Match>, String> {
    let candidate_limit = if diversify_sections { limit * 3 } else { limit };
    let mut exact = Vec::new();
    let mut ranked = Vec::new();
    for (offset, query) in queries.iter().enumerate() {
        let neighbors = semantic.and_then(|(version, vectors)| {
            let vector = vectors.get(offset)?.as_ref()?;
            Some(index.neighbor_ids(version, vector, candidate_limit))
        });
        if mode == RetrievalMode::Vector {
            ranked.push(neighbors.ok_or("仅向量检索暂不可用")??);
        } else {
            exact.push(precise_hits(&index, query, candidate_limit)?);
            let keywords = index.keyword_ids(query, candidate_limit)?;
            ranked.push(match neighbors {
                Some(Ok(neighbors)) => fuse(neighbors, &keywords),
                _ => keywords,
            });
        }
    }

    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    let mut remaining = Vec::new();
    let mut sections = HashSet::new();
    for (id, exact) in interleave(&exact)
        .map(|id| (id, true))
        .chain(interleave(&ranked).map(|id| (id, false)))
        .filter(|(id, _)| seen.insert(*id))
    {
        let Some(hit) = index.passage(id)? else {
            continue;
        };
        let new_section = !diversify_sections
            || sections.insert((
                hit.relative_path.clone(),
                hit.location.heading().map(str::to_owned),
            ));
        if exact || new_section {
            hits.push(hit);
            if hits.len() == limit {
                return Ok(hits);
            }
        } else {
            remaining.push(hit);
        }
    }
    hits.extend(remaining.into_iter().take(limit - hits.len()));
    Ok(hits)
}

fn interleave(queries: &[Vec<i64>]) -> impl Iterator<Item = i64> + '_ {
    // Interleave independent fact queries within each ranking tier.
    let depth = queries.iter().map(Vec::len).max().unwrap_or_default();
    (0..depth).flat_map(|rank| queries.iter().filter_map(move |ids| ids.get(rank).copied()))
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

fn precise_hits(index: &SearchIndex<'_>, query: &str, limit: usize) -> Result<Vec<i64>, String> {
    let normalized = query.to_lowercase();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    if normalized.contains('.') {
        for path in named_files(index, &normalized)? {
            if let Some(id) = index.best_file_passage(&path, query)? {
                if seen.insert(id) {
                    ids.push(id);
                    if ids.len() == limit {
                        return Ok(ids);
                    }
                }
            }
        }
    }
    let mut examined = HashSet::new();
    for token in normalized
        .split(|ch| !is_path_char(ch))
        .filter(|token| !token.contains('/'))
        .map(|token| token.trim_matches(['.', '-', '_']))
        .filter(|token| is_identifier(token) && examined.insert(*token))
    {
        let matches = |hit: &Match| {
            [Some(hit.excerpt.as_str()), hit.location.heading()]
                .into_iter()
                .flatten()
                .any(|text| {
                    mention_spans(&text.to_lowercase(), token, is_identifier_char)
                        .next()
                        .is_some()
                })
        };
        ids.extend(index.identifier_ids(token, limit - ids.len(), |hit| {
            matches(hit) && seen.insert(hit.id)
        })?);
        if ids.len() == limit {
            break;
        }
    }
    Ok(ids)
}

fn is_identifier(token: &str) -> bool {
    let digits = token.bytes().filter(u8::is_ascii_digit).count();
    digits > 0 && (digits >= 3 || token.bytes().any(|ch| ch.is_ascii_alphabetic()))
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')
}

fn is_path_char(ch: char) -> bool {
    is_identifier_char(ch) || ch == '/'
}

fn named_files(index: &SearchIndex<'_>, query: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for path in index.file_paths()? {
        let filename = path.to_lowercase();
        let relative = format!("./{filename}");
        let basename = filename.rsplit_once('/').map(|(_, basename)| basename);
        let spans = mention_spans(query, &filename, is_path_char)
            .chain(mention_spans(query, &relative, is_path_char))
            .chain(
                basename
                    .into_iter()
                    .flat_map(|name| mention_spans(query, name, is_path_char)),
            );
        for span in spans.filter(|span| {
            // Chinese prose can touch a filename. A slash earlier in the
            // same token makes this a suffix of an explicit path component.
            !query[..span.start]
                .chars()
                .rev()
                .take_while(|ch| ch.is_alphanumeric() || is_path_char(*ch))
                .any(|ch| ch == '/')
        }) {
            names.push((span, path.clone()));
        }
    }
    // Chinese words can abut a filename without spaces. Prefer its full name
    // over a suffix that also happens to name another file.
    names.sort_by_key(|(span, _)| span.start);
    let mut seen = HashSet::new();
    Ok(names
        .iter()
        .filter(|(span, _)| {
            !names.iter().any(|(other, _)| {
                other.len() > span.len() && other.start <= span.start && other.end >= span.end
            })
        })
        .filter(|(_, path)| seen.insert(path.as_str()))
        .map(|(_, path)| path.clone())
        .collect())
}

fn mention_spans<'a>(
    text: &'a str,
    value: &'a str,
    is_part: fn(char) -> bool,
) -> impl Iterator<Item = Range<usize>> + 'a {
    text.match_indices(value)
        .filter_map(move |(start, matched)| {
            let end = start + matched.len();
            let before = text[..start].chars().next_back();
            let mut after = text[end..].chars();
            let suffix = after.next();
            let trailing_period = suffix == Some('.') && !after.next().is_some_and(is_part);
            (!matched.is_empty()
                && !before.is_some_and(is_part)
                && (trailing_period || !suffix.is_some_and(is_part)))
            .then_some(start..end)
        })
}
