//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::stored_input::InputError;
use crate::ast::{
    stored_input::{boolean, invalid, number, optional, unit, Input},
    ArraySliceBounds, FunctionDispatch,
};
use uqa_core::json::JSONToken;

impl<'a> Input<'a, '_> {
    pub(super) fn dispatch(
        &mut self,
        token: JSONToken<'a>,
    ) -> Result<FunctionDispatch, InputError> {
        let (tag, object) = self.tag(token)?;
        let value = if matches!(
            tag.as_str(),
            "NumericOperator"
                | "TextOutput"
                | "ObjectPrivilege"
                | "LockObservation"
                | "ModelReport"
                | "Backend"
                | "OperatorProcedure"
                | "BooleanTest"
                | "Conditional"
                | "ArraySlicesWithBounds"
                | "Pattern"
                | "Range"
                | "DeclaredRange"
                | "Enum"
                | "TypeSupport"
                | "BinaryCast"
                | "InputOutputCast"
                | "JsonPath"
                | "JsonExtract"
                | "CollationFor"
                | "PatternEscape"
                | "XMLParse"
                | "ValueNullTest"
                | "Collate"
                | "Concat"
                | "TypeOf"
        ) {
            if !object {
                return Err(invalid());
            }
            let token = self.next()?;
            self.dispatch_payload(&tag, token)?
        } else {
            let value = unit::<FunctionDispatch>(&tag)?;
            if object && self.next()? != JSONToken::Null {
                return Err(invalid());
            }
            value
        };
        self.close_tag(object)?;
        Ok(value)
    }

    fn dispatch_payload(
        &mut self,
        tag: &str,
        token: JSONToken<'a>,
    ) -> Result<FunctionDispatch, InputError> {
        use FunctionDispatch as D;
        match tag {
            "OperatorProcedure" => number(token).map(D::OperatorProcedure),
            "TextOutput" => Ok(D::TextOutput(unit(&self.unit_tag(token)?)?)),
            "NumericOperator" => Ok(D::NumericOperator(unit(&self.unit_tag(token)?)?)),
            "ObjectPrivilege" => Ok(D::ObjectPrivilege(unit(&self.unit_tag(token)?)?)),
            "LockObservation" => Ok(D::CatalogRecord(unit(&self.unit_tag(token)?)?)),
            "ModelReport" => Ok(D::ModelReport(unit(&self.unit_tag(token)?)?)),
            "Backend" => Ok(D::Backend(unit(&self.unit_tag(token)?)?)),
            "BooleanTest" => Ok(D::BooleanTest(unit(&self.unit_tag(token)?)?)),
            "Conditional" => Ok(D::Conditional(unit(&self.unit_tag(token)?)?)),
            "ArraySlicesWithBounds" => Ok(D::ArraySlicesWithBounds(self.slice_bounds(token)?)),
            "Pattern" => self.pattern_dispatch(token),
            "Range" => self.range_dispatch(token),
            "DeclaredRange" => {
                self.typed_operation(token, |operation, type_oid| D::DeclaredRange {
                    operation,
                    type_oid,
                })
            }
            "Enum" => self.typed_operation(token, |operation, type_oid| D::Enum {
                operation,
                type_oid,
            }),
            "BinaryCast" => self.cast_key(token).map(FunctionDispatch::BinaryCast),
            "InputOutputCast" => self.cast_key(token).map(FunctionDispatch::InputOutputCast),
            "TypeSupport" => self.typed_operation(token, |operation, type_oid| D::TypeSupport {
                operation,
                type_oid,
            }),
            "JsonPath" | "JsonExtract" => self.json_dispatch(tag, token),
            "XMLParse" => {
                let [document, preserve_whitespace] =
                    self.binary_options(token, ["document", "preserve_whitespace"])?;
                Ok(D::XMLParse {
                    document,
                    preserve_whitespace,
                })
            }
            "CollationFor" => self.collation_dispatch(token),
            "PatternEscape" | "ValueNullTest" => {
                let mut flag = false;
                let field = if tag == "PatternEscape" {
                    "similar"
                } else {
                    "negated"
                };
                self.fields(token, &[field], 1, |_, _, value| {
                    flag = boolean(value)?;
                    Ok(())
                })?;
                Ok(if tag == "PatternEscape" {
                    D::PatternEscape { similar: flag }
                } else {
                    D::ValueNullTest { negated: flag }
                })
            }
            "Collate" | "Concat" | "TypeOf" => {
                let mut oid = None;
                let field = if tag == "TypeOf" { "type_oid" } else { "oid" };
                self.fields(
                    token,
                    &[field],
                    u64::from(tag == "TypeOf"),
                    |_, _, value| {
                        oid = if tag == "TypeOf" {
                            Some(number(value)?)
                        } else {
                            optional(value)?
                        };
                        Ok(())
                    },
                )?;
                Ok(match tag {
                    "Collate" => D::Collate { oid },
                    "Concat" => D::Concat { oid },
                    _ => D::TypeOf {
                        type_oid: oid.ok_or_else(invalid)?,
                    },
                })
            }
            _ => Err(invalid()),
        }
    }

    pub(super) fn slice_bounds(
        &mut self,
        token: JSONToken<'a>,
    ) -> Result<ArraySliceBounds, InputError> {
        let mut masks = [0; 2];
        self.fields(
            token,
            &["omitted_lower", "omitted_upper"],
            3,
            |_, index, token| {
                masks[index] = number(token)?;
                Ok(())
            },
        )?;
        Ok(ArraySliceBounds::from_stored_masks(masks))
    }

    fn cast_key(
        &mut self,
        token: JSONToken<'a>,
    ) -> Result<crate::catalog::casts::CastKey, InputError> {
        let mut types = [0_u32; 2];
        self.fields(token, &["source", "target"], 3, |_, index, value| {
            types[index] = number(value)?;
            Ok(())
        })?;
        crate::catalog::casts::CastKey::new(types[0], types[1]).ok_or_else(invalid)
    }

    fn pattern_dispatch(&mut self, token: JSONToken<'a>) -> Result<FunctionDispatch, InputError> {
        let (mut operator, mut oid) = (None, None);
        self.fields(token, &["operator", "oid"], 1, |input, index, token| {
            if index == 0 {
                operator = Some(unit(&input.unit_tag(token)?)?);
            } else {
                oid = optional(token)?
                    .map(|value| std::num::NonZeroU32::new(value).ok_or_else(invalid))
                    .transpose()?;
            }
            Ok(())
        })?;
        Ok(FunctionDispatch::Pattern {
            operator: operator.ok_or_else(invalid)?,
            oid,
        })
    }

    fn range_dispatch(&mut self, token: JSONToken<'a>) -> Result<FunctionDispatch, InputError> {
        let (mut operation, mut subtype, mut multirange) = (None, None, false);
        self.fields(
            token,
            &["operation", "subtype", "multirange"],
            7,
            |input, index, token| {
                match index {
                    0 => operation = Some(unit(&input.unit_tag(token)?)?),
                    1 => subtype = Some(unit(&input.unit_tag(token)?)?),
                    _ => multirange = boolean(token)?,
                }
                Ok(())
            },
        )?;
        Ok(FunctionDispatch::Range {
            operation: operation.ok_or_else(invalid)?,
            subtype: subtype.ok_or_else(invalid)?,
            multirange,
        })
    }

    fn typed_operation<O: serde::de::DeserializeOwned>(
        &mut self,
        token: JSONToken<'a>,
        dispatch: impl FnOnce(O, u32) -> FunctionDispatch,
    ) -> Result<FunctionDispatch, InputError> {
        let (mut operation, mut type_oid) = (None, 0);
        self.fields(
            token,
            &["operation", "type_oid"],
            3,
            |input, index, token| {
                if index == 0 {
                    operation = Some(unit(&input.unit_tag(token)?)?);
                } else {
                    type_oid = number(token)?;
                }
                Ok(())
            },
        )?;
        Ok(dispatch(operation.ok_or_else(invalid)?, type_oid))
    }

    fn binary_options(
        &mut self,
        token: JSONToken<'a>,
        names: [&str; 2],
    ) -> Result<[bool; 2], InputError> {
        let mut flags = [false; 2];
        self.fields(token, &names, 3, |_, index, token| {
            flags[index] = boolean(token)?;
            Ok(())
        })?;
        Ok(flags)
    }

    fn json_dispatch(
        &mut self,
        tag: &str,
        token: JSONToken<'a>,
    ) -> Result<FunctionDispatch, InputError> {
        let second = if tag == "JsonPath" { "jsonb" } else { "path" };
        let flags = self.binary_options(token, ["as_text", second])?;
        Ok(if tag == "JsonPath" {
            FunctionDispatch::JSONExtractPath {
                as_text: flags[0],
                jsonb: flags[1],
            }
        } else {
            FunctionDispatch::JSONExtract {
                as_text: flags[0],
                path: flags[1],
            }
        })
    }

    fn collation_dispatch(&mut self, token: JSONToken<'a>) -> Result<FunctionDispatch, InputError> {
        let (mut collation_oid, mut noncollatable_type_oid) = (0, None);
        self.fields(
            token,
            &["collation_oid", "noncollatable_type_oid"],
            1,
            |_, index, token| {
                if index == 0 {
                    collation_oid = number(token)?;
                } else {
                    noncollatable_type_oid = optional(token)?;
                }
                Ok(())
            },
        )?;
        Ok(FunctionDispatch::CollationFor {
            collation_oid,
            noncollatable_type_oid,
        })
    }
}
