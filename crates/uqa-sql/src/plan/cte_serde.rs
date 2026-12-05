//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::model::{CTECyclePlan, CTEPlan, CTEPlanBody, CTESearchPlan};

const STORED_NAME: &str = "CtePlan";

impl serde::Serialize for CTEPlan {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let field_count =
            5 + usize::from(self.search.is_some()) + usize::from(self.cycle.is_some());
        let mut state = serializer.serialize_struct(STORED_NAME, field_count)?;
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
            CTEPlanBody::Query(query) => state.serialize_field("query", query)?,
            CTEPlanBody::Command(command) => state.serialize_field("command", command)?,
        }
        state.end()
    }
}

impl<'de> serde::Deserialize<'de> for CTEPlan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, IgnoredAny, MapAccess, Visitor};
        use std::fmt;

        struct CTEPlanVisitor;

        impl<'de> Visitor<'de> for CTEPlanVisitor {
            type Value = CTEPlan;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "struct {STORED_NAME}")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<CTEPlan, A::Error> {
                let mut name: Option<String> = None;
                let mut columns: Option<Vec<String>> = None;
                let mut recursive: Option<bool> = None;
                let mut materialization: Option<crate::ast::CTEMaterialization> = None;
                let mut search: Option<Option<CTESearchPlan>> = None;
                let mut cycle: Option<Option<CTECyclePlan>> = None;
                let mut body: Option<CTEPlanBody> = None;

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
                            body = Some(CTEPlanBody::Query(map.next_value()?));
                        }
                        "command" => {
                            if body.is_some() {
                                return Err(de::Error::duplicate_field("command"));
                            }
                            body = Some(CTEPlanBody::Command(map.next_value()?));
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                Ok(CTEPlan {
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
        deserializer.deserialize_struct(STORED_NAME, FIELDS, CTEPlanVisitor)
    }
}
