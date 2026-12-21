//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Object diagnostics carried independently of localized SQL messages.

use super::SQLError;

/// The five object name fields in `PostgreSQL` error and notice responses.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiagnosticObjects {
    pub schema: Option<String>,
    pub table: Option<String>,
    pub column: Option<String>,
    pub data_type: Option<String>,
    pub constraint: Option<String>,
}

impl uqa_core::memory::ObserveAllocations for DiagnosticObjects {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.schema)?;
        observer.child(&self.table)?;
        observer.child(&self.column)?;
        observer.child(&self.data_type)?;
        observer.child(&self.constraint)
    }
}

impl DiagnosticObjects {
    #[must_use]
    pub fn relation(identity: &uqa_core::RelationIdentity) -> Self {
        Self {
            schema: Some(identity.schema.clone()),
            table: Some(identity.name.clone()),
            ..Self::default()
        }
    }

    /// Decode the physical catalog key with the same quoting rules as storage.
    pub fn table(table: &str) -> Result<Self, SQLError> {
        let identity =
            uqa_core::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
        Ok(Self {
            schema: Some(identity.schema),
            table: Some(identity.name),
            ..Self::default()
        })
    }

    #[must_use]
    pub fn with_column(mut self, column: &str) -> Self {
        self.column = Some(column.to_owned());
        self
    }

    #[must_use]
    pub fn with_constraint(mut self, name: &str) -> Self {
        self.constraint = Some(name.to_owned());
        self
    }

    pub fn into_fields(self) -> Option<Box<Self>> {
        (self != Self::default()).then(|| Box::new(self))
    }
}

impl SQLError {
    #[must_use]
    pub fn on_table_constraint(self, table: &str, constraint: &str) -> Self {
        match DiagnosticObjects::table(table) {
            Ok(names) => self.with_objects(names.with_constraint(constraint)),
            Err(error) => error,
        }
    }

    #[must_use]
    pub fn on_table(self, table: &str) -> Self {
        match DiagnosticObjects::table(table) {
            Ok(names) => self.with_objects(names),
            Err(error) => error,
        }
    }

    #[must_use]
    pub fn with_objects(self, names: DiagnosticObjects) -> Self {
        match names.into_fields() {
            Some(names) => Self::Objects {
                source: Box::new(self),
                names,
            },
            None => self,
        }
    }
    #[must_use]
    pub fn objects(&self) -> Option<&DiagnosticObjects> {
        match self {
            Self::Objects { names, .. } => Some(names),
            Self::RetainedRoutine(source) => source.error.objects(),
            Self::Context { source, .. }
            | Self::Position { source, .. }
            | Self::InternalPosition { source, .. }
            | Self::Cleanup { source, .. } => source.objects(),
            _ => None,
        }
    }
}
