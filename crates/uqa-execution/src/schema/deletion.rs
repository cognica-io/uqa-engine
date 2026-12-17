//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `performDeletion` for the statements that drop catalog objects: the named objects and everything that depends on them are found in the catalog's dependencies, reported as `PostgreSQL` reports them, and removed one by one with every dependent before the object it depends on.

mod labels;
mod locking;
pub(crate) use locking::CatalogChangeLocks;
mod plan;
mod removal;

pub use labels::drop_graph_label_dependents;

use crate::catalog::context::CatalogContext;
use crate::catalog::projection::CatalogDependencies;
use crate::row_locks::binding::RelationDefinitionSession;
use crate::schema::domains::dependencies::DomainDependencyContext;
use crate::schema::foreign_removal::ForeignTableRemovalContext;
use crate::schema::indexes::removal::IndexRemovalContext;
use crate::schema::namespaces::removal::EmptySchemaRemovalContext;
use crate::schema::table_removal::context::TableRemovalContext;
use plan::DeletionPlan;
use uqa_sql::catalog::dependencies::{DeletionTargets, ObjectAddress};
use uqa_sql::{SQLError, SQLNotice};

/// The catalog services that remove each kind of object.
pub struct CatalogRemovalContext<'a> {
    pub large_objects: crate::query::large_objects::LargeObjectContext<'a>,
    pub type_support: &'a dyn crate::catalog::type_support::TypeSupportPublication,
    pub event_triggers: &'a dyn crate::catalog::event_triggers::EventTriggerPublication,
    pub text_search: &'a dyn crate::catalog::text_search::TextSearchPublication,
    pub statistics: &'a dyn crate::catalog::statistics::StatisticsPublication,
    pub extensions: &'a dyn crate::catalog::extensions::ExtensionPublication,
    pub publications: &'a dyn crate::catalog::publications::PublicationRegistry,
    pub subscriptions: &'a dyn crate::catalog::subscriptions::SubscriptionTransactions,
    pub collations: &'a dyn crate::catalog::collations::CollationPublication,
    pub default_acls: &'a dyn crate::catalog::security::default_acl::DefaultACLPublication,
    pub comments: &'a dyn crate::catalog::comments::CommentPublication,
    pub security_labels: &'a dyn crate::catalog::security_labels::SecurityLabelPublication,
    pub catalog: CatalogContext<'a>,
    pub locks: &'a dyn RelationDefinitionSession,
    pub shared_locks: &'a dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    /// The object identities of relations, which the deletion locks by.
    pub identities: &'a dyn crate::row_locks::binding::RelationLockCatalog,
    /// Tables, and through it views, sequences, routines, triggers, rules, columns, defaults and constraints.
    pub tables: TableRemovalContext<'a>,
    pub foreign_tables: ForeignTableRemovalContext<'a>,
    pub foreign_servers: crate::schema::foreign_server_removal::ForeignServerRemovalPublication<'a>,
    pub foreign_wrappers:
        crate::schema::foreign_wrapper_removal::ForeignWrapperRemovalPublication<'a>,
    pub indexes: IndexRemovalContext<'a>,
    pub domains: DomainDependencyContext<'a>,
    /// Attributes of standalone composite types, whose removal rewrites the stored values of the type.
    pub composites: crate::schema::composites::attributes::CompositeAttributeContext<'a>,
    pub schemas: EmptySchemaRemovalContext<'a>,
    pub events: &'a dyn crate::schema::removal::RelationRemovalEvents,
    pub notices: &'a crate::query::NoticeQueue,
}

/// Build the removal services lazily, so a statement's own context does not contain them.
pub trait CatalogRemovalInputs {
    fn catalog_removal_context(&self) -> CatalogRemovalContext<'_>;
}

/// `performMultipleDeletions`: remove the objects `originals` names in the catalog's dependencies and what depends on them. Without `cascade`, objects that depend on them through normal dependencies make the drop fail with `PostgreSQL`'s detail and hint; with it, they are removed too and reported in a notice. Repeat the dependency search until the transaction holds the deletion locks for every target.
pub fn perform_deletion(
    context: &CatalogRemovalContext<'_>,
    originals: impl Fn(&CatalogDependencies) -> Result<Vec<ObjectAddress>, SQLError>,
    cascade: bool,
) -> Result<(), SQLError> {
    delete_objects(context, originals, cascade, false)
}

/// `PERFORM_DELETION_QUIETLY`: a cascading deletion, such as `ON COMMIT DROP`'s, that reports nothing.
pub fn perform_quiet_cascade(
    context: &CatalogRemovalContext<'_>,
    originals: impl Fn(&CatalogDependencies) -> Result<Vec<ObjectAddress>, SQLError>,
) -> Result<(), SQLError> {
    delete_objects(context, originals, true, true)
}

/// Remove every object owned by a namespace and everything that depends on those objects, retaining the namespace itself. Session temporary cleanup uses the same locking, dependency order and publication as ordinary deletion.
pub fn remove_namespace_members(
    context: &CatalogRemovalContext<'_>,
    namespace: &str,
) -> Result<(), SQLError> {
    perform_quiet_cascade(context, |dependencies| {
        let namespace = required_address(dependencies.schema_address(namespace), || {
            format!("schema {namespace}")
        })?;
        Ok(dependencies
            .graph()
            .dependents_of(namespace)
            .map(|dependency| dependency.dependent)
            .collect())
    })
}

/// Named objects already locked by their DDL owner keep the same addresses through dependency-lock retries.
pub(crate) fn delete_locked_objects(
    context: &CatalogRemovalContext<'_>,
    originals: &[ObjectAddress],
    cascade: bool,
) -> Result<(), SQLError> {
    delete_objects(context, |_| Ok(originals), cascade, false)
}

fn delete_objects<T: AsRef<[ObjectAddress]>>(
    context: &CatalogRemovalContext<'_>,
    originals: impl Fn(&CatalogDependencies) -> Result<T, SQLError>,
    cascade: bool,
    quiet: bool,
) -> Result<(), SQLError> {
    let mut locks = CatalogChangeLocks::default();
    loop {
        let dependencies = catalog_dependencies(&context.catalog)?;
        let selected = originals(&dependencies)?;
        let originals = selected.as_ref();
        if originals.is_empty() {
            return Ok(());
        }
        let original = match originals {
            [original] => Some(*original),
            _ => None,
        };
        let describe = |object| dependencies.describe(&context.catalog, object);
        let targets = DeletionTargets::collect_in_script(
            dependencies.graph(),
            originals,
            &describe,
            context.extensions.script_state().current(),
        )?;
        if locks.lock_objects(
            context,
            targets.targets().iter().map(|target| target.object),
        )? {
            continue;
        }
        let plan = DeletionPlan::new(&dependencies, &targets)?;
        if locks.prepare_write(context, plan.relations())? {
            // Waiting for a lock may have let other sessions change what depends on the objects.
            continue;
        }
        let notice = targets.report(cascade, original, &describe)?;
        crate::catalog::security_labels::remove_objects(
            context.security_labels,
            context.shared_locks,
            targets.targets().iter().map(|target| target.object),
        )?;
        crate::catalog::extensions::privileges::remove(
            context.extensions,
            context.shared_locks,
            targets.targets().iter().map(|target| target.object),
        )?;
        plan.execute(context)?;
        if crate::catalog::comments::remove(
            context.comments,
            targets.targets().iter().map(|target| target.object),
        )? {
            context.domains.changes.catalog_registry_changed();
        }
        if let Some(notice) = notice.filter(|_| !quiet) {
            let report = SQLNotice::notice(notice.message);
            context.notices.push(match notice.detail {
                Some(detail) => report.with_detail(detail),
                None => report,
            });
        }
        return Ok(());
    }
}

/// `PreCommit_on_commit_actions` for `ON COMMIT DROP`: the temporary table and what depends on it, without a notice.
pub fn drop_table_on_commit(
    context: &CatalogRemovalContext<'_>,
    name: &str,
) -> Result<(), SQLError> {
    let relation =
        uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
    perform_quiet_cascade(context, |dependencies| {
        Ok(vec![required_address(
            dependencies.relation_address(&relation, None),
            || format!("table {name}"),
        )?])
    })
}

/// The dependencies of the catalog as other sessions last committed it, with relation names bound as the catalog stores them: `findDependentObjects` scans `pg_depend` with a fresh catalog snapshot, so a search after a lock wait sees the definitions changed while it waited, not a query's retained snapshot.
pub fn catalog_dependencies(context: &CatalogContext<'_>) -> Result<CatalogDependencies, SQLError> {
    let (catalog, resolution) = dependency_inputs(context)?;
    CatalogDependencies::build(context, &catalog, &resolution)
}

pub(crate) fn dependency_inputs(
    context: &CatalogContext<'_>,
) -> Result<
    (
        crate::catalog::CatalogReadView,
        crate::catalog::RelationNameResolution,
    ),
    SQLError,
> {
    context.catalog.refresh_catalog()?;
    let catalog = context.catalog.current_catalog_snapshot();
    let mut resolution = context.session_execution_view().relation_name_resolution();
    resolution.set_lookup_mode(crate::catalog::RelationLookupMode::Bound);
    Ok((catalog, resolution))
}

/// The address of an object a statement names, which the dependencies must know.
pub fn required_address(
    address: Option<ObjectAddress>,
    object: impl FnOnce() -> String,
) -> Result<ObjectAddress, SQLError> {
    address.ok_or_else(|| {
        SQLError::Internal(format!(
            "{} is missing from the catalog dependencies",
            object()
        ))
    })
}
