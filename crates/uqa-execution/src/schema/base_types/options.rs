//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain parse order for duplicate diagnostics. Resolve object-valued
//! options in the catalog order used by the type declaration.

use super::{error, procedures, TypeDeclarationContext};
use std::collections::BTreeMap;
use uqa_sql::{
    ast::{BaseTypeAttribute as Key, CreateBaseType, DefinitionOption, DefinitionOptionValue},
    catalog::{
        base_type::{BaseTypeIO, BaseTypeLayout, TypeAlignment, TypeStorage},
        collations::DEFAULT_COLLATION_OID,
    },
    SQLError, SQLNotice,
};

pub(super) struct Options<'a> {
    fields: BTreeMap<Key, &'a DefinitionOption>,
}

pub(super) struct Declaration {
    pub(super) layout: BaseTypeLayout,
    pub(super) hooks: uqa_sql::catalog::base_type::BaseTypeHooks,
    pub(super) io: BaseTypeIO,
    pub(super) category: u8,
    pub(super) preferred: bool,
    pub(super) delimiter: u8,
    pub(super) default: Option<String>,
    pub(super) collation_oid: u32,
}

impl<'a> Options<'a> {
    pub(super) fn collect(
        context: &TypeDeclarationContext<'_>,
        statement: &'a CreateBaseType,
    ) -> Result<Self, SQLError> {
        let mut fields = BTreeMap::new();
        for option in &statement.options {
            let name = &option.definition.name;
            let Some(key) = Key::from_option(name) else {
                context.types.notices.notice(
                    SQLNotice::warning(format!("type attribute \"{name}\" not recognized"))
                        .with_sqlstate("42601"),
                );
                continue;
            };
            if fields.insert(key, &option.definition).is_some() {
                return Err(
                    error("42601", "conflicting or redundant options").at_position(option.position)
                );
            }
        }
        Ok(Self { fields })
    }

    fn get(&self, key: Key) -> Option<&'a DefinitionOption> {
        self.fields.get(&key).copied()
    }

    fn name(&self, key: Key) -> Result<Option<&'a str>, SQLError> {
        let Some(option) = self.get(key) else {
            return Ok(None);
        };
        match &option.value {
            Some(DefinitionOptionValue::String(name)) => Ok(Some(name.as_str())),
            _ => Err(error("42601", format!("{} requires a name", option.name))),
        }
    }

    fn boolean(&self, key: Key) -> Result<bool, SQLError> {
        self.get(key).map_or(Ok(false), DefinitionOption::boolean)
    }

    pub(super) fn resolve(
        &self,
        context: &TypeDeclarationContext<'_>,
        oid: u32,
    ) -> Result<Declaration, SQLError> {
        let types = context.routines.definition.compilation.analysis.types;
        let mut layout = if let Some(name) = self.name(Key::Like)? {
            BaseTypeLayout::like(&types.resolve_catalog_column_type_name(name)?)?
        } else {
            BaseTypeLayout::default()
        };
        if let Some(length) = self.get(Key::InternalLength) {
            layout.length = BaseTypeLayout::parse_length(length)?;
        }
        let input = self.name(Key::Input)?;
        let output = self.name(Key::Output)?;
        let receive = self.name(Key::Receive)?;
        let send = self.name(Key::Send)?;
        let modifier_input = self.name(Key::TypeModifierInput)?;
        let modifier_output = self.name(Key::TypeModifierOutput)?;
        let analyze = self.name(Key::Analyze)?;
        let subscript = self.name(Key::Subscript)?;
        let category = if let Some(value) = self.get(Key::Category) {
            let text = value.text()?;
            let byte = text.as_bytes().first().copied().unwrap_or_default();
            if !uqa_sql::catalog::base_type::BaseTypeMetadata::valid_category(byte) {
                return Err(error(
                    "22023",
                    format!("invalid type category \"{text}\": must be simple ASCII"),
                ));
            }
            byte
        } else {
            b'U'
        };
        let preferred = self.boolean(Key::Preferred)?;
        let delimiter = if let Some(value) = self.get(Key::Delimiter) {
            value
                .text()?
                .as_bytes()
                .first()
                .copied()
                .unwrap_or_default()
        } else {
            uqa_sql::catalog::type_metadata::DEFAULT_TYPE_DELIMITER
        };
        let element = self
            .name(Key::Element)?
            .map(|name| types.resolve_catalog_column_type_name(name))
            .transpose()?;
        if let Some(ty @ uqa_sql::ColumnType::Pseudo(_)) = &element {
            return Err(error(
                "42804",
                format!("array element type cannot be {}", types.format_type(ty)?),
            ));
        }
        let default = self
            .get(Key::Default)
            .map(|option| option.text().map(std::borrow::Cow::into_owned))
            .transpose()?;
        if let Some(option) = self.get(Key::PassedByValue) {
            layout.by_value = option.boolean()?;
        }
        if let Some(option) = self.get(Key::Alignment) {
            layout.alignment = TypeAlignment::parse(&option.text()?)?;
        }
        if let Some(option) = self.get(Key::Storage) {
            layout.storage = TypeStorage::parse(&option.text()?)?;
        }
        let collation_oid = if self.boolean(Key::Collatable)? {
            u32::try_from(DEFAULT_COLLATION_OID).expect("default collation OID")
        } else {
            0
        };
        let input = input.ok_or_else(|| error("42P17", "type input function must be specified"))?;
        let output =
            output.ok_or_else(|| error("42P17", "type output function must be specified"))?;
        if modifier_output.is_some() && modifier_input.is_none() {
            return Err(error(
                "42P17",
                "type modifier output function is useless without a type modifier input function",
            ));
        }
        let io = procedures::bind(context, oid, input, output, receive, send)?;
        let hooks = procedures::resolve_hooks(
            context,
            modifier_input,
            modifier_output,
            analyze,
            subscript,
            element.as_ref(),
            layout,
        )?;
        layout.validate()?;
        Ok(Declaration {
            layout,
            hooks,
            io,
            category,
            preferred,
            delimiter,
            default,
            collation_oid,
        })
    }
}
