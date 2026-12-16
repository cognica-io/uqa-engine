//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One bounded cursor covers native catalog images.

use super::fields::{Field, Fields};
use crate::catalog::collations::registry::CollationChange;
use crate::catalog::security::default_acl::{DefaultACLKey, DefaultACLRow};
use crate::catalog::security::large_objects::{LargeObjectMetadata, LargeObjectPrivileges};
use crate::catalog::security::{parameters::ParameterPermissions, rights::ObjectRights};
use crate::{
    ast::{ColumnType, FunctionBinding, ObjectACLEntry},
    catalog::{
        casts::{CastKey, StoredCast},
        composite_type::StoredComposite,
        enum_type::StoredEnum,
        foreign_server::ForeignServerDefinition,
        foreign_wrapper::ForeignWrapperDefinition,
        graph_oids::GraphCatalogOids,
        index::operator_families::declared::StoredIndexSupport,
        named_definitions::CapturedDefinitionIter,
        operators::declared::StoredOperator,
        range_type::StoredRange,
        roles::{RoleDefinition, RoleMembership, RoleMembershipKey},
        security::{
            builtin_routines::BuiltinRoutineSecurity,
            database::{BoundDatabaseSecurity, CapturedDatabaseAuthority, DatabasePrivileges},
            sequence_registry::SequenceAuthority,
            system_relations::{SystemACL, SystemRelationSecurity},
            table_binding::{BoundTableACLEntry, BoundTableSecurity, CapturedTableSecurity},
            BoundSchemaSecurity,
        },
        security_labels::{SecurityLabel, SecurityLabelKey},
        shell_type::StoredShellType,
        transforms::{Transform, TransformKey},
    },
    SQLError,
};

mod foreign_wrappers;
mod functions;
mod metadata;
use metadata::Tail;
use std::{io::Write, slice::Iter};
use uqa_core::{
    catalog_acl::TablePrivileges, catalog_role::BoundACLEntry, catalog_schema::SchemaPrivileges,
    catalog_sequence::SequencePrivileges, image_io::ImageOutput, memory::BudgetedMapIter,
    CancellationToken, RelationIdentity,
};

pub(super) enum Entries<'a> {
    NativeTableSecurity(Option<&'a BoundTableSecurity>),
    TableSecurity(Option<&'a CapturedTableSecurity>),
    FunctionBinding(Option<&'a FunctionBinding>),
    SecurityLabels(CapturedDefinitionIter<'a, SecurityLabelKey, SecurityLabel>),
    SequenceAuthorities(CapturedDefinitionIter<'a, RelationIdentity, SequenceAuthority>),
    RoleSettings(
        CapturedDefinitionIter<
            'a,
            crate::catalog::roles::settings::RoleSettingKey,
            crate::catalog::roles::settings::RoleSettingValues,
        >,
    ),
    Roles(CapturedDefinitionIter<'a, String, RoleDefinition>),
    Memberships(CapturedDefinitionIter<'a, RoleMembershipKey, RoleMembership>),
    Schemas(CapturedDefinitionIter<'a, String, BoundSchemaSecurity>),
    Database(Option<&'a CapturedDatabaseAuthority>),
    BuiltinRoutines(CapturedDefinitionIter<'a, u32, BuiltinRoutineSecurity>),
    DefaultACLs(CapturedDefinitionIter<'a, DefaultACLKey, DefaultACLRow>),
    ParameterGrants(CapturedDefinitionIter<'a, String, ParameterPermissions>),
    LargeObjects(CapturedDefinitionIter<'a, u32, LargeObjectMetadata>),
    IndexSupport(CapturedDefinitionIter<'a, u32, StoredIndexSupport>),
    Operators(CapturedDefinitionIter<'a, u32, StoredOperator>),
    Casts(CapturedDefinitionIter<'a, CastKey, StoredCast>),
    Transforms(CapturedDefinitionIter<'a, TransformKey, Transform>),
    EventTriggers(CapturedDefinitionIter<'a, String, crate::catalog::events::StoredEventTrigger>),
    CollationDefinitions(CapturedDefinitionIter<'a, u32, CollationChange>),
    TextSearchDefinitions(
        CapturedDefinitionIter<
            'a,
            crate::catalog::dependencies::ObjectAddress,
            crate::catalog::text_search::definitions::TextSearchChange,
        >,
    ),
    SystemRelations(CapturedDefinitionIter<'a, RelationIdentity, SystemRelationSecurity>),
    Composites(CapturedDefinitionIter<'a, String, StoredComposite>),
    Ranges(CapturedDefinitionIter<'a, String, StoredRange>),
    Enums(CapturedDefinitionIter<'a, String, StoredEnum>),
    Shells(CapturedDefinitionIter<'a, String, StoredShellType>),
    UserMappings(
        CapturedDefinitionIter<
            'a,
            crate::catalog::foreign_user_mapping::UserMappingKey,
            crate::catalog::foreign_user_mapping::UserMapping,
        >,
    ),
    ForeignServers(CapturedDefinitionIter<'a, String, ForeignServerDefinition>),
    ForeignWrappers(CapturedDefinitionIter<'a, String, ForeignWrapperDefinition>),
    GraphOids(CapturedDefinitionIter<'a, String, GraphCatalogOids>),
}
enum ACL<'a> {
    None,
    Schema(Iter<'a, BoundACLEntry<SchemaPrivileges>>),
    Database(Iter<'a, BoundACLEntry<DatabasePrivileges>>),
    Rights {
        entries: Iter<'a, BoundACLEntry<ObjectRights>>,
        explicit_grantor: bool,
    },
    LargeObject(Iter<'a, BoundACLEntry<LargeObjectPrivileges>>),
    Object(Iter<'a, ObjectACLEntry>),
    Table(Iter<'a, BoundACLEntry<TablePrivileges>>),
    Sequence(Iter<'a, BoundACLEntry<SequencePrivileges>>),
}
enum Columns<'a> {
    None,
    Table(Iter<'a, (String, Vec<BoundTableACLEntry>)>),
    NativeTable(BudgetedMapIter<'a, String, Vec<BoundTableACLEntry>>),
    System(BudgetedMapIter<'a, String, SystemACL>),
    Graph(BudgetedMapIter<'a, String, u32>),
}

enum State {
    Active,
    Complete,
    Failed,
}

/// A borrowed immutable image cursor with fixed state and no payload allocation. Its source and capture lease must remain alive through the borrow. Cancellation is checked before every field and at most 4 KiB between payload copies.
pub struct CatalogImageReader<'a> {
    entries: Entries<'a>,
    acl: ACL<'a>,
    columns: Columns<'a>,
    tail: Tail<'a>,
    column_type: Option<&'a ColumnType>,
    fields: Fields<'a>,
    field: Field<'a>,
    offset: usize,
    cancellation: &'a CancellationToken,
    state: State,
}

impl<'a> CatalogImageReader<'a> {
    pub(super) fn new(
        entries: Entries<'a>,
        magic: [u8; 8],
        count: usize,
        cancellation: &'a CancellationToken,
    ) -> Result<Self, SQLError> {
        cancellation.check()?;
        let mut fields = Fields::new();
        fields.scalar(magic);
        fields.count(count);
        Ok(Self {
            entries,
            acl: ACL::None,
            columns: Columns::None,
            tail: Tail::None,
            column_type: None,
            fields,
            field: Field::Bytes(&[]),
            offset: 0,
            cancellation,
            state: State::Active,
        })
    }
    fn next_acl(&mut self) -> bool {
        match &mut self.acl {
            ACL::LargeObject(acl) => {
                if let Some(entry) = acl.next() {
                    self.fields.acl(entry);
                    return true;
                }
            }
            ACL::Sequence(acl) => {
                if let Some(entry) = acl.next() {
                    self.fields.acl(entry);
                    return true;
                }
            }
            ACL::Schema(acl) => {
                if let Some(entry) = acl.next() {
                    self.fields.acl(entry);
                    return true;
                }
            }
            ACL::Database(acl) => {
                if let Some(entry) = acl.next() {
                    self.fields.acl(entry);
                    return true;
                }
            }
            ACL::Rights {
                entries,
                explicit_grantor,
            } => {
                if let Some(entry) = entries.next() {
                    self.fields.rights_entry(entry, *explicit_grantor);
                    return true;
                }
            }
            ACL::Object(acl) => {
                if let Some(entry) = acl.next() {
                    self.fields.object_acl(entry);
                    return true;
                }
            }
            ACL::Table(acl) => {
                if let Some(entry) = acl.next() {
                    self.fields.acl(entry);
                    return true;
                }
            }
            ACL::None => {}
        }
        self.acl = ACL::None;
        false
    }
    fn system_acl(&mut self, value: &'a SystemACL) {
        let SystemACL {
            revision,
            acl,
            location,
        } = value;
        self.fields.scalar(*revision);
        self.fields.optional_tuple_location(*location);
        self.fields.count(acl.len());
        self.acl = ACL::Table(acl.iter());
    }
    fn table_security(&mut self, value: &'a CapturedTableSecurity) {
        let CapturedTableSecurity {
            privileges,
            relation_revision,
            column_revisions,
            relation_location,
            column_locations,
        } = value;
        self.fields.optional_tuple_location(*relation_location);
        self.fields.count(column_locations.len());
        self.fields.identity(privileges.role_owner);
        self.fields.optional_incarnation(*relation_revision);
        self.fields.count(privileges.column_acls().len());
        self.fields.count(column_revisions.len());
        self.fields.flag(privileges.acl().is_some());
        if let Some(acl) = privileges.acl() {
            self.fields.count(acl.len());
            self.acl = ACL::Table(acl.iter());
        }
        self.columns = Columns::Table(privileges.column_acls().iter());
        self.tail = Tail::TableRevisions(column_revisions.iter(), column_locations.iter());
    }
    fn native_table_security(&mut self, value: &'a BoundTableSecurity) {
        self.fields
            .optional_tuple_location(value.tuple_locations.relation);
        self.fields.count(value.tuple_locations.columns.len());
        self.fields.identity(value.role_owner);
        self.fields
            .optional_incarnation(value.acl_revisions.relation);
        self.fields.count(value.column_acls.len());
        self.fields.count(value.acl_revisions.columns.len());
        self.fields.flag(value.acl.is_some());
        if let Some(acl) = &value.acl {
            self.fields.count(acl.len());
            self.acl = ACL::Table(acl.iter());
        }
        self.columns = Columns::NativeTable(value.column_acls.iter());
        self.tail = Tail::NativeTableRevisions(
            value.acl_revisions.columns.iter(),
            &value.tuple_locations.columns,
        );
    }
    fn next_column(&mut self) -> bool {
        match &mut self.columns {
            Columns::NativeTable(columns) => {
                if let Some((name, acl)) = columns.next() {
                    self.fields.text(name);
                    self.fields.count(acl.len());
                    self.acl = ACL::Table(acl.iter());
                    return true;
                }
            }
            Columns::Table(columns) => {
                if let Some((name, acl)) = columns.next() {
                    self.fields.text(name);
                    self.fields.count(acl.len());
                    self.acl = ACL::Table(acl.iter());
                    return true;
                }
            }
            Columns::System(columns) => {
                if let Some((name, value)) = columns.next() {
                    self.fields.text(name);
                    self.system_acl(value);
                    return true;
                }
            }
            Columns::Graph(columns) => {
                if let Some((name, oid)) = columns.next() {
                    self.fields.text(name);
                    self.fields.scalar(oid.to_le_bytes());
                    return true;
                }
            }
            Columns::None => {}
        }
        self.columns = Columns::None;
        false
    }
    fn next_child(&mut self) -> Result<bool, SQLError> {
        if self.next_acl() {
            return Ok(true);
        }
        if let Some(value) = self.column_type.take() {
            self.column_type = self.fields.column_type(value);
            return Ok(true);
        }
        if self.next_column() {
            return Ok(true);
        }
        if self
            .tail
            .next_fields(&mut self.fields, &mut self.columns, &mut self.column_type)?
        {
            return Ok(true);
        }
        Ok(false)
    }
    fn database_security(&mut self, database: &'a CapturedDatabaseAuthority) {
        if let Some(flag) = database.login_event_flag {
            self.fields.flag(flag);
        }
        let BoundDatabaseSecurity { role_owner, acl } = database.as_ref();
        self.fields.identity(*role_owner);
        self.fields.flag(acl.is_some());
        if let Some(acl) = acl {
            self.fields.count(acl.len());
            self.acl = ACL::Database(acl.iter());
        }
    }

    fn large_object(&mut self, oid: u32, metadata: &'a LargeObjectMetadata) {
        self.fields.scalar(oid.to_le_bytes());
        self.fields.identity(metadata.owner);
        self.fields.flag(metadata.acl.is_some());
        if let Some(acl) = &metadata.acl {
            self.fields.count(acl.len());
            self.acl = ACL::LargeObject(acl.iter());
        }
    }

    fn default_acl(&mut self, key: &DefaultACLKey, row: &'a DefaultACLRow) {
        self.fields.identity(key.owner);
        self.fields.scalar(key.namespace.to_le_bytes());
        self.fields
            .scalar([u8::try_from(key.object.code()).expect("ASCII catalog class")]);
        self.object_rights_row(row.oid, &row.acl, false);
    }

    fn object_rights_row(
        &mut self,
        oid: u32,
        acl: &'a [BoundACLEntry<ObjectRights>],
        explicit_grantor: bool,
    ) {
        self.fields.scalar(oid.to_le_bytes());
        self.fields.count(acl.len());
        self.acl = ACL::Rights {
            entries: acl.iter(),
            explicit_grantor,
        };
    }

    fn builtin_routine_security(&mut self, oid: u32, value: &'a BuiltinRoutineSecurity) {
        self.fields.scalar(oid.to_le_bytes());
        self.fields.scalar(value.revision);
        self.fields.count(value.execute_acl.len());
        self.acl = ACL::Object(value.execute_acl.iter());
    }

    fn system_relation_security(
        &mut self,
        relation: &'a RelationIdentity,
        security: &'a SystemRelationSecurity,
    ) {
        self.fields.text(&relation.schema);
        self.fields.text(&relation.name);
        self.fields.count(security.columns.len());
        self.fields.flag(security.table.is_some());
        self.columns = Columns::System(security.columns.iter());
        if let Some(table) = &security.table {
            self.system_acl(table);
        }
    }

    fn next_record(&mut self) -> Result<bool, SQLError> {
        self.fields = Fields::new();
        if self.next_child()? {
            return Ok(true);
        }
        self.next_entry()
    }

    fn next_entry(&mut self) -> Result<bool, SQLError> {
        match &mut self.entries {
            Entries::NativeTableSecurity(entry) => {
                let Some(value) = entry.take() else {
                    return Ok(false);
                };
                self.native_table_security(value);
            }
            Entries::TableSecurity(entry) => {
                let Some(value) = entry.take() else {
                    return Ok(false);
                };
                self.table_security(value);
            }
            Entries::SequenceAuthorities(entries) => {
                let Some((relation, authority)) = entries.next() else {
                    return Ok(false);
                };
                self.fields.sequence_authority(relation, authority)?;
                if let Some(acl) = &authority.security().acl {
                    self.acl = ACL::Sequence(acl.iter());
                }
            }
            Entries::Roles(entries) => {
                let Some((key, role)) = entries.next() else {
                    return Ok(false);
                };
                self.fields.role(key, role);
            }
            Entries::Memberships(entries) => {
                let Some((key, membership)) = entries.next() else {
                    return Ok(false);
                };
                self.fields.membership(key, membership);
            }
            Entries::Schemas(entries) => {
                let Some((key, schema)) = entries.next() else {
                    return Ok(false);
                };
                self.fields.schema(key, schema);
                if let Some(acl) = &schema.acl {
                    self.acl = ACL::Schema(acl.iter());
                }
            }
            Entries::Database(entry) => {
                let Some(database) = entry.take() else {
                    return Ok(false);
                };
                self.database_security(database);
            }
            Entries::ParameterGrants(entries) => {
                let Some((name, row)) = entries.next() else {
                    return Ok(false);
                };
                self.fields.text(name);
                self.object_rights_row(row.oid, &row.acl, true);
            }
            Entries::DefaultACLs(entries) => {
                let Some((key, row)) = entries.next() else {
                    return Ok(false);
                };
                self.default_acl(key, row);
            }
            Entries::LargeObjects(entries) => {
                let Some((&oid, metadata)) = entries.next() else {
                    return Ok(false);
                };
                self.large_object(oid, metadata);
            }
            Entries::BuiltinRoutines(entries) => {
                let Some((oid, value)) = entries.next() else {
                    return Ok(false);
                };
                self.builtin_routine_security(*oid, value);
            }
            Entries::SystemRelations(entries) => {
                let Some((relation, security)) = entries.next() else {
                    return Ok(false);
                };
                self.system_relation_security(relation, security);
            }
            Entries::FunctionBinding(_)
            | Entries::RoleSettings(_)
            | Entries::SecurityLabels(_)
            | Entries::IndexSupport(_)
            | Entries::Operators(_)
            | Entries::Casts(_)
            | Entries::Transforms(_)
            | Entries::EventTriggers(_)
            | Entries::CollationDefinitions(_)
            | Entries::TextSearchDefinitions(_)
            | Entries::Composites(_)
            | Entries::Ranges(_)
            | Entries::Enums(_)
            | Entries::Shells(_)
            | Entries::ForeignWrappers(_)
            | Entries::UserMappings(_)
            | Entries::ForeignServers(_)
            | Entries::GraphOids(_) => return Ok(self.next_metadata().is_some()),
        }
        Ok(true)
    }
    /// Empty output consumes no fields. Errors permanently retire this cursor; partially written artifacts must be discarded.
    pub fn read(&mut self, output: &mut [u8]) -> Result<usize, SQLError> {
        match std::mem::replace(&mut self.state, State::Failed) {
            State::Failed => Err(super::invalid("retired image reader")),
            State::Complete => {
                self.state = State::Complete;
                Ok(0)
            }
            State::Active => {
                let count = self.read_inner(output)?;
                self.state = if count == 0 && !output.is_empty() {
                    State::Complete
                } else {
                    State::Active
                };
                Ok(count)
            }
        }
    }
    fn read_inner(&mut self, output: &mut [u8]) -> Result<usize, SQLError> {
        self.cancellation.check()?;
        let limit = output.len().min(16 * 1024);
        let mut written = 0;
        while written < limit {
            self.cancellation.check()?;
            let bytes = self.field.bytes();
            if self.offset < bytes.len() {
                let length = (bytes.len() - self.offset).min(limit - written).min(4096);
                output[written..written + length]
                    .copy_from_slice(&bytes[self.offset..self.offset + length]);
                self.offset += length;
                written += length;
            } else if let Some(field) = self.fields.next() {
                self.field = field;
                self.offset = 0;
            } else if !self.next_record()? {
                break;
            }
        }
        self.cancellation.check()?;
        Ok(written)
    }
    pub fn write_to(&mut self, writer: &mut dyn Write) -> Result<u64, SQLError> {
        let mut output = ImageOutput {
            writer,
            cancellation: self.cancellation,
            written: 0,
        };
        let mut bytes = [0; 4096];
        loop {
            let length = self.read(&mut bytes)?;
            if length == 0 {
                return Ok(output.written);
            }
            self.state = State::Failed;
            output.bytes(&bytes[..length])?;
            self.state = State::Active;
        }
    }
}
