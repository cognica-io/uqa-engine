//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exhaustive projections preserve native type, foreign-server and graph metadata.

use super::Fields;
use crate::catalog::{
    collations::{
        registry::{CollationChange, StoredCollation},
        CollationDefinition, CollationLocale,
    },
    enum_type::{StoredEnum, StoredEnumLabel},
    foreign_server::{ForeignServerDefinition, ForeignServerMetadata},
    foreign_user_mapping::{UserMapping, UserMappingKey},
    foreign_wrapper::ForeignWrapperReference,
    graph_oids::{EndpointIndexOids, GraphCatalogOids, IndexConstraintOids, LabelCatalogOids},
    relation_oids::RelationCatalogOids,
    security_labels::{SecurityLabel, SecurityLabelKey},
    shell_type::StoredShellType,
    text_search::definitions::TextSearchChange,
};
use uqa_core::RelationIdentity;

impl<'a> Fields<'a> {
    pub fn table_revision(&mut self, column: &'a str, revision: [u8; 16]) {
        self.text(column);
        self.scalar(revision);
    }

    pub fn table_location(&mut self, column: &'a str, location: uqa_core::TupleLocation) {
        self.text(column);
        self.scalar(location.to_le_bytes());
    }

    pub fn security_label(&mut self, key: &'a SecurityLabelKey, label: &'a SecurityLabel) {
        self.scalar(key.object.class_id.to_le_bytes());
        self.scalar(key.object.object_id.to_le_bytes());
        self.scalar(key.object.sub_id.to_le_bytes());
        self.text(&key.provider);
        self.text(&label.text);
    }

    pub(super) fn relation_identity(&mut self, identity: &'a RelationIdentity) {
        let RelationIdentity { schema, name } = identity;
        self.text(schema);
        self.text(name);
    }

    pub fn text_search_definition(
        &mut self,
        key: crate::catalog::dependencies::ObjectAddress,
        change: &'a TextSearchChange,
    ) -> &'a [(i32, u32)] {
        self.scalar(key.class_id.to_le_bytes());
        self.scalar(key.object_id.to_le_bytes());
        self.flag(matches!(change, TextSearchChange::Configuration(_)));
        let TextSearchChange::Configuration(config) = change else {
            return &[];
        };
        self.relation_identity(&config.identity);
        self.identity(config.owner);
        self.scalar(config.parser.to_le_bytes());
        self.count(config.mappings.len());
        &config.mappings
    }

    pub fn collation_definition(&mut self, oid: u32, change: &'a CollationChange) {
        self.scalar(oid.to_le_bytes());
        self.flag(matches!(change, CollationChange::Defined(_)));
        let CollationChange::Defined(StoredCollation {
            identity,
            owner,
            definition,
        }) = change
        else {
            return;
        };
        self.relation_identity(identity);
        self.identity(*owner);
        let CollationDefinition {
            locale,
            deterministic,
            encoding,
            version,
        } = definition;
        self.bytes(locale.provider_code().as_bytes());
        match locale {
            CollationLocale::DatabaseDefault => {}
            CollationLocale::Builtin(name) => self.text(name),
            CollationLocale::Libc { collate, ctype } => {
                self.text(collate);
                self.text(ctype);
            }
            CollationLocale::ICU { locale, rules } => {
                self.text(locale);
                self.optional_text(rules.as_deref());
            }
        }
        self.flag(*deterministic);
        self.scalar(encoding.to_le_bytes());
        self.optional_text(version.as_deref());
    }

    pub fn user_mapping(&mut self, key: &UserMappingKey, row: &UserMapping) {
        self.scalar(key.server.oid.to_le_bytes());
        self.scalar(key.server.object_id);
        self.optional_role(key.role);
        self.scalar(row.oid.to_le_bytes());
        self.scalar(row.object_id);
        self.scalar(row.revision.to_le_bytes());
        self.count(row.options.len());
    }

    pub fn enum_type(&mut self, key: &'a str, value: &'a StoredEnum) {
        let StoredEnum {
            object_id,
            oid,
            array_oid,
            array_name,
            identity,
            owner,
            labels,
            usage_acl: _,
        } = value;
        self.text(key);
        self.scalar(*object_id);
        self.scalar(oid.to_le_bytes());
        self.scalar(array_oid.to_le_bytes());
        self.text(array_name);
        self.relation_identity(identity);
        self.identity(*owner);
        self.count(labels.len());
    }

    pub fn enum_label(&mut self, value: &'a StoredEnumLabel) {
        let StoredEnumLabel {
            oid,
            key,
            label,
            sort_order,
        } = value;
        self.scalar(oid.to_le_bytes());
        self.blob(key.as_bytes());
        self.text(label);
        self.scalar(sort_order.to_bits().to_le_bytes());
    }

    pub fn shell(&mut self, key: &'a str, value: &'a StoredShellType) {
        let StoredShellType {
            object_id,
            oid,
            identity,
            owner,
            usage_acl: _,
            definition,
        } = value;
        self.text(key);
        self.scalar(*object_id);
        self.scalar(oid.to_le_bytes());
        self.relation_identity(identity);
        self.identity(*owner);
        self.flag(definition.is_some());
        if let Some(base) = definition {
            self.text(&base.array_name);
            self.optional_text(base.default.as_deref());
            self.base_type_metadata(base.metadata);
        }
    }

    pub(super) fn base_type_metadata(
        &mut self,
        metadata: crate::catalog::base_type::BaseTypeMetadata,
    ) {
        let fields = crate::catalog::base_type::TypeFields::from(metadata);
        self.scalar(fields.attributes);
        self.scalar::<{ size_of::<[u32; 7]>() }>(
            fields
                .oids
                .map(u32::to_le_bytes)
                .as_flattened()
                .try_into()
                .expect("seven OIDs"),
        );
        self.scalar(fields.input);
        self.scalar(fields.output);
        self.scalar(fields.receive);
        self.scalar(fields.send);
    }

    pub fn foreign_server(&mut self, key: &'a str, value: &'a ForeignServerDefinition) {
        let ForeignServerDefinition {
            name,
            fdw_type,
            options,
            metadata,
        } = value;
        let ForeignServerMetadata {
            oid,
            object_id,
            owner,
            revision,
            server_type,
            version,
            option_order,
            wrapper_reference,
            usage_acl,
        } = metadata;
        self.text(key);
        self.text(name);
        self.text(fdw_type);
        self.scalar(oid.to_le_bytes());
        self.scalar(*object_id);
        self.identity(*owner);
        self.optional_text(server_type.as_deref());
        self.optional_text(version.as_deref());
        self.flag(wrapper_reference.is_some());
        if let Some(ForeignWrapperReference { oid, object_id }) = wrapper_reference {
            self.scalar(oid.to_le_bytes());
            self.scalar(*object_id);
        }
        self.count(options.len());
        let acl_flag = u8::from(usage_acl.is_some()) << 7;
        if *revision == 0 {
            self.scalar([acl_flag | u8::from(option_order.is_some())]);
        } else {
            self.scalar([acl_flag | 2]);
            self.scalar(revision.to_le_bytes());
            self.flag(option_order.is_some());
        }
        if let Some(order) = option_order {
            self.count(order.len());
        }
    }

    pub fn graph(&mut self, key: &'a str, value: &'a GraphCatalogOids) {
        let GraphCatalogOids {
            namespace,
            label_sequence,
            labels,
        } = value;
        self.text(key);
        self.scalar(namespace.to_le_bytes());
        self.scalar(label_sequence.to_le_bytes());
        self.count(labels.len());
    }

    pub fn graph_label(&mut self, key: u32, value: &'a LabelCatalogOids) {
        let LabelCatalogOids {
            sequence,
            relation,
            id_default,
            properties_default,
            not_null,
            toast_table,
            toast_index,
            primary_key,
            endpoint_indexes,
            trigger,
        } = value;
        let RelationCatalogOids {
            relation,
            row_type,
            array_type,
            rule,
        } = relation;
        self.scalar(key.to_le_bytes());
        self.scalar(sequence.to_le_bytes());
        self.scalar(relation.to_le_bytes());
        self.optional_u32(*row_type);
        self.optional_u32(*array_type);
        self.optional_u32(*rule);
        self.scalar(id_default.to_le_bytes());
        self.scalar(properties_default.to_le_bytes());
        self.scalar(toast_table.to_le_bytes());
        self.scalar(toast_index.to_le_bytes());
        self.flag(primary_key.is_some());
        if let Some(IndexConstraintOids { index, constraint }) = primary_key {
            self.scalar(index.to_le_bytes());
            self.scalar(constraint.to_le_bytes());
        }
        self.flag(endpoint_indexes.is_some());
        if let Some(EndpointIndexOids { start_id, end_id }) = endpoint_indexes {
            self.scalar(start_id.to_le_bytes());
            self.scalar(end_id.to_le_bytes());
        }
        self.scalar(trigger.to_le_bytes());
        self.count(not_null.len());
    }
}
