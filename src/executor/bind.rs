//! 束縛: 式を入力スキーマに対して executor 構築時に 1 回だけ検査する。
//!
//! 型は空バッチで 1 回評価して得る(arrow の kernel が唯一の型規則)。
//! 0 行入力でも列の存在と述語の型が検査される。

use anyhow::{anyhow, Result};
use arrow::array::ArrayRef;
use arrow::datatypes::{DataType, SchemaRef};
use arrow::record_batch::RecordBatch;

use super::{evaluate, evaluate_bool, resolve_column};
use crate::sql::ast::{AggFunc, Expr, Value};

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

/// 列名を `schema` に対して束縛し、列の添字を返す。列が無い・曖昧な場合は Err。
pub fn bind_column(schema: &SchemaRef, column: &str) -> Result<usize> {
    resolve_column(schema, column)
}

/// スキーマに対して検査済みの集約引数。
pub struct BoundAggArg {
    /// 引数が単純な列参照のときの添字(バッチごとの名前解決を避ける)
    column: Option<usize>,
    /// 集約の出力型
    pub out_type: DataType,
}

/// 集約の引数式を `schema` に対して束縛する。列が無い・型が合わない場合は Err。
/// 引数の型は空バッチで 1 回評価して得る。
pub fn bind_agg_arg(
    func: &AggFunc,
    expr: &Expr,
    schema: &SchemaRef,
    name: &str,
) -> Result<BoundAggArg> {
    let empty = RecordBatch::new_empty(schema.clone());
    let arg_dt = evaluate(&empty, expr)?.data_type().clone();
    let ok = match func {
        AggFunc::Count => true,
        AggFunc::Sum | AggFunc::Avg => matches!(arg_dt, DataType::Int64 | DataType::Float64),
        AggFunc::Min | AggFunc::Max => {
            matches!(arg_dt, DataType::Int64 | DataType::Float64 | DataType::Utf8)
        }
    };
    if !ok {
        return Err(anyhow!(
            "type error: {:?} is not supported for {:?} (column '{}')",
            arg_dt,
            func,
            name
        ));
    }
    let column = match expr {
        Expr::Column(c) => Some(resolve_column(schema, c)?),
        _ => None,
    };
    let out_type = match func {
        AggFunc::Count => DataType::Int64,
        AggFunc::Avg => DataType::Float64,
        _ => arg_dt,
    };
    Ok(BoundAggArg { column, out_type })
}

impl BoundAggArg {
    /// 非空バッチに対する引数の値を返す。
    pub fn eval(&self, batch: &RecordBatch, expr: &Expr) -> Result<ArrayRef> {
        match self.column {
            Some(i) => Ok(batch.column(i).clone()),
            None => evaluate(batch, expr),
        }
    }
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
