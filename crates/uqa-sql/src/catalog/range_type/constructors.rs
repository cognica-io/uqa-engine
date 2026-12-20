//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range declarations own their generated routine OIDs, source symbols and signatures.

use super::StoredRange;
use crate::catalog::languages::RoutineLanguage;
use crate::{
    ast::{
        CreateFunction, FunctionBody, FunctionParamMode, FunctionReturns, UserTypeIdentity,
        UserTypeKind,
    },
    catalog::{
        type_definitions::TypeDefinitions,
        work::{compare_text, inline, ReferenceWork, Work},
    },
    ColumnType, SQLError,
};
use std::sync::Arc;
use uqa_core::memory::{BudgetedMap, MemoryBudget, Produced, ProductionControl};

#[derive(Clone, Copy)]
pub enum ConstructorArgument {
    Endpoint,
    Flags,
    Range,
    VariadicRanges,
}

impl ConstructorArgument {
    pub fn mode(self) -> FunctionParamMode {
        if matches!(self, Self::VariadicRanges) {
            FunctionParamMode::Variadic
        } else {
            FunctionParamMode::In
        }
    }
}

/// Canonical type names shared by the five routines belonging to one range declaration.
pub struct RangeConstructorTypes {
    endpoint: Produced<String>,
    flags: Produced<String>,
    range: Produced<String>,
    multirange: Produced<String>,
    range_array: Produced<String>,
}

impl RangeConstructorTypes {
    pub fn for_range(
        range: &StoredRange,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        inline(Self::from_range_with_work(range, control, &mut ()))
    }

    async fn from_range_with_work(
        range: &StoredRange,
        control: &ProductionControl<'_>,
        work: &mut (impl Work + Send),
    ) -> Result<Self, SQLError> {
        let native_name = |kind, oid, dimensions| {
            UserTypeIdentity {
                kind,
                oid,
                dimensions,
            }
            .render_with_control(control)
        };
        Ok(Self {
            endpoint: range
                .subtype
                .catalog_name_with_input_work(control, &mut ReferenceWork { control, work })
                .await?,
            flags: ColumnType::Text.catalog_name_with_control(control)?,
            range: native_name(UserTypeKind::Range, range.oid, 0)?,
            multirange: native_name(UserTypeKind::Multirange, range.multirange.oid, 0)?,
            range_array: native_name(UserTypeKind::Range, range.oid, 1)?,
        })
    }

    pub fn argument(&self, argument: ConstructorArgument) -> &str {
        match argument {
            Endpoint => &self.endpoint,
            Flags => &self.flags,
            Range => &self.range,
            VariadicRanges => &self.range_array,
        }
    }

    pub fn result(&self, constructor: &RangeConstructor) -> &str {
        if constructor.multirange {
            &self.multirange
        } else {
            &self.range
        }
    }
}

pub struct RangeConstructor {
    pub symbol: &'static str,
    pub multirange: bool,
    pub arguments: &'static [ConstructorArgument],
}

impl RangeConstructor {
    pub(crate) const EMPTY_MULTIRANGE: Self = Self {
        symbol: "multirange_constructor0",
        multirange: true,
        arguments: &[],
    };

    pub(crate) const SINGLE_RANGE: Self = Self {
        symbol: "multirange_constructor1",
        multirange: true,
        arguments: &[Range],
    };

    pub(crate) const VARIADIC_RANGES: Self = Self {
        symbol: "multirange_constructor2",
        multirange: true,
        arguments: &[VariadicRanges],
    };

    fn result_oid(&self, range: &StoredRange) -> u32 {
        if self.multirange {
            range.multirange.oid
        } else {
            range.oid
        }
    }

    /// Replacing a constructor with a SQL routine retains its OID and releases its internal type dependency.
    pub fn owns_routine(&self, range: &StoredRange, routine: &CreateFunction) -> bool {
        routine.language == RoutineLanguage::Internal
            && constructor_result_oid(routine) == Some(self.result_oid(range))
    }
}

fn constructor_result_oid(routine: &CreateFunction) -> Option<u32> {
    let FunctionReturns::Scalar { type_name } = &routine.returns else {
        return None;
    };
    // The longest canonical scalar spelling contains a multirange prefix and a 32-bit decimal OID.
    if type_name.len() > "multirange#4294967295".len() {
        return None;
    }
    let identity = UserTypeIdentity::parse(type_name)?;
    (identity.dimensions == 0
        && matches!(
            identity.kind,
            UserTypeKind::Range | UserTypeKind::Multirange
        ))
    .then_some(identity.oid)
}

use ConstructorArgument::{Endpoint, Flags, Range, VariadicRanges};

pub type RangeConstructorOIDs = [u32; RANGE_CONSTRUCTORS.len()];

/// Look up the generated cast by its signature, independently of declaration order.
pub(super) fn cast_constructor(oids: RangeConstructorOIDs) -> Option<u32> {
    oids.into_iter()
        .zip(&RANGE_CONSTRUCTORS)
        .find_map(|(oid, constructor)| matches!(constructor.arguments, [Range]).then_some(oid))
}

pub static RANGE_CONSTRUCTORS: [RangeConstructor; 5] = [
    RangeConstructor {
        symbol: "range_constructor2",
        multirange: false,
        arguments: &[Endpoint, Endpoint],
    },
    RangeConstructor {
        symbol: "range_constructor3",
        multirange: false,
        arguments: &[Endpoint, Endpoint, Flags],
    },
    RangeConstructor::EMPTY_MULTIRANGE,
    RangeConstructor::SINGLE_RANGE,
    RangeConstructor::VARIADIC_RANGES,
];

pub(crate) struct CapturedRangeConstructor {
    declaration: &'static RangeConstructor,
    types: Arc<Produced<RangeConstructorTypes>>,
    supplies_cast: bool,
}

impl CapturedRangeConstructor {
    pub(crate) async fn validate(
        &self,
        routine: &CreateFunction,
        control: &ProductionControl<'_>,
        work: &mut (impl Work + Send),
    ) -> Result<(), SQLError> {
        let declaration = self.declaration;
        let mismatch = || {
            SQLError::Internal(format!(
                "range constructor {} disagrees with its type declaration",
                declaration.symbol
            ))
        };
        let (FunctionBody::Source(symbol), FunctionReturns::Scalar { type_name }) =
            (&routine.body, &routine.returns)
        else {
            return Err(mismatch());
        };
        if routine.language != RoutineLanguage::Internal
            || routine.is_procedure
            || symbol != declaration.symbol
            || type_name != self.types.result(declaration)
            || routine.params.len() != declaration.arguments.len()
        {
            return Err(mismatch());
        }
        for (param, expected) in routine.params.iter().zip(declaration.arguments) {
            if param.mode != expected.mode()
                || param.default.is_some()
                || !compare_text(
                    work,
                    &param.type_name,
                    self.types.argument(*expected),
                    control,
                )
                .await?
                .is_eq()
            {
                return Err(mismatch());
            }
        }
        Ok(())
    }
}

/// A range's recorded OIDs identify its constructors even after the types or routines are renamed.
pub struct RangeConstructorOwners {
    routines: BudgetedMap<(u32, u32), CapturedRangeConstructor>,
}

impl RangeConstructorOwners {
    pub fn empty(memory: &MemoryBudget) -> Self {
        Self {
            routines: BudgetedMap::new(memory),
        }
    }

    pub fn from_ranges(
        ranges: &TypeDefinitions<StoredRange>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        inline(Self::from_ranges_with_work(ranges, control, &mut ()))
    }

    pub async fn from_ranges_with_work(
        ranges: &TypeDefinitions<StoredRange>,
        control: &ProductionControl<'_>,
        work: &mut (impl Work + Send),
    ) -> Result<Self, SQLError> {
        let memory = control
            .budget()
            .cloned()
            .unwrap_or_else(|| MemoryBudget::new(usize::MAX));
        let mut owners = Self::empty(&memory);
        for range in ranges.values() {
            work.checkpoint().await?;
            control.check()?;
            if let Some(oids) = range.constructor_oids {
                let types =
                    RangeConstructorTypes::from_range_with_work(range, control, work).await?;
                let types = control
                    .finish(types, control.empty_reservation())?
                    .into_shared(control)?;
                for (oid, declaration) in oids.into_iter().zip(&RANGE_CONSTRUCTORS) {
                    let constructor = CapturedRangeConstructor {
                        supplies_cast: range.cast().is_some_and(|cast| cast.function == oid),
                        declaration,
                        types: Arc::clone(&types),
                    };
                    if owners
                        .routines
                        .insert((oid, declaration.result_oid(range)), constructor)?
                        .is_some()
                    {
                        return Err(SQLError::Internal(format!(
                            "duplicate range constructor OID {oid}"
                        )));
                    }
                }
            }
        }
        Ok(owners)
    }

    /// Release one unoccupied slot. A replaced routine can be dropped independently unless the live range-to-multirange cast still calls it.
    pub fn finish_step(&mut self) -> Result<bool, SQLError> {
        let Some((&key, _)) = self.routines.iter().next() else {
            return Ok(true);
        };
        if self
            .routines
            .remove(&key)
            .is_some_and(|entry| entry.supplies_cast)
        {
            return Err(SQLError::Internal(format!(
                "missing routine for range cast function OID {}",
                key.0
            )));
        }
        Ok(self.routines.is_empty())
    }

    pub(crate) fn take(&mut self, routine: &CreateFunction) -> Option<CapturedRangeConstructor> {
        let key = (routine.catalog_oid?, constructor_result_oid(routine)?);
        let constructor = self.routines.remove(&key)?;
        (routine.language == RoutineLanguage::Internal).then_some(constructor)
    }
}
