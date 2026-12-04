//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read one collation declaration or installed-object removal from persistent catalog metadata.

use super::{invalid_definition, CollationChange, CollationDefinitions, StoredCollation};
use crate::{
    ast::stored_input::{boolean, invalid, number, Input, InputError, Parts},
    catalog::collations::{CollationDefinition, CollationLocale},
    SQLError,
};
use uqa_core::{
    catalog_role::RoleIdentity,
    json::JsonToken,
    memory::{Budgeted, Produced, ProductionControl},
    RelationIdentity,
};

impl CollationDefinitions {
    pub fn read_stored(
        &mut self,
        oid: u32,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let value = decode(text, control).map_err(|error| match error {
            InputError::Invalid => invalid_definition("collation declaration"),
            InputError::Resource(error) => error.into(),
        })?;
        value.validate_durable_header(oid)?;
        if self.contains_key(&oid) {
            return Err(invalid_definition("duplicate collation OID"));
        }
        let value = value.into_budgeted().map_err(|_| {
            SQLError::Internal("stored collation input requires a memory budget".into())
        })?;
        self.insert_image_entry(Budgeted::new(oid, self.budget().empty_reservation()), value)
    }
}

fn decode(
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<CollationChange>, InputError> {
    let mut input = Input::new(text, *control);
    let mut parts = Parts::new(*control);
    let first = input.next()?;
    let change = if first == JsonToken::Null {
        CollationChange::Removed
    } else {
        let mut stored = StoredCollation {
            identity: RelationIdentity::new("", ""),
            owner: RoleIdentity::BOOTSTRAP,
            definition: CollationDefinition {
                locale: CollationLocale::DatabaseDefault,
                deterministic: false,
                encoding: 0,
                version: None,
            },
        };
        input.closed_fields(
            first,
            &[
                "schema",
                "name",
                "owner",
                "locale",
                "deterministic",
                "encoding",
                "version",
            ],
            [127, 127],
            |input, index, token| {
                match index {
                    0 => stored.identity.schema = parts.take(input.text(token)?),
                    1 => stored.identity.name = parts.take(input.text(token)?),
                    2 => stored.owner = input.stored_role_identity(token)?,
                    3 => stored.definition.locale = read_locale(input, token, &mut parts)?,
                    4 => stored.definition.deterministic = boolean(token)?,
                    5 => stored.definition.encoding = number(token)?,
                    _ => stored.definition.version = optional_text(input, token, &mut parts)?,
                }
                Ok(())
            },
        )?;
        CollationChange::Defined(stored)
    };
    input.end()?;
    parts.finish(change)
}

fn text(
    input: &Input<'_, '_>,
    token: JsonToken<'_>,
    parts: &mut Parts<'_>,
) -> Result<String, InputError> {
    let value = input.text(token)?;
    for bytes in value.as_bytes().chunks(4096) {
        input.control.check()?;
        if bytes.contains(&0) {
            return Err(invalid());
        }
    }
    Ok(parts.take(value))
}

fn optional_text(
    input: &Input<'_, '_>,
    token: JsonToken<'_>,
    parts: &mut Parts<'_>,
) -> Result<Option<String>, InputError> {
    if token == JsonToken::Null {
        Ok(None)
    } else {
        text(input, token, parts).map(Some)
    }
}

fn read_locale<'a>(
    input: &mut Input<'a, '_>,
    token: JsonToken<'a>,
    parts: &mut Parts<'_>,
) -> Result<CollationLocale<String>, InputError> {
    let (tag, object) = input.tag(token)?;
    let locale = match (tag.as_str(), object) {
        ("DatabaseDefault", false) => CollationLocale::DatabaseDefault,
        ("Builtin", true) => {
            let token = input.next()?;
            CollationLocale::Builtin(text(input, token, parts)?)
        }
        ("Libc", true) => {
            let (mut collate, mut ctype) = (String::new(), String::new());
            let token = input.next()?;
            input.closed_fields(
                token,
                &["collate", "ctype"],
                [3, 3],
                |input, field, token| {
                    if field == 0 {
                        collate = text(input, token, parts)?;
                    } else {
                        ctype = text(input, token, parts)?;
                    }
                    Ok(())
                },
            )?;
            CollationLocale::Libc { collate, ctype }
        }
        ("Icu", true) => {
            let (mut locale, mut rules) = (String::new(), None);
            let token = input.next()?;
            input.closed_fields(
                token,
                &["locale", "rules"],
                [3, 3],
                |input, field, token| {
                    if field == 0 {
                        locale = text(input, token, parts)?;
                    } else {
                        rules = optional_text(input, token, parts)?;
                    }
                    Ok(())
                },
            )?;
            CollationLocale::Icu { locale, rules }
        }
        _ => return Err(invalid()),
    };
    input.close_tag(object)?;
    Ok(locale)
}
