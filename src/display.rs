use arrow::array::{Array, BooleanArray, Float64Array, Int64Array, StringArray};
use arrow::datatypes::DataType;
use arrow::record_batch::RecordBatch;
use unicode_width::UnicodeWidthStr;

/// 端末へ出す文字列から制御文字(C0・DEL・C1。ESC・改行・タブ・CR を含む)を除き、
/// `\x1b` / `\u{85}` / `\n` 形式の可視表記にする。表の 1 セルを 1 行に保つため
/// 改行・タブも例外にしない。バックスラッシュ自体は変換しない。
pub fn escape_control(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x80 && c.is_control() => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Maximum display columns of one cell (or header). Longer text is cut and ends with `…`.
pub const MAX_CELL_WIDTH: usize = 256;

/// Cut `s` to at most `MAX_CELL_WIDTH` display columns, marking the cut with `…`.
fn truncate_cell(s: String) -> String {
    // Every char is at least 0 columns wide, so short byte length is not a proof; check width.
    if s.len() <= MAX_CELL_WIDTH || s.width() <= MAX_CELL_WIDTH {
        return s;
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > MAX_CELL_WIDTH - 1 {
            break;
        }
        w += cw;
        out.push(c);
    }
    out.push('…');
    out
}

/// Pretty-print batches as one aligned ASCII table on stdout.
pub fn print_batch(batches: &[RecordBatch]) {
    print!("{}", format_batch(batches));
}

/// Render all batches as a single table: one header, widths decided over every row.
/// Returns an empty string when there are no batches (no schema to print).
/// Widths are terminal display columns (`UnicodeWidthStr::width`): full-width
/// characters count 2, combining marks 0.
pub fn format_batch(batches: &[RecordBatch]) -> String {
    let Some(first) = batches.first() else {
        return String::new();
    };
    let schema = first.schema();
    let n_cols = first.num_columns();
    let names: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| truncate_cell(escape_control(f.name())))
        .collect();

    // Stringify every cell, column-major, across all batches.
    let mut col_data: Vec<Vec<String>> = vec![Vec::new(); n_cols];
    for batch in batches {
        for (i, values) in col_data.iter_mut().enumerate() {
            let arr = batch.column(i);
            let dt = schema.field(i).data_type();
            values.extend((0..batch.num_rows()).map(|row| format_value(arr.as_ref(), row, dt)));
        }
    }

    let col_widths: Vec<usize> = (0..n_cols)
        .map(|i| {
            let max_val = col_data[i].iter().map(|s| s.width()).max().unwrap_or(0);
            names[i].width().max(max_val)
        })
        .collect();

    let pad_line = |cells: &mut dyn Iterator<Item = &str>| -> String {
        cells
            .zip(&col_widths)
            .map(|(c, &w)| format!("{c}{}", " ".repeat(w.saturating_sub(c.width()))))
            .collect::<Vec<_>>()
            .join(" | ")
    };

    let mut out = String::new();
    out.push_str(&pad_line(&mut names.iter().map(|n| n.as_str())));
    out.push('\n');
    out.push_str(
        &col_widths
            .iter()
            .map(|&w| "-".repeat(w))
            .collect::<Vec<_>>()
            .join("-+-"),
    );
    out.push('\n');
    let n_rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    for row in 0..n_rows {
        out.push_str(&pad_line(&mut col_data.iter().map(|c| c[row].as_str())));
        out.push('\n');
    }
    out
}

fn format_value(arr: &dyn Array, row: usize, dt: &DataType) -> String {
    if arr.is_null(row) {
        return "NULL".to_string();
    }
    match dt {
        DataType::Int64 => {
            let a = arr.as_any().downcast_ref::<Int64Array>().unwrap();
            a.value(row).to_string()
        }
        DataType::Float64 => {
            let a = arr.as_any().downcast_ref::<Float64Array>().unwrap();
            let v = a.value(row);
            let s = format!("{v:.4}");
            // A nonzero value that rounds to 0.0000 would look like zero: show it in
            // scientific notation (e.g. `1e-5`) instead.
            if v.is_finite() && v != 0.0 && !s.bytes().any(|b| (b'1'..=b'9').contains(&b)) {
                format!("{v:e}")
            } else {
                s
            }
        }
        DataType::Boolean => {
            let a = arr.as_any().downcast_ref::<BooleanArray>().unwrap();
            a.value(row).to_string()
        }
        DataType::Utf8 => {
            let a = arr.as_any().downcast_ref::<StringArray>().unwrap();
            truncate_cell(escape_control(a.value(row)))
        }
        _ => format!("<{:?}>", dt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{ArrayRef, BinaryArray};
    use arrow::datatypes::{Field, Schema};
    use std::sync::Arc;

    fn int_batch(vals: Vec<i64>) -> RecordBatch {
        let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true)]));
        RecordBatch::try_new(schema, vec![Arc::new(Int64Array::from(vals)) as ArrayRef]).unwrap()
    }

    #[test]
    fn header_printed_once_for_1025_rows_in_two_batches() {
        let b1 = int_batch((0..1024).collect());
        let b2 = int_batch(vec![99999]);
        let out = format_batch(&[b1, b2]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2 + 1025);
        assert_eq!(out.matches("id").count(), 1);
        assert_eq!(out.matches("---").count(), 1);
    }

    #[test]
    fn widths_decided_across_batches() {
        let out = format_batch(&[int_batch(vec![1]), int_batch(vec![123456])]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "id    ");
        assert_eq!(lines[1], "------");
        assert_eq!(lines[2], "1     ");
        assert_eq!(lines[3], "123456");
    }

    #[test]
    fn null_float_bool_utf8_and_unsupported() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("f", DataType::Float64, true),
            Field::new("b", DataType::Boolean, true),
            Field::new("s", DataType::Utf8, true),
            Field::new("x", DataType::Binary, true),
        ]));
        let cols: Vec<ArrayRef> = vec![
            Arc::new(Float64Array::from(vec![Some(1.23456789), None])),
            Arc::new(BooleanArray::from(vec![Some(true), None])),
            Arc::new(StringArray::from(vec![Some("a"), None])),
            Arc::new(BinaryArray::from_vec(vec![b"z", b"y"])),
        ];
        let out = format_batch(&[RecordBatch::try_new(schema, cols).unwrap()]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[2], "1.2346 | true | a    | <Binary>");
        assert_eq!(lines[3], "NULL   | NULL | NULL | <Binary>");
    }

    #[test]
    fn small_nonzero_floats_are_not_shown_as_zero() {
        let schema = Arc::new(Schema::new(vec![Field::new("f", DataType::Float64, true)]));
        let col: ArrayRef = Arc::new(Float64Array::from(vec![
            0.00001, -0.00001, 1.5, 10.0, 0.0, 0.0001,
        ]));
        let out = format_batch(&[RecordBatch::try_new(schema, vec![col]).unwrap()]);
        let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
        assert_eq!(lines[2], "1e-5");
        assert_eq!(lines[3], "-1e-5");
        assert_eq!(lines[4], "1.5000");
        assert_eq!(lines[5], "10.0000");
        assert_eq!(lines[6], "0.0000");
        assert_eq!(lines[7], "0.0001");
    }

    #[test]
    fn zero_row_batch_prints_header_only() {
        let out = format_batch(&[int_batch(vec![])]);
        assert_eq!(out, "id\n--\n");
    }

    #[test]
    fn no_batches_is_empty() {
        assert_eq!(format_batch(&[]), "");
    }

    fn str_batch(name: &str, vals: Vec<Option<&str>>) -> RecordBatch {
        let schema = Arc::new(Schema::new(vec![Field::new(name, DataType::Utf8, true)]));
        let col: ArrayRef = Arc::new(StringArray::from(vals));
        RecordBatch::try_new(schema, vec![col]).unwrap()
    }

    #[test]
    fn fullwidth_counts_two_columns_each() {
        let out = format_batch(&[str_batch("s", vec![Some("日本")])]);
        let lines: Vec<&str> = out.lines().collect();
        // "日本" is 4 display columns (6 bytes, 2 chars).
        assert_eq!(lines[0], "s   ");
        assert_eq!(lines[1], "----");
        assert_eq!(lines[2], "日本");
    }

    #[test]
    fn mixed_fullwidth_and_ascii_rows_align() {
        let out = format_batch(&[str_batch("name", vec![Some("日本語"), Some("abc"), None])]);
        let lines: Vec<&str> = out.lines().collect();
        // widest cell "日本語" = 6 columns.
        assert_eq!(lines[0], "name  ");
        assert_eq!(lines[1], "------");
        assert_eq!(lines[2], "日本語");
        assert_eq!(lines[3], "abc   ");
        assert_eq!(lines[4], "NULL  ");
    }

    #[test]
    fn fullwidth_header_and_multiple_columns_align() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("名前", DataType::Utf8, true),
            Field::new("n", DataType::Int64, true),
        ]));
        let cols: Vec<ArrayRef> = vec![
            Arc::new(StringArray::from(vec!["a", "東京都"])),
            Arc::new(Int64Array::from(vec![1, 2])),
        ];
        let out = format_batch(&[RecordBatch::try_new(schema, cols).unwrap()]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "名前   | n");
        assert_eq!(lines[1], "-------+--");
        assert_eq!(lines[2], "a      | 1");
        assert_eq!(lines[3], "東京都 | 2");
    }

    #[test]
    fn fullwidth_widths_decided_across_batches() {
        let out = format_batch(&[
            str_batch("s", vec![Some("a")]),
            str_batch("s", vec![Some("日本")]),
        ]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[1], "----");
        assert_eq!(lines[2], "a   ");
        assert_eq!(lines[3], "日本");
    }

    #[test]
    fn combining_mark_is_zero_width_and_emoji_is_two() {
        // "e" + U+0301 (combining acute) renders in 1 column; "😀" in 2.
        let out = format_batch(&[str_batch(
            "s",
            vec![Some("e\u{301}"), Some("😀"), Some("ab")],
        )]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[1], "--");
        assert_eq!(lines[2], "e\u{301} ");
        assert_eq!(lines[3], "😀");
        assert_eq!(lines[4], "ab");
    }

    fn utf8_batch(name: &str, val: &str) -> RecordBatch {
        let schema = Arc::new(Schema::new(vec![Field::new(name, DataType::Utf8, true)]));
        RecordBatch::try_new(
            schema,
            vec![Arc::new(StringArray::from(vec![val])) as ArrayRef],
        )
        .unwrap()
    }

    #[test]
    fn escape_control_covers_c0_del_c1() {
        assert_eq!(escape_control("a\x1bb"), "a\\x1bb");
        assert_eq!(escape_control("\x07\x00\x7f"), "\\x07\\x00\\x7f");
        assert_eq!(escape_control("\n\r\t"), "\\n\\r\\t");
        assert_eq!(escape_control("\u{85}\u{9b}"), "\\u{85}\\u{9b}");
        assert_eq!(escape_control("日本語 ok\\"), "日本語 ok\\");
    }

    #[test]
    fn cells_and_headers_with_escape_sequences_are_neutralized() {
        let out = format_batch(&[utf8_batch("h\x1b[2J", "\x1b]0;pwned\x07\x1b[31mRED")]);
        assert!(!out.contains('\x1b') && !out.contains('\x07'), "{out:?}");
        assert!(out.contains("\\x1b]0;pwned\\x07\\x1b[31mRED"), "{out:?}");
        assert!(out.contains("h\\x1b[2J"), "{out:?}");
    }

    #[test]
    fn long_cell_is_truncated_with_ellipsis_and_output_stays_small() {
        let long = "x".repeat(1 << 20);
        let rows: Vec<Option<&str>> = std::iter::once(Some(long.as_str()))
            .chain(std::iter::repeat_n(Some("a"), 299))
            .collect();
        let out = format_batch(&[str_batch("s", rows)]);
        assert!(out.len() < 200_000, "len={}", out.len());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 302);
        assert_eq!(lines[2], format!("{}…", "x".repeat(MAX_CELL_WIDTH - 1)));
        assert!(lines.iter().all(|l| l.width() <= MAX_CELL_WIDTH));
    }

    #[test]
    fn cell_at_exact_limit_is_not_truncated() {
        let s = "y".repeat(MAX_CELL_WIDTH);
        let out = format_batch(&[utf8_batch("s", &s)]);
        assert_eq!(out.lines().nth(2).unwrap(), s);
    }

    #[test]
    fn fullwidth_truncation_never_exceeds_limit() {
        let s = "日".repeat(1000);
        let out = format_batch(&[utf8_batch("s", &s)]);
        let line = out.lines().nth(2).unwrap().trim_end();
        assert!(line.ends_with('…'));
        assert!(line.width() <= MAX_CELL_WIDTH);
        // 127 full-width chars (254 cols) + "…" (1 col); a 128th would exceed 255.
        assert_eq!(line.chars().count(), 128);
    }

    #[test]
    fn newline_in_cell_keeps_one_line_per_row() {
        let out = format_batch(&[utf8_batch("s", "a\nb\tc")]);
        assert_eq!(out.lines().count(), 3, "{out:?}");
        assert!(out.contains("a\\nb\\tc"), "{out:?}");
    }
}
