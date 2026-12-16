//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Version labels have no ordering semantics. Each edge costs one script.

use super::{ExtensionControl, PackageError, SQLExtension};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug)]
struct Step {
    depth: usize,
    start: usize,
    via: Option<(usize, usize)>,
}

#[derive(Debug)]
pub(super) struct ScriptGraph {
    outgoing: Vec<Vec<(usize, usize)>>,
    installs: Vec<Option<Step>>,
}

#[derive(Debug)]
pub struct Script<'a> {
    pub from: Option<&'a str>,
    pub to: &'a str,
    pub sql: &'a str,
    pub control: &'a ExtensionControl,
}

impl ScriptGraph {
    pub(super) fn build(extension: &SQLExtension) -> Result<Self, PackageError> {
        let mut outgoing = vec![Vec::new(); extension.versions.len()];
        for (edge, update) in extension.updates.iter().enumerate() {
            let from = extension.index(&update.from)?;
            let to = extension.index(&update.to)?;
            if from == to
                || outgoing[from]
                    .last()
                    .is_some_and(|&(previous, _)| previous == to)
            {
                return Err(PackageError::Invalid("update edge", extension.name.clone()));
            }
            outgoing[from].push((to, edge));
        }
        let roots = extension
            .versions
            .iter()
            .enumerate()
            .filter_map(|(index, version)| version.install.is_some().then_some(index));
        let installs = shortest_paths(&outgoing, roots);
        if installs[extension.index(&extension.default_version)?].is_none() {
            return Err(PackageError::Invalid(
                "default version has no installation path",
                extension.name.clone(),
            ));
        }
        Ok(Self { outgoing, installs })
    }

    pub(super) fn installation_root(&self, version: usize) -> Option<usize> {
        self.installs[version].map(|step| step.start)
    }

    pub(super) fn scripts<'a>(
        &self,
        extension: &'a SQLExtension,
        from: Option<&str>,
        to: &str,
    ) -> Option<Vec<Script<'a>>> {
        let mut target = extension.index(to).ok()?;
        let updates;
        let paths = if let Some(source) = from {
            updates = shortest_paths(&self.outgoing, [extension.index(source).ok()?]);
            &updates
        } else {
            &self.installs
        };
        let mut steps = Vec::new();
        loop {
            let route = paths[target]?;
            let version = &extension.versions[target];
            let (source, sql) = if let Some((_, edge)) = route.via {
                let update = &extension.updates[edge];
                (Some(update.from.as_str()), update.sql.as_str())
            } else if from.is_none() {
                (None, version.install.as_deref()?)
            } else {
                break;
            };
            steps.push(Script {
                from: source,
                to: &version.version,
                sql,
                control: extension.effective_control(target),
            });
            let Some((previous, _)) = route.via else {
                break;
            };
            target = previous;
        }
        steps.reverse();
        Some(steps)
    }
}

impl SQLExtension {
    pub(super) fn index(&self, version: &str) -> Result<usize, PackageError> {
        self.versions
            .binary_search_by(|candidate| candidate.version.as_str().cmp(version))
            .map_err(|_| PackageError::Invalid("unknown version", version.into()))
    }

    pub(super) fn effective_control(&self, index: usize) -> &ExtensionControl {
        self.versions[index]
            .control
            .as_ref()
            .unwrap_or(&self.control)
    }
}

/// All incoming candidates of minimum depth have arrived before a node is
/// dequeued. `PostgreSQL` chooses the greatest installation root, then the
/// least immediate predecessor for ties. Indices follow bytewise label order.
fn shortest_paths(
    outgoing: &[Vec<(usize, usize)>],
    roots: impl IntoIterator<Item = usize>,
) -> Vec<Option<Step>> {
    let mut routes = vec![None; outgoing.len()];
    let mut queue = VecDeque::new();
    for start in roots {
        routes[start] = Some(Step {
            depth: 0,
            start,
            via: None,
        });
        queue.push_back(start);
    }
    while let Some(node) = queue.pop_front() {
        let previous = routes[node].expect("queued version has a route");
        let depth = previous.depth + 1;
        for &(target, edge) in &outgoing[node] {
            if let Some(current) = routes[target] {
                if current.depth < depth
                    || current.start > previous.start
                    || (current.start == previous.start
                        && current.via.is_some_and(|(parent, _)| parent <= node))
                {
                    continue;
                }
            } else {
                queue.push_back(target);
            }
            routes[target] = Some(Step {
                depth,
                start: previous.start,
                via: Some((node, edge)),
            });
        }
    }
    routes
}

// One shortest-path tree per source. The caller can stop at any output row
// without allocating a quadratic result table or copying script bodies.
pub struct UpdatePaths {
    registry: super::ExtensionRegistry,
    name: String,
    source: usize,
    target: usize,
    routes: Vec<Option<Step>>,
}

impl super::ExtensionRegistry {
    pub fn update_paths(&self, name: &str) -> Option<UpdatePaths> {
        self.get(name)?;
        Some(UpdatePaths {
            registry: self.clone(),
            name: name.to_owned(),
            source: 0,
            target: 0,
            routes: Vec::new(),
        })
    }
}

impl Iterator for UpdatePaths {
    type Item = (String, String, Option<String>);
    fn next(&mut self) -> Option<Self::Item> {
        let selected = self.registry.get(&self.name)?;
        let versions = &selected.definition.versions;
        loop {
            let source = &versions.get(self.source)?.version;
            if self.target == versions.len() {
                self.source += 1;
                self.target = 0;
                continue;
            }
            if self.target == 0 {
                self.routes = shortest_paths(&selected.graph.outgoing, [self.source]);
            }
            let target = self.target;
            self.target += 1;
            if target == self.source {
                continue;
            }
            let path = self.routes[target].map(|last| {
                let mut nodes = Vec::with_capacity(last.depth + 1);
                let mut node = target;
                loop {
                    nodes.push(versions[node].version.as_str());
                    let Some((previous, _)) = self.routes[node].expect("reachable predecessor").via
                    else {
                        break;
                    };
                    node = previous;
                }
                nodes.reverse();
                nodes.join("--")
            });
            return Some((source.clone(), versions[target].version.clone(), path));
        }
    }
}
