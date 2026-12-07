use percent_encoding::percent_decode_str;
use quick_xml::{events::Event, name::ResolveResult, NsReader};
use std::io::{Cursor, Read};
use zip::ZipArchive;

const RELATIONSHIPS_NS: &[u8] = b"http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_DOCUMENT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
const STRICT_OFFICE_DOCUMENT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument";
const COMPOUND_HEADER: &[u8] = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1";
const MAX_RELATIONSHIPS_BYTES: usize = 256 * 1024;
const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct DocumentPart {
    pub(super) xml: Vec<u8>,
    pub(super) problem: Option<&'static str>,
}

pub(super) fn main_document(bytes: &[u8]) -> Result<DocumentPart, String> {
    if bytes.starts_with(COMPOUND_HEADER) {
        let compound = cfb::CompoundFile::open(Cursor::new(bytes)).map_err(|_| "DOCX 容器损坏")?;
        return Err(
            if compound.is_stream("/EncryptionInfo") && compound.is_stream("/EncryptedPackage") {
                "DOCX 已加密，无法读取正文".into()
            } else {
                "文件采用旧版或不受支持的 Word 容器格式".into()
            },
        );
    }

    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|error| format!("DOCX 包无法打开：{error}"))?;
    let mut relationships = Vec::new();
    archive
        .by_name("_rels/.rels")
        .map_err(|error| format!("无法打开 DOCX 包关系：{error}"))?
        .take(MAX_RELATIONSHIPS_BYTES as u64 + 1)
        .read_to_end(&mut relationships)
        .map_err(|error| format!("无法读取 DOCX 包关系：{error}"))?;
    if relationships.len() > MAX_RELATIONSHIPS_BYTES {
        return Err("DOCX 包关系超过读取上限".into());
    }
    let relationships = utf8_xml(relationships)?;
    let path = document_path(&relationships)?;
    let mut xml = Vec::new();
    let read = archive
        .by_name(&path)
        .map_err(|error| format!("无法打开 DOCX 正文部件：{error}"))?
        .take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut xml);
    let problem = if read.is_err() {
        Some("DOCX 正文部件读取失败")
    } else if xml.len() > MAX_DOCUMENT_BYTES {
        xml.truncate(MAX_DOCUMENT_BYTES);
        Some("DOCX 正文部件解压后超过 16 MiB")
    } else {
        None
    };
    Ok(DocumentPart {
        xml: utf8_xml(xml)?,
        problem,
    })
}

fn document_path(relationships: &[u8]) -> Result<String, String> {
    let mut reader = NsReader::from_reader(relationships);
    let mut inside_root = false;
    loop {
        let (ns, event) = reader
            .read_resolved_event()
            .map_err(|_| "DOCX 包关系解析失败")?;
        match event {
            Event::Start(tag)
                if !inside_root
                    && matches!(ns, ResolveResult::Bound(ns) if ns.as_ref() == RELATIONSHIPS_NS)
                    && tag.local_name().as_ref() == b"Relationships" =>
            {
                inside_root = true;
            }
            Event::Start(tag) | Event::Empty(tag)
                if inside_root
                    && matches!(ns, ResolveResult::Bound(ns) if ns.as_ref() == RELATIONSHIPS_NS)
                    && tag.local_name().as_ref() == b"Relationship" =>
            {
                let mut office_document = false;
                let mut external = false;
                let mut target = None;
                for attr in tag.attributes() {
                    let attr = attr.map_err(|_| "DOCX 包关系属性无效")?;
                    let value = attr.unescape_value().map_err(|_| "DOCX 包关系属性无效")?;
                    match attr.key.as_ref() {
                        b"Type" => {
                            office_document =
                                matches!(value.as_ref(), OFFICE_DOCUMENT | STRICT_OFFICE_DOCUMENT)
                        }
                        b"TargetMode" => external = value.as_ref() != "Internal",
                        b"Target" => target = Some(value),
                        _ => {}
                    }
                }
                if office_document {
                    if external {
                        return Err("DOCX 正文部件指向文件外部".into());
                    }
                    return internal_document_path(
                        target.as_deref().ok_or("DOCX 正文关系缺少目标")?,
                    );
                }
            }
            Event::DocType(_) => return Err("DOCX 包关系包含不受支持的文档类型声明".into()),
            Event::Eof => return Err("DOCX 缺少正文关系".into()),
            _ => {}
        }
    }
}

fn internal_document_path(target: &str) -> Result<String, String> {
    let target = percent_decode_str(target)
        .decode_utf8()
        .map_err(|_| "DOCX 正文关系路径无效")?;
    let path = target.strip_prefix('/').unwrap_or(&target);
    if path.contains([':', '\\', '?', '#', '\0'])
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("DOCX 正文关系路径无效".into());
    }
    Ok(path.to_owned())
}

fn utf8_xml(xml: Vec<u8>) -> Result<Vec<u8>, String> {
    let little_endian = xml.starts_with(b"\xff\xfe") || xml.starts_with(b"<\0?\0");
    let big_endian = xml.starts_with(b"\xfe\xff") || xml.starts_with(b"\0<\0?");
    if !little_endian && !big_endian {
        return Ok(xml);
    }
    let units = xml
        .chunks_exact(2)
        .map(|pair| {
            let bytes = [pair[0], pair[1]];
            if little_endian {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            }
        })
        .collect::<Vec<_>>();
    let text = String::from_utf16(units.strip_prefix(&[0xfeff]).unwrap_or(&units))
        .map_err(|_| "DOCX XML 的 UTF-16 编码无效")?;
    Ok(text.into_bytes())
}
