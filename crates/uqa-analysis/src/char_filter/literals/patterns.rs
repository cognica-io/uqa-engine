//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Combine literal rules whose leftmost matches have the same priority as ordered replacement.

use std::collections::{HashMap, HashSet};

use crate::{work::Work, AnalysisError, AnalysisResult};

use super::index::{PrefixIndex, Rule};

#[derive(Debug)]
pub(super) enum Matcher {
    Scalars(HashMap<char, String>),
    Patterns(Box<PrefixIndex>),
}

#[derive(Default)]
pub(super) struct Group {
    rules: Vec<Rule>,
    stage: usize,
    starts: HashSet<char>,
    produced: HashSet<char>,
    deletes: bool,
    compounds: bool,
}

impl Group {
    pub(super) async fn add(
        &mut self,
        key: String,
        value: String,
        work: &mut impl Work<AnalysisError>,
    ) -> AnalysisResult<()> {
        let first = key.chars().next().expect("nonempty mapping");
        let compound = key.len() != first.len_utf8();
        let mut barrier = self.deletes && compound;
        // A higher-priority key starting inside this key must be applied first.
        // A match that consumes previous output or crosses a deletion needs the
        // transformed source map. All other matches can be emitted left to right.
        for (index, c) in key.chars().enumerate() {
            work.records(index).await?;
            if self.produced.contains(&c) || index != 0 && self.starts.contains(&c) {
                barrier = true;
                break;
            }
        }
        if barrier {
            self.stage += 1;
            self.starts = HashSet::new();
            self.produced = HashSet::new();
            self.deletes = false;
        }
        for (index, c) in value.chars().enumerate() {
            work.records(index).await?;
            self.produced.insert(c);
        }
        self.starts.insert(first);
        self.compounds |= compound;
        self.deletes |= value.is_empty();
        self.rules.push(Rule {
            key,
            replacement: value,
            stage: self.stage,
        });
        Ok(())
    }

    pub(super) async fn finish(
        self,
        work: &mut impl Work<AnalysisError>,
    ) -> AnalysisResult<Matcher> {
        if self.compounds || self.stage > 0 {
            return Ok(Matcher::Patterns(Box::new(
                PrefixIndex::prepare(self.rules, work).await?,
            )));
        }
        let mut values = HashMap::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            work.records(index).await?;
            values.insert(
                rule.key.chars().next().expect("single scalar"),
                rule.replacement,
            );
        }
        Ok(Matcher::Scalars(values))
    }
}
