use serde::{Deserialize, Serialize};
use std::{io::Read, path::Path};

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const PASSAGE_BYTES: usize = 1600;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(in crate::assistant) enum Location {
    Lines {
        heading: Option<String>,
        start_line: usize,
        end_line: usize,
    },
}

pub(super) struct Passage {
    pub(super) location: Location,
    pub(super) excerpt: String,
}

enum Format {
    Markdown,
    Text,
}

fn format(path: &Path) -> Option<Format> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "md" | "markdown" => Some(Format::Markdown),
        "txt" => Some(Format::Text),
        _ => None,
    }
}

pub(super) fn supports(path: &Path) -> bool {
    format(path).is_some()
}

pub(super) fn parse(path: &Path, reader: impl Read) -> Result<Vec<Passage>, String> {
    let format = format(path).ok_or("暂不支持该文件格式")?;
    let mut bytes = Vec::new();
    reader
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("无法读取文件：{error}"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("文件超过 16 MiB".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "文件不是有效的 UTF-8")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let passages = split_passages(text, matches!(format, Format::Markdown));
    if passages.is_empty() {
        return Err("没有可检索的文字".into());
    }
    Ok(passages)
}

#[derive(Default)]
struct PassageBuilder {
    excerpt: String,
    start_line: usize,
    end_line: usize,
    heading: Option<String>,
}

impl PassageBuilder {
    fn push(&mut self, line_number: usize, text: &str, passages: &mut Vec<Passage>) {
        let mut remaining = text;
        while !remaining.is_empty() {
            if self.excerpt.len() + remaining.len() > PASSAGE_BYTES {
                self.flush(passages);
            }
            let end = remaining.floor_char_boundary(PASSAGE_BYTES);
            if self.excerpt.is_empty() {
                self.start_line = line_number;
            }
            self.end_line = line_number;
            self.excerpt.push_str(&remaining[..end]);
            remaining = &remaining[end..];
        }
    }

    fn flush(&mut self, passages: &mut Vec<Passage>) {
        let excerpt = self.excerpt.trim_end_matches(['\r', '\n']);
        if !excerpt.trim().is_empty() {
            passages.push(Passage {
                location: Location::Lines {
                    heading: self.heading.clone(),
                    start_line: self.start_line,
                    end_line: self.end_line,
                },
                excerpt: excerpt.to_owned(),
            });
        }
        self.excerpt.clear();
    }
}

fn split_passages(text: &str, markdown: bool) -> Vec<Passage> {
    let mut passages = Vec::new();
    let mut builder = PassageBuilder::default();
    let mut fenced = None;
    let mut lines = text.split_inclusive('\n').enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        let trimmed = line.trim();
        if markdown {
            let first = trimmed.chars().next();
            if first.is_some_and(|ch| {
                matches!(ch, '`' | '~') && trimmed.starts_with(&ch.to_string().repeat(3))
            }) {
                if fenced == first {
                    fenced = None;
                } else if fenced.is_none() {
                    fenced = first;
                }
            }
            if fenced.is_none() {
                let heading = atx_heading(trimmed).or_else(|| {
                    (!trimmed.is_empty()
                        && lines
                            .peek()
                            .is_some_and(|(_, next)| setext_underline(next.trim())))
                    .then_some(trimmed)
                });
                if let Some(heading) = heading {
                    builder.flush(&mut passages);
                    builder.heading = Some(heading.chars().take(160).collect());
                }
            }
        }
        if trimmed.is_empty() {
            builder.flush(&mut passages);
        } else {
            builder.push(index + 1, line, &mut passages);
        }
    }
    builder.flush(&mut passages);
    passages
}

fn atx_heading(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let hashes = line.len() - text.len();
    ((1..=6).contains(&hashes) && text.starts_with([' ', '\t']))
        .then(|| text.trim().trim_end_matches('#').trim_end())
        .filter(|text| !text.is_empty())
}

fn setext_underline(line: &str) -> bool {
    line.starts_with(['=', '-'])
        && line
            .bytes()
            .all(|byte| Some(&byte) == line.as_bytes().first())
}
