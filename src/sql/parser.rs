use pest::iterators::Pair;
use pest::Parser;
use pest_derive::Parser;

use super::ast::*;
use anyhow::{anyhow, bail, Result};

#[derive(Parser)]
#[grammar = "sql/grammar.pest"]
pub struct SqlParser;

/// Maximum accepted SQL length in bytes.
const MAX_SQL_LEN: usize = 64 * 1024;
/// Maximum nesting depth of parentheses plus prefix operators (`NOT`, `-`).
const MAX_NEST_DEPTH: usize = 128;
/// Maximum number of JOINs. Each join rebuilds the whole left side, so cost grows
/// quadratically (200 chained JOINs: 4.36GB RSS, 68s) and ~1500 overflow the stack (#194).
const MAX_JOINS: usize = 32;

/// Maximum cumulative depth of the expression tree, counting operator chains
/// (`1+1+...`), comparisons, `NOT`, unary minus, aggregates and parentheses
/// together. Left-deep chains recurse in `evaluate` and in the AST's `Drop`, so
/// the sum along any nesting path is bounded, not each chain on its own (#138).
///
/// Measured overflow point (#149): the largest `a+1+...+1` / `AND` / `OR` chain
/// that still parses and runs through `executor.next()` on a 2MB thread is about
/// 795 terms in a `cargo test` debug build and about 796 in a `cargo llvm-cov`
/// instrumented build. 500 therefore leaves only ~1.6x headroom, in both builds.
/// Do not raise it; any change that grows the recursion frames must re-measure
/// with `tests/deep_expr_stack_test.rs` (EMBER_PROBE_N=<terms>, MAX_EXPR_DEPTH
/// temporarily lifted).
const MAX_EXPR_DEPTH: usize = 500;

thread_local! {
    /// Depth consumed so far by the expression currently being built.
    static EXPR_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Holds `n` units of depth budget until dropped.
struct DepthGuard(usize);

impl Drop for DepthGuard {
    fn drop(&mut self) {
        EXPR_DEPTH.with(|d| d.set(d.get().saturating_sub(self.0)));
    }
}

/// Charges `n` levels to the running total; rejects before the tree is built.
fn charge(n: usize) -> Result<DepthGuard> {
    let guard = DepthGuard(n);
    // Registered first so the charge is released even when rejecting.
    let total = EXPR_DEPTH.with(|d| {
        d.set(d.get() + n);
        d.get()
    });
    if total >= MAX_EXPR_DEPTH {
        return Err(too_deep());
    }
    Ok(guard)
}

fn too_deep() -> anyhow::Error {
    anyhow!("SQL is too deeply nested (max depth {MAX_NEST_DEPTH} for parentheses/NOT/-, {MAX_EXPR_DEPTH} for expressions)")
}

/// Rejects oversized or deeply nested input before the recursive parser runs,
/// so hostile SQL returns an error instead of overflowing the stack.
fn check_limits(sql: &str) -> Result<()> {
    if sql.len() > MAX_SQL_LEN {
        return Err(anyhow!("SQL is too long (max {MAX_SQL_LEN} bytes)"));
    }
    let b = sql.as_bytes();
    let (mut i, mut base, mut run) = (0, 0usize, 0usize);
    let mut stack: Vec<usize> = Vec::new();
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                run = 0;
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'-' => run += 1,
            b'(' => {
                let added = run + 1;
                base += added;
                stack.push(added);
                run = 0;
            }
            b')' => {
                base -= stack.pop().unwrap_or(0);
                run = 0;
            }
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                let start = i;
                while i + 1 < b.len() && (b[i + 1].is_ascii_alphanumeric() || b[i + 1] == b'_') {
                    i += 1;
                }
                if b[start..=i].eq_ignore_ascii_case(b"NOT") {
                    run += 1;
                } else {
                    run = 0;
                }
            }
            c if c.is_ascii_whitespace() => {}
            // U+3000 is grammar whitespace (WHITESPACE in grammar.pest) and must not reset the run.
            0xE3 if sql[i..].starts_with('\u{3000}') => i += '\u{3000}'.len_utf8() - 1,
            _ => run = 0,
        }
        if base + run > MAX_NEST_DEPTH {
            return Err(too_deep());
        }
        i += 1;
    }
    Ok(())
}

/// Entry point — parses a SQL string into a `SelectStmt`.
pub fn parse(sql: &str) -> Result<SelectStmt> {
    check_limits(sql)?;
    let mut pairs =
        SqlParser::parse(Rule::query, sql).map_err(|e| anyhow!("Parse error: {}", e))?;

    let query = pairs.next().ok_or_else(|| anyhow!("empty parse"))?;
    let select_stmt = query
        .into_inner()
        .find(|p| p.as_rule() == Rule::select_stmt)
        .ok_or_else(|| anyhow!("no select_stmt found"))?;

    EXPR_DEPTH.with(|d| d.set(0));
    parse_select_stmt(select_stmt)
}

/// Depth charged for a flat chain of `n` operands (`n - 1` operators); the
/// same for every operator, so the boundary is the same number of terms.
fn chain_guard(n: usize) -> Result<DepthGuard> {
    charge(n.saturating_sub(1))
}

fn parse_select_stmt(pair: Pair<Rule>) -> Result<SelectStmt> {
    let mut inner = pair.into_inner();

    // select_list
    let select_list = inner.next().ok_or_else(|| anyhow!("missing select_list"))?;
    let select = parse_select_list(select_list)?;

    // table_ref: the file is found by the caller; the name/alias tag its columns (#92).
    let (name, alias) = parse_table_ref(inner.next().ok_or_else(|| anyhow!("missing table_ref"))?);
    let from = super::ast::TableRef { name, alias };

    let mut joins = Vec::new();
    let mut where_ = None;
    let mut group_by = Vec::new();
    let mut order_by = Vec::new();
    let mut limit = None;

    for p in inner {
        match p.as_rule() {
            Rule::unsupported_join => {
                let kind = p
                    .as_str()
                    .split(|c: char| !c.is_alphanumeric())
                    .next()
                    .unwrap_or("")
                    .to_uppercase();
                bail!("{kind} JOIN is not supported (only [INNER] JOIN)");
            }
            Rule::join_clause => {
                if joins.len() >= MAX_JOINS {
                    bail!("SQL has too many JOINs (max {MAX_JOINS})");
                }
                joins.push(parse_join_clause(p)?);
            }
            Rule::where_clause => {
                let expr_pair = p
                    .into_inner()
                    .next()
                    .ok_or_else(|| anyhow!("empty WHERE"))?;
                where_ = Some(parse_expr(expr_pair)?);
            }
            Rule::group_by_clause => {
                for col in p.into_inner() {
                    if col.as_rule() == Rule::column_ref {
                        group_by.push(super::nfc(col.as_str()));
                    }
                }
            }
            Rule::order_by_clause => {
                for item in p.into_inner() {
                    if item.as_rule() == Rule::order_item {
                        order_by.push(parse_order_item(item));
                    }
                }
            }
            Rule::limit_clause => {
                let n_str = p
                    .into_inner()
                    .next()
                    .ok_or_else(|| anyhow!("empty LIMIT"))?
                    .as_str();
                limit = Some(n_str.parse::<u64>()?);
            }
            _ => {}
        }
    }

    Ok(SelectStmt {
        select,
        from,
        joins,
        where_,
        group_by,
        order_by,
        limit,
    })
}

/// Table name and optional alias of a `table_ref`.
fn parse_table_ref(pair: Pair<Rule>) -> (String, Option<String>) {
    let (mut name, mut alias) = (String::new(), None);
    for p in pair.into_inner() {
        match p.as_rule() {
            Rule::table_alias => alias = Some(super::nfc(p.as_str())),
            _ if name.is_empty() => name = p.as_str().to_string(),
            _ => {}
        }
    }
    (name, alias)
}

fn parse_join_clause(pair: Pair<Rule>) -> Result<super::ast::JoinClause> {
    let mut inner = pair.into_inner();
    let table_ref = inner.next().ok_or_else(|| anyhow!("JOIN missing table"))?;
    let (table, alias) = parse_table_ref(table_ref);
    let on_pair = inner
        .next()
        .ok_or_else(|| anyhow!("JOIN missing ON expr"))?;
    let on = parse_expr(on_pair)?;
    Ok(super::ast::JoinClause { table, alias, on })
}

fn parse_order_item(pair: Pair<Rule>) -> super::ast::OrderByItem {
    let mut inner = pair.into_inner();
    let column = inner
        .next()
        .map(|p| super::nfc(p.as_str()))
        .unwrap_or_default();
    let asc = inner
        .find(|p| p.as_rule() == Rule::sort_dir)
        .is_none_or(|p| !p.as_str().eq_ignore_ascii_case("DESC"));
    super::ast::OrderByItem { column, asc }
}

fn parse_select_list(pair: Pair<Rule>) -> Result<Vec<SelectItem>> {
    let mut items = Vec::new();
    for p in pair.into_inner() {
        if p.as_rule() == Rule::select_item {
            items.push(parse_select_item(p)?);
        }
    }
    Ok(items)
}

fn parse_select_item(pair: Pair<Rule>) -> Result<SelectItem> {
    let inner = pair
        .into_inner()
        .next()
        .ok_or_else(|| anyhow!("empty select_item"))?;
    match inner.as_rule() {
        Rule::wildcard => Ok(SelectItem::Wildcard),
        Rule::aliased_expr => {
            let mut parts = inner.into_inner();
            let expr_pair = parts
                .next()
                .ok_or_else(|| anyhow!("missing expr in aliased_expr"))?;
            let expr = parse_expr(expr_pair)?;
            let alias = parts.next().map(|p| super::nfc(p.as_str()));
            Ok(SelectItem::Expr(expr, alias))
        }
        r => Err(anyhow!("unexpected rule in select_item: {:?}", r)),
    }
}

fn parse_expr(pair: Pair<Rule>) -> Result<Expr> {
    match pair.as_rule() {
        Rule::expr => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| anyhow!("empty expr"))?;
            parse_expr(inner)
        }
        Rule::or_expr => parse_or_expr(pair),
        Rule::and_expr => parse_and_expr(pair),
        Rule::not_expr => parse_not_expr(pair),
        Rule::cmp_expr => parse_cmp_expr(pair),
        Rule::add_expr => parse_add_expr(pair),
        Rule::mul_expr => parse_mul_expr(pair),
        Rule::unary_expr => parse_unary_expr(pair),
        Rule::primary => parse_primary(pair),
        Rule::literal => parse_literal_expr(pair),
        Rule::func_call => parse_func_call(pair),
        Rule::column_ref => Ok(Expr::Column(super::nfc(pair.as_str()))),
        r => Err(anyhow!("unexpected rule in parse_expr: {:?}", r)),
    }
}

fn parse_or_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let _g = chain_guard(children.len())?;
    let mut left = parse_expr(children.next().ok_or_else(|| anyhow!("empty or_expr"))?)?;
    for right_pair in children {
        let right = parse_expr(right_pair)?;
        left = Expr::BinOp {
            op: BinOp::Or,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_and_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let _g = chain_guard(children.len())?;
    let mut left = parse_expr(children.next().ok_or_else(|| anyhow!("empty and_expr"))?)?;
    for right_pair in children {
        let right = parse_expr(right_pair)?;
        left = Expr::BinOp {
            op: BinOp::And,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_not_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let first = children.next().ok_or_else(|| anyhow!("empty not_expr"))?;
    match first.as_rule() {
        Rule::not_expr => {
            // NOT <not_expr>
            let _g = charge(1)?;
            Ok(Expr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(parse_expr(first)?),
            })
        }
        _ => parse_expr(first),
    }
}

fn parse_cmp_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    // Charge before parsing either side so both count the comparison level (#149).
    let _g = if children.len() > 1 {
        Some(charge(1)?)
    } else {
        None
    };
    let left = parse_expr(
        children
            .next()
            .ok_or_else(|| anyhow!("empty cmp_expr lhs"))?,
    )?;

    if let Some(op_pair) = children.next() {
        let op = match op_pair.as_str() {
            "=" => BinOp::Eq,
            "<>" | "!=" => BinOp::Ne,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            s => return Err(anyhow!("unknown cmp_op: {}", s)),
        };
        let right = parse_expr(
            children
                .next()
                .ok_or_else(|| anyhow!("missing cmp_expr rhs"))?,
        )?;
        Ok(Expr::BinOp {
            op,
            left: Box::new(left),
            right: Box::new(right),
        })
    } else {
        Ok(left)
    }
}

fn parse_add_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let _g = chain_guard(children.len() / 2 + 1)?;
    let mut left = parse_expr(children.next().ok_or_else(|| anyhow!("empty add_expr"))?)?;

    while let Some(op_pair) = children.next() {
        let op = match op_pair.as_str() {
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            s => return Err(anyhow!("unknown add_op: {}", s)),
        };
        let right = parse_expr(
            children
                .next()
                .ok_or_else(|| anyhow!("missing add_expr rhs"))?,
        )?;
        left = Expr::BinOp {
            op,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_mul_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let _g = chain_guard(children.len() / 2 + 1)?;
    let mut left = parse_expr(children.next().ok_or_else(|| anyhow!("empty mul_expr"))?)?;

    while let Some(op_pair) = children.next() {
        let op = match op_pair.as_str() {
            "*" => BinOp::Mul,
            "/" => BinOp::Div,
            s => return Err(anyhow!("unknown mul_op: {}", s)),
        };
        let right = parse_expr(
            children
                .next()
                .ok_or_else(|| anyhow!("missing mul_expr rhs"))?,
        )?;
        left = Expr::BinOp {
            op,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_unary_expr(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let first = children.next().ok_or_else(|| anyhow!("empty unary_expr"))?;
    if first.as_rule() == Rule::neg_op {
        let inner = children
            .next()
            .ok_or_else(|| anyhow!("missing unary_expr operand"))?;
        let _g = charge(1)?;
        Ok(Expr::Unary {
            op: UnaryOp::Neg,
            expr: Box::new(parse_expr(inner)?),
        })
    } else {
        parse_expr(first)
    }
}

fn parse_primary(pair: Pair<Rule>) -> Result<Expr> {
    let inner = pair
        .into_inner()
        .next()
        .ok_or_else(|| anyhow!("empty primary"))?;
    match inner.as_rule() {
        Rule::expr => {
            let _g = charge(1)?;
            parse_expr(inner)
        }
        Rule::func_call => parse_func_call(inner),
        Rule::literal => parse_literal_expr(inner),
        Rule::column_ref => Ok(Expr::Column(super::nfc(inner.as_str()))),
        r => Err(anyhow!("unexpected rule in primary: {:?}", r)),
    }
}

fn parse_func_call(pair: Pair<Rule>) -> Result<Expr> {
    let mut children = pair.into_inner();
    let name_pair = children
        .next()
        .ok_or_else(|| anyhow!("missing func_name"))?;
    let func = match name_pair.as_str().to_uppercase().as_str() {
        "COUNT" => AggFunc::Count,
        "SUM" => AggFunc::Sum,
        "AVG" => AggFunc::Avg,
        "MIN" => AggFunc::Min,
        "MAX" => AggFunc::Max,
        n => return Err(anyhow!("unknown function: {}", n)),
    };

    let args_pair = children
        .next()
        .ok_or_else(|| anyhow!("missing func_args"))?;
    let arg_inner = args_pair
        .into_inner()
        .next()
        .ok_or_else(|| anyhow!("empty func_args"))?;

    let arg_expr = match arg_inner.as_rule() {
        Rule::star_arg => Expr::Wildcard,
        _ => {
            let _g = charge(1)?;
            parse_expr(arg_inner)?
        }
    };

    Ok(Expr::Agg {
        func,
        expr: Box::new(arg_expr),
    })
}

fn parse_literal_expr(pair: Pair<Rule>) -> Result<Expr> {
    let inner = pair
        .into_inner()
        .next()
        .ok_or_else(|| anyhow!("empty literal"))?;
    let val = match inner.as_rule() {
        Rule::null_lit => Value::Null,
        Rule::bool_lit => {
            let b = inner.as_str().to_uppercase() == "TRUE";
            Value::Bool(b)
        }
        Rule::float_lit => {
            let f: f64 = inner.as_str().parse()?;
            Value::Float(f)
        }
        Rule::integer_lit => {
            let i: i64 = inner.as_str().parse()?;
            Value::Int(i)
        }
        Rule::string_lit => {
            let s = inner.as_str();
            // Strip surrounding quotes
            let stripped = &s[1..s.len() - 1];
            Value::Str(stripped.to_string())
        }
        r => return Err(anyhow!("unexpected literal rule: {:?}", r)),
    };
    Ok(Expr::Literal(val))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(s: &str) -> Box<Expr> {
        Box::new(Expr::Column(s.to_string()))
    }

    fn eq(c: &str, n: i64) -> Expr {
        Expr::BinOp {
            op: BinOp::Eq,
            left: col(c),
            right: Box::new(Expr::Literal(Value::Int(n))),
        }
    }

    fn nested_ok(sql: &str) {
        parse(sql).unwrap();
    }

    #[test]
    fn moderate_nesting_still_parses() {
        let n = 100;
        nested_ok(&format!(
            "SELECT * FROM t WHERE {}a = 1{}",
            "(".repeat(n),
            ")".repeat(n)
        ));
        nested_ok(&format!("SELECT * FROM t WHERE {}a = 1", "NOT ".repeat(n)));
        nested_ok(&format!("SELECT * FROM t WHERE a = {}1", "- ".repeat(n)));
        nested_ok("SELECT * FROM t WHERE a = '((((((' AND b = '))))'");
    }

    #[test]
    fn deeply_nested_parens_are_rejected_not_aborted() {
        let n = 10_000;
        let sql = format!(
            "SELECT * FROM t WHERE {}a = 1{}",
            "(".repeat(n),
            ")".repeat(n)
        );
        let err = parse(&sql).unwrap_err().to_string();
        assert!(
            err.contains("too deeply nested") || err.contains("too long"),
            "{err}"
        );
    }

    #[test]
    fn deeply_nested_not_is_rejected_not_aborted() {
        let sql = format!("SELECT * FROM t WHERE {}a = 1", "NOT ".repeat(10_000));
        let err = parse(&sql).unwrap_err().to_string();
        assert!(
            err.contains("too deeply nested") || err.contains("too long"),
            "{err}"
        );
    }

    #[test]
    fn deeply_nested_unary_minus_is_rejected_not_aborted() {
        let sql = format!("SELECT * FROM t WHERE a = {}1", "- ".repeat(10_000));
        let err = parse(&sql).unwrap_err().to_string();
        assert!(
            err.contains("too deeply nested") || err.contains("too long"),
            "{err}"
        );
    }

    #[test]
    fn overlong_sql_is_rejected() {
        let sql = format!("SELECT * FROM t WHERE a = '{}'", "x".repeat(MAX_SQL_LEN));
        assert!(parse(&sql).unwrap_err().to_string().contains("too long"));
    }

    fn chained_join_sql(n: usize) -> String {
        let mut sql = String::from("SELECT * FROM t0");
        for i in 1..=n {
            sql.push_str(&format!(" JOIN t{i} ON t0.id = t{i}.id"));
        }
        sql
    }

    #[test]
    fn joins_at_limit_parse_and_over_limit_is_rejected() {
        let s = parse(&chained_join_sql(MAX_JOINS)).unwrap();
        assert_eq!(s.joins.len(), MAX_JOINS);
        let err = parse(&chained_join_sql(MAX_JOINS + 1))
            .unwrap_err()
            .to_string();
        assert!(err.contains("too many JOINs"), "{err}");
    }

    #[test]
    fn where_followed_by_order_by_parses() {
        let s = parse("SELECT * FROM orders WHERE qty > 1 ORDER BY qty").unwrap();
        assert!(s.where_.is_some());
        assert_eq!(s.order_by.len(), 1);
        assert_eq!(s.order_by[0].column, "qty");
    }

    #[test]
    fn join_on_followed_by_order_by_parses() {
        let s = parse("SELECT * FROM a JOIN b ON a.id = b.id ORDER BY a.id DESC").unwrap();
        assert_eq!(s.joins.len(), 1);
        assert_eq!(s.order_by.len(), 1);
        assert!(!s.order_by[0].asc);
    }

    #[test]
    fn or_and_precedence_unchanged() {
        let s = parse("SELECT * FROM t WHERE a = 1 OR b = 2 AND c = 3").unwrap();
        let expected = Expr::BinOp {
            op: BinOp::Or,
            left: Box::new(eq("a", 1)),
            right: Box::new(Expr::BinOp {
                op: BinOp::And,
                left: Box::new(eq("b", 2)),
                right: Box::new(eq("c", 3)),
            }),
        };
        assert_eq!(s.where_.unwrap(), expected);
    }

    #[test]
    fn keyword_followed_by_paren_or_space_still_works() {
        let s = parse("SELECT * FROM t WHERE NOT(a = 1) OR(b = 2) AND  c = 3").unwrap();
        assert!(s.where_.is_some());
    }

    #[test]
    fn identifiers_starting_with_keywords_are_columns() {
        let s = parse(
            "SELECT order_id, notes, nullable, true_flag, android FROM t \
             WHERE order_id = 1 OR notes = 2 AND android = 3 ORDER BY order_id",
        )
        .unwrap();
        assert_eq!(s.select.len(), 5);
        assert_eq!(
            s.select[1],
            SelectItem::Expr(Expr::Column("notes".into()), None)
        );
        assert_eq!(
            s.select[2],
            SelectItem::Expr(Expr::Column("nullable".into()), None)
        );
        assert_eq!(
            s.select[3],
            SelectItem::Expr(Expr::Column("true_flag".into()), None)
        );
        assert_eq!(s.order_by[0].column, "order_id");
    }

    #[test]
    fn alias_and_sort_direction_keywords_need_boundary() {
        let s = parse("SELECT a AS b FROM t ORDER BY a ASC LIMIT 3").unwrap();
        assert_eq!(
            s.select[0],
            SelectItem::Expr(Expr::Column("a".into()), Some("b".into()))
        );
        assert!(s.order_by[0].asc);
        assert_eq!(s.limit, Some(3));
    }

    #[test]
    fn order_by_column_ending_in_desc_is_ascending() {
        let s = parse("SELECT * FROM t ORDER BY is_desc").unwrap();
        assert!(s.order_by[0].asc);
        assert_eq!(s.order_by[0].column, "is_desc");
    }

    #[test]
    fn order_by_explicit_desc_is_descending() {
        let s = parse("SELECT * FROM t ORDER BY x DESC").unwrap();
        assert!(!s.order_by[0].asc);
        assert_eq!(s.order_by[0].column, "x");
    }

    // ---- Issue #45: expression parsing and invalid input ----

    fn lit(v: Value) -> Box<Expr> {
        Box::new(Expr::Literal(v))
    }

    fn bin(op: BinOp, l: Box<Expr>, r: Box<Expr>) -> Box<Expr> {
        Box::new(Expr::BinOp {
            op,
            left: l,
            right: r,
        })
    }

    /// Parses `SELECT <e> FROM t` and returns the single select expression.
    fn sel(e: &str) -> Expr {
        let s = parse(&format!("SELECT {e} FROM t")).unwrap();
        assert_eq!(s.select.len(), 1);
        match s.select.into_iter().next().unwrap() {
            SelectItem::Expr(x, None) => x,
            other => panic!("unexpected select item: {other:?}"),
        }
    }

    fn where_of(cond: &str) -> Expr {
        parse(&format!("SELECT * FROM t WHERE {cond}"))
            .unwrap()
            .where_
            .unwrap()
    }

    #[test]
    fn subtraction_is_left_associative() {
        let expected = *bin(BinOp::Sub, bin(BinOp::Sub, col("a"), col("b")), col("c"));
        assert_eq!(sel("a - b - c"), expected);
    }

    #[test]
    fn division_is_left_associative() {
        let expected = *bin(BinOp::Div, bin(BinOp::Div, col("a"), col("b")), col("c"));
        assert_eq!(sel("a / b / c"), expected);
    }

    #[test]
    fn mul_binds_tighter_than_add() {
        let expected = *bin(BinOp::Add, col("a"), bin(BinOp::Mul, col("b"), col("c")));
        assert_eq!(sel("a + b * c"), expected);
        let expected = *bin(BinOp::Add, bin(BinOp::Mul, col("a"), col("b")), col("c"));
        assert_eq!(sel("a * b + c"), expected);
    }

    #[test]
    fn parentheses_override_precedence() {
        let expected = *bin(BinOp::Mul, bin(BinOp::Add, col("a"), col("b")), col("c"));
        assert_eq!(sel("(a + b) * c"), expected);
    }

    #[test]
    fn comparison_binds_looser_than_arithmetic() {
        let expected = *bin(
            BinOp::Gt,
            bin(BinOp::Add, col("a"), col("b")),
            lit(Value::Int(1)),
        );
        assert_eq!(where_of("a + b > 1"), expected);
    }

    #[test]
    fn unary_minus_on_column() {
        let expected = Expr::Unary {
            op: UnaryOp::Neg,
            expr: col("x"),
        };
        assert_eq!(sel("-x"), expected);
    }

    #[test]
    fn unary_minus_double_nests() {
        let expected = Expr::Unary {
            op: UnaryOp::Neg,
            expr: Box::new(Expr::Unary {
                op: UnaryOp::Neg,
                expr: col("x"),
            }),
        };
        assert_eq!(sel("- -x"), expected);
    }

    #[test]
    fn unary_minus_on_parenthesized_and_precedence() {
        // -(a + b) は括弧全体を反転、-a * b は (-a) * b
        assert_eq!(
            sel("-(a + b)"),
            Expr::Unary {
                op: UnaryOp::Neg,
                expr: Box::new(Expr::BinOp {
                    op: BinOp::Add,
                    left: col("a"),
                    right: col("b"),
                }),
            }
        );
        assert_eq!(
            sel("-a * b"),
            Expr::BinOp {
                op: BinOp::Mul,
                left: Box::new(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: col("a"),
                }),
                right: col("b"),
            }
        );
    }

    #[test]
    fn binary_minus_is_not_neg() {
        let expected = Expr::BinOp {
            op: BinOp::Sub,
            left: col("a"),
            right: col("b"),
        };
        assert_eq!(sel("a - b"), expected);
        assert_eq!(sel("a-b"), expected);
    }

    #[test]
    fn negative_literals_keep_their_sign() {
        assert_eq!(sel("-1"), Expr::Literal(Value::Int(-1)));
        assert_eq!(sel("-2.5"), Expr::Literal(Value::Float(-2.5)));
        assert_eq!(
            sel("x - -1"),
            Expr::BinOp {
                op: BinOp::Sub,
                left: col("x"),
                right: lit(Value::Int(-1)),
            }
        );
    }

    #[test]
    fn unary_minus_in_where() {
        let w = where_of("-x < 0");
        match w {
            Expr::BinOp {
                op: BinOp::Lt,
                left,
                ..
            } => assert_eq!(
                *left,
                Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: col("x"),
                }
            ),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn double_not_nests() {
        let expected = Expr::Unary {
            op: UnaryOp::Not,
            expr: Box::new(Expr::Unary {
                op: UnaryOp::Not,
                expr: col("a"),
            }),
        };
        assert_eq!(where_of("NOT NOT a"), expected);
    }

    #[test]
    fn single_not_wraps_comparison() {
        let expected = Expr::Unary {
            op: UnaryOp::Not,
            expr: Box::new(eq("a", 1)),
        };
        assert_eq!(where_of("NOT a = 1"), expected);
    }

    #[test]
    fn string_literal_quotes_are_stripped() {
        let expected = *bin(BinOp::Eq, col("name"), lit(Value::Str("it".into())));
        assert_eq!(where_of("name = 'it'"), expected);
    }

    #[test]
    fn empty_string_literal() {
        assert_eq!(sel("''"), Expr::Literal(Value::Str(String::new())));
    }

    #[test]
    fn scalar_literals() {
        assert_eq!(sel("42"), Expr::Literal(Value::Int(42)));
        assert_eq!(sel("2.5"), Expr::Literal(Value::Float(2.5)));
        assert_eq!(sel("TRUE"), Expr::Literal(Value::Bool(true)));
        assert_eq!(sel("false"), Expr::Literal(Value::Bool(false)));
        assert_eq!(sel("NULL"), Expr::Literal(Value::Null));
        assert_eq!(sel("null"), Expr::Literal(Value::Null));
    }

    #[test]
    fn count_star() {
        let expected = Expr::Agg {
            func: AggFunc::Count,
            expr: Box::new(Expr::Wildcard),
        };
        assert_eq!(sel("COUNT(*)"), expected);
    }

    #[test]
    fn aggregate_name_is_case_insensitive() {
        let expected = Expr::Agg {
            func: AggFunc::Sum,
            expr: col("x"),
        };
        assert_eq!(sel("sum(x)"), expected);
        assert_eq!(sel("SUM(x)"), expected);
        assert_eq!(sel("Sum(x)"), expected);
    }

    #[test]
    fn unknown_function_is_error() {
        assert!(parse("SELECT FOO(x) FROM t").is_err());
    }

    #[test]
    fn limit_value_is_parsed() {
        let s = parse("SELECT * FROM t LIMIT 10").unwrap();
        assert_eq!(s.limit, Some(10));
        let s = parse(&format!("SELECT * FROM t LIMIT {}", u64::MAX)).unwrap();
        assert_eq!(s.limit, Some(u64::MAX));
    }

    #[test]
    fn limit_overflow_is_error() {
        assert!(parse("SELECT * FROM t LIMIT 99999999999999999999").is_err());
    }

    #[test]
    fn negative_limit_is_error() {
        assert!(parse("SELECT * FROM t LIMIT -1").is_err());
    }

    #[test]
    fn empty_and_blank_input_is_error() {
        assert!(parse("").is_err());
        assert!(parse("   \n").is_err());
    }

    #[test]
    fn select_without_columns_is_error() {
        assert!(parse("SELECT FROM").is_err());
        assert!(parse("SELECT FROM t").is_err());
    }

    #[test]
    fn missing_from_is_error() {
        assert!(parse("SELECT a").is_err());
        assert!(parse("SELECT * WHERE a = 1").is_err());
    }

    #[test]
    fn missing_table_name_is_error() {
        assert!(parse("SELECT * FROM").is_err());
    }

    #[test]
    fn group_by_multiple_columns() {
        let s = parse("SELECT a, b FROM t GROUP BY a, b").unwrap();
        assert_eq!(s.group_by, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn from_alias_with_as_is_discarded() {
        let s = parse("SELECT * FROM t AS x").unwrap();
        assert_eq!(s.select, vec![SelectItem::Wildcard]);
        assert!(s.joins.is_empty());
    }

    #[test]
    fn from_alias_without_as_is_discarded() {
        let s = parse("SELECT * FROM t x").unwrap();
        assert_eq!(s.select, vec![SelectItem::Wildcard]);
    }

    #[test]
    fn from_alias_without_as_before_clauses() {
        let s = parse("SELECT * FROM t x WHERE a = 1").unwrap();
        assert!(s.where_.is_some());
        let s = parse("SELECT * FROM t x GROUP BY a").unwrap();
        assert_eq!(s.group_by, vec!["a".to_string()]);
        let s = parse("SELECT * FROM t x ORDER BY a").unwrap();
        assert_eq!(s.order_by.len(), 1);
        let s = parse("SELECT * FROM t x LIMIT 1").unwrap();
        assert_eq!(s.limit, Some(1));
    }

    #[test]
    fn unsupported_join_kinds_are_errors_not_aliases() {
        for kind in ["LEFT", "left", "RIGHT", "FULL", "CROSS", "NATURAL", "OUTER"] {
            for sql in [
                format!("SELECT * FROM t1 {kind} JOIN t2 ON t1.id = t2.t1_id"),
                format!("SELECT * FROM t1 {kind} JOIN t2"),
                format!("SELECT * FROM t1 a {kind} JOIN t2 b ON a.id = b.t1_id"),
            ] {
                let e = parse(&sql).unwrap_err().to_string();
                assert!(e.contains("not supported"), "{sql}: {e}");
            }
        }
        // ON-less kinds still get the explicit error, not a generic syntax error.
        for sql in [
            "SELECT * FROM t1 CROSS JOIN t2",
            "SELECT * FROM t1 NATURAL JOIN t2",
            "SELECT * FROM t1 NATURAL LEFT JOIN t2 WHERE t1.id = 1",
        ] {
            let e = parse(sql).unwrap_err().to_string();
            assert!(e.contains("JOIN is not supported"), "{sql}: {e}");
        }
        assert!(parse("SELECT * FROM t1 LEFT").is_err());
        let e = parse("SELECT * FROM t1 LEFT OUTER JOIN t2 ON t1.id = t2.t1_id")
            .unwrap_err()
            .to_string();
        assert!(e.contains("LEFT JOIN is not supported"), "{e}");
    }

    #[test]
    fn join_kind_prefixed_identifiers_still_work() {
        assert!(parse("SELECT left_col FROM t").is_ok());
        assert!(parse("SELECT * FROM t leftover").is_ok());
        assert!(parse("SELECT * FROM t fuller JOIN u ON fuller.a = u.a").is_ok());
        assert!(parse("SELECT * FROM t crossing WHERE crossing.a = 1").is_ok());
        assert!(parse("SELECT * FROM t1 JOIN left_t ON t1.a = left_t.a").is_ok());
    }

    #[test]
    fn from_alias_without_as_with_join() {
        let s = parse("SELECT * FROM t x JOIN u y ON x.a = y.a").unwrap();
        assert_eq!(s.joins.len(), 1);
        assert_eq!(s.joins[0].table, "u");
        let s = parse("SELECT * FROM t x INNER JOIN u y ON x.a = y.a WHERE x.a = 1").unwrap();
        assert_eq!(s.joins[0].table, "u");
        assert!(s.where_.is_some());
        let s = parse("SELECT * FROM t JOIN u AS y ON t.a = y.a").unwrap();
        assert_eq!(s.joins[0].table, "u");
        // #92: the alias is kept and becomes the qualifier tag.
        assert_eq!(s.joins[0].alias.as_deref(), Some("y"));
        assert_eq!((s.from.tag(), s.joins[0].tag()), ("t".into(), "y".into()));
        let s = parse("SELECT * FROM t x JOIN u ON x.a = u.a").unwrap();
        assert_eq!(
            (
                s.from.name.as_str(),
                s.from.tag().as_str(),
                s.joins[0].tag().as_str()
            ),
            ("t", "x", "u")
        );
    }

    #[test]
    fn keywords_after_table_are_not_aliases() {
        let s = parse("SELECT * FROM t WHERE a = 1").unwrap();
        assert!(s.where_.is_some());
        let s = parse("SELECT * FROM t LIMIT 1").unwrap();
        assert_eq!(s.limit, Some(1));
        let s = parse("SELECT * FROM t ORDER BY a").unwrap();
        assert_eq!(s.order_by.len(), 1);
        let s = parse("SELECT * FROM t GROUP BY a").unwrap();
        assert_eq!(s.group_by, vec!["a".to_string()]);
        let s = parse("SELECT * FROM t JOIN u ON t.a = u.a").unwrap();
        assert_eq!(s.joins[0].table, "u");
        let s = parse("SELECT * FROM t INNER JOIN u ON t.a = u.a").unwrap();
        assert_eq!(s.joins.len(), 1);
        // identifiers that merely start with a keyword are valid aliases
        assert!(parse("SELECT * FROM t order_x").is_ok());
        assert!(parse("SELECT * FROM t AS").is_err());
    }

    #[test]
    fn unicode_identifiers_in_all_positions() {
        let s = parse(
            "SELECT 名前, 地域.売上 AS 合計 FROM 売上表 地域 \
             WHERE 価格 > 100 GROUP BY 地域 ORDER BY 価格 DESC",
        )
        .unwrap();
        assert_eq!(
            s.select[0],
            SelectItem::Expr(Expr::Column("名前".into()), None)
        );
        assert_eq!(s.order_by[0].column, "価格");
        assert_eq!(s.group_by, vec!["地域".to_string()]);
    }

    #[test]
    fn identifiers_are_nfc_normalized() {
        // NFD `カ` + U+3099 written in SQL equals NFC `ガ`
        let nfd = "\u{30AB}\u{3099}";
        let s = parse(&format!(
            "SELECT {nfd} AS {nfd} FROM t GROUP BY {nfd} ORDER BY {nfd}"
        ));
        let s = s.unwrap();
        assert_eq!(
            s.select[0],
            SelectItem::Expr(Expr::Column("\u{30AC}".into()), Some("\u{30AC}".into()))
        );
        assert_eq!(s.order_by[0].column, "\u{30AC}");
        assert_eq!(s.group_by, vec!["\u{30AC}".to_string()]);
    }

    #[test]
    fn keyword_followed_by_unicode_is_one_identifier() {
        // `SELECT名前` is a single identifier, not SELECT + 名前
        assert!(parse("SELECT名前 FROM t").is_err());
        assert!(parse("SELECT a FROM t WHERE x = 1 ORDERさ BY a").is_err());
        // identifier that starts with a keyword and continues with Unicode
        let s = parse("SELECT ORDER名 FROM t").unwrap();
        assert_eq!(
            s.select[0],
            SelectItem::Expr(Expr::Column("ORDER名".into()), None)
        );
        // Unicode directly after a keyword with a space still works
        assert!(parse("SELECT * FROM t WHERE 名前 = 'a' AND 価格 > 1").is_ok());
    }

    #[test]
    fn path_characters_are_not_identifier_characters() {
        for sql in [
            "SELECT * FROM a/b",
            "SELECT * FROM ..",
            "SELECT * FROM a\\b",
            "SELECT * FROM t JOIN ../x ON 1 = 1",
            "SELECT * FROM t JOIN 表/x ON 1 = 1",
            "SELECT * FROM t JOIN 表\\x ON 1 = 1",
        ] {
            assert!(parse(sql).is_err(), "{sql}");
        }
        // `.` never becomes part of a table name: `a.b` is not a valid table_ref
        assert!(parse("SELECT * FROM a.b").is_err());
    }

    #[test]
    fn double_quoted_names_are_syntax_errors_not_strings() {
        for sql in [
            "SELECT * FROM a WHERE \"v\" = 'x'",
            "SELECT \"v\" FROM a",
            "SELECT \"\" FROM a",
            "SELECT * FROM a WHERE v = \"x\"",
        ] {
            assert!(parse(sql).is_err(), "{sql}");
        }
        // single-quoted strings (incl. a double quote inside) still work
        assert_eq!(sel("'a\"b'"), Expr::Literal(Value::Str("a\"b".into())));
    }

    #[test]
    fn fullwidth_space_is_whitespace() {
        // U+3000 separates tokens like an ASCII space (#104)
        let a = parse("SELECT 名前\u{3000}FROM\u{3000}t").unwrap();
        let b = parse("SELECT 名前 FROM t").unwrap();
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
        assert!(parse("SELECT *\u{3000}FROM t\u{3000}WHERE\u{3000}a\u{3000}=\u{3000}1").is_ok());
    }

    #[test]
    fn fullwidth_space_splits_identifier_at_its_position() {
        // U+3000 is not an identifier char: the error is reported at `x`
        // (col 11), after the skipped U+3000, not at the U+3000 (col 10, pre-fix).
        let err = parse("SELECT 名前\u{3000}x FROM t")
            .unwrap_err()
            .to_string();
        assert!(err.contains("1:11"), "{err}");
    }

    #[test]
    fn fullwidth_space_inside_string_literal_is_unchanged() {
        // Behavior-preserving: also passes on pre-fix code (literals are not whitespace).
        let stmt = parse("SELECT * FROM t WHERE a = 'x\u{3000}y'").unwrap();
        match stmt.where_.unwrap() {
            Expr::BinOp { right, .. } => {
                assert_eq!(
                    format!("{right:?}"),
                    format!("{:?}", Expr::Literal(Value::Str("x\u{3000}y".to_string())))
                )
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    fn assert_too_deep(sql: &str) {
        let err = parse(sql).unwrap_err().to_string();
        assert!(err.contains("too deeply nested"), "unexpected error: {err}");
    }

    #[test]
    fn long_left_binop_chain_is_rejected_not_aborted() {
        // 30000 terms fit in 64KB; the left-deep AST used to overflow evaluate (#128).
        let sql = format!("SELECT 1{} AS s FROM a", "+1".repeat(30000));
        assert_too_deep(&sql);
        for op in ["-", "*", "/"] {
            assert_too_deep(&format!(
                "SELECT 1{} AS s FROM a",
                format!("{op}1").repeat(1100)
            ));
        }
        assert_too_deep(&format!("SELECT * FROM a WHERE x{}", " AND x".repeat(1100)));
    }

    #[test]
    fn moderate_binop_chain_still_parses() {
        nested_ok(&format!("SELECT 1{} AS s FROM a", "+1".repeat(400)));
    }

    #[test]
    fn fullwidth_space_does_not_bypass_nesting_limit() {
        // U+3000 is grammar whitespace (#115); it must not reset the run (#135).
        assert_too_deep(&format!(
            "SELECT * FROM t WHERE {}a = 1",
            "NOT\u{3000}".repeat(200)
        ));
        assert_too_deep(&format!(
            "SELECT * FROM t WHERE a = {}1",
            "-\u{3000}".repeat(200)
        ));
    }

    #[test]
    fn nested_parens_and_chains_accumulate_depth() {
        // 40 parens x 20 terms: each level is under its own limit, but the
        // tree is ~800 deep (#138).
        let mut e = String::from("1");
        for _ in 0..40 {
            e = format!("({e}{})", "+1".repeat(19));
        }
        assert_too_deep(&format!("SELECT {e} AS s FROM a"));
    }

    #[test]
    fn chain_boundary_is_same_for_all_operators() {
        let ok = |sql: String| {
            parse(&sql).unwrap();
        };
        for op in ["+", "-", "*", "/"] {
            ok(format!(
                "SELECT 1{} AS s FROM a",
                format!("{op}1").repeat(499)
            ));
            assert_too_deep(&format!(
                "SELECT 1{} AS s FROM a",
                format!("{op}1").repeat(500)
            ));
        }
        for op in ["AND", "OR"] {
            ok(format!(
                "SELECT * FROM a WHERE x{}",
                format!(" {op} x").repeat(499)
            ));
            assert_too_deep(&format!(
                "SELECT * FROM a WHERE x{}",
                format!(" {op} x").repeat(500)
            ));
        }
    }

    /// Largest chain length `n` for which `build(n)` parses.
    fn max_accepted(build: impl Fn(usize) -> String) -> usize {
        (0..600)
            .take_while(|&n| parse(&build(n)).is_ok())
            .last()
            .unwrap()
    }

    #[test]
    fn comparison_charges_both_sides_alike() {
        // A chain on the left of `<` used to be one level cheaper than on the
        // right, because the left was parsed before the comparison was charged.
        let left = max_accepted(|n| format!("SELECT * FROM a WHERE (x{}) < 1", "+1".repeat(n)));
        let right = max_accepted(|n| format!("SELECT * FROM a WHERE 1 < (x{})", "+1".repeat(n)));
        assert_eq!(left, right);
        // 1 (comparison) + 1 (parens) + n (chain) must stay below 500.
        assert_eq!(left, 497);
        assert_too_deep(&format!(
            "SELECT * FROM a WHERE (x{}) < 1",
            "+1".repeat(left + 1)
        ));
        // Without a comparison nothing is charged for it.
        parse(&format!("SELECT * FROM a WHERE x{}", "+1".repeat(499))).unwrap();
    }
}
