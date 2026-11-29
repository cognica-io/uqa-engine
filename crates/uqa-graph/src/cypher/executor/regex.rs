//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE's `textregexeq` under the `C` collation, with a bounded cache owned by one Cypher statement.

use std::cell::RefCell;

use super::CypherError;
use crate::cypher::CypherDiagnostic;
use uqa_core::memory::{
    MemoryReservation, OwnedProductionControl, Produced, ProductionControl, ProductionSmallVec,
};
use uqa_core::{Value, ValueRetentionError};
use uqa_pg_regex::{
    code_point_buffer_bytes, Regex, RegexCollation, RegexError, RegexResources, RetainedRegex,
    REG_ADVANCED, REG_NOSUB,
};

const MAX_PATTERNS: usize = 8;
const MAX_RETAINED_SOURCE: usize = 4096;

struct Entry {
    pattern: Produced<String>,
    regex: RetainedRegex<Allowance>,
}

pub(in crate::cypher) struct PatternCache {
    control: OwnedProductionControl,
    entries: RefCell<[Option<Entry>; MAX_PATTERNS]>,
}

impl PatternCache {
    pub(in crate::cypher) fn new(control: &ProductionControl<'_>) -> Self {
        Self {
            control: control.capture(),
            entries: RefCell::new(Default::default()),
        }
    }

    pub(super) fn matches(&self, lhs: &Value, rhs: &Value) -> Result<Value, CypherError> {
        let (text, pattern) = match (lhs, rhs) {
            (Value::Null, _) | (_, Value::Null) => return Ok(Value::Null),
            (Value::Str(text), Value::Str(pattern)) => (text, pattern),
            _ => {
                return Err(CypherDiagnostic {
                    sqlstate: "22023",
                    message: "agtype string values expected".into(),
                    detail: None,
                    hint: None,
                }
                .into())
            }
        };
        let control = self.control.control();
        control.check()?;
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.pattern.as_str() == pattern)
        {
            return self.search(&mut entry.regex, text);
        }

        let mut pattern_memory = Allowance::new(&self.control);
        let mut compiled = Regex::compile_with_resources(
            pattern,
            REG_ADVANCED | REG_NOSUB,
            RegexCollation::C,
            &mut pattern_memory,
        )
        .map(|regex| regex.into_retained(Allowance::transfer))
        .map_err(|error| pattern_memory.failure(error, "invalid regular expression"))?;
        let result = self.search(&mut compiled, text)?;
        if pattern.len() <= MAX_RETAINED_SOURCE {
            match control.copy_text(pattern) {
                Ok(pattern) => {
                    entries.rotate_right(1);
                    entries[0] = Some(Entry {
                        pattern,
                        regex: compiled,
                    });
                }
                Err(ValueRetentionError::Memory(_)) => {} // Caching is optional.
                Err(error) => return Err(error.into()),
            }
        }
        Ok(result)
    }

    fn search(
        &self,
        regex: &mut RetainedRegex<Allowance>,
        text: &str,
    ) -> Result<Value, CypherError> {
        let mut scratch = Allowance::new(&self.control);
        code_point_buffer_bytes(text.len())
            .map_err(|error| scratch.failure(error, "regular expression failed"))?;
        let mut points = ProductionSmallVec::<[u32; 64]>::new(self.control.control());
        for character in text.chars() {
            points.push(u32::from(character))?;
        }
        regex
            .exec(&points, 0, &mut [], &mut scratch)
            .map(Value::Bool)
            .map_err(|error| scratch.failure(error, "regular expression failed"))
    }
}

/// Compilation transfers its lease to the cached pattern. Each search charges and releases its own scratch.
struct Allowance {
    control: OwnedProductionControl,
    lease: Option<MemoryReservation>,
    refusal: Option<ValueRetentionError>,
}

impl Allowance {
    fn new(control: &OwnedProductionControl) -> Self {
        Self {
            control: control.clone(),
            lease: control.control().empty_reservation(),
            refusal: None,
        }
    }

    fn transfer(&mut self) -> Self {
        Self {
            control: self.control.clone(),
            lease: self.lease.take(),
            refusal: None,
        }
    }

    fn failure(&mut self, error: RegexError, context: &str) -> CypherError {
        match (error, self.refusal.take()) {
            (RegexError::Cancelled, Some(cause @ ValueRetentionError::Cancelled(_)))
            | (
                RegexError::OutOfMemory | RegexError::Code(uqa_pg_regex::REG_ESPACE),
                Some(cause @ ValueRetentionError::Memory(_)),
            ) => {
                return cause.into();
            }
            _ => {}
        }
        let message = if error.code().is_some() {
            format!("{context}: {}", error.message())
        } else {
            error.to_string()
        };
        CypherDiagnostic {
            sqlstate: error.sqlstate().unwrap_or("XX000"),
            message,
            detail: None,
            hint: error.hint(),
        }
        .into()
    }
}

impl RegexResources for Allowance {
    fn reserve(&mut self, bytes: usize) -> bool {
        if let Some(lease) = &mut self.lease {
            if let Err(error) = lease.grow(bytes) {
                self.refusal.get_or_insert_with(|| error.into());
                return false;
            }
        }
        true
    }
    fn release(&mut self, bytes: usize) {
        if let Some(lease) = &mut self.lease {
            drop(lease.split(bytes));
        }
    }
    fn cancel_requested(&mut self) -> bool {
        if let Err(cancelled) = self.control.control().check_cancellation() {
            self.refusal = Some(cancelled.into());
            return true;
        }
        false
    }
    fn stack_too_deep(&mut self, _: usize) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_cypher_patterns_match_without_allocating_or_recompiling() {
        let patterns = PatternCache::new(&ProductionControl::uncontrolled());
        let word = Value::Str("coffee bean".into());
        let pattern = Value::Str("be(a|e)n".into());
        assert_eq!(
            patterns.matches(&word, &pattern).unwrap(),
            Value::Bool(true)
        );
        let allocated = allocation_counter::measure(|| {
            for _ in 0..2048 {
                assert_eq!(
                    patterns.matches(&word, &pattern).unwrap(),
                    Value::Bool(true)
                );
            }
        });
        assert_eq!(allocated.count_total, 0);
        assert_eq!(patterns.entries.borrow().iter().flatten().count(), 1);
    }

    #[test]
    fn cache_retention_preserves_null_invalid_and_oversized_pattern_results() {
        let patterns = PatternCache::new(&ProductionControl::uncontrolled());
        let text = Value::Str("abc".into());
        let invalid = Value::Str("[".into());
        assert_eq!(
            patterns.matches(&Value::Null, &invalid).unwrap(),
            Value::Null
        );
        assert!(
            matches!(patterns.matches(&text, &Value::Int(3)), Err(CypherError::Diagnostic(error)) if error.sqlstate == "22023" && error.message == "agtype string values expected")
        );
        assert!(
            matches!(patterns.matches(&text, &invalid), Err(CypherError::Diagnostic(error)) if error.sqlstate == "2201B" && error.message.starts_with("invalid regular expression:"))
        );
        let long = Value::Str(format!("(?x)b#{}", "x".repeat(MAX_RETAINED_SOURCE)));
        assert_eq!(patterns.matches(&text, &long).unwrap(), Value::Bool(true));
        assert!(patterns.entries.borrow().iter().all(Option::is_none));
        for index in 0..(MAX_PATTERNS + 2) {
            patterns
                .matches(&text, &Value::Str(index.to_string()))
                .unwrap();
        }
        let entries = patterns.entries.borrow();
        assert_eq!(entries.iter().flatten().count(), MAX_PATTERNS);
        assert!(entries
            .iter()
            .flatten()
            .all(|entry| entry.pattern.as_str() != "0" && entry.pattern.as_str() != "1"));
    }

    #[test]
    fn null_propagates_and_other_non_string_operands_report_invalid_parameter_value() {
        let patterns = PatternCache::new(&ProductionControl::uncontrolled());
        for value in [
            Value::Int(1),
            Value::List(vec![Value::Int(1)]),
            Value::Map(std::collections::BTreeMap::new()),
            Value::Bool(false),
        ] {
            let text = Value::Str("a".into());
            for (lhs, rhs) in [(&value, &text), (&text, &value)] {
                assert!(
                    matches!(patterns.matches(lhs, rhs), Err(CypherError::Diagnostic(error)) if error.sqlstate == "22023" && error.message == "agtype string values expected")
                );
            }
            for (lhs, rhs) in [(&Value::Null, &value), (&value, &Value::Null)] {
                assert_eq!(patterns.matches(lhs, rhs).unwrap(), Value::Null);
            }
        }
    }

    #[test]
    fn a_new_pattern_charges_its_first_search_to_the_statement() {
        use uqa_core::{memory::MemoryBudget, CancellationToken};
        let token = CancellationToken::new();
        let pattern = "(a)\\1";
        let measured = MemoryBudget::new(1 << 20);
        let control = ProductionControl::new(&measured, &token, &token).capture();
        let mut compiler = Allowance::new(&control);
        drop(
            Regex::compile_with_resources(
                pattern,
                REG_ADVANCED | REG_NOSUB,
                RegexCollation::C,
                &mut compiler,
            )
            .unwrap(),
        );
        assert_eq!(measured.used(), 0);

        // The subject fits in the inline code point buffer. The first execution needs native scratch beyond the compilation peak.
        let budget = MemoryBudget::new(measured.peak());
        let cache = PatternCache::new(&ProductionControl::new(&budget, &token, &token));
        let error = cache
            .matches(&Value::Str("aa".into()), &Value::Str(pattern.into()))
            .unwrap_err();
        assert!(error.to_string().contains("exceeding limit"), "{error}");
        assert_eq!(budget.used(), 0);
        assert!(cache.entries.borrow().iter().all(Option::is_none));
    }

    #[test]
    fn compilation_and_cached_search_obey_the_statement_allowance_and_cancellation() {
        use uqa_core::{memory::MemoryBudget, CancellationToken};
        let token = CancellationToken::new();
        let text = Value::Str("aaa".into());
        let pattern = Value::Str("(a)\\1".into());
        let budget = MemoryBudget::new(1);
        let cache = PatternCache::new(&ProductionControl::new(&budget, &token, &token));
        let error = cache.matches(&text, &pattern).unwrap_err();
        assert!(error.to_string().contains("exceeding limit 1"), "{error}");
        assert_eq!(budget.used(), 0);

        let budget = MemoryBudget::new(1 << 20);
        let cache = PatternCache::new(&ProductionControl::new(&budget, &token, &token));
        assert_eq!(cache.matches(&text, &pattern).unwrap(), Value::Bool(true));
        let retained = budget.used();
        assert!(retained > 0);
        let large = Value::Str("a".repeat(1 << 20));
        let error = cache.matches(&large, &pattern).unwrap_err();
        assert!(error.to_string().contains("exceeding limit"), "{error}");
        assert_eq!(budget.used(), retained);
        token.cancel();
        assert!(cache.matches(&text, &pattern).is_err());
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
}
