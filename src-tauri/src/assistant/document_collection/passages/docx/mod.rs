use super::{append_located_text, Location, Parsed, Passage, TableCell, PASSAGE_BYTES};
use quick_xml::{
    events::{BytesRef, BytesStart, Event},
    name::ResolveResult,
    NsReader,
};

mod package;

const WORD_NS: &[u8] = b"http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const STRICT_WORD_NS: &[u8] = b"http://purl.oclc.org/ooxml/wordprocessingml/main";
const MAX_DEPTH: usize = 256;

pub(super) fn parse(bytes: &[u8]) -> Result<Parsed, String> {
    let part = package::main_document(bytes)?;
    let mut body = Body::default();
    let parsed = body.read(&part.xml);
    let failure = part
        .problem
        .or_else(|| parsed.err())
        .map(|reason| format!("{}：{reason}", body.interrupted_at()));
    if failure.is_some() {
        body.retain_complete_cells();
    }
    if body.passages.is_empty() {
        return Err(failure.unwrap_or_else(|| "DOCX 正文和表格中没有可检索的文字".into()));
    }
    Ok(Parsed {
        passages: body.passages,
        missing: failure,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Element {
    Document,
    Body,
    Paragraph,
    ParagraphProperties,
    Run,
    Text,
    Table,
    Row,
    Cell,
    Wrapper,
    Other,
}

#[derive(Default)]
struct Body {
    stack: Vec<Element>,
    body_finished: bool,
    document_finished: bool,
    paragraph: Option<ParagraphText>,
    body_paragraphs: usize,
    body_tables: usize,
    tables: Vec<Table>,
    heading: Option<String>,
    passages: Vec<Passage>,
}

#[derive(Default)]
struct ParagraphText {
    text: String,
    heading_style: bool,
    outline_level: Option<bool>,
}

struct Table {
    number: usize,
    parent_cells: Vec<TableCell>,
    rows: usize,
    row_open: bool,
    cells: Vec<String>,
    completed_cells: usize,
    tables_in_cell: usize,
}

impl Body {
    fn read(&mut self, xml: &[u8]) -> Result<(), &'static str> {
        let mut reader = NsReader::from_reader(xml);
        reader.config_mut().expand_empty_elements = true;
        loop {
            let event = reader.read_event().map_err(|_| "正文 XML 解析失败")?;
            match event {
                Event::Start(tag) => {
                    if self.stack.len() == MAX_DEPTH {
                        return Err("正文 XML 超过最大嵌套层数");
                    }
                    let (ns, local_name) = reader.resolver().resolve_element(tag.name());
                    let element = if is_word_namespace(ns) {
                        self.open(local_name.as_ref(), &tag, &reader)?
                    } else {
                        Element::Other
                    };
                    if self.stack.is_empty()
                        && (element != Element::Document || self.document_finished)
                    {
                        return Err("没有有效的 Word 正文根元素");
                    }
                    self.stack.push(element);
                }
                Event::End(_) => {
                    let element = self.stack.pop().ok_or("正文 XML 结束标签无效")?;
                    self.close(element);
                }
                Event::Text(text) if self.stack.is_empty() => {
                    if !text
                        .iter()
                        .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
                    {
                        return Err("正文 XML 根元素之外存在多余文本");
                    }
                }
                Event::Text(text) if self.in_text() => {
                    let text = text.xml10_content().map_err(|_| "正文文字编码无效")?;
                    self.push_text(&text);
                }
                Event::CData(text) if self.in_text() => {
                    let text = text.xml10_content().map_err(|_| "正文文字编码无效")?;
                    self.push_text(&text);
                }
                Event::GeneralRef(reference) if self.in_text() => {
                    self.push_reference(&reference)?;
                }
                Event::DocType(_) => return Err("正文 XML 包含不受支持的文档类型声明"),
                Event::Eof
                    if self.body_finished && self.document_finished && self.stack.is_empty() =>
                {
                    return Ok(())
                }
                Event::Eof => return Err("正文 XML 意外结束"),
                _ => {}
            }
        }
    }

    fn open(
        &mut self,
        name: &[u8],
        tag: &BytesStart<'_>,
        reader: &NsReader<&[u8]>,
    ) -> Result<Element, &'static str> {
        use Element::*;
        let parent = self
            .stack
            .iter()
            .rev()
            .copied()
            .find(|element| *element != Wrapper);
        let element = match (name, parent) {
            (b"document", None) => Document,
            (b"body", Some(Document)) if !self.body_finished => Body,
            (b"p", Some(Body | Cell)) => {
                self.paragraph = Some(ParagraphText::default());
                if self.tables.is_empty() {
                    self.body_paragraphs += 1;
                }
                Paragraph
            }
            (b"pPr", Some(Paragraph)) => ParagraphProperties,
            (b"pStyle" | b"outlineLvl", Some(ParagraphProperties)) => {
                let value = word_value(tag, reader)?;
                if let Some(paragraph) = self.paragraph.as_mut() {
                    if name == b"pStyle" {
                        paragraph.heading_style = value.is_some_and(|value| heading_style(&value));
                    } else {
                        paragraph.outline_level = value
                            .and_then(|value| value.parse::<u8>().ok())
                            .map(|level| level < 9);
                    }
                }
                Other
            }
            (b"r", Some(Paragraph)) => Run,
            (b"t", Some(Run)) => Text,
            (b"tab", Some(Run)) => {
                self.push_text("\t");
                Other
            }
            (b"br" | b"cr", Some(Run)) => {
                self.push_text("\n");
                Other
            }
            (b"noBreakHyphen", Some(Run)) => {
                self.push_text("‑");
                Other
            }
            (b"tbl", Some(Body | Cell)) => {
                self.start_table();
                Table
            }
            (b"tr", Some(Table)) => {
                if let Some(table) = self.tables.last_mut() {
                    table.rows += 1;
                    table.row_open = true;
                    table.completed_cells = 0;
                }
                Row
            }
            (b"tc", Some(Row)) => {
                if let Some(table) = self.tables.last_mut() {
                    table.cells.push(String::new());
                    table.tables_in_cell = 0;
                }
                Cell
            }
            (
                b"sdt" | b"sdtContent" | b"customXml" | b"ins" | b"moveTo" | b"hyperlink"
                | b"smartTag" | b"fldSimple",
                _,
            ) => Wrapper,
            _ => Other,
        };
        Ok(element)
    }

    fn close(&mut self, element: Element) {
        match element {
            Element::Paragraph => {
                if let Some(paragraph) = self.paragraph.take() {
                    self.add_paragraph(paragraph);
                }
            }
            Element::Row => self.finish_row(),
            Element::Cell => {
                if let Some(table) = self.tables.last_mut() {
                    table.completed_cells += 1;
                }
            }
            Element::Table => {
                self.tables.pop();
            }
            Element::Body => self.body_finished = true,
            Element::Document => self.document_finished = true,
            _ => {}
        }
    }

    fn add_paragraph(&mut self, paragraph: ParagraphText) {
        let text = paragraph.text.trim();
        if text.is_empty() {
            return;
        }
        if let Some(cell) = self
            .tables
            .last_mut()
            .and_then(|table| table.cells.last_mut())
        {
            if !cell.is_empty() {
                cell.push('\n');
            }
            cell.push_str(text);
            return;
        }
        if paragraph.outline_level.unwrap_or(paragraph.heading_style) {
            self.heading = Some(text.chars().take(160).collect());
        }
        let location = Location::WordParagraph {
            heading: self.heading.clone(),
            paragraph: self.body_paragraphs,
        };
        append_located_text(&mut self.passages, location, text);
    }

    fn start_table(&mut self) {
        let number = if let Some(parent) = self.tables.last_mut() {
            parent.tables_in_cell += 1;
            parent.tables_in_cell
        } else {
            self.body_tables += 1;
            self.body_tables
        };
        let parent_cells = self
            .tables
            .iter()
            .map(|parent| TableCell {
                table: parent.number,
                row: parent.rows,
                cell: parent.cells.len(),
            })
            .collect();
        self.tables.push(Table {
            number,
            parent_cells,
            rows: 0,
            row_open: false,
            cells: Vec::new(),
            completed_cells: 0,
            tables_in_cell: 0,
        });
    }

    fn finish_row(&mut self) {
        let Some(table) = self.tables.last_mut() else {
            return;
        };
        table.row_open = false;
        let location = |start_cell, end_cell| Location::WordTableRow {
            heading: self.heading.clone(),
            parent_cells: table.parent_cells.clone(),
            table: table.number,
            row: table.rows,
            start_cell,
            end_cell,
        };
        // Keep short cells from the same row together so a label and its value can be cited together.
        let mut excerpt = String::new();
        let mut first = 0;
        let mut last = 0;
        for (index, text) in table.cells.drain(..).enumerate() {
            if text.is_empty() {
                continue;
            }
            let cell = index + 1;
            if !excerpt.is_empty() && excerpt.len() + 3 + text.len() > PASSAGE_BYTES {
                append_located_text(&mut self.passages, location(first, last), &excerpt);
                excerpt.clear();
            }
            if text.len() > PASSAGE_BYTES {
                append_located_text(&mut self.passages, location(cell, cell), &text);
                continue;
            }
            if excerpt.is_empty() {
                first = cell;
            } else {
                excerpt.push_str(" | ");
            }
            excerpt.push_str(&text);
            last = cell;
        }
        if !excerpt.is_empty() {
            append_located_text(&mut self.passages, location(first, last), &excerpt);
        }
    }

    fn retain_complete_cells(&mut self) {
        while let Some(table) = self.tables.last_mut() {
            if table.row_open {
                table.cells.truncate(table.completed_cells);
                self.finish_row();
            }
            self.tables.pop();
        }
    }

    fn in_text(&self) -> bool {
        self.stack.last() == Some(&Element::Text)
    }

    fn push_text(&mut self, text: &str) {
        if let Some(paragraph) = self.paragraph.as_mut() {
            paragraph.text.push_str(text);
        }
    }

    fn push_reference(&mut self, reference: &BytesRef<'_>) -> Result<(), &'static str> {
        let invalid = "正文包含无法解析的 XML 字符引用";
        if let Some(ch) = reference.resolve_char_ref().map_err(|_| invalid)? {
            self.push_text(ch.encode_utf8(&mut [0; 4]));
        } else {
            let name = reference.decode().map_err(|_| invalid)?;
            self.push_text(quick_xml::escape::resolve_xml_entity(&name).ok_or(invalid)?);
        }
        Ok(())
    }

    fn interrupted_at(&self) -> String {
        if let Some(table) = self.tables.last() {
            let parent = table
                .parent_cells
                .iter()
                .map(|cell| format!("表 {} / 行 {} / 单元格 {}", cell.table, cell.row, cell.cell));
            let position = if table.row_open {
                format!(
                    "表 {} / 行 {} / 单元格 {}",
                    table.number,
                    table.rows,
                    table.completed_cells + 1
                )
            } else {
                format!("表 {} / 行 {}", table.number, table.rows + 1)
            };
            return format!(
                "从 {} 附近起未完整提取",
                parent
                    .chain(std::iter::once(position))
                    .collect::<Vec<_>>()
                    .join(" / ")
            );
        }
        if self.body_finished {
            return "正文尾部校验失败".into();
        }
        let paragraph = if self.paragraph.is_some() {
            self.body_paragraphs
        } else {
            self.body_paragraphs + 1
        };
        format!("从正文第 {} 段附近起未完整提取", paragraph.max(1))
    }
}

fn is_word_namespace(ns: ResolveResult<'_>) -> bool {
    matches!(ns, ResolveResult::Bound(ns) if matches!(ns.as_ref(), WORD_NS | STRICT_WORD_NS))
}

fn word_value(
    tag: &BytesStart<'_>,
    reader: &NsReader<&[u8]>,
) -> Result<Option<String>, &'static str> {
    for attribute in tag.attributes() {
        let attribute = attribute.map_err(|_| "正文属性无法解析")?;
        let (ns, name) = reader.resolver().resolve_attribute(attribute.key);
        if is_word_namespace(ns) && name.as_ref() == b"val" {
            return attribute
                .unescape_value()
                .map(|value| Some(value.into_owned()))
                .map_err(|_| "正文属性无法解析");
        }
    }
    Ok(None)
}

fn heading_style(style: &str) -> bool {
    let style = style.to_ascii_lowercase();
    style == "title"
        || style
            .strip_prefix("heading")
            .and_then(|level| level.trim().parse::<u8>().ok())
            .is_some_and(|level| (1..=9).contains(&level))
}
