//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependencies of user-defined types, as `GenerateTypeDependencies` records them for enums, domains, composite types and their array types, `heap_create_with_catalog` for a composite type's attributes, and `domainAddConstraint` for domain constraints.

use super::{ColumnScope, ConstraintOwner, DependencyBuilder, MemberObject, References};
use uqa_sql::catalog::dependencies::{
    DependencyKind, ObjectAddress, CAST_CLASS, COLLATION_CLASS, CONSTRAINT_CLASS, OPCLASS_CLASS,
    PROCEDURE_CLASS, RELATION_CLASS, TYPE_CLASS,
};
use uqa_sql::SQLError;

impl DependencyBuilder<'_> {
    pub(super) fn record_type_support(&mut self) {
        use uqa_sql::catalog::dependencies::{NAMESPACE_CLASS, OPERATOR_CLASS};
        for (&oid, row) in self.catalog.snapshot().definitions.operators.iter() {
            let mut references = References::default();
            references.add(ObjectAddress::whole(NAMESPACE_CLASS, row.namespace.get()));
            for target in row.dependencies() {
                references.add(target);
            }
            self.recorder.record_references(
                ObjectAddress::whole(OPERATOR_CLASS, oid),
                references,
                DependencyKind::Normal,
            );
        }
        for (&key, row) in self.catalog.snapshot().definitions.casts.iter() {
            let mut references = References::default();
            for target in row.references(key) {
                references.add(target);
            }
            self.recorder.record_references(
                ObjectAddress::whole(CAST_CLASS, row.oid.get()),
                references,
                DependencyKind::Normal,
            );
        }
        for (&key, row) in self.catalog.snapshot().definitions.transforms.iter() {
            let mut references = References::default();
            for target in row.references(key) {
                references.add(target);
            }
            self.recorder.record_references(
                ObjectAddress::whole(
                    uqa_sql::catalog::dependencies::TRANSFORM_CLASS,
                    row.oid.get(),
                ),
                references,
                DependencyKind::Normal,
            );
        }
    }
    pub(super) fn record_types(&mut self) -> Result<(), SQLError> {
        let catalog = self.catalog;
        for (element, array) in super::super::ag_catalog::catalog_type_arrays() {
            self.record_array_type(array, element);
        }
        for definition in catalog.shells() {
            let ty = ObjectAddress::whole(TYPE_CLASS, definition.oid);
            self.record_namespace(ty, &definition.identity.schema);
            if let Some(base) = &definition.definition {
                let metadata = base.metadata;
                self.record_array_type(metadata.array_oid, definition.oid);
                for oid in metadata.procedure_oids() {
                    self.recorder.record(
                        ty,
                        ObjectAddress::whole(PROCEDURE_CLASS, oid),
                        DependencyKind::Normal,
                    );
                }
                for (class, oid) in [
                    (TYPE_CLASS, metadata.hooks.element),
                    (COLLATION_CLASS, metadata.collation_oid),
                ] {
                    if oid != 0 {
                        self.recorder.record(
                            ty,
                            ObjectAddress::whole(class, oid),
                            DependencyKind::Normal,
                        );
                    }
                }
            }
        }
        for definition in catalog.enums() {
            // `EnumValuesCreate`: the array type, then the enum.
            self.record_array_type(definition.array_oid, definition.oid);
            let enum_type = ObjectAddress::whole(TYPE_CLASS, definition.oid);
            self.record_namespace(enum_type, &definition.identity.schema);
        }
        for definition in catalog.ranges() {
            self.record_range(definition)?;
        }
        for definition in catalog.composites() {
            // `heap_create_with_catalog`: each attribute depends on its type; `AddNewRelationType`: the array type, and then the row type, which a standalone composite relation belongs to.
            for attribute in definition.live_attributes() {
                let mut references = References::default();
                if let Ok(ty) =
                    u32::try_from(uqa_sql::catalog::type_metadata::pg_type_oid(&attribute.ty))
                {
                    references.add_type(ty);
                }
                self.recorder.record_references(
                    ObjectAddress::column(definition.relation_oid, i32::from(attribute.number)),
                    references,
                    DependencyKind::Normal,
                );
            }
            self.record_array_type(definition.array_oid, definition.oid);
            let composite_type = ObjectAddress::whole(TYPE_CLASS, definition.oid);
            self.record_namespace(composite_type, &definition.identity.schema);
            self.recorder.record(
                ObjectAddress::whole(RELATION_CLASS, definition.relation_oid),
                composite_type,
                DependencyKind::Internal,
            );
        }
        for domain in catalog.domains() {
            let domain_type = ObjectAddress::whole(TYPE_CLASS, domain.oid);
            let array = super::catalog_oid(uqa_sql::catalog::type_metadata::pg_domain_array_oid(
                domain.oid,
                domain.array_oid,
            ))?;
            self.record_array_type(array, domain.oid);
            // The domain's namespace and base type, then its default.
            self.record_namespace(domain_type, &domain.identity.schema);
            let mut references = References::default();
            if let Ok(base) = u32::try_from(uqa_sql::catalog::type_metadata::pg_type_oid(
                &domain.definition.base,
            )) {
                references.add_type(base);
            }
            self.recorder
                .record_references(domain_type, references, DependencyKind::Normal);
            if let Some(default) = &domain.definition.default {
                // `DefineDomain` coerces the default to the base type.
                let mut references = References::default();
                self.expressions().collect_assigned(
                    default,
                    &domain.definition.base,
                    (ColumnScope::None, &[]),
                    &mut references,
                )?;
                self.recorder
                    .record_references(domain_type, references, DependencyKind::Normal);
            }
            self.record_domain_constraints(domain)?;
        }
        Ok(())
    }

    fn record_range(
        &mut self,
        definition: &uqa_sql::catalog::range_type::StoredRange,
    ) -> Result<(), SQLError> {
        let range = ObjectAddress::whole(TYPE_CLASS, definition.oid);
        let multirange = ObjectAddress::whole(TYPE_CLASS, definition.multirange.oid);
        self.record_array_type(definition.array_oid, definition.oid);
        self.record_array_type(definition.multirange.array_oid, definition.multirange.oid);
        self.record_namespace(range, &definition.identity.schema);
        self.record_namespace(multirange, &definition.multirange.identity.schema);
        self.recorder
            .record(multirange, range, DependencyKind::Internal);
        if let Some(constructors) = definition.constructor_oids {
            use uqa_sql::catalog::range_type::constructors::RANGE_CONSTRUCTORS;
            for (oid, constructor) in constructors.into_iter().zip(&RANGE_CONSTRUCTORS) {
                let Some(routine) = self.catalog.sql_function_by_oid(oid)? else {
                    continue;
                };
                if !constructor.owns_routine(definition, &routine.def) {
                    continue;
                }
                let owner = if constructor.multirange {
                    multirange
                } else {
                    range
                };
                self.recorder.record(
                    ObjectAddress::whole(PROCEDURE_CLASS, oid),
                    owner,
                    DependencyKind::Internal,
                );
            }
        }
        if let Some(cast) = definition.cast() {
            let address = ObjectAddress::whole(CAST_CLASS, cast.oid);
            for dependency in [
                range,
                multirange,
                ObjectAddress::whole(PROCEDURE_CLASS, cast.function),
            ] {
                self.recorder
                    .record(address, dependency, DependencyKind::Internal);
            }
        }
        for (class, oid) in [
            (
                TYPE_CLASS,
                super::catalog_oid(uqa_sql::catalog::type_metadata::pg_type_oid(
                    &definition.subtype,
                ))?,
            ),
            (OPCLASS_CLASS, definition.subtype_operator_class),
            (COLLATION_CLASS, definition.collation_oid),
            (PROCEDURE_CLASS, definition.canonical_oid.unwrap_or(0)),
            (
                PROCEDURE_CLASS,
                definition.subtype_difference_oid.unwrap_or(0),
            ),
        ] {
            if oid != 0 {
                self.recorder.record(
                    range,
                    ObjectAddress::whole(class, oid),
                    DependencyKind::Normal,
                );
            }
        }
        Ok(())
    }

    fn record_domain_constraints(
        &mut self,
        domain: &uqa_sql::catalog::domain::StoredDomain,
    ) -> Result<(), SQLError> {
        let domain_type = ObjectAddress::whole(TYPE_CLASS, domain.oid);
        let not_null = domain.definition.not_null.iter().map(|constraint| {
            (
                constraint.name.as_deref(),
                constraint.catalog_identity,
                None,
            )
        });
        let checks = domain.definition.checks.iter().map(|constraint| {
            (
                constraint.name.as_deref(),
                constraint.catalog_identity,
                Some(&constraint.expression),
            )
        });
        for (name, identity, expression) in not_null.chain(checks).collect::<Vec<_>>() {
            let (Some(name), Some(identity)) = (name, identity) else {
                return Err(SQLError::Internal(format!(
                    "constraint of domain {} has no catalog identity",
                    domain.identity.qualified_name()
                )));
            };
            let oid = super::catalog_oid(identity.oid)?;
            self.objects.add_member(
                CONSTRAINT_CLASS,
                oid,
                MemberObject::Constraint {
                    name: name.to_string(),
                    owner: ConstraintOwner::Domain(domain.oid),
                    not_null: expression.is_none(),
                },
            );
            let constraint = ObjectAddress::whole(CONSTRAINT_CLASS, oid);
            self.recorder
                .record(constraint, domain_type, DependencyKind::Auto);
            if let Some(expression) = expression {
                let mut references = References::default();
                self.expressions().collect(
                    expression,
                    ColumnScope::Domain(&domain.definition.base),
                    &mut references,
                )?;
                self.recorder
                    .record_references(constraint, references, DependencyKind::Normal);
            }
        }
        Ok(())
    }

    /// An implicitly created array type is part of its element type.
    fn record_array_type(&mut self, array: u32, element: u32) {
        self.recorder.record(
            ObjectAddress::whole(TYPE_CLASS, array),
            ObjectAddress::whole(TYPE_CLASS, element),
            DependencyKind::Internal,
        );
    }
}
