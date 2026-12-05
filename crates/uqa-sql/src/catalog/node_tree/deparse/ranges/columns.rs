//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Choose the names required by stored USING columns before assigning live column aliases to each input.

use std::collections::{btree_map::Entry, BTreeMap, HashMap, HashSet};

use super::{invalid, list, read_alias, string_value, unique_name, Field, Node, Range, SQLError};

#[derive(Default)]
pub(super) struct Names {
    forced: BTreeMap<usize, String>,
    ancestors: HashSet<String>,
    join: Option<JoinInputs>,
}

pub(super) struct Namespace {
    pub ranges: Vec<Names>,
    pub global: HashSet<String>,
}

struct JoinInputs {
    indexes: [usize; 2],
    origins: Vec<[Option<i16>; 2]>,
    merged: usize,
}

struct JoinDeclaration<'a> {
    index: usize,
    using: &'a [Field],
    alias: Option<&'a Node>,
    inputs: JoinInputs,
    requires_unique_names: bool,
}

pub(super) fn range_index(value: i64) -> Result<usize, SQLError> {
    usize::try_from(value)
        .ok()
        .and_then(|number| number.checked_sub(1))
        .ok_or_else(|| invalid("invalid stored range table index"))
}

impl Namespace {
    pub fn read(entries: &[&Node], from: &Node) -> Result<Self, SQLError> {
        let mut joins = Vec::new();
        for item in list(from, "fromlist")? {
            JoinDeclaration::collect(item.as_node()?, entries, &mut joins)?;
        }
        let global_using = joins.iter().any(|join| join.requires_unique_names);
        let mut ranges: Vec<_> = (0..entries.len()).map(|_| Names::default()).collect();
        let mut global = HashSet::new();
        for join in joins {
            let JoinDeclaration {
                index,
                using,
                alias,
                inputs,
                ..
            } = join;
            let labels = alias.map_or(Ok(&[][..]), |alias| list(alias, "colnames"))?;
            let names = &mut ranges[index];
            let mut reserved = names.reserved(&global);
            let mut inherited = names.ancestors.clone();
            for (slot, name) in using.iter().enumerate() {
                let chosen = match names.forced.entry(slot) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let preferred = string_value(labels.get(slot).unwrap_or(name))?;
                        let chosen = unique_name(preferred, &mut reserved);
                        if global_using {
                            global.insert(chosen.clone());
                        }
                        entry.insert(chosen)
                    }
                };
                inherited.insert(chosen.clone());
            }
            // An unnamed join cannot rename an output independently of the input that supplies it.
            let (children, parent) = ranges.split_at_mut(index);
            for (side, child) in inputs.indexes.iter().enumerate() {
                let names = &mut children[*child];
                names.ancestors.clone_from(&inherited);
                for (&slot, name) in &parent[0].forced {
                    if slot < inputs.merged || alias.is_none() {
                        let origins = inputs
                            .origins
                            .get(slot)
                            .ok_or_else(|| invalid("invalid propagated join column"))?;
                        if let Some(origin) = origins[side].filter(|number| *number > 0) {
                            names
                                .forced
                                .insert(range_index(i64::from(origin))?, name.clone());
                        }
                    }
                }
            }
            parent[0].join = Some(inputs);
        }
        Ok(Self { ranges, global })
    }
}

impl<'a> JoinDeclaration<'a> {
    fn collect(
        node: &'a Node,
        entries: &[&'a Node],
        joins: &mut Vec<Self>,
    ) -> Result<(), SQLError> {
        if node.kind == "RANGETBLREF" {
            return Ok(());
        }
        if node.kind != "JOINEXPR" {
            return Err(invalid("invalid stored FROM item"));
        }
        let index = range_index(node.integer("rtindex")?)?;
        let entry = entries
            .get(index)
            .ok_or_else(|| invalid("invalid stored join range index"))?;
        let children = [
            node.field("larg")?.as_node()?,
            node.field("rarg")?.as_node()?,
        ];
        let indexes = [
            range_index(children[0].integer("rtindex")?)?,
            range_index(children[1].integer("rtindex")?)?,
        ];
        if indexes.iter().any(|child| *child >= index) || indexes[0] == indexes[1] {
            return Err(invalid("invalid stored join input index"));
        }
        let using = list(node, "usingClause")?;
        let merged = using.len();
        let vars = list(entry, "joinaliasvars")?;
        let left = super::super::number_list::<i16>(entry, "joinleftcols", "i")?;
        let right = super::super::number_list::<i16>(entry, "joinrightcols", "i")?;
        if usize::try_from(entry.integer("joinmergedcols")?).ok() != Some(merged)
            || left.len() < merged
            || right.len() < merged
            || left.len() - merged + right.len() != vars.len()
            || list(entry.field("eref")?.as_node()?, "colnames")?.len() != vars.len()
        {
            return Err(invalid("inconsistent stored join columns"));
        }
        let origins = left
            .iter()
            .take(merged)
            .zip(&right)
            .map(|(l, r)| [Some(*l), Some(*r)])
            .chain(left[merged..].iter().map(|number| [Some(*number), None]))
            .chain(right[merged..].iter().map(|number| [None, Some(*number)]))
            .collect();
        let alias = read_alias(entry, "alias")?;
        let requires_unique_names = alias.is_none()
            && vars[..merged]
                .iter()
                .any(|var| !matches!(var, Field::Node(node) if node.kind == "VAR"));
        joins.push(Self {
            index,
            using,
            alias,
            inputs: JoinInputs {
                indexes,
                origins,
                merged,
            },
            requires_unique_names,
        });
        for child in children {
            Self::collect(child, entries, joins)?;
        }
        Ok(())
    }
}

impl Names {
    fn reserved(&self, global: &HashSet<String>) -> HashSet<String> {
        self.ancestors
            .iter()
            .chain(global)
            .chain(self.forced.values())
            .cloned()
            .collect()
    }
    fn choose(
        &self,
        slot: usize,
        labels: &[Field],
        original: &str,
        used: &mut HashSet<String>,
    ) -> Result<String, SQLError> {
        if let Some(forced) = self.forced.get(&slot) {
            return Ok(forced.clone());
        }
        let preferred = labels
            .get(slot)
            .map(string_value)
            .transpose()?
            .unwrap_or(original);
        Ok(unique_name(preferred, used))
    }
}

enum LiveColumn {
    Stored(usize),
    Added(String),
}

pub(super) struct Columns {
    stored: Vec<Option<String>>,
    live: Vec<LiveColumn>,
    print: bool,
}

impl Columns {
    fn with_width(width: usize) -> Self {
        Self {
            stored: vec![None; width],
            live: Vec::new(),
            print: false,
        }
    }

    pub fn table(
        entry: &Node,
        attributes: &[(i16, String)],
        labels: &[Field],
        names: &Names,
        global: &HashSet<String>,
    ) -> Result<Self, SQLError> {
        let width = list(entry.field("eref")?.as_node()?, "colnames")?.len();
        let mut columns = Self::with_width(width);
        let mut used = names.reserved(global);
        for (number, current) in attributes {
            let slot = range_index(i64::from(*number))?;
            let chosen = names.choose(slot, labels, current, &mut used)?;
            columns.print |= chosen != *current;
            if slot < width {
                columns.stored[slot] = Some(chosen);
                columns.live.push(LiveColumn::Stored(slot));
            } else {
                columns.live.push(LiveColumn::Added(chosen));
            }
        }
        Ok(columns)
    }

    pub fn join(
        entry: &Node,
        ranges: &[Range],
        names: &Names,
        global: &HashSet<String>,
    ) -> Result<(Self, usize), SQLError> {
        let inputs = names
            .join
            .as_ref()
            .ok_or_else(|| invalid("join range missing from join tree"))?;
        let alias = read_alias(entry, "alias")?;
        let labels = alias.map_or(Ok(&[][..]), |alias| list(alias, "colnames"))?;
        let originals = list(entry.field("eref")?.as_node()?, "colnames")?;
        let mut used = names.reserved(global);
        let mut columns = Self::with_width(inputs.origins.len());
        for (slot, origins) in inputs.origins.iter().enumerate() {
            if slot < inputs.merged {
                columns.stored[slot] = Some(names.forced[&slot].clone());
                columns.live.push(LiveColumn::Stored(slot));
                continue;
            }
            let (side, origin) = origins
                .iter()
                .enumerate()
                .find_map(|(side, origin)| origin.map(|n| (side, n)))
                .ok_or_else(|| invalid("join column has no input"))?;
            let inherited = if origin > 0 {
                let Some(column) = ranges[inputs.indexes[side]].column(i64::from(origin)) else {
                    continue;
                };
                column
            } else {
                string_value(&originals[slot])?
            };
            let chosen = if alias.is_some() {
                names.choose(slot, labels, inherited, &mut used)?
            } else {
                inherited.to_owned()
            };
            columns.print |= chosen != inherited;
            columns.stored[slot] = Some(chosen);
        }
        // A child's added columns can appear between original attributes of a nested join.
        for (side, index) in inputs.indexes.iter().enumerate() {
            let child = ranges[*index].columns();
            let slots: HashMap<_, _> = inputs
                .origins
                .iter()
                .enumerate()
                .filter_map(|(output, origins)| {
                    let origin = origins[side]?;
                    usize::try_from(i32::from(origin) - 1)
                        .ok()
                        .map(|slot| (slot, output))
                })
                .collect();
            for live in &child.live {
                match live {
                    LiveColumn::Stored(slot) => {
                        if let Some(output) = slots
                            .get(slot)
                            .copied()
                            .filter(|slot| *slot >= inputs.merged)
                        {
                            columns.live.push(LiveColumn::Stored(output));
                        }
                    }
                    LiveColumn::Added(name) => {
                        let chosen = if alias.is_some() {
                            unique_name(name, &mut used)
                        } else {
                            name.clone()
                        };
                        columns.print |= &chosen != name;
                        columns.live.push(LiveColumn::Added(chosen));
                    }
                }
            }
        }
        Ok((columns, inputs.merged))
    }

    pub fn stored(&self, number: i64) -> Option<&str> {
        self.stored.get(range_index(number).ok()?)?.as_deref()
    }

    pub fn merged_names(&self, count: usize) -> Result<Vec<String>, SQLError> {
        self.stored
            .iter()
            .take(count)
            .map(|name| {
                name.clone()
                    .ok_or_else(|| invalid("missing merged column name"))
            })
            .collect()
    }

    pub fn printed(&self) -> Vec<String> {
        if !self.print {
            return Vec::new();
        }
        self.live
            .iter()
            .filter_map(|column| match column {
                LiveColumn::Stored(slot) => self.stored[*slot].clone(),
                LiveColumn::Added(name) => Some(name.clone()),
            })
            .collect()
    }
}
