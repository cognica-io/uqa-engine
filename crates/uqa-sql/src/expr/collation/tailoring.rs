//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compile ICU reset and relation rules against the SQL provider's Unicode data.

use super::{
    elements::{
        CollationElement, HANGUL_L_BASE, HANGUL_N_COUNT, HANGUL_S_COUNT, HANGUL_T_COUNT,
        HANGUL_V_BASE,
    },
    identical,
    stream::CollationElements,
    tables::{self, ElementTables, LocaleTables},
    tailoring_weights::{Element, Weights},
    ICUOrdering, ProductionControl, ProductionSmallVec, SQLError, Strength, NO_CE_PRIMARY,
};
use crate::catalog::collations::{
    collator_error, script_first_primary, CollationRule, PositionGroup, ResetPosition,
};
use icu_collator::options::MaxVariable;
use icu_normalizer::properties::CanonicalCombiningClassMap;
use icu_properties::props::Script;
use uqa_core::memory::{Produced, ProductionMap, ProductionVec};

mod suppression;

// UCol's expansion CE32 has five length bits.
const MAX_EXPANSION: usize = 31;

struct Mapping<T> {
    previous: Option<usize>,
    prefix: Produced<Vec<char>>,
    text: Produced<Vec<char>>,
    values: Produced<Vec<T>>,
}

pub(super) struct Tailoring {
    heads: Produced<Vec<(char, usize)>>,
    mappings: Produced<Vec<Mapping<CollationElement>>>,
}

impl Tailoring {
    pub fn elements(
        &self,
        text: &str,
        tables: ElementTables<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<CollationElement>>, SQLError> {
        let mut text = identical::decompose(text, tables.normalize, control)?;
        let mut output = ProductionVec::new(*control);
        emit_mapped(
            &self.mappings,
            |ch| {
                self.heads
                    .binary_search_by_key(&ch, |entry| entry.0)
                    .ok()
                    .map(|index| self.heads[index].1)
            },
            text.as_mut_slice(),
            tables,
            control,
            |ce| ce,
            |ce| Ok(output.push_copy(ce)?),
        )?;
        Ok(output.finish()?)
    }
}

fn emit_base(
    slice: &[char],
    prefix: &[char],
    tables: ElementTables<'_>,
    control: &ProductionControl<'_>,
    mut emit: impl FnMut(CollationElement) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    if slice.is_empty() {
        return Ok(());
    }
    let mut stream = CollationElements::new(slice.iter().copied(), *control, tables);
    stream.init()?;
    for (slot, &ch) in stream.prefix.iter_mut().zip(prefix.iter().rev()) {
        *slot = ch;
    }
    loop {
        let ce = stream.next()?;
        if ce.primary() == NO_CE_PRIMARY {
            return Ok(());
        }
        emit(ce)?;
    }
}

fn equal(left: &[char], right: &[char], control: &ProductionControl<'_>) -> Result<bool, SQLError> {
    for (a, b) in left.iter().zip(right) {
        control.check()?;
        if a != b {
            return Ok(false);
        }
    }
    Ok(left.len() == right.len())
}

/// A combining mark can participate across intervening marks only when their classes do not block it.
fn match_extent(
    pattern: &[char],
    input: &[char],
    control: &ProductionControl<'_>,
) -> Result<Option<usize>, SQLError> {
    let classes = CanonicalCombiningClassMap::new();
    let mut consumed = 1;
    for &expected in &pattern[1..] {
        let expected_class = classes.get_u8(expected);
        loop {
            control.check()?;
            let Some(&actual) = input.get(consumed) else {
                return Ok(None);
            };
            consumed += 1;
            if actual == expected {
                break;
            }
            let class = classes.get_u8(actual);
            if class == 0 || class >= expected_class {
                return Ok(None);
            }
        }
    }
    Ok(Some(consumed))
}

/// Revisit skipped marks with their own mappings after emitting the contraction.
fn move_skipped_marks(
    pattern: &[char],
    span: &mut [char],
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    if pattern.len() != span.len() {
        let mut skipped = ProductionSmallVec::<[char; 8]>::new(*control);
        let mut expected = pattern.iter().peekable();
        for &ch in span.iter() {
            control.check()?;
            if expected.next_if(|next| **next == ch).is_none() {
                skipped.push(ch)?;
            }
        }
        for (slot, ch) in span.iter_mut().zip(pattern.iter().chain(skipped.iter())) {
            control.check()?;
            *slot = *ch;
        }
    }
    Ok(())
}

fn emit_mapped<T: Copy>(
    mappings: &[Mapping<T>],
    head: impl Fn(char) -> Option<usize>,
    input: &mut [char],
    tables: ElementTables<'_>,
    control: &ProductionControl<'_>,
    base: impl Fn(CollationElement) -> T,
    mut emit: impl FnMut(T) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut ordinary = 0;
    let mut index = 0;
    while index < input.len() {
        control.check()?;
        let mut selected: Option<(&Mapping<T>, usize)> = None;
        let mut next = head(input[index]);
        while let Some(id) = next {
            control.check()?;
            let mapping = &mappings[id];
            next = mapping.previous;
            if mapping.prefix.len() > index || mapping.text.len() > input.len() - index {
                continue;
            }
            let Some(consumed) = match_extent(&mapping.text, &input[index..], control)? else {
                continue;
            };
            if selected.is_some_and(|(old, span)| {
                (old.prefix.len(), old.text.len(), std::cmp::Reverse(span))
                    >= (
                        mapping.prefix.len(),
                        mapping.text.len(),
                        std::cmp::Reverse(consumed),
                    )
            }) {
                continue;
            }
            if equal(
                &mapping.prefix,
                &input[index - mapping.prefix.len()..index],
                control,
            )? {
                selected = Some((mapping, consumed));
            }
        }
        let Some((mapping, consumed)) = selected else {
            index += 1;
            continue;
        };
        emit_base(
            &input[ordinary..index],
            &input[..ordinary],
            tables,
            control,
            |ce| emit(base(ce)),
        )?;
        for &value in mapping.values.iter() {
            control.check()?;
            emit(value)?;
        }
        move_skipped_marks(&mapping.text, &mut input[index..index + consumed], control)?;
        index += mapping.text.len();
        ordinary = index;
    }
    emit_base(
        &input[ordinary..],
        &input[..ordinary],
        tables,
        control,
        |ce| emit(base(ce)),
    )
}

pub(super) struct Builder<'a, 'c> {
    locale: &'a str,
    rules: &'a str,
    root_tables: ElementTables<'static>,
    locale_tables: ElementTables<'static>,
    settings_group: MaxVariable,
    mappings: ProductionVec<'c, Mapping<Element>>,
    heads: ProductionMap<'c, char, usize>,
    anchor: ProductionSmallVec<'c, [Element; 8]>,
    before: bool,
    weights: Weights<'c>,
    control: ProductionControl<'c>,
}

impl<'a, 'c> Builder<'a, 'c> {
    pub fn compile(
        settings: &mut ICUOrdering,
        locale: &'a str,
        rules: &'a str,
        control: ProductionControl<'c>,
    ) -> Result<Option<Tailoring>, SQLError> {
        // PostgreSQL supplies the base locale's rules to ucol_openRules and explicitly selects tertiary strength.
        let source = settings.base_rules;
        let data_locale = if source.is_empty() {
            "und"
        } else {
            settings.data_locale
        };
        *settings = ICUOrdering::for_resource(data_locale, locale);
        settings.strength = Some(Strength::Tertiary);
        let mut inherited = None;
        let mut builder = Self {
            locale,
            rules,
            root_tables: LocaleTables::get("und")?.elements()?,
            locale_tables: LocaleTables::get(data_locale)?.elements()?,
            settings_group: MaxVariable::Punctuation,
            mappings: ProductionVec::new(control),
            heads: ProductionMap::new(control),
            anchor: ProductionSmallVec::new(control),
            before: false,
            weights: Weights::new(control),
            control,
        };
        settings.read_rules(locale, rules, rules, &control, |rule, settings| {
            if inherited.is_none() {
                let mut base_settings = ICUOrdering::for_resource("und", "und");
                base_settings.read_rules(
                    locale,
                    rules,
                    source,
                    &control,
                    |base_rule, attributes| {
                        builder.settings_group =
                            attributes.max_variable.unwrap_or(MaxVariable::Punctuation);
                        builder.add(base_rule)
                    },
                )?;
                inherited = Some(base_settings);
            }
            builder.settings_group = settings
                .max_variable
                .or_else(|| inherited.as_ref().and_then(|base| base.max_variable))
                .unwrap_or(MaxVariable::Punctuation);
            builder.add(rule)
        })?;
        if let Some(base) = inherited {
            settings.inherit_rule_settings(base);
        }
        if builder.mappings.is_empty() {
            return Ok(None);
        }
        builder
            .weights
            .allocate(&|reason| collator_error(locale, Some(rules), reason))?;
        let mut resolved = ProductionVec::new(control);
        let (mappings, _memory) = builder.mappings.finish()?.into_parts();
        for Mapping {
            previous,
            prefix,
            text,
            values,
        } in mappings
        {
            let mut output = ProductionVec::new(control);
            for &elem in values.iter() {
                output.push_copy(builder.weights.resolve(elem))?;
            }
            resolved.push_produced(control.finish(
                Mapping {
                    previous,
                    prefix,
                    text,
                    values: output.finish()?,
                },
                control.empty_reservation(),
            )?)?;
        }
        let mut heads = ProductionVec::new(control);
        for entry in builder.heads {
            heads.push_copy(entry)?;
        }
        Ok(Some(Tailoring {
            heads: heads.finish()?,
            mappings: resolved.finish()?,
        }))
    }

    fn error(&self, reason: &str) -> SQLError {
        collator_error(self.locale, Some(self.rules), reason)
    }

    fn add(&mut self, rule: CollationRule<'_>) -> Result<(), SQLError> {
        match rule {
            CollationRule::SuppressContractions(set) => self.suppress(set)?,
            CollationRule::Reset { before, position } => {
                self.before = before.is_some();
                self.anchor.clear();
                match position {
                    ResetPosition::Text(text) => {
                        self.anchor = self.lookup(text)?;
                    }
                    ResetPosition::First(group) | ResetPosition::Last(group) => {
                        let ce =
                            self.special(group, matches!(position, ResetPosition::First(_)))?;
                        self.anchor.push(Element::from_base(ce))?;
                    }
                }
            }
            CollationRule::Relation {
                strength,
                prefix,
                text,
                extension,
            } => self.relate(strength, prefix, text, extension)?,
        }
        Ok(())
    }

    fn lookup(&self, text: &str) -> Result<ProductionSmallVec<'c, [Element; 8]>, SQLError> {
        let mut text = identical::nfd(text, &self.control)?;
        let mut out = ProductionSmallVec::new(self.control);
        emit_mapped(
            &self.mappings,
            |ch| self.heads.get(&ch).copied(),
            text.as_mut_slice(),
            self.root_tables,
            &self.control,
            Element::from_base,
            |ce| {
                if out.len() == MAX_EXPANSION {
                    return Err(self.error("U_ILLEGAL_ARGUMENT_ERROR"));
                }
                Ok(out.push(ce)?)
            },
        )?;
        Ok(out)
    }

    fn relate(
        &mut self,
        strength: Strength,
        prefix: &str,
        text: &str,
        extension: &str,
    ) -> Result<(), SQLError> {
        let prefix = identical::nfd(prefix, &self.control)?;
        let text = identical::nfd(text, &self.control)?;
        if invalid_hangul_contraction(&text) {
            return Err(self.error("U_UNSUPPORTED_ERROR"));
        }
        if strength != Strength::Identical {
            let level = match strength {
                Strength::Primary => 0,
                Strength::Secondary => 1,
                Strength::Tertiary => 2,
                _ => 3,
            };
            while self.anchor.last().is_some_and(|ce| ce.strength() > level) {
                self.control.check()?;
                self.anchor.pop();
            }
            if self.anchor.is_empty() {
                self.anchor
                    .push(Element::from_base(CollationElement::new(0)))?;
            }
            let last = self.anchor.last_mut().expect("nonempty reset anchor");
            let (locale, rules) = (self.locale, self.rules);
            self.weights
                .insert(last, strength, self.before, &|reason| {
                    collator_error(locale, Some(rules), reason)
                })?;
        }
        self.before = false;
        self.case_bits(&text)?;
        let mut values = ProductionVec::new(self.control);
        values.extend_from_slice(&self.anchor)?;
        if !extension.is_empty() {
            let extra = self.lookup(extension)?;
            if values.len() + extra.len() > MAX_EXPANSION {
                return Err(self.error("U_ILLEGAL_ARGUMENT_ERROR"));
            }
            values.extend_from_slice(&extra)?;
        }
        let previous = self.heads.get(&text[0]).copied();
        self.add_mapping(prefix, text, values.finish()?, previous)
    }

    fn add_mapping(
        &mut self,
        prefix: Produced<Vec<char>>,
        text: Produced<Vec<char>>,
        values: Produced<Vec<Element>>,
        previous: Option<usize>,
    ) -> Result<(), SQLError> {
        self.heads.insert_copy(text[0], self.mappings.len())?;
        let mapping = Mapping {
            previous,
            prefix,
            text,
            values,
        };
        self.mappings.push_produced(
            self.control
                .finish(mapping, self.control.empty_reservation())?,
        )?;
        Ok(())
    }

    fn case_bits(&mut self, text: &[char]) -> Result<(), SQLError> {
        let primaries = self.anchor.iter().filter(|ce| ce.strength() == 0).count();
        let mut bits = [0u16; MAX_EXPANSION];
        if primaries != 0 {
            let mut n = 0usize;
            emit_base(text, &[], self.root_tables, &self.control, |ce| {
                if ce.primary() != 0 {
                    let case = ce
                        .non_primary()
                        .tertiary_case_quarternary(super::elements::CASE_MASK);
                    if n < primaries {
                        bits[n] = case;
                    } else if bits[primaries - 1] != case {
                        bits[primaries - 1] = 1 << 14;
                    }
                    n += 1;
                }
                Ok(())
            })?;
        }
        let mut cases = bits.into_iter();
        for ce in self.anchor.iter_mut() {
            ce.case = match ce.strength() {
                0 => cases.next().expect("one case per primary"),
                2 => 0x8000,
                _ => 0,
            };
        }
        Ok(())
    }

    fn special(&self, group: PositionGroup, first: bool) -> Result<CollationElement, SQLError> {
        let root = &self.weights.root;
        let variable = tables::variable_limit(self.settings_group)?;
        let primary = match group {
            PositionGroup::TertiaryIgnorable => return Ok(CollationElement::new(0)),
            PositionGroup::SecondaryIgnorable => return Ok(root.ignorable(false, first)),
            PositionGroup::PrimaryIgnorable => return Ok(root.ignorable(true, first)),
            PositionGroup::Variable if first => root.primary_after(root.first_primary()),
            PositionGroup::Variable => root
                .first_at_least(variable)
                .and_then(|p| root.primary_before(p)),
            PositionGroup::Regular if first => root
                .first_at_least(variable)
                .and_then(|p| root.primary_after(p)),
            PositionGroup::Regular => root.first_at_least(script_first_primary(Script::Han)),
            PositionGroup::Implicit if first => {
                let mut first = None;
                emit_base(&['\u{4e00}'], &[], self.root_tables, &self.control, |ce| {
                    first = Some(ce);
                    Ok(())
                })?;
                return first.ok_or_else(|| self.error("U_INTERNAL_PROGRAM_ERROR"));
            }
            PositionGroup::Implicit => return Err(self.error("U_UNSUPPORTED_ERROR")),
            PositionGroup::Trailing if first => root.primary_after(0xff02_0000),
            PositionGroup::Trailing => return Err(self.error("U_ILLEGAL_ARGUMENT_ERROR")),
        };
        primary
            .map(CollationElement::new_from_primary)
            .ok_or_else(|| self.error("U_UNSUPPORTED_ERROR"))
    }
}

fn invalid_hangul_contraction(text: &[char]) -> bool {
    let [first, rest @ .., last] = text else {
        return false;
    };
    let leading = |c: char| {
        (HANGUL_L_BASE..HANGUL_L_BASE + HANGUL_S_COUNT / HANGUL_N_COUNT).contains(&u32::from(c))
    };
    let vowel = |c: char| {
        (HANGUL_V_BASE..HANGUL_V_BASE + HANGUL_N_COUNT / HANGUL_T_COUNT).contains(&u32::from(c))
    };
    leading(*first)
        || vowel(*first)
        || leading(*last)
        || (vowel(*last) && leading(rest.last().copied().unwrap_or(*first)))
}
