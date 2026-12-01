//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve exact routine signatures from the same catalog identities for grants and transform declarations.

use crate::catalog::projection::user_routine_catalog_oid;
use crate::catalog::CatalogReadView;
use std::sync::Arc;
use uqa_sql::routines::lifecycle::{
    names::{RoutineCatalogIdentity, RoutineNameCatalog},
    RoutineRegistry,
};
use uqa_sql::{ast::AlterRoutineKind, SQLError};

#[derive(Clone)]
pub(crate) enum RoutineTarget {
    User(uqa_sql::routines::SQLRoutine),
    Builtin(crate::catalog::projection::BuiltinRoutineIdentity),
}
pub(crate) struct RoutineTargets {
    pub identities: Vec<RoutineCatalogIdentity>,
    pub targets: Vec<RoutineTarget>,
}

impl RoutineTargets {
    pub fn collect(
        routines: &RoutineRegistry,
        catalog: &CatalogReadView,
    ) -> Result<Self, SQLError> {
        let mut targets = Vec::new();
        let mut identities = Vec::new();
        for (name, overloads) in routines {
            for routine in overloads {
                let oid = u32::try_from(user_routine_catalog_oid(routine)?)
                    .map_err(|error| SQLError::Internal(error.to_string()))?;
                let relation = uqa_core::RelationIdentity::from_legacy_name(name)
                    .map_err(SQLError::Internal)?;
                let argument_types = uqa_sql::routines::routine_signature_types(&routine.def)
                    .iter()
                    .map(|ty| crate::catalog::projection::catalog_routine_type_oid(catalog, ty))
                    .collect();
                identities.push(RoutineCatalogIdentity {
                    oid,
                    relation,
                    argument_types,
                    kind: if routine.def.is_procedure { 'p' } else { 'f' },
                });
                targets.push(RoutineTarget::User(Arc::clone(routine)));
            }
        }
        for routine in crate::catalog::projection::builtin_routine_identities() {
            identities.push(RoutineCatalogIdentity {
                oid: routine.oid,
                relation: uqa_core::RelationIdentity::new("pg_catalog", routine.name),
                argument_types: routine.argument_types.to_vec(),
                kind: routine.kind,
            });
            targets.push(RoutineTarget::Builtin(routine));
        }
        Ok(Self {
            identities,
            targets,
        })
    }

    pub fn named(
        &self,
        catalog: &CatalogReadView,
        names: &dyn RoutineNameCatalog,
        name: &str,
        types: Option<&[String]>,
        kind: AlterRoutineKind,
    ) -> Result<usize, SQLError> {
        let oids = types.map(|types| {
            types
                .iter()
                .map(|ty| crate::catalog::projection::catalog_routine_type_oid(catalog, ty))
                .collect::<Vec<_>>()
        });
        uqa_sql::routines::security::grants::targets::named(
            names,
            &self.identities,
            name,
            oids.as_deref(),
            types,
            kind,
        )
    }
}
