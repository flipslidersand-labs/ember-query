use anyhow::Result;
use arrow::record_batch::RecordBatch;
use std::path::Path;

fn run_query(csv_path: &str, sql: &str) -> Result<Vec<RecordBatch>> {
    // Reuse the same pipeline as main.rs
    let schema = ember_query::catalog::infer_schema(Path::new(csv_path))?;
    let stmt = ember_query::sql::parse(sql)?;
    let cat = std::collections::HashMap::new();
    let plan = ember_query::planner::build(&stmt, csv_path, schema, &cat)?;
    let mut exec = ember_query::executor::build_executor(plan)?;

    let mut batches = Vec::new();
    while let Some(batch) = exec.next()? {
        batches.push(batch);
    }
    Ok(batches)
}

fn sample_csv() -> String {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    format!("{}/tests/fixtures/sample.csv", manifest)
}

#[test]
fn test_select_star_where_price_limit() -> Result<()> {
    let path = sample_csv();
    let batches = run_query(&path, "SELECT * FROM data WHERE price > 1000 LIMIT 3")?;

    let total_rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(total_rows, 3, "expected 3 rows, got {}", total_rows);
    Ok(())
}

#[test]
fn test_select_columns_where_in_stock() -> Result<()> {
    let path = sample_csv();
    let batches = run_query(&path, "SELECT name, price FROM data WHERE in_stock = true")?;

    let total_rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(
        total_rows, 3,
        "expected 3 rows (Apple, Banana, Date), got {}",
        total_rows
    );
    Ok(())
}

#[test]
fn test_count_star() -> Result<()> {
    let path = sample_csv();
    let batches = run_query(&path, "SELECT COUNT(*) FROM data")?;

    let total_rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(total_rows, 1, "COUNT(*) should produce 1 row");

    // The count value should be 5
    let batch = &batches[0];
    let col = batch.column(0);
    let count_arr = col
        .as_any()
        .downcast_ref::<arrow::array::Int64Array>()
        .expect("COUNT(*) should produce Int64Array");
    assert_eq!(count_arr.value(0), 5, "COUNT(*) should be 5");
    Ok(())
}

fn types_of(sql: &str) -> Result<Vec<arrow::datatypes::DataType>> {
    let batches = run_query(&sample_csv(), sql)?;
    Ok(batches[0]
        .schema()
        .fields()
        .iter()
        .map(|f| f.data_type().clone())
        .collect())
}

#[test]
fn test_project_arithmetic_expr_is_int64() -> Result<()> {
    use arrow::array::Int64Array;
    let batches = run_query(&sample_csv(), "SELECT price * 2 FROM data")?;
    let col = batches[0].column(0);
    let arr = col.as_any().downcast_ref::<Int64Array>().expect("Int64");
    assert_eq!(arr.value(0), 3000);
    Ok(())
}

#[test]
fn test_float_division_by_zero_is_error() {
    let err = run_query(&sample_csv(), "SELECT price / 0.0 FROM data").unwrap_err();
    assert!(
        err.to_string().to_lowercase().contains("divide by zero"),
        "{err}"
    );
}

#[test]
fn test_project_comparison_expr_is_boolean() -> Result<()> {
    use arrow::datatypes::DataType;
    assert_eq!(types_of("SELECT price > 1 FROM data")?, [DataType::Boolean]);
    Ok(())
}

#[test]
fn test_project_null_literal_is_int64() -> Result<()> {
    use arrow::datatypes::DataType;
    assert_eq!(types_of("SELECT NULL FROM data")?, [DataType::Int64]);
    Ok(())
}

#[test]
fn test_where_or_null_keeps_true_rows() -> Result<()> {
    // in_stock = true の3行は TRUE OR NULL = TRUE で残り、false 行は NULL で落ちる
    let batches = run_query(
        &sample_csv(),
        "SELECT name FROM data WHERE in_stock OR NULL",
    )?;
    let rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(rows, 3);
    Ok(())
}

#[test]
fn test_where_null_predicates_return_no_rows() -> Result<()> {
    for pred in ["NULL", "NOT NULL", "NULL AND TRUE"] {
        let sql = format!("SELECT name FROM data WHERE {pred}");
        let batches = run_query(&sample_csv(), &sql)?;
        let rows: usize = batches.iter().map(|b| b.num_rows()).sum();
        assert_eq!(rows, 0, "{pred}");
    }
    Ok(())
}

#[test]
fn test_where_non_null_non_boolean_still_errors() {
    assert!(run_query(&sample_csv(), "SELECT name FROM data WHERE 1").is_err());
}

#[test]
fn test_project_not_null_is_boolean_null() -> Result<()> {
    use arrow::datatypes::DataType;
    let batches = run_query(&sample_csv(), "SELECT NOT NULL FROM data")?;
    assert_eq!(batches[0].column(0).data_type(), &DataType::Boolean);
    assert_eq!(batches[0].column(0).null_count(), batches[0].num_rows());
    Ok(())
}

#[test]
fn test_project_neg_keeps_input_type() -> Result<()> {
    use arrow::datatypes::DataType;
    assert_eq!(types_of("SELECT -price FROM data")?, [DataType::Int64]);
    Ok(())
}

#[test]
fn test_project_duplicate_columns() -> Result<()> {
    let batches = run_query(&sample_csv(), "SELECT price, price FROM data")?;
    assert_eq!(batches[0].num_columns(), 2);
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 5: JOIN / ORDER BY / GROUP BY end-to-end (parse -> plan -> execute)
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> String {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    format!("{}/tests/fixtures/{}", manifest, name)
}

/// Like `run_query`, but resolves JOIN tables through the catalog
/// (`<table>.csv` under tests/fixtures), mirroring main.rs.
fn run_query_with_catalog(csv_path: &str, sql: &str) -> Result<Vec<RecordBatch>> {
    let schema = ember_query::catalog::infer_schema(Path::new(csv_path))?;
    let stmt = ember_query::sql::parse(sql)?;
    let mut cat = std::collections::HashMap::new();
    for join in &stmt.joins {
        let join_path = fixture(&format!("{}.csv", join.table));
        if let Ok(s) = ember_query::catalog::infer_schema(Path::new(&join_path)) {
            cat.insert(join.table.clone(), (join_path, s));
        }
    }
    let plan = ember_query::planner::build(&stmt, csv_path, schema, &cat)?;
    let mut exec = ember_query::executor::build_executor(plan)?;
    let mut batches = Vec::new();
    while let Some(batch) = exec.next()? {
        batches.push(batch);
    }
    Ok(batches)
}

/// Flatten batches into rows of stringified cells.
fn rows_of(batches: &[RecordBatch]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for b in batches {
        for r in 0..b.num_rows() {
            rows.push(
                (0..b.num_columns())
                    .map(|c| arrow::util::display::array_value_to_string(b.column(c), r).unwrap())
                    .collect(),
            );
        }
    }
    rows
}

fn strs(rows: &[&[&str]]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.iter().map(|s| s.to_string()).collect())
        .collect()
}

#[test]
fn test_inner_join_on_catalog_table() -> Result<()> {
    let batches = run_query_with_catalog(
        &sample_csv(),
        "SELECT * FROM data JOIN orders ON id = item_id",
    )?;
    // Row order of a JOIN is unspecified in SQL, so compare sorted by order_id.
    // (ORDER BY after JOIN ... ON cannot be parsed: "OR" matches the prefix of
    // "ORDER"; see PR description.)
    let mut rows = rows_of(&batches);
    rows.sort_by_key(|r| r[4].parse::<i64>().unwrap());
    // Elderberry (id 5) and order 105 (item 9) have no match and are dropped.
    assert_eq!(
        rows,
        strs(&[
            &["1", "Apple", "1500", "true", "101", "1", "3", "east"],
            &["2", "Banana", "200", "true", "102", "2", "5", "west"],
            &["1", "Apple", "1500", "true", "103", "1", "2", "west"],
            &["4", "Date", "800", "true", "104", "4", "7", "east"],
            &["3", "Cherry", "3500", "false", "106", "3", "4", "west"],
        ])
    );
    Ok(())
}

#[test]
fn test_order_by_desc_limit() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT order_id, qty FROM orders ORDER BY qty DESC LIMIT 3",
    )?;
    assert_eq!(
        rows_of(&batches),
        strs(&[&["104", "7"], &["102", "5"], &["106", "4"]])
    );
    Ok(())
}

#[test]
fn test_order_by_column_not_in_select() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT order_id FROM orders ORDER BY qty DESC LIMIT 3",
    )?;
    // Same ordering as test_order_by_desc_limit, but qty is not selected.
    assert_eq!(batches[0].num_columns(), 1);
    assert_eq!(rows_of(&batches), strs(&[&["104"], &["102"], &["106"]]));
    Ok(())
}

#[test]
fn test_group_by_sum_order_by_key() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT region, SUM(qty) FROM orders GROUP BY region ORDER BY region",
    )?;
    // east: 3+7+2 = 12, west: 5+2+4 = 11
    // SUM(Int64) stays Int64, so the rendered values are exact integers.
    assert_eq!(rows_of(&batches), strs(&[&["east", "12"], &["west", "11"]]));
    Ok(())
}

#[test]
fn test_error_unknown_column() {
    let res = run_query(&fixture("orders.csv"), "SELECT nope FROM orders");
    assert!(res.is_err(), "unknown column must be an error");
}

#[test]
fn test_error_unknown_join_table() {
    let res = run_query_with_catalog(
        &fixture("orders.csv"),
        "SELECT * FROM orders JOIN missing ON order_id = id",
    );
    let err = res.expect_err("unknown JOIN table must be an error");
    assert!(
        err.to_string().contains("missing"),
        "error should name the table, got: {}",
        err
    );
}

#[test]
fn test_error_unknown_from_table() {
    let res = run_query(&fixture("missing.csv"), "SELECT * FROM missing");
    assert!(res.is_err(), "unknown table file must be an error");
}

// ---------------------------------------------------------------------------
// Unary minus (#71)
// ---------------------------------------------------------------------------

#[test]
fn test_unary_minus_negates_column() -> Result<()> {
    let b = run_query(&fixture("orders.csv"), "SELECT -qty FROM orders")?;
    assert_eq!(rows_of(&b)[..3], strs(&[&["-3"], &["-5"], &["-2"]])[..]);
    Ok(())
}

#[test]
fn test_unary_minus_in_where() -> Result<()> {
    // 修正前は -qty が qty として評価され、全行が落ちる(0 件)
    let b = run_query(
        &fixture("orders.csv"),
        "SELECT order_id FROM orders WHERE -qty < 0",
    )?;
    let all = run_query(&fixture("orders.csv"), "SELECT order_id FROM orders")?;
    assert_eq!(rows_of(&b), rows_of(&all));
    let none = run_query(
        &fixture("orders.csv"),
        "SELECT order_id FROM orders WHERE -qty > 0",
    )?;
    assert!(rows_of(&none).is_empty());
    Ok(())
}

#[test]
fn test_unary_minus_double_and_binary() -> Result<()> {
    let b = run_query(
        &fixture("orders.csv"),
        "SELECT - -qty, qty - -1, qty - 1 FROM orders",
    )?;
    assert_eq!(rows_of(&b)[0], ["3", "4", "2"]);
    Ok(())
}

#[test]
fn test_unary_minus_i64_min_overflows_via_sql() {
    let res = run_query(&fixture("minint.csv"), "SELECT -v FROM minint");
    let err = res.expect_err("-i64::MIN must overflow").to_string();
    assert!(err.contains("integer overflow"), "got: {err}");
}

// 負リテラル: master では -1 が 1 と評価されていた(#71 と同根)。
// orders.csv の qty は 2 以上なので `qty > -1` 単独では master と差が出ない。
// 差が出る `qty - -1 = 4`(master は qty - 1 = 4 で qty=5 の行)を境界に使う。
#[test]
fn test_negative_literal_keeps_sign_in_where() -> Result<()> {
    let b = run_query(
        &fixture("orders.csv"),
        "SELECT order_id FROM orders WHERE qty - -1 = 4",
    )?;
    assert_eq!(rows_of(&b)[0], ["101"]); // qty=3
    let all = rows_of(&run_query(
        &fixture("orders.csv"),
        "SELECT order_id FROM orders",
    )?);
    let gt = run_query(
        &fixture("orders.csv"),
        "SELECT order_id FROM orders WHERE qty > -1",
    )?;
    assert_eq!(rows_of(&gt), all);
    Ok(())
}

#[test]
fn test_negative_literal_in_projection() -> Result<()> {
    let b = run_query(&fixture("orders.csv"), "SELECT -1, qty - -1 FROM orders")?;
    assert_eq!(rows_of(&b)[0], ["-1", "4"]);
    Ok(())
}

#[test]
fn test_negative_i64_min_literal_parses() -> Result<()> {
    let b = run_query(
        &fixture("orders.csv"),
        "SELECT -9223372036854775808 FROM orders",
    )?;
    assert_eq!(rows_of(&b)[0], ["-9223372036854775808"]);
    Ok(())
}

// 100 段の単項マイナスが評価まで届く(パースだけでなく結果が正しい)。
// 偶数段なので qty のまま、奇数段なら符号反転。
// 注: `- -qty` のような偶数段は master でも qty として通るため、検出力は
// 奇数段(test_unary_minus_negates_column / 下の 101 段)側にある。
#[test]
fn test_deep_unary_minus_evaluates() -> Result<()> {
    let even = format!("SELECT {}qty FROM orders", "- ".repeat(100));
    let odd = format!("SELECT {}qty FROM orders", "- ".repeat(101));
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &even)?)[0],
        ["3"]
    );
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &odd)?)[0],
        ["-3"]
    );
    Ok(())
}

// ── #41: aggregate queries honour the SELECT list ────────────────────────────

#[test]
fn test_agg_select_order_follows_select_list() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT SUM(qty), region FROM orders GROUP BY region ORDER BY region",
    )?;
    // Aggregate emits (region, sum); the SELECT list asks for (sum, region).
    assert_eq!(rows_of(&batches), strs(&[&["12", "east"], &["11", "west"]]));
    Ok(())
}

#[test]
fn test_agg_non_grouped_column_is_error() {
    let res = run_query(
        &fixture("orders.csv"),
        "SELECT region, COUNT(*) FROM orders",
    );
    let err = res.expect_err("non-grouped column must be an error");
    assert!(
        err.to_string().contains("must appear in the GROUP BY"),
        "{err}"
    );
}

#[test]
fn test_agg_compound_expression_is_unsupported_error() {
    let res = run_query(&fixture("orders.csv"), "SELECT SUM(qty) + 1 FROM orders");
    let err = res.expect_err("aggregate inside an expression must be an error");
    assert!(err.to_string().contains("not supported"), "{err}");
}

#[test]
fn test_agg_order_by_unselected_group_column_still_works() -> Result<()> {
    // Excluding order 105 makes the groups differ in size (east 2, west 3),
    // so ASC and DESC give different results.
    let sql = |dir: &str| {
        format!(
            "SELECT COUNT(*) FROM orders WHERE order_id != 105 GROUP BY region ORDER BY region {dir}"
        )
    };
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &sql("DESC"))?),
        strs(&[&["3"], &["2"]])
    );
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &sql("ASC"))?),
        strs(&[&["2"], &["3"]])
    );
    Ok(())
}

#[test]
fn test_agg_alias_colliding_with_group_column_is_error() {
    let res = run_query(
        &fixture("orders.csv"),
        "SELECT COUNT(*) AS region, region FROM orders GROUP BY region",
    );
    let err = res.expect_err("duplicate aggregate output name must be an error");
    assert!(err.to_string().contains("duplicate"), "{err}");
}

// #231: an alias equal to an internal/auto name or to an unselected input
// column is not a collision.
#[test]
fn test_agg_alias_equal_to_auto_name_is_ok() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT COUNT(*) AS agg_1, SUM(qty) FROM orders",
    )?;
    assert_eq!(batches[0].schema().field(0).name(), "agg_1");
    assert_eq!(batches[0].schema().field(1).name(), "agg_1");
    Ok(())
}

#[test]
fn test_agg_alias_equal_to_unselected_group_column_is_ok() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT COUNT(*) AS region FROM orders GROUP BY orders.region",
    )?;
    assert_eq!(rows_of(&batches), strs(&[&["3"], &["3"]]));
    Ok(())
}

#[test]
fn test_agg_duplicate_alias_is_error() {
    let res = run_query(
        &fixture("orders.csv"),
        "SELECT COUNT(*) AS x, SUM(qty) AS x FROM orders",
    );
    let err = res.expect_err("duplicate alias must be an error");
    assert!(err.to_string().contains("duplicate"), "{err}");
}

// #39: qualified column names (`table.col`) resolve against a single table.

#[test]
fn test_qualified_columns_in_select_and_where() -> Result<()> {
    let all = run_query(
        &fixture("orders.csv"),
        "SELECT orders.order_id FROM orders WHERE orders.qty > 1",
    )?;
    assert_eq!(
        rows_of(&all),
        strs(&[&["101"], &["102"], &["103"], &["104"], &["105"], &["106"]])
    );
    let some = run_query(
        &fixture("orders.csv"),
        "SELECT orders.order_id FROM orders WHERE orders.qty > 3",
    )?;
    assert_eq!(rows_of(&some), strs(&[&["102"], &["104"], &["106"]]));
    Ok(())
}

#[test]
fn test_qualified_group_by_and_aggregate_argument() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT orders.region, SUM(orders.qty) FROM orders GROUP BY orders.region ORDER BY orders.region",
    )?;
    assert_eq!(rows_of(&batches), strs(&[&["east", "12"], &["west", "11"]]));
    Ok(())
}

#[test]
fn test_qualified_and_unqualified_group_columns_match() -> Result<()> {
    let expected = strs(&[&["east", "12"], &["west", "11"]]);
    for sql in [
        "SELECT orders.region, SUM(qty) FROM orders GROUP BY region ORDER BY region",
        "SELECT region, SUM(qty) FROM orders GROUP BY orders.region ORDER BY region",
    ] {
        assert_eq!(
            rows_of(&run_query(&fixture("orders.csv"), sql)?),
            expected,
            "{sql}"
        );
    }
    Ok(())
}

#[test]
fn test_qualified_order_by() -> Result<()> {
    let cases: [(&str, &[&[&str]]); 3] = [
        (
            "SELECT orders.order_id FROM orders ORDER BY orders.qty DESC LIMIT 3",
            &[&["104"], &["102"], &["106"]],
        ),
        (
            "SELECT order_id FROM orders ORDER BY orders.order_id DESC LIMIT 2",
            &[&["106"], &["105"]],
        ),
        (
            "SELECT orders.order_id FROM orders ORDER BY order_id DESC LIMIT 2",
            &[&["106"], &["105"]],
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(
            rows_of(&run_query(&fixture("orders.csv"), sql)?),
            strs(expected),
            "{sql}"
        );
    }
    Ok(())
}

/// After a JOIN whose tables share column names, the right side's columns
/// are renamed `right_<col>`. A qualified `t2.col` resolves to the right
/// table's column by its source-table tag, `t1.col` to the left one (#40).
#[test]
fn test_join_name_collision_qualified_right_column_resolves() -> Result<()> {
    let j = "FROM t1 JOIN t2 ON t1.id = t2.t1_id";
    for (sql, expected) in [
        (
            format!("SELECT t2.id, t2.name {j}"),
            vec![vec!["100", "x"], vec!["300", "y"]],
        ),
        (
            format!("SELECT t1.id, t2.id, t1.name {j}"),
            vec![vec!["1", "100", "a"], vec!["2", "300", "b"]],
        ),
        (
            format!("SELECT * {j} WHERE t2.id = 300"),
            vec![vec!["2", "b", "20", "300", "2", "y"]],
        ),
        (format!("SELECT t1.name {j} WHERE t2.id = 1"), vec![]),
        (
            format!("SELECT t2.name, COUNT(*) {j} GROUP BY t2.name ORDER BY t2.name"),
            vec![vec!["x", "1"], vec!["y", "1"]],
        ),
    ] {
        let rows = rows_of(&run_query_with_catalog(&fixture("t1.csv"), &sql)?);
        assert_eq!(rows, expected, "{sql}");
    }
    Ok(())
}

/// An unqualified name present in both JOIN tables is ambiguous (#40).
#[test]
fn test_join_unqualified_colliding_column_is_ambiguous() {
    for sql in [
        "SELECT id FROM t1 JOIN t2 ON t1.id = t2.t1_id",
        "SELECT t1.v FROM t1 JOIN t2 ON t1.id = t2.t1_id WHERE name = 'x'",
        "SELECT t1.v FROM t1 JOIN t2 ON t1.id = t2.t1_id ORDER BY id",
    ] {
        let res = run_query_with_catalog(&fixture("t1.csv"), sql);
        let err = res.expect_err(sql).to_string();
        assert!(err.contains("ambiguous"), "{sql}: {err}");
    }
}

/// ORDER BY a bare name matching several unaliased SELECT columns is ambiguous
/// even when an expression alias in the list routes through the alias path (#145).
#[test]
fn test_order_by_ambiguous_with_expr_alias_is_error() {
    let sql = "SELECT t1.name, t2.name, 0-t1.v AS q FROM t1 JOIN t2 ON t1.id = t2.t1_id \
               ORDER BY name, q, t1.id";
    let err = run_query_with_catalog(&fixture("t1.csv"), sql)
        .expect_err(sql)
        .to_string();
    assert!(err.contains("ambiguous"), "{err}");
}

/// ORDER BY a name that two SELECT items alias differently is ambiguous, not a
/// silent sort by the first one (#200). Repeating the same expression is fine.
#[test]
fn test_order_by_duplicate_alias_is_ambiguous() -> Result<()> {
    let files = [("d", "a,b\n2,1\n1,2\n3,0\n")];
    for (tag, sql) in [
        ("p", "SELECT a AS x, b AS x FROM d ORDER BY x"),
        ("e", "SELECT a+0 AS x, b+0 AS x FROM d ORDER BY x"),
        ("m", "SELECT a AS x, b+0 AS x FROM d ORDER BY x"),
    ] {
        let err = run_query_in_dir(&format!("dupalias_{tag}"), &files, sql)
            .expect_err(sql)
            .to_string();
        assert!(err.contains("'x' is ambiguous"), "{sql}: {err}");
    }
    let rows = rows_of(&run_query_in_dir(
        "dupalias_same",
        &files,
        "SELECT a AS x, a AS x FROM d ORDER BY x",
    )?);
    assert_eq!(rows, vec![vec!["1", "1"], vec!["2", "2"], vec!["3", "3"]]);
    Ok(())
}

/// Run `sql` over CSVs `<table>.csv` written to a fresh temp dir; the first
/// file is the FROM table, the rest are resolved as JOIN tables.
fn run_query_in_dir(tag: &str, files: &[(&str, &str)], sql: &str) -> Result<Vec<RecordBatch>> {
    let dir = std::env::temp_dir().join(format!("ember_q40_{}_{tag}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    for (name, body) in files {
        std::fs::write(dir.join(format!("{name}.csv")), body)?;
    }
    let path = |t: &str| dir.join(format!("{t}.csv")).to_string_lossy().into_owned();
    let main = path(files[0].0);
    let schema = ember_query::catalog::infer_schema(Path::new(&main))?;
    let stmt = ember_query::sql::parse(sql)?;
    let mut cat = std::collections::HashMap::new();
    for join in &stmt.joins {
        let p = path(&join.table);
        let s = ember_query::catalog::infer_schema(Path::new(&p))?;
        cat.insert(join.table.clone(), (p, s));
    }
    let plan = ember_query::planner::build(&stmt, &main, schema, &cat)?;
    let mut exec = ember_query::executor::build_executor(plan)?;
    let mut batches = Vec::new();
    while let Some(b) = exec.next()? {
        batches.push(b);
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(batches)
}

/// orders/customers both have `id`; ORDER BY the right table's `id` must sort
/// by customers.id, not orders.id (#40).
#[test]
fn test_join_order_by_right_table_same_named_column() -> Result<()> {
    let files = [
        ("orders", "id,customer_id,amount\n1,20,5\n2,10,7\n3,30,9\n"),
        ("customers", "id,name\n10,c10\n20,c20\n30,c30\n"),
    ];
    let j = "FROM orders JOIN customers ON orders.customer_id = customers.id";
    for (tag, sql, expected) in [
        (
            "sel",
            format!("SELECT orders.id, customers.id, customers.name {j} ORDER BY customers.id"),
            vec![
                vec!["2", "10", "c10"],
                vec!["1", "20", "c20"],
                vec!["3", "30", "c30"],
            ],
        ),
        (
            "hidden",
            format!("SELECT orders.amount {j} ORDER BY customers.id DESC"),
            vec![vec!["9"], vec!["5"], vec!["7"]],
        ),
        (
            "star",
            format!("SELECT * {j} ORDER BY customers.id DESC"),
            vec![
                vec!["3", "30", "9", "30", "c30"],
                vec!["1", "20", "5", "20", "c20"],
                vec!["2", "10", "7", "10", "c10"],
            ],
        ),
    ] {
        let rows = rows_of(&run_query_in_dir(tag, &files, &sql)?);
        assert_eq!(rows, expected, "{sql}");
    }
    Ok(())
}

#[test]
fn test_join_qualified_unique_columns_still_resolve() -> Result<()> {
    let batches = run_query_with_catalog(
        &fixture("t1.csv"),
        "SELECT t1.v, t2.t1_id FROM t1 JOIN t2 ON t1.id = t2.t1_id WHERE t1.v > 10",
    )?;
    assert_eq!(rows_of(&batches), strs(&[&["20", "2"]]));
    Ok(())
}

/// A qualified ORDER BY key must not be captured by an output alias of the
/// same bare name, and t2.id must sort differently from t1.id (#91 review).
#[test]
fn test_join_qualified_order_by_not_captured_by_alias() -> Result<()> {
    let files = [
        ("t1", "id,name,v\n1,a,20\n2,b,10\n3,c,30\n"),
        ("t2", "id,t1_id,name\n300,1,x\n100,2,z\n200,3,y\n"),
    ];
    let j = "FROM t1 JOIN t2 ON t1.id = t2.t1_id";
    for (tag, sql, expected) in [
        (
            "alias_v",
            format!("SELECT t2.name AS v {j} ORDER BY t1.v DESC"),
            vec![vec!["y"], vec!["x"], vec!["z"]],
        ),
        (
            "alias_id",
            format!("SELECT t1.v AS id {j} ORDER BY t2.id DESC"),
            vec![vec!["20"], vec!["30"], vec!["10"]],
        ),
        (
            "right_id",
            format!("SELECT t1.name {j} ORDER BY t2.id DESC"),
            vec![vec!["a"], vec!["c"], vec!["b"]],
        ),
    ] {
        let rows = rows_of(&run_query_in_dir(tag, &files, &sql)?);
        assert_eq!(rows, expected, "{sql}");
    }
    Ok(())
}

/// An alias beside its source column, or a repeated column, is not
/// ambiguous on a single table (same results as before #40).
#[test]
fn test_alias_beside_source_column_order_by_still_works() -> Result<()> {
    let ew = |a: usize| -> Vec<Vec<&str>> {
        ["east", "east", "east", "west", "west", "west"]
            .iter()
            .map(|r| vec![*r; a])
            .collect()
    };
    for sql in [
        "SELECT region AS r, region FROM orders ORDER BY region",
        "SELECT region, region AS r FROM orders ORDER BY region",
    ] {
        assert_eq!(
            rows_of(&run_query(&fixture("orders.csv"), sql)?),
            ew(2),
            "{sql}"
        );
    }
    let sql = "SELECT qty, qty FROM orders ORDER BY qty";
    let qty: Vec<Vec<&str>> = ["2", "2", "3", "4", "5", "7"]
        .iter()
        .map(|q| vec![*q, *q])
        .collect();
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), sql)?),
        qty,
        "{sql}"
    );
    let sql = "SELECT qty AS region, region AS qty FROM orders ORDER BY qty";
    let col1: Vec<String> = rows_of(&run_query(&fixture("orders.csv"), sql)?)
        .into_iter()
        .map(|r| r[1].clone())
        .collect();
    assert_eq!(col1, ew(1).concat(), "{sql}");
    Ok(())
}

// #78: aggregate ORDER BY resolves SELECT aliases.

#[test]
fn test_agg_order_by_group_column_alias() -> Result<()> {
    let sql = |dir: &str| {
        format!("SELECT region AS r, COUNT(*) FROM orders GROUP BY region ORDER BY r {dir}")
    };
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &sql("DESC"))?),
        strs(&[&["west", "3"], &["east", "3"]])
    );
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &sql("ASC"))?),
        strs(&[&["east", "3"], &["west", "3"]])
    );
    Ok(())
}

#[test]
fn test_agg_order_by_aggregate_alias() -> Result<()> {
    let sql = |dir: &str| {
        format!(
            "SELECT region, COUNT(*) AS c FROM orders WHERE order_id != 105 GROUP BY region ORDER BY c {dir}"
        )
    };
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &sql("DESC"))?),
        strs(&[&["west", "3"], &["east", "2"]])
    );
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), &sql("ASC"))?),
        strs(&[&["east", "2"], &["west", "3"]])
    );
    Ok(())
}

#[test]
fn test_agg_qualified_select_column_with_unqualified_group_by() -> Result<()> {
    let batches = run_query(
        &fixture("orders.csv"),
        "SELECT orders.region, COUNT(*) FROM orders GROUP BY region ORDER BY region",
    )?;
    assert_eq!(rows_of(&batches), strs(&[&["east", "3"], &["west", "3"]]));
    Ok(())
}

// -AGG(...) は #71 で Unary{Agg} になる。列が黙って消えず、#74 の
// 「集約を式に埋め込めない」エラーになること。
#[test]
fn test_agg_under_unary_minus_is_unsupported_error() {
    for sql in [
        "SELECT region, -COUNT(*) FROM orders GROUP BY region",
        "SELECT region, -SUM(qty) FROM orders GROUP BY region",
    ] {
        let err = run_query(&fixture("orders.csv"), sql).expect_err(sql);
        assert!(err.to_string().contains("not supported"), "{sql}: {err}");
    }
}

#[test]
fn test_table_alias_without_as() -> Result<()> {
    let path = sample_csv();
    let batches = run_query(&path, "SELECT * FROM data d WHERE price > 1000 LIMIT 3")?;
    let total: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(total, 3);
    let batches = run_query(&path, "SELECT * FROM data LIMIT 1")?;
    let total: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(total, 1);
    Ok(())
}

// #95: 先頭 100 行が整数で 101 行目が N/A の列は、全行推論で Utf8 になる。
// CSV 読み取り時の "cannot parse 'N/A' as i64" は起きず、文字列として照会できる。
// (Utf8 列と整数リテラルの比較は別問題で、現状は比較演算の型エラーになる。)
#[test]
fn test_type_mismatch_after_row_100_does_not_fail_at_runtime() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("ember_query_it95_{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("samp.csv");
    let mut s = String::from("n\n");
    for i in 0..100 {
        s.push_str(&format!("{}\n", i));
    }
    s.push_str("N/A\n");
    std::fs::write(&path, s)?;
    let p = path.to_str().unwrap();
    let result = run_query(p, "SELECT n FROM samp WHERE n = '5'");
    let issue_query = run_query(p, "SELECT n FROM samp WHERE n = 5");
    let _ = std::fs::remove_dir_all(&dir);

    let total: usize = result?.iter().map(|b| b.num_rows()).sum();
    assert_eq!(total, 1);
    // Utf8 列と整数リテラルの比較は型エラー(本 Issue の範囲外)。CSV 読み取りの parse エラーではない。
    let e = issue_query.expect_err("Utf8 == Int64 is currently a type error");
    let msg = e.to_string();
    assert!(!msg.contains("cannot parse"), "got: {msg}");
    assert!(msg.contains("Utf8") && msg.contains("Int64"), "got: {msg}");
    Ok(())
}

// #96: 日本語ヘッダの CSV を列名・表名として参照できる
#[test]
fn test_unicode_identifiers_select_where_order_group() -> Result<()> {
    let path = fixture("jp.csv");
    let b = run_query(
        &path,
        "SELECT 名前 FROM jp WHERE 価格 > 100 ORDER BY 価格 DESC",
    )?;
    assert_eq!(rows_of(&b), strs(&[&["ぶどう"], &["もも"], &["りんご"]]));

    let b = run_query(
        &path,
        "SELECT 地域, COUNT(*) AS 件数, SUM(価格) FROM jp GROUP BY 地域 ORDER BY 地域",
    )?;
    assert_eq!(
        rows_of(&b),
        strs(&[&["大阪", "2", "330"], &["東京", "2", "420"]])
    );
    Ok(())
}

#[test]
fn test_unicode_table_name_join() -> Result<()> {
    let path = fixture("jp.csv");
    let b = run_query_with_catalog(
        &path,
        "SELECT jp.名前, 地域.売上 FROM jp JOIN 地域 ON jp.地域 = 地域.地域 \
         WHERE 地域.売上 > 10 ORDER BY jp.名前",
    )?;
    assert_eq!(rows_of(&b), strs(&[&["みかん", "20"], &["もも", "20"]]));
    Ok(())
}

#[test]
fn test_join_table_name_cannot_contain_path_chars() {
    for sql in [
        "SELECT * FROM jp JOIN ../jp ON 1 = 1",
        "SELECT * FROM jp JOIN a/b ON 1 = 1",
        "SELECT * FROM jp JOIN a\\b ON 1 = 1",
    ] {
        assert!(ember_query::sql::parse(sql).is_err(), "{sql}");
    }
}

// #97: 重複ヘッダは黙って先頭列を返さず、列名つきのエラーにする。
#[test]
fn test_duplicate_header_is_error() {
    let p = std::env::temp_dir().join(format!("ember_query_dup_header_{}.csv", std::process::id()));
    std::fs::write(&p, "id,id\n1,2\n").unwrap();
    let err = run_query(p.to_str().unwrap(), "SELECT id FROM data").unwrap_err();
    let _ = std::fs::remove_file(&p);
    let msg = format!("{err:#}");
    assert!(msg.contains("duplicate") && msg.contains("'id'"), "{msg}");
}

// #92: table aliases and the FROM name tag the columns; #86: unknown qualifiers fail.

const Q92_T1: &str = "id,name,v\n1,a,10\n2,b,20\n";
/// t2.id runs opposite to t1.id, so picking the wrong table's `id` shows.
const Q92_T2: &str = "id,t1_id,name\n2,1,x\n1,2,y\n";

#[test]
fn test_q92_alias_qualified_column_picks_aliased_table() -> Result<()> {
    let rows = rows_of(&run_query_in_dir(
        "alias",
        &[("t1", Q92_T1), ("t2", Q92_T2)],
        "SELECT a.id, b.id, b.name, a.name FROM t1 AS a JOIN t2 AS b ON a.id = b.t1_id ORDER BY b.id",
    )?);
    assert_eq!(rows, strs(&[&["2", "1", "y", "b"], &["1", "2", "x", "a"]]));
    let rows = rows_of(&run_query_with_catalog(
        &fixture("t1.csv"),
        "SELECT b.name FROM t1 a JOIN t2 b ON a.id = b.t1_id ORDER BY a.id",
    )?);
    assert_eq!(rows, strs(&[&["x"], &["y"]]));
    // t2 has no `v`: `b.v` must not fall back to t1's `v`.
    let err = run_query_with_catalog(
        &fixture("t1.csv"),
        "SELECT b.v FROM t1 AS a JOIN t2 AS b ON a.id = b.t1_id",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("not found"), "{err}");
    Ok(())
}

#[test]
fn test_q92_input_file_name_differs_from_from_name() -> Result<()> {
    let rows = rows_of(&run_query_in_dir(
        "stem",
        &[("t1.v2", Q92_T1), ("t2", Q92_T2)],
        "SELECT t1.id, t2.id FROM t1 JOIN t2 ON t1.id = t2.t1_id ORDER BY t2.id",
    )?);
    assert_eq!(rows, strs(&[&["2", "1"], &["1", "2"]]));
    Ok(())
}

#[test]
fn test_q92_self_join_distinguished_by_alias() -> Result<()> {
    // a.v points at b.id: row 1 joins row 2 and vice versa.
    let rows = rows_of(&run_query_in_dir(
        "self",
        &[("t1", "id,name,v\n1,a,2\n2,b,1\n")],
        "SELECT a.id, b.id, b.name FROM t1 a JOIN t1 b ON a.v = b.id ORDER BY a.id",
    )?);
    assert_eq!(rows, strs(&[&["1", "2", "b"], &["2", "1", "a"]]));
    Ok(())
}

#[test]
fn test_q92_self_join_select_star_succeeds() -> Result<()> {
    for sql in [
        "SELECT * FROM t1 JOIN t1 ON t1.id = t1.id",
        "SELECT * FROM t1 a JOIN t1 b ON a.id = b.id",
    ] {
        let rows = rows_of(&run_query_with_catalog(&fixture("t1.csv"), sql)?);
        assert_eq!(
            rows,
            strs(&[
                &["1", "a", "10", "1", "a", "10"],
                &["2", "b", "20", "2", "b", "20"]
            ]),
            "{sql}"
        );
    }
    Ok(())
}

#[test]
fn test_q86_unknown_qualifier_is_error_in_every_clause() {
    for sql in [
        "SELECT x.name FROM t1",
        "SELECT x.name FROM t1 WHERE x.v > 10",
        "SELECT name FROM t1 WHERE x.v > 10",
        "SELECT name FROM t1 ORDER BY x.v",
        "SELECT COUNT(*) FROM t1 GROUP BY x.name",
        "SELECT SUM(x.v) FROM t1",
        "SELECT t1.name FROM t1 JOIN t2 ON t1.id = x.t1_id",
    ] {
        let err = run_query_with_catalog(&fixture("t1.csv"), sql)
            .err()
            .unwrap_or_else(|| panic!("expected error: {sql}"))
            .to_string();
        assert!(err.contains("unknown table qualifier 'x'"), "{sql}: {err}");
    }
}

#[test]
fn test_q86_alias_hides_original_table_name() -> Result<()> {
    for sql in [
        "SELECT t1.v FROM t1 a",
        "SELECT a.v FROM t1 a WHERE t1.v > 10",
        "SELECT a.name FROM t1 a JOIN t2 b ON t1.id = b.t1_id",
        "SELECT a.name FROM t1 a JOIN t2 b ON a.id = b.t1_id ORDER BY t2.id",
    ] {
        let err = run_query_with_catalog(&fixture("t1.csv"), sql)
            .err()
            .unwrap_or_else(|| panic!("expected error: {sql}"))
            .to_string();
        assert!(err.contains("unknown table qualifier"), "{sql}: {err}");
    }
    let rows = rows_of(&run_query_with_catalog(
        &fixture("t1.csv"),
        "SELECT a.v FROM t1 a WHERE a.v > 10",
    )?);
    assert_eq!(rows, strs(&[&["20"]]));
    Ok(())
}

/// Asymmetric self-JOIN data: 1→2, 2→3, 3→1, so swapped ON sides show.
const Q92_S: &str = "id,v\n1,2\n2,3\n3,1\n";

#[test]
fn test_q92_join_on_operand_order_does_not_matter() -> Result<()> {
    for on in ["a.v = b.id", "b.id = a.v"] {
        let sql = format!("SELECT a.id, b.id FROM s a JOIN s b ON {on} ORDER BY a.id");
        let rows = rows_of(&run_query_in_dir("onorder", &[("s", Q92_S)], &sql)?);
        assert_eq!(
            rows,
            strs(&[&["1", "2"], &["2", "3"], &["3", "1"]]),
            "{sql}"
        );
    }
    let rows = rows_of(&run_query_with_catalog(
        &fixture("t1.csv"),
        "SELECT a.name, b.name FROM t1 a JOIN t2 b ON b.t1_id = a.id ORDER BY a.id",
    )?);
    assert_eq!(rows, strs(&[&["a", "x"], &["b", "y"]]));
    Ok(())
}

#[test]
fn test_q92_join_on_columns_of_one_side_is_error() {
    let err = run_query_in_dir(
        "oneside",
        &[("s", Q92_S)],
        "SELECT a.id FROM s a JOIN s b ON a.id = a.v",
    )
    .expect_err("ON comparing one side must fail")
    .to_string();
    assert!(err.contains("JOIN ON"), "{err}");
}

#[test]
fn test_q86_duplicate_table_alias_is_error() {
    for sql in [
        "SELECT a.id FROM t1 a JOIN t2 a ON a.id = a.t1_id",
        "SELECT t1.id FROM t1 JOIN t2 t1 ON t1.id = t1.t1_id",
    ] {
        let err = run_query_with_catalog(&fixture("t1.csv"), sql)
            .err()
            .unwrap_or_else(|| panic!("expected error: {sql}"))
            .to_string();
        assert!(err.contains("duplicate table alias"), "{sql}: {err}");
    }
    // An unaliased self-JOIN keeps working as on master.
    let sql = "SELECT * FROM t1 JOIN t1 ON t1.id = t1.id";
    assert!(run_query_with_catalog(&fixture("t1.csv"), sql).is_ok());
}

// #94/#126: "nan" を含む列は Float ではなく Utf8 と推論され、MIN/MAX は行順に依存しない。
// (Float 列内の NaN 順序は hash_agg.rs の単体テストで検証)
#[test]
fn test_min_max_nan_is_row_order_independent() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("ember_query_94_{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    for (name, body) in [
        ("nan_first.csv", "x\nnan\n1.5\n"),
        ("nan_last.csv", "x\n1.5\nnan\n"),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, body)?;
        let batches = run_query(path.to_str().unwrap(), "SELECT MIN(x), MAX(x) FROM data")?;
        assert_eq!(rows_of(&batches), strs(&[&["1.5", "nan"]]), "{name}");
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

// #129: an alias of a computed expression shadows an input column of the same
// name in ORDER BY, and is resolvable even when other keys are hidden.

fn col0(sql: &str) -> Result<Vec<String>> {
    Ok(rows_of(&run_query(&fixture("orders.csv"), sql)?)
        .into_iter()
        .map(|r| r[0].clone())
        .collect())
}

#[test]
fn test_order_by_expr_alias_shadows_input_column() -> Result<()> {
    // Sorted by the alias (-qty), not by the input qty.
    let want = ["-7", "-5", "-4", "-3", "-2", "-2"];
    assert_eq!(
        col0("SELECT 0 - qty AS qty FROM orders ORDER BY qty, region")?,
        want
    );
    assert_eq!(
        col0("SELECT 0 - qty AS qty FROM orders ORDER BY qty")?,
        want
    );
    Ok(())
}

#[test]
fn test_order_by_expr_alias_with_hidden_column() -> Result<()> {
    // Non-shadowing alias beside a hidden key (previously "not found").
    let got = col0("SELECT -qty AS q FROM orders ORDER BY region, q")?;
    assert_eq!(got.len(), 6);
    let (east, west) = got.split_at(3);
    for half in [east, west] {
        let v: Vec<i64> = half.iter().map(|s| s.parse().unwrap()).collect();
        assert!(v.windows(2).all(|w| w[0] <= w[1]), "{got:?}");
    }
    Ok(())
}

#[test]
fn test_agg_order_by_expr_alias() -> Result<()> {
    let got = col0("SELECT 0 - qty AS qty, COUNT(*) FROM orders GROUP BY qty ORDER BY qty")?;
    assert_eq!(got, ["-7", "-5", "-4", "-3", "-2"]);
    let got = col0("SELECT -qty AS q FROM orders GROUP BY region, qty ORDER BY region, q")?;
    assert_eq!(got, ["-7", "-3", "-2", "-5", "-4", "-2"]);
    let sql = "SELECT region, 0 - qty AS q FROM orders GROUP BY region, qty ORDER BY q, region";
    assert_eq!(
        rows_of(&run_query(&fixture("orders.csv"), sql)?),
        strs(&[
            &["east", "-7"],
            &["west", "-5"],
            &["west", "-4"],
            &["east", "-3"],
            &["east", "-2"],
            &["west", "-2"],
        ])
    );
    Ok(())
}

#[test]
fn test_order_by_expr_alias_keeps_every_output_column() -> Result<()> {
    // Two unaliased expressions must stay distinct columns.
    let sql = "SELECT qty + 1, qty + 2, 0 - qty AS q FROM orders ORDER BY region, q";
    let rows = rows_of(&run_query(&fixture("orders.csv"), sql)?);
    assert_eq!(rows[0], ["8", "9", "-7"]);
    assert_eq!(rows[3], ["6", "7", "-5"]);
    // Wildcard beside an aliased expression.
    let sql = "SELECT *, 0 - qty AS q FROM orders ORDER BY q, region";
    let rows = rows_of(&run_query(&fixture("orders.csv"), sql)?);
    assert_eq!(rows[0], ["104", "4", "7", "east", "-7"]);
    // Same output name twice: alias first, then the plain column.
    let sql = "SELECT 0 - qty AS qty, qty FROM orders ORDER BY qty, region";
    let rows = rows_of(&run_query(&fixture("orders.csv"), sql)?);
    assert_eq!(rows[0], ["-7", "7"]);
    assert_eq!(rows[5], ["-2", "2"]);
    // Qualified column beside a computed alias and a hidden key.
    let sql = "SELECT orders.order_id, 0 - qty AS q FROM orders ORDER BY region, q";
    let rows = rows_of(&run_query(&fixture("orders.csv"), sql)?);
    assert_eq!(rows[0], ["104", "-7"]);
    Ok(())
}

// ── #131: 0 行でも存在しない列は検出する ──

#[test]
fn test_missing_projection_column_errors_with_zero_rows() {
    let err = run_query(
        &sample_csv(),
        "SELECT nope FROM data WHERE price > 100000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
}

#[test]
fn test_missing_order_by_column_errors_with_zero_rows() {
    let err = run_query(
        &sample_csv(),
        "SELECT * FROM data WHERE price > 100000000 ORDER BY zzz",
    )
    .unwrap_err();
    assert!(err.to_string().contains("zzz"), "{err}");
}

#[test]
fn test_missing_count_column_errors_with_zero_rows() {
    let err = run_query(
        &sample_csv(),
        "SELECT COUNT(nope) FROM data WHERE price > 100000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
}

/// #190: JOIN キーの型が Int/Float 以外で食い違うなら 0 行ではなく型エラー。
#[test]
fn test_join_key_type_mismatch_is_error() {
    let err = run_query_in_dir(
        "q190",
        &[("a", "id,v\n1,x\n2,y\n"), ("b", "id,w\n1,p\nA2,q\n")],
        "SELECT * FROM a JOIN b ON a.id = b.id",
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Int64 == Utf8"), "{msg}");
}
