//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{lexical, message, ColumnType, ProductionControl, SQLError, Work};

pub(super) async fn integer<W: Work<Error = SQLError>>(
    value: &str,
    range: std::ops::RangeInclusive<i64>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<i64>, SQLError> {
    lexical::integer(value, range, true, control, work).await
}

pub(super) async fn optional_unsigned<W: Work<Error = SQLError>>(
    value: Option<&str>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<u32>, SQLError> {
    match value {
        None => Ok(None),
        Some(value) => Ok(integer(value, 0..=i64::from(u32::MAX), control, work)
            .await?
            .map(|value| u32::try_from(value).expect("validated unsigned modifier"))),
    }
}

pub(super) async fn temporal<W: Work<Error = SQLError>>(
    value: Option<&str>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<i64>, SQLError> {
    let Some(value) = value else { return Ok(None) };
    let trimmed = lexical::trim(value, control, work).await?;
    let Some(parsed) = integer(trimmed, i64::MIN..=i64::MAX, control, work).await? else {
        return Err(SQLError::TypeMismatch(
            message("invalid temporal precision: ", value, "", control, work).await?,
        ));
    };
    Ok(Some(parsed))
}

pub(super) async fn character_type<W: Work<Error = SQLError>>(
    ty: ColumnType,
    value: Option<&str>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<ColumnType, SQLError> {
    let Some(value) = value else { return Ok(ty) };
    let value = lexical::trim(value, control, work).await?;
    let literal = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\''));
    let length = match literal {
        Some(text) => crate::expr::integer_from_text(text, crate::expr::IntegerWidth::Integer)?,
        None => integer(value, i64::MIN..=i64::MAX, control, work)
            .await?
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "22023".into(),
                message: "invalid type modifier".into(),
            })?,
    };
    ty.with_character_length(length)
}

async fn part<'a, W: Work<Error = SQLError>>(
    remaining: &mut Option<&'a str>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<&'a str>, SQLError> {
    let Some(text) = remaining.take() else {
        return Ok(None);
    };
    for (index, byte) in text.bytes().enumerate() {
        if index % 1024 == 0 {
            lexical::checkpoint(control, work).await?;
        }
        if byte == b',' {
            *remaining = Some(&text[index + 1..]);
            return Ok(Some(lexical::trim(&text[..index], control, work).await?));
        }
    }
    Ok(Some(lexical::trim(text, control, work).await?))
}

pub(super) async fn numeric<W: Work<Error = SQLError>>(
    modifier: Option<&str>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<(Option<u32>, Option<i32>), SQLError> {
    let Some(modifier) = modifier else {
        return Ok((None, None));
    };
    let mut remaining = Some(modifier);
    let first = part(&mut remaining, control, work).await?;
    let precision = optional_unsigned(first, control, work).await?;
    if let Some(precision) = precision {
        let scale = match part(&mut remaining, control, work).await? {
            None => Some(0),
            Some(value) => {
                integer(
                    value,
                    i64::from(i32::MIN)..=i64::from(i32::MAX),
                    control,
                    work,
                )
                .await?
            }
        };
        if let Some(scale) = scale {
            if remaining.is_none() {
                return Ok((
                    Some(precision),
                    Some(i32::try_from(scale).expect("validated numeric scale")),
                ));
            }
        }
    }
    Err(SQLError::TypeMismatch(
        message("invalid numeric modifier `", modifier, "`", control, work).await?,
    ))
}

pub(super) async fn catalog_interval_type<W: Work<Error = SQLError>>(
    modifier: Option<&str>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<ColumnType, SQLError> {
    let Some(modifier) = modifier else {
        return Ok(ColumnType::Interval);
    };
    let mut remaining = Some(modifier);
    let mut modifiers = [0; 2];
    let mut count = 0;
    while let Some(text) = part(&mut remaining, control, work).await? {
        let value = integer(text, i64::MIN..=i64::MAX, control, work).await?;
        match (modifiers.get_mut(count), value) {
            (Some(slot), Some(value)) => *slot = value,
            _ => {
                return Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: "invalid INTERVAL type modifier".into(),
                })
            }
        }
        count += 1;
    }
    ColumnType::catalog_interval(&modifiers[..count])
}
