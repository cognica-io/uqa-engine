//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A path-compressed byte prefix index. Edges borrow labels by index into the
//! owned mapping keys, so long common prefixes and tails need no per-byte states.

use crate::{source::EditBuilder, work::Work, AnalysisError, AnalysisResult};
use std::collections::{btree_map::Entry, BTreeMap};

#[derive(Debug, Clone, Copy)]
struct Edge {
    rule: usize,
    start: usize,
    end: usize,
    target: usize,
}

#[derive(Debug)]
pub(super) struct Rule {
    pub(super) key: String,
    pub(super) replacement: String,
    pub(super) stage: usize,
}

#[derive(Debug)]
pub(super) struct PrefixIndex {
    rules: Vec<Rule>,
    stages: usize,
    edges: BTreeMap<(usize, u8), Edge>,
    terminals: BTreeMap<usize, usize>,
    starts: [bool; 256],
}

impl PrefixIndex {
    pub(super) async fn prepare(
        rules: Vec<Rule>,
        work: &mut impl Work<AnalysisError>,
    ) -> AnalysisResult<Self> {
        let mut edges = BTreeMap::new();
        let mut terminals = BTreeMap::new();
        let mut starts = [false; 256];
        let mut next_node = 1;
        for (rule, pattern) in rules.iter().enumerate() {
            work.records(rule).await?;
            let key = pattern.key.as_bytes();
            starts[usize::from(key[0])] = true;
            let mut node = 0;
            let mut offset = 0;
            while offset < key.len() {
                let mut entry = match edges.entry((node, key[offset])) {
                    Entry::Vacant(vacant) => {
                        node = next_node;
                        next_node += 1;
                        vacant.insert(Edge {
                            rule,
                            start: offset,
                            end: key.len(),
                            target: node,
                        });
                        break;
                    }
                    Entry::Occupied(entry) => entry,
                };
                let edge = *entry.get();
                let label = &rules[edge.rule].key.as_bytes()[edge.start..edge.end];
                let mut prefix = CommonPrefix::new(label, &key[offset..]);
                while prefix.pending() {
                    work.checkpoint().await?;
                    prefix.advance();
                }
                let common = prefix.matched;
                offset += common;
                if common == label.len() {
                    node = edge.target;
                    continue;
                }
                node = next_node;
                next_node += 1;
                let split = edge.start + common;
                entry.insert(Edge {
                    end: split,
                    target: node,
                    ..edge
                });
                edges.insert(
                    (node, label[common]),
                    Edge {
                        start: split,
                        ..edge
                    },
                );
            }
            terminals.insert(node, rule);
        }
        let stages = rules.last().map_or(0, |rule| rule.stage + 1);
        Ok(Self {
            rules,
            stages,
            edges,
            terminals,
            starts,
        })
    }

    pub(super) fn apply(
        &self,
        stage: usize,
        input: &str,
        edits: &mut EditBuilder<'_, '_>,
    ) -> AnalysisResult<Option<usize>> {
        let input = input.as_bytes();
        let mut start = 0;
        let mut next_check = 0;
        let mut next_stage = self.stages;
        while start < input.len() {
            if start >= next_check {
                edits.check()?;
                next_check = start.saturating_add(1024);
            }
            if !self.starts[usize::from(input[start])] {
                start += 1;
                continue;
            }
            let mut end = start;
            let mut node = 0;
            let mut longest = None;
            while let Some(&byte) = input.get(end) {
                let Some(edge) = self.edges.get(&(node, byte)) else {
                    break;
                };
                let label = &self.rules[edge.rule].key.as_bytes()[edge.start..edge.end];
                let Some(candidate) = input[end..].get(..label.len()) else {
                    break;
                };
                let mut prefix = CommonPrefix::new(label, candidate);
                while prefix.pending() {
                    edits.check()?;
                    prefix.advance();
                }
                let n = prefix.matched;
                if n != label.len() {
                    break;
                }
                end += n;
                node = edge.target;
                if let Some(&index) = self.terminals.get(&node) {
                    let rule = &self.rules[index];
                    if rule.stage == stage {
                        longest = Some((end, rule));
                    } else if rule.stage > stage {
                        next_stage = next_stage.min(rule.stage);
                    }
                }
            }
            if let Some((end, rule)) = longest {
                edits.edit(start..end, std::iter::once(rule.replacement.as_str()))?;
                // An edit can introduce a match before any later match seen in this input.
                next_stage = stage + 1;
                start = end;
            } else {
                start += 1;
            }
        }
        Ok((next_stage < self.stages).then_some(next_stage))
    }
}

struct CommonPrefix<'a> {
    left: &'a [u8],
    right: &'a [u8],
    matched: usize,
    end: usize,
}

impl<'a> CommonPrefix<'a> {
    fn new(left: &'a [u8], right: &'a [u8]) -> Self {
        Self {
            left,
            right,
            matched: 0,
            end: left.len().min(right.len()),
        }
    }

    fn pending(&self) -> bool {
        self.matched < self.end
    }

    fn advance(&mut self) {
        let end = self.matched.saturating_add(1024).min(self.end);
        let a = &self.left[self.matched..end];
        let b = &self.right[self.matched..end];
        if a == b {
            self.matched = end;
        } else {
            self.matched += a
                .iter()
                .zip(b)
                .position(|(a, b)| a != b)
                .expect("different blocks");
            self.end = self.matched;
        }
    }
}
