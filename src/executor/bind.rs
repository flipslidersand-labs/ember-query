//! 束縛: 式を入力スキーマに対して executor 構築時に 1 回だけ検査する。
//!
//! 型は空バッチで 1 回評価して得る(arrow の kernel が唯一の型規則)。
//! 0 行入力でも列の存在と述語の型が検査される。

use anyhow::{anyhow, Result};
use arrow::datatypes::{DataType, SchemaRef};
use arrow::record_batch::RecordBatch;

use super::{evaluate, evaluate_bool};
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
