use serde::{Deserialize, Serialize};
use std::{io::Read, path::Path};

mod docx;
#[cfg(target_os = "macos")]
mod pdf;

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const PASSAGE_BYTES: usize = 1600;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(in crate::assistant) enum Location {
    PdfPage {
        page: usize,
    },
    WordParagraph {
        heading: Option<String>,
        paragraph: usize,
    },
    WordTableRow {
        heading: Option<String>,
        parent_cells: Vec<TableCell>,
        table: usize,
        row: usize,
        start_cell: usize,
        end_cell: usize,
    },
    Lines {
        heading: Option<String>,
        start_line: usize,
        end_line: usize,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(in crate::assistant) struct TableCell {
    table: usize,
    row: usize,
    cell: usize,
}

impl Location {
    pub(super) fn heading(&self) -> Option<&str> {
        match self {
            Self::Lines { heading, .. }
            | Self::WordParagraph { heading, .. }
            | Self::WordTableRow { heading, .. } => heading.as_deref(),
            Self::PdfPage { .. } => None,
        }
    }

    pub(super) fn is_heading_only(&self, excerpt: &str) -> bool {
        let Some(heading) = self.heading() else {
            return false;
        };
        match self {
            Self::Lines { .. } => match excerpt.trim().lines().collect::<Vec<_>>().as_slice() {
                [line] => atx_heading(line.trim())
                    .is_some_and(|title| title.chars().take(160).eq(heading.chars())),
                [line, underline] => {
                    setext_underline(underline.trim())
                        && line.trim().chars().take(160).eq(heading.chars())
                }
                _ => false,
            },
            Self::WordParagraph { .. } => excerpt.trim().chars().take(160).eq(heading.chars()),
            _ => false,
        }
    }
}

pub(super) struct Parsed {
    pub(super) passages: Vec<Passage>,
    pub(super) missing: Option<String>,
}

pub(super) struct Passage {
    pub(super) location: Location,
    pub(super) excerpt: String,
}

enum Format {
    Markdown,
    Text,
    Pdf,
    Docx,
    LegacyWord,
}

fn format(path: &Path) -> Option<Format> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "md" | "markdown" => Some(Format::Markdown),
        "txt" => Some(Format::Text),
        "pdf" => Some(Format::Pdf),
        "docx" => Some(Format::Docx),
        "doc" => Some(Format::LegacyWord),
        _ => None,
    }
}

pub(super) fn supports(path: &Path) -> bool {
    format(path).is_some()
}

pub(super) fn parse(path: &Path, reader: impl Read) -> Result<Parsed, String> {
    let format = format(path).ok_or("暂不支持该文件格式")?;
    if matches!(format, Format::LegacyWord) {
        return Err("暂不支持旧版 Word（.doc）格式".into());
    }
    let mut bytes = Vec::new();
    reader
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("无法读取文件：{error}"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("文件超过 16 MiB".into());
    }
    if matches!(format, Format::Pdf) {
        #[cfg(target_os = "macos")]
        return pdf::parse(&bytes);
        #[cfg(not(target_os = "macos"))]
        return Err("当前系统不支持提取 PDF 文字".into());
    }
    if matches!(format, Format::Docx) {
        return docx::parse(&bytes);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "文件不是有效的 UTF-8")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let passages = split_passages(text, matches!(format, Format::Markdown));
    if passages.is_empty() {
        return Err("没有可检索的文字".into());
    }
    Ok(Parsed {
        passages,
        missing: None,
    })
}

fn append_located_text(result: &mut Vec<Passage>, location: Location, text: &str) {
    let mut rest = text.trim();
    while !rest.is_empty() {
        let mut end = rest.floor_char_boundary(PASSAGE_BYTES);
        if end < rest.len() {
            if let Some(boundary) = rest[..end].rfind(char::is_whitespace) {
                if boundary >= PASSAGE_BYTES / 2 {
                    end = boundary;
                }
            }
        }
        result.push(Passage {
            location: location.clone(),
            excerpt: rest[..end].trim_end().to_owned(),
        });
        rest = rest[end..].trim_start();
    }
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
