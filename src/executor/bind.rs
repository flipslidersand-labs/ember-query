//! 束縛: 式を入力スキーマに対して executor 構築時に 1 回だけ検査する。
//!
//! 型は空バッチで 1 回評価して得る(arrow の kernel が唯一の型規則)。
//! 0 行入力でも列の存在と述語の型が検査される。

use anyhow::{anyhow, Result};
use arrow::datatypes::{DataType, SchemaRef};
use arrow::record_batch::RecordBatch;

use super::{evaluate, evaluate_bool, resolve_column};
use crate::sql::ast::{Expr, Value};

/// スキーマに対して検査済みの真偽値述語。
pub struct BoundPredicate {
    expr: Expr,
}

/// `expr` を `schema` に対して束縛する。列が無い・真偽値でない場合は Err。
/// `WHERE NULL`(NULL リテラル)は全行を落とす述語として許す。
pub fn bind_predicate(expr: Expr, schema: SchemaRef) -> Result<BoundPredicate> {
    let empty = RecordBatch::new_empty(schema);
    let arr = evaluate(&empty, &expr)?;
    if arr.data_type() != &DataType::Boolean && !matches!(expr, Expr::Literal(Value::Null)) {
        return Err(anyhow!(
            "predicate did not evaluate to boolean; got {:?}",
            arr.data_type()
        ));
    }
    Ok(BoundPredicate { expr })
}

impl BoundPredicate {
    /// 非空バッチに対する真偽値マスクを返す。
    pub fn eval(&self, batch: &RecordBatch) -> Result<arrow::array::BooleanArray> {
        evaluate_bool(batch, &self.expr)
    }
}

/// 射影式を `schema` に対して束縛し、出力型を返す。列が無い・型が合わない場合は Err。
/// 集約を含む式は ProjectExec では評価できないので `None`(検査対象外)。
pub fn bind_projection(expr: &Expr, schema: &SchemaRef) -> Result<Option<DataType>> {
    if crate::planner::logical::contains_agg(expr) {
        return Ok(None);
    }
    let empty = RecordBatch::new_empty(schema.clone());
    Ok(Some(evaluate(&empty, expr)?.data_type().clone()))
}

/// ORDER BY の列を `schema` に対して束縛し、列の添字を返す。
/// 列が無い・並べ替えに対応しない型の場合は Err(入力が 0 行でも検出する)。
pub fn bind_sort_key(schema: &SchemaRef, column: &str) -> Result<usize> {
    let idx = resolve_column(schema, column)
        .map_err(|e| anyhow!("ORDER BY column '{}': {}", column, e))?;
    let dt = schema.field(idx).data_type();
    if !matches!(
        dt,
        DataType::Int64 | DataType::Float64 | DataType::Utf8 | DataType::Boolean
    ) {
        return Err(anyhow!("ORDER BY on column type {:?} is not supported", dt));
    }
    Ok(idx)
}
