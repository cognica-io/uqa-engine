//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::sync::Arc;
use uqa_sql::{catalog::dependencies::ObjectAddress, SQLError};

/// Input to a session's security label provider after the object's ownership check.
pub struct SecurityLabelCheck<'a> {
    pub object: ObjectAddress,
    pub role: &'a str,
    pub superuser: bool,
    pub label: Option<&'a str>,
}

pub type LabelProvider = Arc<dyn Fn(SecurityLabelCheck<'_>) -> Result<(), SQLError> + Send + Sync>;

#[derive(Default)]
pub struct SecurityLabelProviders(Vec<(String, LabelProvider)>);

impl SecurityLabelProviders {
    /// Explicit selection uses the first registration for the name, as in `PostgreSQL`.
    pub fn register(&mut self, name: String, callback: LabelProvider) -> Result<(), SQLError> {
        if name.is_empty() || name.contains('\0') {
            return Err(invalid("invalid security label provider name".into()));
        }
        self.0.push((name, callback));
        Ok(())
    }

    pub fn resolve(&self, name: Option<&str>) -> Result<(String, LabelProvider), SQLError> {
        let entry = if let Some(name) = name {
            self.0
                .iter()
                .find(|(registered, _)| registered == name)
                .ok_or_else(|| {
                    invalid(format!("security label provider \"{name}\" is not loaded"))
                })?
        } else {
            match self.0.as_slice() {
                [entry] => entry,
                [] => {
                    return Err(invalid(
                        "no security label providers have been loaded".into(),
                    ))
                }
                _ => return Err(invalid(
                    "must specify provider when multiple security label providers have been loaded"
                        .into(),
                )),
            }
        };
        Ok((entry.0.clone(), Arc::clone(&entry.1)))
    }
}

fn invalid(message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message,
    }
}
