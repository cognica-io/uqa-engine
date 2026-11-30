//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::model::{CteCyclePlan, CtePlan, CtePlanBody, CteSearchPlan};

impl serde::Serialize for CtePlan {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let field_count =
            5 + usize::from(self.search.is_some()) + usize::from(self.cycle.is_some());
        let mut state = serializer.serialize_struct("CtePlan", field_count)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("columns", &self.columns)?;
        state.serialize_field("recursive", &self.recursive)?;
        state.serialize_field("materialization", &self.materialization)?;
        if let Some(search) = &self.search {
            state.serialize_field("search", search)?;
        }
        if let Some(cycle) = &self.cycle {
            state.serialize_field("cycle", cycle)?;
        }
        match &self.body {
            CtePlanBody::Query(query) => state.serialize_field("query", query)?,
            CtePlanBody::Command(command) => state.serialize_field("command", command)?,
        }
        state.end()
    }
}

impl<'de> serde::Deserialize<'de> for CtePlan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, IgnoredAny, MapAccess, Visitor};
        use std::fmt;

        struct CtePlanVisitor;

        impl<'de> Visitor<'de> for CtePlanVisitor {
            type Value = CtePlan;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct CtePlan")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<CtePlan, A::Error> {
                let mut name: Option<String> = None;
                let mut columns: Option<Vec<String>> = None;
                let mut recursive: Option<bool> = None;
                let mut materialization: Option<crate::ast::CteMaterialization> = None;
                let mut search: Option<Option<CteSearchPlan>> = None;
                let mut cycle: Option<Option<CteCyclePlan>> = None;
                let mut body: Option<CtePlanBody> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => {
                            if name.is_some() {
                                return Err(de::Error::duplicate_field("name"));
                            }
                            name = Some(map.next_value()?);
                        }
                        "columns" => {
                            if columns.is_some() {
                                return Err(de::Error::duplicate_field("columns"));
                            }
                            columns = Some(map.next_value()?);
                        }
                        "recursive" => {
                            if recursive.is_some() {
                                return Err(de::Error::duplicate_field("recursive"));
                            }
                            recursive = Some(map.next_value()?);
                        }
                        "materialization" => {
                            if materialization.is_some() {
                                return Err(de::Error::duplicate_field("materialization"));
                            }
                            materialization = Some(map.next_value()?);
                        }
                        "search" => {
                            if search.is_some() {
                                return Err(de::Error::duplicate_field("search"));
                            }
                            search = Some(map.next_value()?);
                        }
                        "cycle" => {
                            if cycle.is_some() {
                                return Err(de::Error::duplicate_field("cycle"));
                            }
                            cycle = Some(map.next_value()?);
                        }
                        "query" => {
                            if body.is_some() {
                                return Err(de::Error::duplicate_field("query"));
                            }
                            body = Some(CtePlanBody::Query(map.next_value()?));
                        }
                        "command" => {
                            if body.is_some() {
                                return Err(de::Error::duplicate_field("command"));
                            }
                            body = Some(CtePlanBody::Command(map.next_value()?));
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                Ok(CtePlan {
                    name: name.ok_or_else(|| de::Error::missing_field("name"))?,
                    columns: columns.ok_or_else(|| de::Error::missing_field("columns"))?,
                    recursive: recursive.ok_or_else(|| de::Error::missing_field("recursive"))?,
                    materialization: materialization.unwrap_or_default(),
                    search: search.flatten(),
                    cycle: cycle.flatten(),
                    body: body.ok_or_else(|| de::Error::missing_field("query"))?,
                })
            }
        }

        const FIELDS: &[&str] = &[
            "name",
            "columns",
            "recursive",
            "materialization",
            "search",
            "cycle",
            "query",
            "command",
        ];
        deserializer.deserialize_struct("CtePlan", FIELDS, CtePlanVisitor)
    }
}
