//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native child iterators resume without a catalog prewalk or output allocation.

use super::{foreign_wrappers::Wrapper, functions::Binding};
use super::{CatalogImageReader, Columns, Entries, Fields, ACL};
use crate::SQLError;
use crate::{
    ast::{ColumnType, ObjectACLEntry},
    catalog::{
        casts::StoredCast, composite_type::StoredCompositeAttribute, enum_type::StoredEnumLabel,
        graph_oids::LabelCatalogOids, index::operator_families::declared::StoredIndexSupport,
        operators::declared::StoredOperator, range_type::StoredMultirange, transforms::Transform,
    },
};
use std::slice::Iter;
use uqa_core::memory::{BudgetedMapIter, OwnedMap};

pub(super) enum Tail<'a> {
    None,
    TableRevisions(
        Iter<'a, (String, [u8; 16])>,
        Iter<'a, (String, uqa_core::TupleLocation)>,
    ),
    NativeTableRevisions(
        BudgetedMapIter<'a, String, [u8; 16]>,
        &'a OwnedMap<String, uqa_core::TupleLocation>,
    ),
    NativeTableLocations(BudgetedMapIter<'a, String, uqa_core::TupleLocation>),
    TextPairs(Iter<'a, (String, String)>),
    EventTriggerTags(Iter<'a, crate::ast::CommandTag>),
    TextSearchMappings(Iter<'a, (i32, u32)>),
    Wrapper(Wrapper<'a>),
    FunctionBinding(Binding<'a>),
    Composite(Iter<'a, StoredCompositeAttribute>),
    Multirange(Option<&'a StoredMultirange>),
    Enum(Iter<'a, StoredEnumLabel>),
    Server {
        options: BudgetedMapIter<'a, String, String>,
        order: Option<Iter<'a, String>>,
    },
    Graph(BudgetedMapIter<'a, u32, LabelCatalogOids>),
}

impl<'a> Tail<'a> {
    pub(super) fn next_fields(
        &mut self,
        fields: &mut Fields<'a>,
        columns: &mut Columns<'a>,
        column_type: &mut Option<&'a ColumnType>,
    ) -> Result<bool, SQLError> {
        if let Self::NativeTableRevisions(revisions, locations) = self {
            if revisions.len() == 0 {
                *self = Self::NativeTableLocations(locations.iter());
            }
        }
        match self {
            Self::None => {}
            Self::EventTriggerTags(values) => {
                if let Some(tag) = values.next() {
                    fields.text(tag.name());
                    return Ok(true);
                }
            }
            Self::TextSearchMappings(mappings) => {
                if let Some(&(token, dictionary)) = mappings.next() {
                    fields.scalar(token.to_le_bytes());
                    fields.scalar(dictionary.to_le_bytes());
                    return Ok(true);
                }
            }
            Self::TextPairs(values) => {
                if let Some((name, value)) = values.next() {
                    fields.text(name);
                    fields.text(value);
                    return Ok(true);
                }
            }
            Self::NativeTableRevisions(revisions, _) => {
                if let Some((column, revision)) = revisions.next() {
                    fields.table_revision(column, *revision);
                    return Ok(true);
                }
            }
            Self::NativeTableLocations(locations) => {
                if let Some((column, location)) = locations.next() {
                    fields.table_location(column, *location);
                    return Ok(true);
                }
            }
            Self::TableRevisions(revisions, locations) => {
                if let Some((column, revision)) = revisions.next() {
                    fields.table_revision(column, *revision);
                    return Ok(true);
                }
                if let Some((column, location)) = locations.next() {
                    fields.table_location(column, *location);
                    return Ok(true);
                }
            }
            Self::Wrapper(value) => {
                if value.next(fields, column_type)? {
                    return Ok(true);
                }
            }
            Self::FunctionBinding(value) => {
                if value.next(fields, column_type)? {
                    return Ok(true);
                }
            }
            Self::Composite(attributes) => {
                if let Some(attribute) = attributes.next() {
                    fields.composite_attribute(attribute);
                    *column_type = Some(&attribute.ty);
                    return Ok(true);
                }
            }
            Self::Multirange(value) => {
                if let Some(value) = value.take() {
                    fields.multirange(value);
                    return Ok(true);
                }
            }
            Self::Enum(labels) => {
                if let Some(label) = labels.next() {
                    fields.enum_label(label);
                    return Ok(true);
                }
            }
            Self::Server { options, order } => {
                if let Some((key, value)) = options.next() {
                    fields.text(key);
                    fields.text(value);
                    return Ok(true);
                }
                if let Some(name) = order.as_mut().and_then(Iterator::next) {
                    fields.text(name);
                    return Ok(true);
                }
            }
            Self::Graph(labels) => {
                if let Some((key, label)) = labels.next() {
                    fields.graph_label(*key, label);
                    *columns = Columns::Graph(label.not_null.iter());
                    return Ok(true);
                }
            }
        }
        *self = Self::None;
        Ok(false)
    }
}

impl<'a> CatalogImageReader<'a> {
    fn event_trigger(
        &mut self,
        name: &'a str,
        row: &'a crate::catalog::events::StoredEventTrigger,
    ) {
        self.fields.text(name);
        self.fields.scalar(row.oid.get().to_le_bytes());
        self.fields.identity(row.owner);
        self.fields.scalar(row.function_oid.get().to_le_bytes());
        self.fields.text(row.enabled.catalog_code());
        self.fields.text(row.selection.event.name());
        self.fields.flag(row.selection.tags.is_some());
        if let Some(tags) = &row.selection.tags {
            self.fields.count(tags.len());
            self.tail = Tail::EventTriggerTags(tags.iter());
        }
    }

    fn foreign_server(
        &mut self,
        key: &'a str,
        value: &'a crate::catalog::foreign_server::ForeignServerDefinition,
    ) {
        self.fields.foreign_server(key, value);
        self.object_acl_entries(value.metadata.usage_acl.as_deref());
        self.tail = Tail::Server {
            options: value.options.iter(),
            order: value
                .metadata
                .option_order
                .as_ref()
                .map(|order| order.iter()),
        };
    }

    fn optional_object_acl(&mut self, acl: Option<&'a [ObjectACLEntry]>) {
        self.fields.flag(acl.is_some());
        self.object_acl_entries(acl);
    }

    fn object_acl_entries(&mut self, acl: Option<&'a [ObjectACLEntry]>) {
        if let Some(acl) = acl {
            self.fields.count(acl.len());
            self.acl = ACL::Object(acl.iter());
        }
    }

    fn role_settings(
        &mut self,
        key: &crate::catalog::roles::settings::RoleSettingKey,
        settings: &'a crate::catalog::roles::settings::RoleSettingValues,
    ) {
        self.fields.scalar(key.database.to_le_bytes());
        self.fields.optional_role(key.role);
        self.fields.count(settings.0.len());
        self.tail = Tail::TextPairs(settings.0.iter());
    }

    pub(super) fn next_metadata(&mut self) -> Option<()> {
        match &mut self.entries {
            Entries::FunctionBinding(entry) => {
                let binding = entry.take()?;
                self.tail = Tail::FunctionBinding(Binding::new(binding));
            }
            Entries::SecurityLabels(entries) => {
                let (key, label) = entries.next()?;
                self.fields.security_label(key, label);
            }
            Entries::RoleSettings(entries) => {
                let (key, settings) = entries.next()?;
                self.role_settings(key, settings);
            }
            Entries::TextSearchDefinitions(entries) => {
                let (&key, change) = entries.next()?;
                let mappings = self.fields.text_search_definition(key, change);
                self.tail = Tail::TextSearchMappings(mappings.iter());
            }
            Entries::CollationDefinitions(entries) => {
                let (&oid, change) = entries.next()?;
                self.fields.collation_definition(oid, change);
            }
            Entries::EventTriggers(entries) => {
                let (name, row) = entries.next()?;
                self.event_trigger(name, row);
            }
            Entries::IndexSupport(entries) => self
                .fields
                .next_fixed(entries, StoredIndexSupport::fields)?,
            Entries::Operators(entries) => {
                self.fields.next_fixed(entries, StoredOperator::fields)?;
            }
            Entries::Casts(entries) => self.fields.next_fixed(entries, StoredCast::fields)?,
            Entries::Transforms(entries) => {
                self.fields.next_fixed(entries, Transform::catalog_oids)?;
            }
            Entries::Composites(entries) => {
                let (key, value) = entries.next()?;
                self.fields.composite(key, value);
                self.tail = Tail::Composite(value.attributes.iter());
                self.optional_object_acl(value.usage_acl.as_deref());
            }
            Entries::Ranges(entries) => {
                let (key, value) = entries.next()?;
                self.fields.range(key, value);
                self.tail = Tail::Multirange(Some(&value.multirange));
                self.column_type = Some(&value.subtype);
                self.optional_object_acl(value.usage_acl.as_deref());
            }
            Entries::Enums(entries) => {
                let (key, value) = entries.next()?;
                self.fields.enum_type(key, value);
                self.tail = Tail::Enum(value.labels.iter());
                self.optional_object_acl(value.usage_acl.as_deref());
            }
            Entries::Shells(entries) => {
                let (key, value) = entries.next()?;
                self.fields.shell(key, value);
                self.optional_object_acl(value.usage_acl.as_deref());
            }
            Entries::ForeignWrappers(entries) => {
                let (key, value) = entries.next()?;
                self.fields.foreign_wrapper(key, value);
                self.object_acl_entries(value.usage_acl.as_deref());
                self.tail = Tail::Wrapper(Wrapper::new(value));
            }
            Entries::UserMappings(entries) => {
                let (key, row) = entries.next()?;
                self.fields.user_mapping(key, row);
                self.tail = Tail::TextPairs(row.options.iter());
            }
            Entries::ForeignServers(entries) => {
                let (key, value) = entries.next()?;
                self.foreign_server(key, value);
            }
            Entries::GraphOids(entries) => {
                let (key, value) = entries.next()?;
                self.fields.graph(key, value);
                self.tail = Tail::Graph(value.labels.iter());
            }
            Entries::NativeTableSecurity(_)
            | Entries::TableSecurity(_)
            | Entries::Roles(_)
            | Entries::SequenceAuthorities(_)
            | Entries::Memberships(_)
            | Entries::Schemas(_)
            | Entries::Database(_)
            | Entries::ParameterGrants(_)
            | Entries::DefaultACLs(_)
            | Entries::LargeObjects(_)
            | Entries::BuiltinRoutines(_)
            | Entries::SystemRelations(_) => {
                unreachable!("security entries are emitted by their native cursor")
            }
        }
        Some(())
    }
}
