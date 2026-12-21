//! Candidate 1: the lossy control. Parse with `serde-saphyr` into an order-keeping
//! `serde_json::Value`, edit the data, write it back with `serde-saphyr`.

use serde_json::Value;

use crate::ops::{Candidate, Op, Outcome, apply_value};

pub struct SerdeValue;

impl Candidate for SerdeValue {
    fn name(&self) -> &'static str {
        "serde-saphyr (Value)"
    }

    fn run(&self, src: &str, op: &Op) -> Outcome {
        let mut value: Value = match serde_saphyr::from_str(src) {
            Ok(v) => v,
            Err(e) => return Outcome::Failed(format!("load: {e}")),
        };
        if let Err(e) = apply_value(&mut value, op) {
            return Outcome::Failed(e);
        }
        match serde_saphyr::to_string(&value) {
            Ok(text) => Outcome::text(text),
            Err(e) => Outcome::Failed(format!("save: {e}")),
        }
    }
}
