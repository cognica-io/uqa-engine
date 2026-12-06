//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::resolution::RelationKind;
use crate::catalog::roles::RoleDefinitions;
use crate::catalog::roles::RoleReference;
use crate::{
    ast::{ColumnDef, FunctionBinding, TableHierarchy},
    binding::{
        snapshot::BindingSnapshot,
        stored_columns::{StoredColumnBindingContext, StoredColumnCatalog},
        stored_relations::{StoredQueryNamespace, StoredQuerySequences, StoredRelationCatalog},
        stored_routines::analysis::{CatalogRoutineAnalysisContext, CatalogRoutineScopes},
    },
    catalog::{
        regrole_dependencies::StoredRegroleResolver, security::table::TableACLPrivilege,
        stored_view::StoredView,
    },
    routines::{
        compilation::RoutineCompilationCatalog, merge_columns::StoredMergeColumnCatalog,
        registration::RoutineSupportAuthority, security::RoutineExecutionAuthority,
        RoutineResolution, SQLUserFunction,
    },
    semantics::{
        mutation_privileges::MutationPrivilegeCatalog,
        privileges::TargetSelectPrivilegeRequest,
        returning::{ReturningAnalysisContext, ReturningCatalog, ReturningScope},
        rules::action_binding::RuleSourceCatalog,
        view_privileges::ViewPrivilegeCatalog,
    },
    ColumnType, FunctionTypeResolver, RowSchema,
};
use std::sync::{Arc, Mutex};

pub(in crate::catalog::events::definition) struct Catalog {
    pub events: Mutex<Vec<String>>,
    pub kind: RelationKind,
    pub allow_owner: bool,
    pub allow_trigger: bool,
    pub routines: Vec<crate::routines::SQLRoutine>,
    pub columns: Option<Vec<ColumnDef>>,
}
impl Default for Catalog {
    fn default() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            kind: RelationKind::Table,
            allow_owner: true,
            allow_trigger: true,
            routines: vec![routine()],
            columns: None,
        }
    }
}
impl Catalog {
    pub fn record(&self, event: impl Into<String>) {
        self.events.lock().unwrap().push(event.into());
    }
    fn analysis_context(&self) -> crate::binding::BindingContext<'static> {
        let columns = self
            .columns
            .as_ref()
            .expect("declaration rejection must precede catalog binding");
        let mut context = crate::binding::fixture::empty_binding_context();
        context.catalog = crate::binding::fixture::catalog(std::collections::BTreeMap::from([
            (
                RelationIdentity::new("public", "items"),
                crate::binding::fixture::table_definition(columns.clone()),
            ),
            (
                RelationIdentity::new("public", "log"),
                crate::binding::fixture::table_definition(vec![ColumnDef::nullable(
                    "c",
                    ColumnType::Text,
                )]),
            ),
        ]));
        context
    }

    pub fn context(&self) -> EventAnalysisContext<'_> {
        EventAnalysisContext {
            catalog: self,
            relations: self,
            sources: self,
            routines: self,
            authority: self,
            privileges: self,
            foreign_privileges: self,
            columns: StoredColumnBindingContext {
                sources: self,
                merge: self,
            },
            returning: ReturningAnalysisContext {
                catalog: self,
                routines: self,
                aggregates: self,
                scope: self,
            },
            stored_routines: CatalogRoutineAnalysisContext {
                scopes: self,
                routines: self,
            },
            namespaces: self,
            sequences: self,
            regroles: self,
        }
    }
}
fn routine() -> crate::routines::SQLRoutine {
    let Statement::CreateFunction(mut def) = crate::compile("CREATE FUNCTION public.handler() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$").unwrap().remove(0) else {panic!("expected routine")};
    def.owner = Some(crate::catalog::roles::RoleIdentity {
        oid: 42,
        object_id: [42; 16],
    });
    let compiled = crate::routines::CompiledFunctionBody::PLpgSQL(
        crate::plpgsql::parse_function(&def).unwrap(),
    );
    SQLUserFunction::new(*def, crate::routines::RoutineBody::Bound(compiled.shared())).shared()
}
impl crate::catalog::resolution::RelationKindCatalog for Catalog {
    fn bound_relation_catalog_kind(
        &self,
        _: &uqa_core::RelationIdentity,
        kind: crate::catalog::resolution::RelationKind,
    ) -> Result<crate::catalog::resolution::CatalogRelationKind, crate::SQLError> {
        Ok(kind.into())
    }
}

impl EventRelationCatalog for Catalog {
    fn event_relation_owner(
        &self,
        relation: &RelationIdentity,
    ) -> Result<(crate::catalog::roles::RoleIdentity, &'static str), SQLError> {
        self.record(format!("owner:{}", relation.qualified_name()));
        Ok((
            crate::catalog::roles::RoleIdentity {
                oid: 42,
                object_id: [42; 16],
            },
            self.kind.description(),
        ))
    }
    fn view_kind(&self, _: &RelationIdentity) -> Option<StoredViewKind> {
        self.record("view-kind");
        match self.kind {
            RelationKind::View => Some(StoredViewKind::View),
            RelationKind::MaterializedView => Some(StoredViewKind::Materialized),
            _ => None,
        }
    }
    fn view(&self, _: &RelationIdentity) -> Option<StoredView> {
        panic!("unexpected view entry read")
    }
    fn foreign_columns(&self, _: &RelationIdentity) -> Option<Vec<ColumnDef>> {
        assert_eq!(
            self.kind,
            RelationKind::ForeignTable,
            "unexpected foreign entry read"
        );
        Some(self.columns.clone().expect("unexpected foreign entry read"))
    }
    fn restored_catalog_view_definition(&self, _: &str) -> Result<Option<StoredView>, SQLError> {
        panic!("unexpected restored view read")
    }
    fn stored_view_schema(&self, _: &StoredView) -> Result<RowSchema, SQLError> {
        panic!("unexpected view schema")
    }
    fn loaded_table_hierarchy(&self, _: &RelationIdentity) -> Option<TableHierarchy> {
        panic!("no transition declarations require hierarchy metadata")
    }
}
impl EventForeignPrivileges for Catalog {
    fn ensure_foreign_table_privilege(
        &self,
        _: &str,
        _: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        panic!("unexpected foreign privilege check")
    }
}
impl StoredRelationCatalog for Catalog {
    fn resolve_age_label_relation_name(&self, _: &str) -> Result<Option<String>, SQLError> {
        Ok(None)
    }
    fn resolve_visible_relation_kind(&self, name: &str) -> Result<RelationResolution, SQLError> {
        self.record(format!("visible:{name}"));
        Ok(RelationResolution::Found(
            if name.contains('.') {
                name.to_string()
            } else {
                format!("public.{name}")
            },
            self.kind,
        ))
    }
    fn resolve_loaded_visible_relation_kind(
        &self,
        _: &str,
    ) -> Result<RelationResolution, SQLError> {
        panic!("unexpected loaded-name lookup")
    }
    fn resolve_bound_relation_kind(&self, name: &str) -> Result<RelationResolution, SQLError> {
        self.record(format!("bound:{name}"));
        Ok(RelationResolution::Found(
            if name.contains('.') {
                name.to_string()
            } else {
                format!("public.{name}")
            },
            self.kind,
        ))
    }
}
impl FunctionTypeResolver for Catalog {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        panic!("unexpected function type query")
    }
}
impl RoutineResolution for Catalog {
    fn lookup_visible_sql_functions(
        &self,
        name: &str,
    ) -> Result<Option<Vec<crate::routines::SQLRoutine>>, SQLError> {
        self.record(format!("routine-visible:{name}"));
        Ok(Some(self.routines.clone()))
    }
    fn lookup_bound_sql_functions(&self, name: &str) -> Option<Vec<crate::routines::SQLRoutine>> {
        self.record(format!("routine-bound:{name}"));
        Some(self.routines.clone())
    }
    fn lookup_bound_sql_functions_by_binding(
        &self,
        binding: &FunctionBinding,
    ) -> Option<Vec<crate::routines::SQLRoutine>> {
        self.record(format!("routine-id:{}", binding.name));
        None
    }
}
impl RoutineSupportAuthority for Catalog {
    fn current_user_is_superuser(&self) -> bool {
        self.record("superuser");
        false
    }
}
impl RoutineExecutionAuthority for Catalog {
    fn current_role(&self) -> RoleReference {
        self.record("current-user");
        "reader".into()
    }
    fn current_user_has_role_identity_privileges(
        &self,
        role: crate::catalog::roles::RoleIdentity,
    ) -> bool {
        assert_eq!(
            role,
            crate::catalog::roles::RoleIdentity {
                oid: 42,
                object_id: [42; 16]
            }
        );
        self.record("inherits:owner");
        self.allow_owner
    }
}
impl ViewPrivilegeCatalog for Catalog {
    fn ensure_query_select(&self, _: &crate::plan::QueryPlan) -> Result<(), SQLError> {
        panic!("unexpected view query authorization")
    }
    fn bound_role(
        &self,
        identity: crate::catalog::roles::RoleIdentity,
    ) -> Result<RoleReference, SQLError> {
        assert_eq!(identity.oid, 42);
        Ok(RoleReference::Bound(Arc::new(
            crate::catalog::roles::identity::RoleBinding::new(
                "owner".into(),
                42,
                identity.object_id,
            ),
        )))
    }
    fn view_definition(&self, _: &str) -> Result<Option<StoredView>, SQLError> {
        panic!("unexpected visible view")
    }
    fn current_role(&self) -> RoleReference {
        RoutineExecutionAuthority::current_role(self)
    }
    fn ensure_view_privilege_for(
        &self,
        _: &str,
        _: &StoredView,
        _: &RoleReference,
        _: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        panic!("unexpected view privilege")
    }
    fn ensure_view_column_privilege_for(
        &self,
        _: &str,
        _: &StoredView,
        _: &str,
        _: &RoleReference,
        _: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        panic!("unexpected view column privilege")
    }
    fn ensure_any_view_column_privilege_for(
        &self,
        _: &str,
        _: &StoredView,
        _: &RoleReference,
        _: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        panic!("unexpected view column privilege")
    }
    fn ensure_target_select(
        &self,
        _: TargetSelectPrivilegeRequest<'_, '_>,
    ) -> Result<(), SQLError> {
        panic!("unexpected SELECT privilege")
    }
}
impl MutationPrivilegeCatalog for Catalog {
    fn bound_table_column_names(&self, _: &str) -> Result<Vec<String>, SQLError> {
        panic!("unexpected bound columns")
    }
    fn ensure_table_privilege_for(
        &self,
        table: &str,
        subject: &RoleReference,
        privilege: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        assert!(matches!(privilege, TableACLPrivilege::Trigger));
        let subject = subject.catalog_name(&RoleDefinitions::new())?;
        self.record(format!("trigger-privilege:{table}:{subject}"));
        if self.allow_trigger {
            Ok(())
        } else {
            Err(SQLError::Routine {
                sqlstate: "42501".into(),
                message: "permission denied for table items".into(),
            })
        }
    }
    fn ensure_column_privilege_for(
        &self,
        _: &str,
        _: &str,
        _: &RoleReference,
        _: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        panic!("unexpected column privilege")
    }
    fn ensure_any_column_privilege_for(
        &self,
        _: &str,
        _: &RoleReference,
        _: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        panic!("unexpected column privilege")
    }
}
impl ReturningCatalog for Catalog {
    fn try_describe_table_row_type(&self, table: &str) -> Result<Option<Vec<ColumnDef>>, String> {
        self.record(format!("columns:{table}"));
        if let Some(columns) = &self.columns {
            return Ok(Some(if matches!(table, "log" | "public.log") {
                vec![ColumnDef::nullable("c", ColumnType::Text)]
            } else {
                columns.clone()
            }));
        }
        let Statement::CreateTable(table) = crate::compile("CREATE TABLE items (id integer)")
            .unwrap()
            .remove(0)
        else {
            panic!("expected table")
        };
        Ok(Some(table.columns))
    }
    fn try_table_columns(&self, _: &str) -> Result<Vec<String>, String> {
        panic!("unexpected untyped columns")
    }
    fn view_schema(&self, _: &str) -> Result<Option<RowSchema>, SQLError> {
        panic!("unexpected returning view schema")
    }
}
impl ReturningScope for Catalog {
    fn binding_snapshot(&self) -> Result<BindingSnapshot, SQLError> {
        Ok(self.analysis_context().into())
    }
}
impl crate::plan::AggregateClassifier for Catalog {
    fn is_registered_aggregate(&self, _: &str) -> bool {
        false
    }
}
impl RuleSourceCatalog for Catalog {
    fn query_source_columns(&self, name: &str, _: bool) -> Result<Option<Vec<String>>, SQLError> {
        self.stored_relation_column_names(name)
    }
    fn rule_relation_definitions(&self, name: &str) -> Result<Vec<ColumnDef>, SQLError> {
        self.context().rule_relation_definitions(name)
    }
}
impl StoredColumnCatalog for Catalog {
    fn stored_relation_column_names(&self, name: &str) -> Result<Option<Vec<String>>, SQLError> {
        assert!(self.columns.is_some(), "unexpected stored columns");
        Ok(self
            .try_describe_table_row_type(name)
            .map_err(SQLError::Internal)?
            .map(|columns| columns.into_iter().map(|column| column.name).collect()))
    }
}
impl StoredMergeColumnCatalog for Catalog {
    fn stored_merge_target_definitions(&self, _: &str) -> Option<Vec<ColumnDef>> {
        panic!("unexpected MERGE metadata")
    }
}
impl StoredRegroleResolver for Catalog {
    fn resolve_stored_regrole(&self, _: &str) -> Result<Option<i64>, SQLError> {
        panic!("unexpected stored regrole")
    }
}
impl StoredQuerySequences for Catalog {
    fn query_sequence(&self, _: &str) -> Result<String, String> {
        panic!("unexpected sequence")
    }
    fn loaded_query_sequence(&self, _: &str) -> Result<String, String> {
        panic!("unexpected loaded sequence")
    }
}
impl RoutineCompilationCatalog for Catalog {
    fn has_registered_aggregate_function(&self, _: &str) -> bool {
        false
    }
    fn binding_snapshot(&self) -> Result<BindingSnapshot, SQLError> {
        panic!("unexpected detached compilation scope")
    }
    fn stored_query_namespace(&self) -> StoredQueryNamespace {
        assert!(self.columns.is_some(), "unexpected query namespace");
        StoredQueryNamespace {
            temporary_schema: "pg_temp_1".into(),
            transition_relations: std::collections::BTreeSet::new(),
        }
    }
}
impl CatalogRoutineScopes for Catalog {
    fn with_catalog_scope(
        &self,
        analyze: crate::binding::statements::StatementAnalysisOperation<'_>,
    ) -> Result<(), SQLError> {
        analyze(self)
    }
}

impl crate::schema::dependencies::oid_alias::OidAliasInput for Catalog {
    fn resolve_oid_alias_input(&self, _: &ColumnType, _: &str) -> Result<Option<i64>, SQLError> {
        panic!("unexpected routine-default OID input")
    }
}

impl crate::binding::statements::StatementBindingScope for Catalog {
    fn binding_context(&self) -> Result<crate::binding::BindingContext<'_>, SQLError> {
        Ok(self.analysis_context())
    }
}
