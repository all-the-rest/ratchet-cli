//! Property tests for the glob scope of a rule with tear-pbt.
//!
//! The unit tests in `src/config.rs` pin the fixed `src/**` example. This
//! property states the SPEC §3.7 contract for every small prefix: a literal
//! pattern matches only itself, `*` stays inside one path segment, and a
//! pattern ending in `/**` matches the directory itself and everything
//! below it — never a sibling that merely shares the name prefix.
//!
//! A failing run prints a replay token; rerun that one property with
//! `PBT_REPLAY=<token> cargo test --test property_glob <name>`.

use ratchet::config::{Rule, compile_globs, compile_globs_grouped, parse_config_str};
use serde_json::json;
use tear_pbt::prelude::*;

/// A rule whose `files` scope is exactly `patterns`, parsed through the
/// real config parser so the compiled matchers are the production ones.
fn rule_with_files(patterns: &[String]) -> Rule {
    let text = json!({
        "rules": {
            "r": {
                "class": "c",
                "incident": "i",
                "unit": "u",
                "direction": "ceiling",
                "count": { "command": ["true"] },
                "files": patterns,
            }
        }
    })
    .to_string();
    parse_config_str(&text)
        .expect("the generated scope parses")
        .rules
        .remove("r")
        .expect("the generated rule exists")
}

/// The §3.7 contracts hold for every generated prefix: literal, `*` and
/// trailing `/**` patterns match exactly what the spec says, and widening
/// a literal scope to `<prefix>/**` never loses a match below the prefix.
#[tear_pbt::test]
fn glob_scope_matches_literal_star_and_double_star_contracts() {
    property(
        gens::tuple((
            gens::vec(gens::constant_from(["a", "ab", "b", "src"]), 1..=3),
            gens::constant_from(["x", "y", "file.rs"]),
            gens::constant_from(["x", "y", "file.rs"]),
        )),
        |cx, (segments, seg, other_seg)| {
            let prefix = segments.join("/");
            cx.collect(prefix.as_str());

            let literal = prefix.clone();
            let star = format!("{prefix}/*");
            let double_star = format!("{prefix}/**");
            let below = format!("{prefix}/{seg}");
            let deep_below = format!("{prefix}/{seg}/{other_seg}");
            let sibling = format!("{prefix}x/{seg}");
            let sibling_dir = format!("{prefix}x");

            // A literal pattern matches only the path itself.
            let literal_rule = rule_with_files(std::slice::from_ref(&literal));
            prop_assert!(literal_rule.in_scope(&prefix));
            prop_assert!(!literal_rule.in_scope(&below));
            prop_assert!(!literal_rule.in_scope(&sibling_dir));

            // `*` is any run of characters except `/`: one segment, no more.
            let star_rule = rule_with_files(std::slice::from_ref(&star));
            prop_assert!(star_rule.in_scope(&below));
            prop_assert!(!star_rule.in_scope(&deep_below));
            prop_assert!(!star_rule.in_scope(&prefix));

            // A pattern ending in `/**` also matches the directory itself
            // (SPEC §3.7), and everything below it at any depth.
            let double_star_rule = rule_with_files(std::slice::from_ref(&double_star));
            prop_assert!(double_star_rule.in_scope(&prefix));
            prop_assert!(double_star_rule.in_scope(&format!("{prefix}/")));
            prop_assert!(double_star_rule.in_scope(&below));
            prop_assert!(double_star_rule.in_scope(&deep_below));

            // …but never a sibling that only shares the name prefix.
            prop_assert!(!double_star_rule.in_scope(&sibling));
            prop_assert!(!double_star_rule.in_scope(&sibling_dir));

            // Widening to `/**` never loses a match of the literal or the
            // one-segment scope over the candidate paths.
            for candidate in [&prefix, &below, &deep_below, &sibling, &sibling_dir] {
                if literal_rule.in_scope(candidate) || star_rule.in_scope(candidate) {
                    prop_assert!(double_star_rule.in_scope(candidate));
                }
            }

            // The expansion stays attached to its pattern: the grouped
            // compilation has one non-empty group per original pattern, and
            // only the trailing `/**` pattern expands to a second matcher.
            let grouped =
                compile_globs_grouped(&[double_star.clone(), literal.clone(), star], "test")
                    .expect("the generated patterns compile");
            prop_assert_eq!(grouped.len(), 3);
            prop_assert_eq!(grouped[0].len(), 2);
            prop_assert_eq!(grouped[1].len(), 1);
            prop_assert_eq!(grouped[2].len(), 1);
            prop_assert_eq!(
                compile_globs(std::slice::from_ref(&double_star), "test")
                    .expect("the pattern compiles")
                    .len(),
                2
            );
        },
    )
    .check();
}
