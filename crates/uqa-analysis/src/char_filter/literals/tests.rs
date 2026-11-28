//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::stream::replace_literal;
use super::*;
use crate::CharFilter;

fn compare_ranges(old: &FilteredText<'_>, new: &FilteredText<'_>) {
    assert_eq!(old.as_str(), new.as_str());
    assert_eq!(old.final_offsets(), new.final_offsets());
    let boundaries: Vec<_> = old
        .as_str()
        .char_indices()
        .map(|(i, _)| i)
        .chain([old.as_str().len()])
        .collect();
    for (i, &start) in boundaries.iter().enumerate() {
        for &end in &boundaries[i..] {
            assert_eq!(
                old.source_offsets(start..end).unwrap(),
                new.source_offsets(start..end).unwrap()
            );
        }
    }
    let end = old.as_str().encode_utf16().count();
    for i in 0..=end {
        for j in i..=end {
            assert_eq!(
                old.source_offsets_utf16(i..j)
                    .map_err(|error| error.to_string()),
                new.source_offsets_utf16(i..j)
                    .map_err(|error| error.to_string())
            );
            assert_eq!(
                old.source_covering_offsets_utf16(i..j).unwrap(),
                new.source_covering_offsets_utf16(i..j).unwrap()
            );
        }
    }
}

#[test]
fn compound_and_nested_html_entities_preserve_every_original_span() {
    for text in [
        "&amp;lt;&amp;gt;&amp;quot;&amp;#39;&amp;apos;&amp;nbsp;",
        "🙂&amp;amp;lt;&A&amp;&lt;&amp; &amp;&amp;lt;",
        "<b>&amp;lt;</b><>&amp;xx &qu",
    ] {
        let budget = MemoryBudget::new(1 << 20);
        let mut original = FilteredText::new(text);
        super::super::stream::replace_html(&mut original, &budget, &mut || Ok(())).unwrap();
        for &(entity, value) in HTML_ENTITIES {
            replace_literal(&mut original, entity, value, &budget, &mut || Ok(())).unwrap();
        }
        original
            .prepare_coordinates(&budget, &mut || Ok(()))
            .unwrap();
        let actual = CharFilter::HTMLStrip.filter_with_offsets(text).unwrap();
        compare_ranges(&original, &actual);
    }
}

#[test]
fn independent_scalar_edits_preserve_ordered_cascades_and_all_offsets() {
    for rules in [
        vec![("a", "b"), ("b", "🙂"), ("z", ""), ("é", "ä")],
        vec![("ab", "é"), ("ba", "X"), ("a", "aa"), ("b", "c"), ("c", "")],
        vec![("a", ""), ("x", "X"), ("b", ""), ("", "-")],
        vec![("🙂", "é"), ("é", "🙂"), ("b", "é"), ("z", ""), ("a", "bb")],
    ] {
        let mapping = rules
            .into_iter()
            .map(|(s, t)| (s.to_owned(), t.to_owned()))
            .collect::<BTreeMap<_, _>>();
        let ordered = crate::work::inline(mapping_longest_first(&mapping, &mut ())).unwrap();
        let filter = CharFilter::Mapping { mapping };
        for text in ["ababa", "z🙂bé", "🙂🙂 xé", "b", ""] {
            let budget = MemoryBudget::new(1 << 20);
            let mut original = FilteredText::new(text);
            for (key, value) in &ordered {
                replace_literal(&mut original, key, value, &budget, &mut || Ok(())).unwrap();
            }
            original
                .prepare_coordinates(&budget, &mut || Ok(()))
                .unwrap();
            let actual = filter.filter_with_offsets(text).unwrap();
            compare_ranges(&original, &actual);
        }
    }
}

#[test]
fn prepared_rules_retain_overlapping_priority_and_spans_across_generated_inputs() {
    let keys = [
        "a", "b", "é", "🙂", "ab", "ba", "aa", "abé", "éa", "b🙂", "",
    ];
    let values = ["", "a", "b", "ab", "é", "🙂", "ba", "xx"];
    let alphabet = ["a", "b", "é", "🙂"];
    let budget = MemoryBudget::new(1 << 20);
    let mut seed = 73_u32;
    let mut draw = |len: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((seed >> 8) as usize) % len
    };
    for _ in 0..256 {
        let mut mapping = BTreeMap::new();
        for _ in 0..5 {
            mapping.insert(
                keys[draw(keys.len())].to_owned(),
                values[draw(values.len())].to_owned(),
            );
        }
        let ordered = crate::work::inline(mapping_longest_first(&mapping, &mut ())).unwrap();
        let mappings = crate::work::inline(LiteralMappings::prepare(&mapping, &mut ())).unwrap();
        for _ in 0..8 {
            let input: String = (0..6).map(|_| alphabet[draw(alphabet.len())]).collect();
            let mut reference = FilteredText::new(&input);
            let mut actual = FilteredText::new(&input);
            for (key, value) in &ordered {
                replace_literal(&mut reference, key, value, &budget, &mut || Ok(())).unwrap();
            }
            mappings
                .replace(&mut actual, &budget, &mut || Ok(()))
                .unwrap();
            reference
                .prepare_coordinates(&budget, &mut || Ok(()))
                .unwrap();
            actual.prepare_coordinates(&budget, &mut || Ok(())).unwrap();
            assert_eq!(
                actual.as_str(),
                reference.as_str(),
                "{mapping:?}, {input:?}"
            );
            compare_ranges(&reference, &actual);
        }
    }
}

#[test]
fn independent_compound_rules_scan_unmatched_input_once_with_no_allocation() {
    let mapping: BTreeMap<_, _> = (0..512)
        .map(|index| (format!("{{{index:03x}}}"), "#".to_owned()))
        .collect();
    let mappings = crate::work::inline(LiteralMappings::prepare(&mapping, &mut ())).unwrap();
    let input = "x".repeat(32 * 1024);
    let mut text = FilteredText::new(&input);
    let budget = MemoryBudget::new(0);
    let mut polls = 0;
    let cost = allocation_counter::measure(|| {
        mappings
            .replace(&mut text, &budget, &mut || {
                polls += 1;
                Ok(())
            })
            .unwrap();
    });
    assert!((32..=40).contains(&polls), "{polls} polls");
    assert_eq!(cost.count_total, 0, "{cost:?}");
    assert_eq!(text.as_str().as_ptr(), input.as_ptr());
    assert_eq!(budget.peak(), 0);
    let mut interrupted = 0;
    let result = mappings.replace(&mut text, &budget, &mut || {
        interrupted += 1;
        if interrupted == 8 {
            Err(AnalysisError::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(AnalysisError::Cancelled)));
    assert_eq!(text.as_str().as_ptr(), input.as_ptr());
}

#[test]
fn absent_dependent_rules_share_one_scan_including_partial_matches() {
    let input = "ordinary prose. ".repeat(512) + "{000?}{00!}";
    for count in [16, 256] {
        let mapping = (0..count)
            .map(|index| (format!("{{{index:03x}}}"), "{id}".to_owned()))
            .collect();
        let mappings = crate::work::inline(LiteralMappings::prepare(&mapping, &mut ())).unwrap();
        let mut text = FilteredText::new(&input);
        let budget = MemoryBudget::new(0);
        let mut polls = 0;
        let cost = allocation_counter::measure(|| {
            mappings
                .replace(&mut text, &budget, &mut || {
                    polls += 1;
                    Ok(())
                })
                .unwrap();
        });
        assert!((8..=24).contains(&polls), "{count} rules: {polls} polls");
        assert_eq!(cost.count_total, 0, "{cost:?}");
        assert_eq!(budget.peak(), 0);
        assert_eq!(text.as_str().as_ptr(), input.as_ptr());
    }
}

#[test]
fn incomplete_long_keys_skip_unreachable_edges_and_keep_shorter_matches() {
    let key = "-".repeat(8192) + "end";
    let mut mapping = BTreeMap::from([(key.clone(), "X".to_owned())]);
    let filter = CharFilter::Mapping {
        mapping: mapping.clone(),
    };
    for bytes in [2048, 4096, 8192] {
        let input = &key[..bytes];
        let budget = MemoryBudget::new(64 * 1024);
        let mut checks = 0;
        let result = filter
            .filter_with_offsets_budgeted(input, &budget, &mut || {
                checks += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(result.as_str().as_ptr(), input.as_ptr());
        assert_eq!(result.source_offsets(0..bytes).unwrap().utf8, 0..bytes);
        assert!(
            checks <= 8 + 2 * bytes.div_ceil(1024),
            "{bytes} bytes: {checks} checks"
        );
    }

    mapping.insert("--".to_owned(), "!".to_owned());
    let filter = CharFilter::Mapping { mapping };
    let input = format!("--/{key}");
    let result = filter.filter_with_offsets(&input).unwrap();
    assert_eq!(result.as_str(), "!/X");
    assert_eq!(result.source_offsets(0..1).unwrap().utf8, 0..2);
    assert_eq!(result.source_offsets(2..3).unwrap().utf8, 3..input.len());
}

#[test]
fn one_late_match_skips_absent_stages_before_and_after_the_edit() {
    let mapping = (0..256)
        .map(|index| (format!("{{{index:03x}}}"), "{id}".to_owned()))
        .collect();
    let mappings = crate::work::inline(LiteralMappings::prepare(&mapping, &mut ())).unwrap();
    let prefix = "ordinary prose. ".repeat(128);
    let input = format!("{prefix}{{0f0}}!");
    let mut text = FilteredText::new(&input);
    let budget = MemoryBudget::new(64 * 1024);
    let mut polls = 0;
    mappings
        .replace(&mut text, &budget, &mut || {
            polls += 1;
            Ok(())
        })
        .unwrap();
    assert!(polls < 80, "{polls} polls");
    assert_eq!(text.as_str(), format!("{prefix}{{id}}!"));
    assert_eq!(
        text.source_offsets(prefix.len()..prefix.len() + 4)
            .unwrap()
            .utf8,
        prefix.len()..prefix.len() + 5
    );
    drop(text);
    assert_eq!(budget.used(), 0);
}

#[test]
fn later_matches_include_keys_formed_by_deletion_and_replacement() {
    let mapping = [
        ("{0000}", "{id}"),
        ("{0001}", ""),
        ("{0002}", "{id}"),
        ("a🙂", "é"),
        ("aé", "Q"),
        ("id", "x"),
        ("", "-"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into_iter()
    .collect();
    let input = "aa{0001}🙂 {0002}";
    let ordered = crate::work::inline(mapping_longest_first(&mapping, &mut ())).unwrap();
    let budget = MemoryBudget::new(1 << 20);
    let mut reference = FilteredText::new(input);
    for (key, value) in ordered {
        replace_literal(&mut reference, &key, &value, &budget, &mut || Ok(())).unwrap();
    }
    reference
        .prepare_coordinates(&budget, &mut || Ok(()))
        .unwrap();
    let actual = CharFilter::Mapping { mapping }
        .filter_with_offsets(input)
        .unwrap();
    assert_eq!(actual.as_str(), "-Q- -{-x-}-");
    compare_ranges(&reference, &actual);
}
