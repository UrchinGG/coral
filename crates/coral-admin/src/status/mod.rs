use serde::Serialize;
use tracing::warn;

use crate::error::AdminError;

pub mod abuse;
pub mod budgets;
pub mod health;
pub mod signals;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub part: &'static str,
    pub code: &'static str,
}

/// Reads each part on its own, so one failing part blanks only itself.
#[derive(Debug, Default, Serialize)]
#[serde(transparent)]
pub struct Failures(Vec<Failure>);

impl Failures {
    pub fn read<T>(&mut self, part: &'static str, outcome: Result<T, AdminError>) -> Option<T> {
        outcome
            .inspect_err(|error| {
                warn!(%error, part, "read a status part");
                self.0.push(Failure {
                    part,
                    code: error.code(),
                });
            })
            .ok()
    }
}
