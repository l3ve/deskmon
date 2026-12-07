use super::{test_fixtures::word_fixture, CollectionRoot, Snapshot};
use serde_json::json;
use std::{fs, io::Cursor};
use tokio_util::sync::CancellationToken;

#[test]
fn collection_reports_missing_ranges_and_keeps_readable_evidence_from_other_files() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("material");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("room.txt"), "RM62 订单可以续住").unwrap();
    fs::write(root.join("old.doc"), b"legacy Word format").unwrap();
    fs::write(root.join("bad.pdf"), b"corrupted PDF").unwrap();
    fs::write(
        root.join("mixed.pdf"),
        include_bytes!("../fixtures/collection-text-and-image.pdf"),
    )
    .unwrap();
    fs::write(
        root.join("encrypted.pdf"),
        include_bytes!("../fixtures/collection-encrypted.pdf"),
    )
    .unwrap();
    let mut compound = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    compound.create_stream("EncryptionInfo").unwrap();
    compound.create_stream("EncryptedPackage").unwrap();
    fs::write(root.join("locked.docx"), compound.into_inner().into_inner()).unwrap();
    let interrupted_word = word_fixture(
        r#"<w:p><w:r><w:t>可用的 SK26 段落</w:t></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>RC22 可用的单元格</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>INCOMPLETE"#,
    );
    fs::write(root.join("partial.docx"), interrupted_word).unwrap();
    let index = Snapshot::build(
        CollectionRoot::select(&root).unwrap(),
        &workspace.path().join("app-data"),
        &CancellationToken::new(),
    )
    .unwrap();

    let status = serde_json::to_value(index.files()).unwrap();
    assert_eq!(status["readableCount"], 3);
    let issues = status["issues"].as_array().unwrap();
    let kind = |path: &str| {
        issues
            .iter()
            .find(|issue| issue["relativePath"] == path)
            .unwrap()
    };
    for (file, expected_kind, reason) in [
        ("mixed.pdf", "partial", "第 1 页无可提取文字层"),
        ("encrypted.pdf", "failed", "PDF 已加密"),
        ("locked.docx", "failed", "DOCX 已加密"),
        ("old.doc", "failed", "暂不支持旧版 Word"),
        ("bad.pdf", "failed", "PDF 解析失败"),
        ("partial.docx", "partial", "表 1 / 行 1 / 单元格 2"),
    ] {
        let issue = kind(file);
        assert_eq!(issue["kind"], json!(expected_kind));
        assert!(
            issue["reason"].as_str().unwrap().contains(reason),
            "{issue}"
        );
    }
    let evidence = index
        .search(
            &[
                "RM62".into(),
                "FL26".into(),
                "SK26 RC22".into(),
                "INCOMPLETE".into(),
            ],
            6,
        )
        .unwrap();
    assert_eq!(evidence.len(), 4);
    assert!(evidence
        .iter()
        .any(|hit| hit.excerpt == "RC22 可用的单元格"));
    assert!(evidence
        .iter()
        .all(|hit| !hit.excerpt.contains("INCOMPLETE")));
}
