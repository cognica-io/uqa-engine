//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

use super::{IntervalFields, RangeSubtype};

mod catalog_names;
mod display;
mod identity;
mod input;
mod lexical;
mod modifiers;
mod names;
mod ownership;
mod parsing;
mod production;
pub(crate) use production::ColumnTypeInputWork;
mod pseudo;
mod references;
pub use pseudo::ExpressionPseudoType;

pub use display::TypeDisplayScope;
pub use identity::{TypeIdentityInputError, UserTypeIdentity, UserTypeKind};

pub(crate) use modifiers::split_type_modifier_with_control;

/// The immutable selection in an external signature. Names are display metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellTypeReference {
    pub schema: String,
    pub name: String,
    pub oid: u32,
    pub object_id: [u8; 16],
}

impl PartialEq for ShellTypeReference {
    fn eq(&self, other: &Self) -> bool {
        self.oid == other.oid && self.object_id == other.object_id
    }
}

impl Eq for ShellTypeReference {}

/// The type incarnation is independent of its display name and generated array name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseTypeReference {
    pub schema: String,
    pub name: String,
    pub oid: u32,
    pub object_id: [u8; 16],
    pub metadata: crate::catalog::base_type::BaseTypeMetadata,
}

impl PartialEq for BaseTypeReference {
    fn eq(&self, other: &Self) -> bool {
        self.oid == other.oid && self.object_id == other.object_id
    }
}
impl Eq for BaseTypeReference {}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColumnType {
    /// A declaration awaiting catalog type resolution. This variant is never a stored column type.
    Named(String),
    /// An undefined catalog type can already occur in external signatures.
    Shell(ShellTypeReference),
    Base(Box<BaseTypeReference>),
    SmallInteger,
    Integer,
    BigInteger,
    /// `PostgreSQL` object identifier (`pg_catalog.oid`).
    Oid,
    /// `PostgreSQL` transaction identifier (`pg_catalog.xid`).
    Xid,
    Boolean,
    /// `PostgreSQL`'s non-null zero-width `void` pseudo-type.
    Void,
    Text,
    /// `PostgreSQL` cursor portal name (`pg_catalog.refcursor`).
    RefCursor,
    Name,
    Uuid,
    /// An IPv4 or IPv6 host address with its network prefix.
    Inet,
    Varchar(Option<u32>),
    /// Internal unconstrained `bpchar` type used after common-type selection.
    Bpchar,
    /// `PostgreSQL` blank-padded `CHARACTER(n)` / `CHAR(n)` (`bpchar`).
    /// The length counts Unicode scalar values and defaults to one when the
    /// declaration omits an explicit modifier.
    Character(u32),
    Real,
    DoublePrecision,
    /// `NUMERIC(precision, scale)` -- exact decimal storage. When
    /// `scale` is `Some(s)` the engine rounds `INSERT` values to `s`
    /// fractional digits. `precision` is captured for round-tripping
    /// the catalog text but is not currently enforced.
    Numeric {
        precision: Option<u32>,
        scale: Option<i32>,
    },
    /// `JSON` / `JSONB` columns store typed JSON values.
    #[serde(rename = "Json")]
    JSON,
    /// Native SQL/XML value; its textual carrier retains the original admitted input.
    Xml,
    /// `JSONB` columns store typed JSON values with `PostgreSQL` JSONB operators.
    #[serde(rename = "JsonB")]
    JSONB,
    /// `BYTEA` columns store opaque bytes.
    Bytea,
    /// Fixed-length bit sequence; the unmodified catalog type has no length constraint.
    Bit(Option<u32>),
    /// Varying bit sequence with an optional maximum logical length.
    VarBit(Option<u32>),
    /// `PostgreSQL`'s internal single-byte `"char"` catalog type.
    InternalChar,
    Regproc,
    /// `PostgreSQL` routine-signature object identifier (`pg_catalog.regprocedure`).
    Regprocedure,
    Regoper,
    Regoperator,
    /// `PostgreSQL` relation object identifier (`pg_catalog.regclass`).
    Regclass,
    /// `PostgreSQL` namespace object identifier (`pg_catalog.regnamespace`).
    Regnamespace,
    /// `PostgreSQL` collation object identifier (`pg_catalog.regcollation`).
    Regcollation,
    /// A text search configuration OID.
    Regconfig,
    /// A text search dictionary OID.
    Regdictionary,
    /// `PostgreSQL` role object identifier (`pg_catalog.regrole`).
    Regrole,
    Regtype,
    PgNodeTree,
    /// Internal, read-only input types for collected statistics.
    Statistics(super::StatisticsKind),
    #[serde(rename = "AclItem")]
    ACLItem,
    Int2Vector,
    OidVector,
    AnyArray,
    /// Catalog identity of an expression pseudo-type. Relation columns cannot store this declaration.
    Pseudo(ExpressionPseudoType),
    /// `PostgreSQL`'s anonymous composite pseudo-type (OID 2249).
    Record,
    /// A `PostgreSQL` array whose elements retain their declared SQL type.
    /// Nested array bounds are represented recursively.
    Array(Box<ColumnType>),
    /// `DATE` columns store days since 1970-01-01.
    Date,
    /// `TIME` columns store microseconds since midnight.
    Time,
    /// `TIME(p)` with an explicit fractional-second precision.
    TimePrecision(u32),
    /// `TIME WITH TIME ZONE` columns store local time plus offset.
    TimeTz,
    /// `TIME(p) WITH TIME ZONE` with an explicit fractional-second precision.
    TimeTzPrecision(u32),
    /// `TIMESTAMP WITHOUT TIME ZONE` columns store naive microseconds
    /// since 1970-01-01 00:00:00.
    Timestamp,
    /// `TIMESTAMP(p)` with an explicit fractional-second precision.
    TimestampPrecision(u32),
    /// `TIMESTAMP WITH TIME ZONE` columns store UTC microseconds since
    /// 1970-01-01 00:00:00Z.
    TimestampTz,
    /// `TIMESTAMP(p) WITH TIME ZONE` with an explicit fractional-second precision.
    TimestampTzPrecision(u32),
    Interval,
    /// An interval retaining its stored-field restriction and fractional-second precision.
    IntervalWithFields {
        fields: IntervalFields,
        precision: Option<u32>,
    },
    /// One of `PostgreSQL`'s six built-in range identities. Values use a
    /// canonical textual carrier so bounds remain durable across every
    /// storage backend while the declared subtype stays in row metadata.
    Range(RangeSubtype),
    /// The `PostgreSQL` multirange paired with one built-in range subtype.
    Multirange(RangeSubtype),
    /// A catalog-bound range identity, independent of its endpoint type.
    DeclaredRange(super::RangeTypeReference),
    /// A catalog-bound multirange identity with its own name and array type.
    DeclaredMultirange(super::RangeTypeReference),
    /// `VECTOR(N)` columns store an `N`-dimensional `f32` embedding.
    Vector(u32),
    /// `TENSOR(N)` columns store an array of `N`-dimensional `f32`
    /// embeddings. The row remains the retrieval identity; vector
    /// indexes score against the best element in the tensor.
    Tensor(u32),
    /// A named `PostgreSQL` domain retaining both its own type identity and the
    /// base type used for value conversion and operator selection.
    Domain {
        schema: String,
        name: String,
        oid: u32,
        /// The OID of the domain's generated array type, allocated with the domain. Domains created before array OIDs were recorded derive it from the domain OID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        array_oid: Option<u32>,
        /// Immutable default collation selected when the domain was declared. Legacy domains inherit the base type's collation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        collation_oid: Option<u32>,
        base: Box<ColumnType>,
    },
    /// A user-defined enum type bound by catalog identity.
    Enum(super::EnumTypeReference),
    /// A composite type bound by catalog identity: a standalone composite type or a relation's row type.
    Composite(super::CompositeTypeReference),
    /// `PostgreSQL` full-text lexemes with optional positions and weights.
    #[serde(rename = "TsVector")]
    TSVector,
    /// `PostgreSQL` command identifier (`pg_catalog.cid`).
    CommandId,
    /// `PostgreSQL` tuple identifier (`pg_catalog.tid`).
    TupleIdentifier,
    /// A `PostgreSQL` write-ahead log sequence number.
    LogSequenceNumber,
    /// A `PostgreSQL` geometric point with two double precision coordinates.
    Point,
    /// A parsed SQL/JSON path with its execution mode and variable references.
    JSONPath,
    /// A `PostgreSQL` text search expression over lexemes.
    TSQuery,
}

impl ColumnType {
    /// `PostgreSQL`'s array element identity is independent of its number of dimensions. A domain element remains a domain even when its own base type is an array.
    #[must_use]
    pub fn array_element_type(&self) -> Option<&Self> {
        if !matches!(self, Self::Array(_)) {
            return None;
        }
        Some(
            crate::catalog::work::inline(self.array_shape_with_work(
                &uqa_core::memory::ProductionControl::uncontrolled(),
                &mut (),
            ))
            .expect("ordinary array element lookup has no resource limit or cancellation")
            .0,
        )
    }

    pub(crate) async fn array_shape_with_work<W: ColumnTypeInputWork>(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(&Self, usize), W::Error> {
        let mut source = self;
        let mut dimensions = 0;
        while let Self::Array(inner) = source {
            work.position(control).await?;
            source = inner;
            dimensions += 1;
        }
        Ok((source, dimensions))
    }

    /// Whether modifier removal changes this type; a domain retains its declared base.
    pub(crate) fn has_type_modifiers(&self) -> bool {
        let mut element = self;
        while let Self::Array(child) = element {
            element = child;
        }
        match element {
            Self::Varchar(length) | Self::Bit(length) | Self::VarBit(length) => length.is_some(),
            Self::Numeric { precision, scale } => precision.is_some() || scale.is_some(),
            Self::Character(_)
            | Self::TimePrecision(_)
            | Self::TimeTzPrecision(_)
            | Self::TimestampPrecision(_)
            | Self::TimestampTzPrecision(_)
            | Self::IntervalWithFields { .. } => true,
            _ => false,
        }
    }

    /// Retain the SQL type identity without a declaration's length, scale, or temporal precision.
    #[must_use]
    pub fn without_type_modifiers(&self) -> Self {
        self.without_type_modifiers_with_control(
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .expect("ordinary type modifier removal cannot be limited or cancelled")
        .into_uncontrolled()
        .expect("ordinary type modifier removal has no reservation")
    }

    #[must_use]
    pub const fn temporal_precision(&self) -> Option<u32> {
        match self {
            Self::IntervalWithFields { precision, .. } => *precision,
            Self::TimePrecision(p)
            | Self::TimeTzPrecision(p)
            | Self::TimestampPrecision(p)
            | Self::TimestampTzPrecision(p) => Some(*p),
            _ => None,
        }
    }

    #[must_use]
    pub const fn without_temporal_modifiers(&self) -> &Self {
        match self {
            Self::IntervalWithFields { .. } => const { &ColumnType::Interval },
            Self::TimePrecision(_) => const { &ColumnType::Time },
            Self::TimeTzPrecision(_) => const { &ColumnType::TimeTz },
            Self::TimestampPrecision(_) => const { &ColumnType::Timestamp },
            Self::TimestampTzPrecision(_) => const { &ColumnType::TimestampTz },
            other => other,
        }
    }

    pub(crate) fn with_temporal_precision(
        self,
        precision: Option<i64>,
    ) -> Result<Self, crate::SQLError> {
        let Some(precision) = precision else {
            return Ok(self);
        };
        if precision < 0 {
            return Err(crate::SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!(
                    "{} precision must not be negative",
                    self.regtype_name().to_uppercase()
                ),
            });
        }
        let precision =
            u32::try_from(precision.min(i64::from(uqa_core::TemporalValue::FRACTIONAL_DIGITS)))
                .expect("bounded temporal precision");
        Ok(match self {
            Self::Time => Self::TimePrecision(precision),
            Self::TimeTz => Self::TimeTzPrecision(precision),
            Self::Timestamp => Self::TimestampPrecision(precision),
            Self::TimestampTz => Self::TimestampTzPrecision(precision),
            other => other,
        })
    }

    /// `PostgreSQL` bounds declared character widths by `MaxAttrSize` in `access/htup_details.h`.
    pub(crate) fn with_character_length(&self, length: i64) -> Result<Self, crate::SQLError> {
        const MAX_ATTRIBUTE_SIZE: i64 = 10 * 1024 * 1024;
        let name = match self {
            Self::Varchar(_) => "varchar",
            Self::Bpchar => "char",
            _ => {
                return Err(crate::SQLError::Internal(
                    "character length on a non-character type".into(),
                ))
            }
        };
        let error = |message| crate::SQLError::Routine {
            sqlstate: "22023".into(),
            message,
        };
        if length < 1 {
            return Err(error(format!("length for type {name} must be at least 1")));
        }
        if length > MAX_ATTRIBUTE_SIZE {
            return Err(error(format!(
                "length for type {name} cannot exceed {MAX_ATTRIBUTE_SIZE}"
            )));
        }
        let length = u32::try_from(length).expect("bounded character length");
        Ok(match self {
            Self::Varchar(_) => Self::Varchar(Some(length)),
            _ => Self::Character(length),
        })
    }

    pub(crate) fn catalog_interval(modifiers: &[i64]) -> Result<Self, crate::SQLError> {
        let invalid = || crate::SQLError::Routine {
            sqlstate: "22023".into(),
            message: "invalid INTERVAL type modifier".into(),
        };
        let (mask, precision) = match modifiers {
            [] => return Ok(Self::Interval),
            [mask] => (*mask, None),
            [mask, precision] => (*mask, Some(*precision)),
            _ => return Err(invalid()),
        };
        let fields = IntervalFields::from_modifier_mask(mask).ok_or_else(invalid)?;
        Self::with_interval_modifiers(fields, precision)
    }

    pub(crate) fn with_interval_modifiers(
        fields: IntervalFields,
        precision: Option<i64>,
    ) -> Result<Self, crate::SQLError> {
        let precision = precision
            .map(|precision| {
                if precision < 0 {
                    return Err(crate::SQLError::Routine {
                        sqlstate: "22023".into(),
                        message: format!("INTERVAL({precision}) precision must not be negative"),
                    });
                }
                Ok(u32::try_from(
                    precision.min(i64::from(uqa_core::TemporalValue::FRACTIONAL_DIGITS)),
                )
                .expect("bounded interval precision"))
            })
            .transpose()?;
        if fields == IntervalFields::All && precision.is_none() {
            return Ok(Self::Interval);
        }
        Ok(Self::IntervalWithFields { fields, precision })
    }

    #[must_use]
    pub fn is_integer(&self) -> bool {
        match self {
            Self::SmallInteger | Self::Integer | Self::BigInteger | Self::Oid | Self::Xid => true,
            Self::Domain { base, .. } => base.is_integer(),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_character_string(&self) -> bool {
        match self {
            Self::Text
            | Self::Name
            | Self::Varchar(_)
            | Self::Bpchar
            | Self::Character(_)
            | Self::InternalChar
            | Self::PgNodeTree
            | Self::ACLItem => true,
            Self::Domain { base, .. } => base.is_character_string(),
            _ => false,
        }
    }
}
