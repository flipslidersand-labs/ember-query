use anyhow::Result;
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use std::sync::Arc;

use super::bind::bind_projection;
use super::{evaluate, resolve_column, Executor};
use crate::sql::ast::{Expr, SelectItem};

/// An output column: an input column by position, or an expression.
enum Proj {
    /// From `SELECT *`. Bound by position so a self-JOIN's `id` and
    /// `right_id`, both tagged `t1.id`, stay distinct (#92).
    Input(usize),
    Expr(Expr),
}

pub struct ProjectExec {
    input: Box<dyn Executor>,
    /// (output field name, source)
    projections: Vec<(String, Proj)>,
    out_schema: SchemaRef,
}

impl ProjectExec {
    pub fn new(input: Box<dyn Executor>, exprs: Vec<SelectItem>) -> Result<Self> {
        let in_schema = input.schema();

        let mut projections: Vec<(String, Proj)> = Vec::new();

        for item in &exprs {
            match item {
                SelectItem::Wildcard => {
                    // Expand all columns
                    for (i, field) in in_schema.fields().iter().enumerate() {
                        projections.push((field.name().clone(), Proj::Input(i)));
                    }
                }
                SelectItem::Expr(expr, alias) => {
                    let name = alias.clone().unwrap_or_else(|| expr_name(expr));
                    projections.push((name, Proj::Expr(expr.clone())));
                }
            }
        }

        // Build output schema. 式は構築時に 1 回束縛し、0 行入力でも
        // 存在しない列・型エラーを検出する(出力型も束縛の結果を使う)。
        let mut fields: Vec<Field> = Vec::with_capacity(projections.len());
        for (name, proj) in &projections {
            let field = match proj {
                // Keeps the source tag so a Sort above can still resolve `t.col`.
                Proj::Input(i) => {
                    let src = in_schema.field(*i);
                    Field::new(name, src.data_type().clone(), true)
                        .with_metadata(src.metadata().clone())
                }
                Proj::Expr(expr) => {
                    // 集約を含む式は束縛対象外で、従来どおり Utf8。
                    let dt = bind_projection(expr, &in_schema)?.unwrap_or(DataType::Utf8);
                    let f = Field::new(name, dt, true);
                    // A plain, unaliased column keeps its source tag so a Sort above can
                    // still resolve `t.col` (e.g. `SELECT t2.id ... ORDER BY t2.id`).
                    match expr {
                        Expr::Column(c) => match resolve_column(&in_schema, c) {
                            Ok(i) if c == name || in_schema.field(i).name() == name => {
                                f.with_metadata(in_schema.field(i).metadata().clone())
                            }
                            _ => f,
                        },
                        _ => f,
                    }
                }
            };
            fields.push(field);
        }

        let out_schema = Arc::new(Schema::new(fields));

        Ok(Self {
            input,
            projections,
            out_schema,
        })
    }
}

impl Executor for ProjectExec {
    fn schema(&self) -> SchemaRef {
        self.out_schema.clone()
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        match self.input.next()? {
            None => Ok(None),
            Some(batch) => {
                let columns = self
                    .projections
                    .iter()
                    .map(|(_, proj)| match proj {
                        Proj::Input(i) => Ok(batch.column(*i).clone()),
                        Proj::Expr(expr) => evaluate(&batch, expr),
                    })
                    .collect::<Result<Vec<_>>>()?;

                RecordBatch::try_new(self.out_schema.clone(), columns)
                    .map(Some)
                    .map_err(anyhow::Error::from)
            }
        }
    }
}

fn expr_name(expr: &Expr) -> String {
    match expr {
        Expr::Column(name) => name.clone(),
        Expr::Literal(val) => format!("{:?}", val),
        Expr::Agg { func, expr: _ } => format!("{:?}", func).to_lowercase(),
        _ => "expr".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::ast::{BinOp, Value};

    struct Empty(SchemaRef);

    impl Executor for Empty {
        fn next(&mut self) -> Result<Option<RecordBatch>> {
            Ok(None)
        }
        fn schema(&self) -> SchemaRef {
            self.0.clone()
        }
    }

    fn input() -> Box<dyn Executor> {
        Box::new(Empty(Arc::new(Schema::new(vec![
            Field::new("name", DataType::Utf8, true),
            Field::new("price", DataType::Float64, true),
        ]))))
    }

    fn item(e: Expr) -> Vec<SelectItem> {
        vec![SelectItem::Expr(e, None)]
    }

    #[test]
    fn unknown_column_errors_with_zero_rows() {
        assert!(ProjectExec::new(input(), item(Expr::Column("nope".into()))).is_err());
    }

    #[test]
    fn type_error_in_expr_errors_with_zero_rows() {
        let e = Expr::BinOp {
            op: BinOp::Add,
            left: Box::new(Expr::Column("name".into())),
            right: Box::new(Expr::Literal(Value::Int(1))),
        };
        assert!(ProjectExec::new(input(), item(e)).is_err());
    }

    #[test]
    fn output_type_comes_from_binding() {
        let e = Expr::BinOp {
            op: BinOp::Add,
            left: Box::new(Expr::Column("price".into())),
            right: Box::new(Expr::Literal(Value::Int(1))),
        };
        let p = ProjectExec::new(input(), item(e)).unwrap();
        assert_eq!(p.schema().field(0).data_type(), &DataType::Float64);
    }
}
