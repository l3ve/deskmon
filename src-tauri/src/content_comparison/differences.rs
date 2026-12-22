use super::Row;
use imara_diff::{Algorithm, Diff, Hunk, InternedInput};
use serde::Serialize;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Side {
    Left,
    Right,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Difference {
    Text {
        row: usize,
        // UTF-16 offsets match text selection and slicing in the WebView.
        left: [usize; 2],
        right: [usize; 2],
    },
    Lines {
        start: usize,
        end: usize,
    },
    FinalNewline {
        row: usize,
        side: Side,
    },
}

pub(super) fn collect(rows: &[Row]) -> Vec<Difference> {
    let mut differences = Vec::new();
    let mut input = InternedInput::default();
    let mut row_index = 0;
    while let Some(row) = rows.get(row_index) {
        if !row.changed {
            row_index += 1;
            continue;
        }
        if let (Some(left), Some(right)) = (&row.left, &row.right) {
            if left.text != right.text {
                text_changes(
                    row_index,
                    &left.text,
                    &right.text,
                    &mut input,
                    &mut differences,
                );
            }
            append_final_newline(row, row_index, &mut differences);
            row_index += 1;
        } else {
            let extra_left = row.left.is_some();
            let first = row_index;
            while rows.get(row_index).is_some_and(|row| {
                row.left.is_some() == extra_left && row.right.is_some() != extra_left
            }) {
                row_index += 1;
            }
            differences.push(Difference::Lines {
                start: first,
                end: row_index,
            });
            for (index, row) in rows[first..row_index].iter().enumerate() {
                append_final_newline(row, first + index, &mut differences);
            }
        }
    }
    differences
}

fn text_changes<'a>(
    row: usize,
    left: &'a str,
    right: &'a str,
    input: &mut InternedInput<&'a str>,
    output: &mut Vec<Difference>,
) {
    input.clear();
    let mut left_offsets = vec![0];
    let mut right_offsets = vec![0];
    input.update_before(
        left.graphemes(true)
            .inspect(|part| advance(&mut left_offsets, part)),
    );
    input.update_after(
        right
            .graphemes(true)
            .inspect(|part| advance(&mut right_offsets, part)),
    );

    let to_difference = |hunk: Hunk| Difference::Text {
        row,
        left: [
            left_offsets[hunk.before.start as usize],
            left_offsets[hunk.before.end as usize],
        ],
        right: [
            right_offsets[hunk.after.start as usize],
            right_offsets[hunk.after.end as usize],
        ],
    };
    if let Some(hunks) = identical_shared_sequence(input) {
        output.extend(hunks.into_iter().map(to_difference));
    } else {
        output.extend(
            Diff::compute(Algorithm::Myers, input)
                .hunks()
                .map(to_difference),
        );
    }
}

fn identical_shared_sequence(input: &InternedInput<&str>) -> Option<Vec<Hunk>> {
    let (left, right) = (&input.before, &input.after);
    if left.len().max(right.len()) < 512 {
        return None;
    }

    // When all shared tokens occur in the same order, they already form a longest
    // common subsequence. Match them directly to avoid rescanning long runs of repeats.
    let mut occurrences = vec![0u8; input.interner.num_tokens() as usize];
    for token in left {
        occurrences[token.0 as usize] |= 1;
    }
    for token in right {
        occurrences[token.0 as usize] |= 2;
    }
    let left_shared = left
        .iter()
        .enumerate()
        .filter(|(_, token)| occurrences[token.0 as usize] == 3);
    let right_shared = right
        .iter()
        .enumerate()
        .filter(|(_, token)| occurrences[token.0 as usize] == 3);
    if !left_shared
        .clone()
        .map(|(_, token)| token)
        .eq(right_shared.clone().map(|(_, token)| token))
    {
        return None;
    }

    let mut hunks = Vec::new();
    let (mut left_start, mut right_start) = (0, 0);
    let matches = left_shared
        .zip(right_shared)
        .map(|((left, _), (right, _))| (left as u32, right as u32));
    for (left_end, right_end) in
        matches.chain(std::iter::once((left.len() as u32, right.len() as u32)))
    {
        if left_start < left_end || right_start < right_end {
            hunks.push(Hunk {
                before: left_start..left_end,
                after: right_start..right_end,
            });
        }
        left_start = left_end + 1;
        right_start = right_end + 1;
    }
    Some(hunks)
}

fn advance(offsets: &mut Vec<usize>, grapheme: &str) {
    offsets.push(offsets.last().copied().unwrap_or_default() + grapheme.encode_utf16().count());
}

fn append_final_newline(row: &Row, index: usize, differences: &mut Vec<Difference>) {
    for (side, line) in [(Side::Left, &row.left), (Side::Right, &row.right)] {
        if line.as_ref().is_some_and(|line| line.missing_final_newline) {
            differences.push(Difference::FinalNewline { row: index, side });
        }
    }
}
