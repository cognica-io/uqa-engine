//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog dependencies as `PostgreSQL` records them in `pg_depend` and `pg_shdepend`, and the deletion search and reports that `DROP` makes from them.

mod address;
mod deletion;
mod edge;
mod graph;
mod ordering;
mod shared;

pub use address::{
    ObjectAddress, AGGREGATE_CLASS, ATTRIBUTE_DEFAULT_CLASS, CAST_CLASS, COLLATION_CLASS,
    CONSTRAINT_CLASS, DATABASE_CLASS, DEFAULT_ACL_CLASS, ENUM_CLASS, EVENT_TRIGGER_CLASS,
    EXTENSION_CLASS, FOREIGN_SERVER_CLASS, FOREIGN_WRAPPER_CLASS, INIT_PRIVS_CLASS, LANGUAGE_CLASS,
    LARGE_OBJECT_CLASS, MODEL_INSTANCE_CLASS, MODEL_STATISTICS_CLASS, NAMESPACE_CLASS,
    OPCLASS_CLASS, OPERATOR_CLASS, OPFAMILY_CLASS, PARAMETER_ACL_CLASS, POLICY_CLASS,
    PROCEDURE_CLASS, PUBLICATION_CLASS, PUBLICATION_NAMESPACE_CLASS, PUBLICATION_RELATION_CLASS,
    RELATION_CLASS, REPLICATION_ORIGIN_CLASS, REWRITE_CLASS, ROLE_CLASS, ROLE_MEMBERSHIP_CLASS,
    STATISTIC_CLASS, STATISTIC_EXT_CLASS, SUBSCRIPTION_CLASS, TABLESPACE_CLASS,
    TEXT_SEARCH_CONFIG_CLASS, TEXT_SEARCH_DICTIONARY_CLASS, TEXT_SEARCH_PARSER_CLASS,
    TEXT_SEARCH_TEMPLATE_CLASS, TRANSFORM_CLASS, TRIGGER_CLASS, TYPE_CLASS, USER_MAPPING_CLASS,
};
pub use deletion::{
    CascadeNotice, DeletionFlags, DeletionTarget, DeletionTargets, DependencyReport,
};
pub use edge::{Dependency, DependencyKind};
pub use graph::DependencyGraph;
pub use ordering::relation_dependency_order;
pub use shared::{shared_dependency_detail, SharedDependency, SharedDependencyKind};

/// `getObjectDescription`: an object's description, `None` for an object that does not exist.
pub type Describe<'a> = &'a dyn Fn(ObjectAddress) -> Result<Option<String>, crate::SQLError>;
