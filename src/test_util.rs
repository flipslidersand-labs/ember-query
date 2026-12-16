//! Test doubles shared by unit tests across modules.

use crate::executor::Executor;
use anyhow::Result;
use arrow::datatypes::SchemaRef;
use arrow::record_batch::RecordBatch;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Stub executor that yields prepared batches in order and counts `next()` calls.
pub struct VecExec {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    pub calls: Arc<AtomicUsize>,
}

impl VecExec {
    pub fn new(schema: SchemaRef, batches: Vec<RecordBatch>) -> Self {
        VecExec {
            schema,
            batches,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl Executor for VecExec {
    fn next(&mut self) -> Result<Option<RecordBatch>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(if self.batches.is_empty() {
            None
        } else {
            Some(self.batches.remove(0))
        })
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
}

/// Temp CSV that is removed on drop.
pub struct TmpCsv(pub PathBuf);

impl TmpCsv {
    pub fn new(content: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "ember_query_test_{}_{}.csv",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(&p, content).unwrap();
        TmpCsv(p)
    }

    pub fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TmpCsv {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
