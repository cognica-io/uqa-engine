//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The ICU resource bundle sequences behind locale tailorings and LDML imports.

use super::{ancestors, key, LazyLock, Locale};

static SOURCES: LazyLock<Vec<(&str, &str, &str)>> = LazyLock::new(|| {
    let mut sources: Vec<(&str, &str, &str)> = Vec::new();
    for line in include_str!("icu76-rule-sources.tsv").lines() {
        let mut fields = line.splitn(4, '\t');
        let locale = fields.next().expect("ICU rule locale");
        let kind = fields.next().unwrap_or("");
        let text = match fields.next() {
            Some("") => fields.next().expect("ICU rule sequence"),
            Some(first) => sources[first.parse::<usize>().expect("ICU rule source row")].2,
            None => "",
        };
        sources.push((locale, kind, text));
    }
    sources
});

fn lookup(locale: &str, kind: &str) -> Option<&'static str> {
    SOURCES
        .binary_search_by(|(l, k, _)| (*l, *k).cmp(&(locale, kind)))
        .ok()
        .map(|index| SOURCES[index].2)
}

pub(super) fn base_rules(locale: &str) -> &'static str {
    ancestors(locale)
        .find_map(|name| lookup(name, ""))
        .expect("packaged ICU root rules")
}

pub(super) fn imported(tag: &Locale) -> Option<&'static str> {
    let kind = tag
        .extensions
        .unicode
        .keywords
        .get(&key!("co"))
        .map(ToString::to_string);
    let locale = tag.id.to_string();
    let mut parents = ancestors(&locale);
    parents.find_map(|parent| lookup(parent, kind.as_deref().unwrap_or("standard")))
}
