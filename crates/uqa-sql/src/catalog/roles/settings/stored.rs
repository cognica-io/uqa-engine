//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{RoleSettingKey, RoleSettingValues, RoleSettings};
use crate::{
    ast::stored_input::{invalid, number, Input, Parts},
    catalog::roles::{identity::RoleSubject, RoleDefinitions},
    SQLError,
};
use uqa_core::{
    json::JsonToken,
    memory::{Budgeted, BudgetedMap, ProductionControl},
};

impl RoleSettings {
    pub fn read_stored(
        &mut self,
        text: &str,
        roles: &RoleDefinitions,
        control: &ProductionControl<'_>,
    ) -> Result<RoleSettingKey, SQLError> {
        let mut input = Input::new(text, *control);
        let mut parts = Parts::new(*control);
        let mut key = RoleSettingKey {
            database: 0,
            role: None,
        };
        let mut settings = RoleSettingValues::default();
        let first = input.next()?;
        input.fields(
            first,
            &["database", "role", "settings"],
            7,
            |input, index, token| {
                match index {
                    0 => key.database = number(token)?,
                    1 if token != JsonToken::Null => {
                        key.role = Some(input.stored_role_identity(token)?);
                    }
                    1 => (),
                    _ => {
                        settings.0 = parts.take(input.array(token, |input, token| {
                            let mut pair = input.array_cursor(token)?;
                            let name = pair.next(input)?.ok_or_else(invalid)?;
                            let name = input.text(name)?;
                            let value = pair.next(input)?.ok_or_else(invalid)?;
                            let value = input.text(value)?;
                            if pair.next(input)?.is_some() {
                                return Err(invalid());
                            }
                            let mut parts = Parts::new(input.control);
                            let fields = (parts.take(name), parts.take(value));
                            parts.finish(fields)
                        })?);
                    }
                }
                Ok(())
            },
        )?;
        input.end()?;
        key.validate_database()?;
        if key.role.is_some_and(|role| role.role_name(roles).is_none()) {
            return Err(SQLError::Internal(
                "role setting references an unknown role incarnation".into(),
            ));
        }
        if settings.0.is_empty() || self.contains_key(&key) {
            return Err(SQLError::Internal(
                "empty or duplicate role setting tuple".into(),
            ));
        }
        let mut names = BudgetedMap::new(self.budget());
        for (name, _) in &settings.0 {
            control.check()?;
            if name.is_empty()
                || name.contains(['\0', '='])
                || names.insert(name.as_str(), ())?.is_some()
            {
                return Err(SQLError::Internal(
                    "invalid or duplicate role setting name".into(),
                ));
            }
        }
        drop(names);
        let entry = parts.finish(settings)?.into_budgeted().map_err(|_| {
            SQLError::Internal("role setting input requires an admitted control".into())
        })?;
        self.insert_image_entry(Budgeted::new(key, self.budget().empty_reservation()), entry)?;
        Ok(key)
    }
}
