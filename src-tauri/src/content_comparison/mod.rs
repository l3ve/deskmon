use imara_diff::{Algorithm, Diff, InternedInput};
use serde::Serialize;

pub(crate) mod desktop;
mod differences;
mod import;

#[cfg(test)]
mod tests;

const MAX_BYTES: usize = 1024 * 1024;
const MAX_LINES: usize = 20_000;
const TOO_MANY_BYTES: &str = "最多支持 1 MiB 的 UTF-8 文本";

#[derive(Debug, Serialize)]
pub(super) struct Comparison {
    rows: Vec<Row>,
    differences: Vec<differences::Difference>,
}

#[derive(Debug, Serialize)]
struct Row {
    left: Option<Line>,
    right: Option<Line>,
    changed: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    number: usize,
    text: String,
    ending: &'static str,
    missing_final_newline: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct CompareError {
    side: Option<&'static str>,
    message: &'static str,
}

fn validate_text(text: &str) -> Result<(), &'static str> {
    if text.len() > MAX_BYTES {
        return Err(TOO_MANY_BYTES);
    }
    if text.split_inclusive('\n').take(MAX_LINES + 1).count() > MAX_LINES {
        return Err("最多支持 20,000 行文本");
    }
    Ok(())
}

pub(super) fn compare(left: &str, right: &str) -> Result<Comparison, CompareError> {
    for (side, text) in [("left", left), ("right", right)] {
        validate_text(text).map_err(|message| CompareError {
            side: Some(side),
            message,
        })?;
    }
    if left.is_empty() && right.is_empty() {
        return Err(CompareError {
            side: None,
            message: "请至少输入一侧内容",
        });
    }

    let (mut left, mut right) = (lines(left), lines(right));
    let left_missing = left.last().is_some_and(|line| line.ending.is_empty());
    let right_missing = right.last().is_some_and(|line| line.ending.is_empty());
    if left_missing != right_missing {
        let missing = if left_missing { &mut left } else { &mut right };
        if let Some(line) = missing.last_mut() {
            line.missing_final_newline = true;
        }
    }

    let mut input = InternedInput::default();
    input.update_before(left.iter().map(|line| line.text.as_str()));
    input.update_after(right.iter().map(|line| line.text.as_str()));
    let diff = Diff::compute(Algorithm::Histogram, &input);
    let mut rows = Vec::with_capacity(left.len().max(right.len()));
    let (mut left_start, mut right_start) = (0, 0);
    for hunk in diff.hunks() {
        let left_range = hunk.before.start as usize..hunk.before.end as usize;
        let right_range = hunk.after.start as usize..hunk.after.end as usize;
        append_rows(
            &mut rows,
            &left[left_start..left_range.start],
            &right[right_start..right_range.start],
            false,
        );
        left_start = left_range.end;
        right_start = right_range.end;
        append_rows(&mut rows, &left[left_range], &right[right_range], true);
    }
    append_rows(&mut rows, &left[left_start..], &right[right_start..], false);
    let differences = differences::collect(&rows);
    Ok(Comparison { rows, differences })
}

fn lines(source: &str) -> Vec<Line> {
    source
        .split_inclusive('\n')
        .enumerate()
        .map(|(index, raw)| {
            let (text, ending) = if let Some(text) = raw.strip_suffix("\r\n") {
                (text, "\r\n")
            } else if let Some(text) = raw.strip_suffix('\n') {
                (text, "\n")
            } else {
                (raw, "")
            };
            Line {
                number: index + 1,
                text: text.to_owned(),
                ending,
                missing_final_newline: false,
            }
        })
        .collect()
}

fn append_rows(rows: &mut Vec<Row>, left: &[Line], right: &[Line], changed: bool) {
    for index in 0..left.len().max(right.len()) {
        let left = left.get(index).cloned();
        let right = right.get(index).cloned();
        let changed = changed
            || left.as_ref().is_some_and(|line| line.missing_final_newline)
            || right
                .as_ref()
                .is_some_and(|line| line.missing_final_newline);
        rows.push(Row {
            left,
            right,
            changed,
        });
    }
}
