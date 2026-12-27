//! A query engine whose answers the test sets.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use blok_alerting::{Labels, QueryEngine, Sample};
use blok_domain::BlokError;

#[derive(Debug, Default)]
pub struct FakeEngine {
    answers: Mutex<BTreeMap<String, Result<Vec<Sample>, String>>>,
    pub missing: Option<String>,
}

impl FakeEngine {
    pub fn set(&self, expr: &str, samples: Vec<Sample>) {
        self.answers
            .lock()
            .unwrap()
            .insert(expr.to_owned(), Ok(samples));
    }

    pub fn fail(&self, expr: &str, message: &str) {
        self.answers
            .lock()
            .unwrap()
            .insert(expr.to_owned(), Err(message.to_owned()));
    }
}

impl QueryEngine for FakeEngine {
    fn missing(&self) -> Option<&str> {
        self.missing.as_deref()
    }

    fn instant(&self, expr: &str, _at_ms: i64) -> Result<Vec<Sample>, BlokError> {
        match self.answers.lock().unwrap().get(expr) {
            Some(Ok(samples)) => Ok(samples.clone()),
            Some(Err(message)) => Err(BlokError::invalid_input(message.clone(), "test")),
            None => Ok(Vec::new()),
        }
    }
}

pub fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

pub fn sample(pairs: &[(&str, &str)], value: f64) -> Sample {
    Sample {
        labels: labels(pairs),
        value,
    }
}

pub const S: i64 = 1_000;
pub const M: i64 = 60_000;
