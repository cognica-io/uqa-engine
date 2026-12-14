//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parse type modifiers once and retain any reconstructed qualified spelling with its owner.

use super::lexical::{self, Work};
use std::borrow::Cow;
use uqa_core::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

impl super::ColumnType {
    /// Each built-in type declares its modifier input in `pg_type`. UQA's vector and tensor declarations consume their own dimension.
    pub fn validate_type_modifier(
        &self,
        name: impl std::fmt::Display,
        control: &ProductionControl<'_>,
    ) -> Result<(), crate::SQLError> {
        let (element, _) =
            crate::catalog::work::inline(self.array_shape_with_work(control, &mut ()))?;
        if matches!(element, Self::Vector(_) | Self::Tensor(_))
            || crate::catalog::type_metadata::pg_type_routine_oids(element).modifier_input != 0
        {
            return Ok(());
        }
        Err(Self::unsupported_type_modifier(name, control))
    }

    /// Report a modifier on a catalog type that has no modifier input routine.
    pub fn unsupported_type_modifier(
        name: impl std::fmt::Display,
        control: &ProductionControl<'_>,
    ) -> crate::SQLError {
        match control.format(format_args!(
            "type modifier is not allowed for type \"{name}\""
        )) {
            Ok(message) => crate::SQLError::Routine {
                sqlstate: "42601".into(),
                message: message.into_parts().0,
            },
            Err(error) => error.into(),
        }
    }
}

#[cfg(test)]
pub(crate) fn split_type_modifier(ty: &str) -> (Cow<'_, str>, Option<&str>) {
    let (base, modifier) = split_type_modifier_with_control(ty, &ProductionControl::uncontrolled())
        .expect("uncontrolled type modifier formatting cannot be cancelled or limited");
    (
        base.into_uncontrolled()
            .expect("uncontrolled type spelling has no reservation"),
        modifier,
    )
}

/// Preserve the existing modifier grammar; a suffix is copied only after its destination is admitted.
pub(crate) fn split_type_modifier_with_control<'a>(
    ty: &'a str,
    control: &ProductionControl<'_>,
) -> Result<(Produced<Cow<'a, str>>, Option<&'a str>), ValueRetentionError> {
    crate::catalog::work::inline(split_type_modifier_from(ty, control, &mut ()))
}

pub(super) async fn split_type_modifier_from<'a, W: Work>(
    ty: &'a str,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<(Produced<Cow<'a, str>>, Option<&'a str>), W::Error> {
    let mut open = None;
    let mut close = None;
    for (index, byte) in ty.bytes().enumerate() {
        if index % 1024 == 0 {
            lexical::checkpoint(control, work).await?;
        }
        if byte == b'(' && open.is_none() {
            open = Some(index);
        } else if byte == b')' {
            close = Some(index);
        }
    }
    let (prefix, suffix, modifier) = match (open, close) {
        (Some(open), Some(close)) if close > open => (
            lexical::trim_end(&ty[..open], control, work).await?,
            lexical::trim(&ty[close + 1..], control, work).await?,
            Some(lexical::trim(&ty[open + 1..close], control, work).await?),
        ),
        _ => (ty, "", None),
    };
    let base = if suffix.is_empty() {
        control.finish(Cow::Borrowed(prefix), control.empty_reservation())?
    } else {
        let (text, memory) = lexical::text(&[prefix, " ", suffix], control, work)
            .await?
            .into_parts();
        control.finish(Cow::Owned(text), memory)?
    };
    Ok((base, modifier))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn modifier_spelling_preserves_borrowing_and_suffix_grammar() {
        for (input, expected, modifier) in [
            ("numeric(10, 2)", "numeric", Some("10, 2")),
            ("time(3) with time zone", "time with time zone", Some("3")),
            (
                "interval day to second (4)",
                "interval day to second",
                Some("4"),
            ),
            ("varchar", "varchar", None),
            ("time(3", "time(3", None),
            ("time)3(", "time)3(", None),
        ] {
            let actual = split_type_modifier(input);
            assert_eq!(actual.0, expected);
            assert_eq!(actual.1, modifier);
        }
        assert!(matches!(split_type_modifier("text(4)").0, Cow::Borrowed(_)));
    }

    #[test]
    fn modifier_suffix_is_admitted_and_released() {
        let budget = MemoryBudget::new(1024);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let (base, modifier) =
            split_type_modifier_with_control("time(3) with time zone", &control).unwrap();
        assert_eq!(&**base, "time with time zone");
        assert_eq!(modifier, Some("3"));
        assert!(base.reserved_bytes() >= base.len());
        drop(base);
        assert_eq!(budget.used(), 0);
        let budget = MemoryBudget::new(0);
        let control = ProductionControl::new(&budget, &token, &token);
        assert!(split_type_modifier_with_control("time(3) with time zone", &control).is_err());
        assert!(split_type_modifier_with_control("numeric(3)", &control).is_ok());
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn either_modifier_owner_can_cancel_even_a_borrowed_name() {
        for original_cancelled in [true, false] {
            let budget = MemoryBudget::new(1024);
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            if original_cancelled {
                original.cancel();
            } else {
                invoking.cancel();
            }
            let control = ProductionControl::new(&budget, &original, &invoking);
            assert!(matches!(
                split_type_modifier_with_control("text", &control),
                Err(ValueRetentionError::Cancelled(_))
            ));
            assert_eq!(budget.used(), 0);
        }
    }
}
