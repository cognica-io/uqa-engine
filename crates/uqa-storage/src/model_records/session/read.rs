//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{AddressForm, ModelRead, ModelRecordKey, ModelView};
use crate::{
    key_value::prefix_upper_bound,
    mvcc::{
        SerializableKeySpace, SerializablePredicate, SerializableReadContext, VersionError,
        VersionResult,
    },
    read_control::KeyValueWhileVisitor,
};
use std::ops::Bound::{self, Excluded, Included, Unbounded};

impl ModelView<'_> {
    pub fn visit(
        &self,
        request: ModelRead<'_>,
        context: Option<&SerializableReadContext>,
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> VersionResult<()> {
        self.control.check()?;
        let ModelRead {
            section,
            start,
            end,
            limit,
        } = request;
        let mut remaining = usize::try_from(limit.get())
            .map_err(|_| VersionError::InvalidEncoding("invalid model read limit"))?;
        let prefix = ModelRecordKey::key(section, &[], self.control)?;
        let address = |key: &[u8]| ModelRecordKey::key(section, key, self.control);
        let first = match start {
            Included(key) | Excluded(key) => Some(address(key)?),
            Unbounded => None,
        };
        let lower = match start {
            Included(_) | Unbounded => Included(first.as_deref().unwrap_or(&prefix)),
            Excluded(_) => Excluded(first.as_deref().expect("bounded start")),
        };
        let last = match end {
            Included(key) | Excluded(key) => Some(address(key)?),
            Unbounded => None,
        };
        let upper = match end {
            Included(_) => Included(last.as_deref().expect("bounded end")),
            Excluded(_) => Excluded(last.as_deref().expect("bounded end")),
            Unbounded => Unbounded,
        };
        if let Some(context) = context {
            let object = section.namespace.object;
            let space = SerializableKeySpace::Rows;
            let next;
            let predicate = match (lower, upper) {
                (Included(a), Included(b)) if a == b => {
                    SerializablePredicate::point(object, space, a)
                }
                (_, Unbounded) => {
                    next = prefix_upper_bound(&prefix).expect("framed model prefix");
                    SerializablePredicate::range(object, space, lower, Excluded(&next))
                }
                _ => SerializablePredicate::range(object, space, lower, upper),
            };
            context.observe_read(predicate, self.control)?;
        }
        // The provider continuation is strictly exclusive. Check an inclusive
        // lower bound once as a point, including the empty key of an open range.
        let from = first.as_deref().unwrap_or(&prefix);
        if !below_end(upper, from) {
            return Ok(());
        }
        let key = self.layout.address(from, AddressForm::Key, self.control)?;
        if matches!(lower, Included(_)) {
            let mut more = true;
            self.reader
                .visit_value_budgeted(&key, self.control, &mut |value| {
                    if let Some(value) = value {
                        more = self
                            .emit(request, &key, value, visit)
                            .map_err(VersionError::into_storage_error)?;
                        remaining -= 1;
                    }
                    Ok(())
                })?;
            if !more || remaining == 0 || upper == lower {
                return Ok(());
            }
        }
        let scan = self
            .layout
            .address(&prefix, AddressForm::Prefix, self.control)?;
        self.reader.visit_prefix_while(
            &scan,
            Some(&key),
            remaining,
            self.control,
            &mut |key, value| {
                self.emit(request, key, value, visit)
                    .map_err(VersionError::into_storage_error)
            },
        )?;
        Ok(())
    }

    fn emit(
        &self,
        request: ModelRead<'_>,
        key: &[u8],
        row: &[u8],
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> VersionResult<bool> {
        self.control.check()?;
        let (address, value) = self.layout.decode(key, row, self.control)?;
        let (section, suffix) = ModelRecordKey::address(address)?;
        if section != request.section {
            return Err(VersionError::InvalidEncoding(
                "model record outside selected section",
            ));
        }
        if !below_end(request.end, suffix) {
            return Ok(false);
        }
        if section.kind == crate::model_records::ModelRecordKind::Counter {
            crate::model_records::decode_counter(value)?;
        }
        Ok(visit(suffix, value)?)
    }
}

fn below_end(end: Bound<&[u8]>, key: &[u8]) -> bool {
    match end {
        Included(bound) => key <= bound,
        Excluded(bound) => key < bound,
        Unbounded => true,
    }
}
