use super::{
    compare,
    differences::{Difference, Side},
    import::read_text,
    MAX_BYTES, MAX_LINES,
};

#[test]
fn reports_each_replacement_on_the_same_line_as_a_separate_difference() {
    let result = compare("timeout=500, retries=2", "timeout=800, retries=4").unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(
        result.differences,
        [
            Difference::Text {
                row: 0,
                left: [8, 9],
                right: [8, 9]
            },
            Difference::Text {
                row: 0,
                left: [21, 22],
                right: [21, 22]
            },
        ]
    );
}

#[test]
fn keeps_compound_characters_whole_and_counts_tabs_and_final_newlines_separately() {
    let result = compare("猫🙂 a\u{301} 👩🏽‍💻\t\n", "狗🙂 a\u{308} 👨🏻‍💻").unwrap();
    assert_eq!(
        result.differences,
        [
            Difference::Text {
                row: 0,
                left: [0, 1],
                right: [0, 1]
            },
            Difference::Text {
                row: 0,
                left: [4, 6],
                right: [4, 6]
            },
            Difference::Text {
                row: 0,
                left: [7, 15],
                right: [7, 14]
            },
            Difference::FinalNewline {
                row: 0,
                side: Side::Right
            },
        ]
    );
}

#[test]
fn counts_contiguous_unpaired_lines_as_one_difference() {
    let result = compare("prefix\nline 1\nline 2\nsuffix\n", "prefix\nsuffix\n").unwrap();
    assert_eq!(result.differences, [Difference::Lines { start: 1, end: 3 }]);
}

#[test]
fn retains_every_difference_in_a_dense_line_at_the_byte_limit() {
    let count = MAX_BYTES / 2;
    let result = compare(&"aX".repeat(count), &"aY".repeat(count)).unwrap();
    assert_eq!(result.differences.len(), count);
    let last = [MAX_BYTES - 1, MAX_BYTES];
    assert_eq!(
        result.differences.last(),
        Some(&Difference::Text {
            row: 0,
            left: last,
            right: last
        })
    );
}

#[test]
fn compares_whitespace_and_aligns_original_line_numbers() {
    let result = compare("first\r\nold\r\nremove me\r\nlast\r\n", "first\nnew \nlast").unwrap();
    let rows: Vec<_> = result
        .rows
        .iter()
        .map(|row| {
            (
                row.left
                    .as_ref()
                    .map(|line| (line.number, line.text.as_str())),
                row.right
                    .as_ref()
                    .map(|line| (line.number, line.text.as_str())),
                row.changed,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (Some((1, "first")), Some((1, "first")), false),
            (Some((2, "old")), Some((2, "new ")), true),
            (Some((3, "remove me")), None, true),
            (Some((4, "last")), Some((3, "last")), true),
        ],
    );
    assert!(result.rows[3].right.as_ref().unwrap().missing_final_newline);
    assert_eq!(result.rows[0].left.as_ref().unwrap().ending, "\r\n");
}

#[test]
fn accepts_empty_side_and_treats_only_crlf_and_lf_as_equivalent() {
    let equal = compare("same\r\n\r\n", "same\n\n").unwrap();
    assert_eq!(equal.rows.len(), 2);
    assert!(equal.rows.iter().all(|row| !row.changed));

    let added = compare("", "\n\t ").unwrap();
    assert_eq!(added.rows.len(), 2);
    assert!(added
        .rows
        .iter()
        .all(|row| row.changed && row.left.is_none()));
    assert_eq!(added.rows[1].right.as_ref().unwrap().text, "\t ");
    assert_eq!(compare("", "").unwrap_err().message, "请至少输入一侧内容");
}

#[test]
fn accepts_both_exact_limits_and_reconstructs_high_difference_inputs() {
    let part = (0..MAX_LINES - 1)
        .map(|index| format!("left {index}\n"))
        .collect::<String>();
    let remaining = MAX_BYTES - part.len();
    let left = part + &" ".repeat(remaining);
    let right = (0..MAX_LINES)
        .map(|index| format!("right {index}\n"))
        .collect::<String>();
    let result = compare(&left, &right).unwrap();
    assert_eq!(result.rows.len(), MAX_LINES);
    assert!(result.rows.iter().all(|row| row.changed));
    for (expected, left_side) in [(left.as_str(), true), (right.as_str(), false)] {
        let reconstructed = result
            .rows
            .iter()
            .filter_map(|row| {
                if left_side {
                    row.left.as_ref()
                } else {
                    row.right.as_ref()
                }
            })
            .flat_map(|line| [line.text.as_str(), line.ending])
            .collect::<String>();
        assert_eq!(reconstructed, expected);
    }
    assert_eq!(
        compare(&(left + " "), &right).unwrap_err().side,
        Some("left")
    );
    assert_eq!(
        compare("same", &(right + "next")).unwrap_err().side,
        Some("right")
    );
}

#[test]
fn reads_utf8_without_extension_and_rejects_unsupported_or_oversized_imports() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes");
    let original = "首行\r\n\t内容  ";
    std::fs::write(&file, original).unwrap();
    assert_eq!(read_text(&file).unwrap(), original);
    assert!(read_text(dir.path()).is_err());
    assert!(read_text(&dir.path().join("missing")).is_err());
    for bytes in [b"%PDF-1.5\nexample".as_slice(), b"\xff\xfe", b"\0binary"] {
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(read_text(&file).unwrap_err(), "仅支持 UTF-8 文本文件");
    }
    std::fs::write(&file, "\n".repeat(MAX_LINES + 1)).unwrap();
    assert_eq!(read_text(&file).unwrap_err(), "最多支持 20,000 行文本");
    std::fs::write(&file, "a".repeat(MAX_BYTES + 1)).unwrap();
    assert_eq!(
        read_text(&file).unwrap_err(),
        "最多支持 1 MiB 的 UTF-8 文本"
    );
}
