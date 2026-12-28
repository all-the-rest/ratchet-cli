//! Property tests for `ratchet::baseline` with tear-pbt.
//!
//! The unit tests in `src/baseline.rs` pin two fixed records and one scoped
//! record. This property covers the whole shape instead: any small baseline
//! (rule records with or without a value, reasons and scoped records)
//! serializes, parses back to the same value, and serializes again to the
//! identical bytes — rules sorted by id, absent fields absent (SPEC §4).
//!
//! A failing run prints a replay token; rerun that one property with
//! `PBT_REPLAY=<token> cargo test --test property_baseline <name>`.

use ratchet::baseline::{BASELINE_VERSION, Baseline, BaselineRecord, ScopeBaselineRecord};
use serde_json::Value;
use std::collections::BTreeMap;
use tear_pbt::prelude::*;

/// A reason in a small alphabet that includes the characters JSON has to
/// escape, so a round trip cannot pass by accident on plain words only.
fn reason() -> Gen<Option<String>> {
    gens::option(gens::string_of(
        gens::constant_from(['a', 'b', ' ', '"', '\\', '\n']),
        0..=4,
    ))
}

/// One generated rule record as drawn: the value and reason are optional,
/// plus zero to three scoped records. Values stay in `0..=9`: counts are
/// nonnegative (negative baselines are tracked separately, issue #57).
type RecordDraw = (
    Option<i64>,
    Option<String>,
    Vec<(String, i64, Option<String>)>,
);

fn record_draw() -> Gen<RecordDraw> {
    gens::tuple((
        gens::option(gens::i64_range(0..=9)),
        reason(),
        gens::vec(
            gens::tuple((
                gens::string_of(gens::constant_from(['c', 'd']), 1..=3),
                gens::i64_range(0..=9),
                reason(),
            )),
            0..=3,
        ),
    ))
}

/// Every baseline serializes and parses back to itself, byte for byte on a
/// second serialization, with the rules sorted by id and every absent
/// `value`/`reason`/`scopes` field actually absent from the document.
#[tear_pbt::test]
fn baseline_round_trips_deterministically_with_scopes_and_reasons() {
    property(
        gens::vec(
            gens::tuple((
                gens::string_of(gens::constant_from(['a', 'b']), 1..=3),
                record_draw(),
            )),
            0..=4,
        ),
        |cx, draws| {
            let mut rules: BTreeMap<String, BaselineRecord> = BTreeMap::new();
            for (id_draw, (value, reason, scopes)) in draws {
                // The `r` prefix keeps rule ids disjoint from scope ids
                // (`s…`) and from the reason alphabet (no `r`), so a quoted
                // rule id occurs in the document only as a rule key.
                let id = format!("r{id_draw}");
                let scopes = scopes
                    .into_iter()
                    .map(|(scope_draw, scope_value, scope_reason)| {
                        (
                            format!("s{scope_draw}"),
                            ScopeBaselineRecord {
                                value: scope_value,
                                reason: scope_reason,
                            },
                        )
                    })
                    .collect();
                rules.insert(
                    id,
                    BaselineRecord {
                        value,
                        reason,
                        scopes,
                    },
                );
            }
            let baseline = Baseline {
                version: BASELINE_VERSION,
                rules,
            };
            cx.collect(format!("{} rules", baseline.rules.len()));

            let text = serde_json::to_string_pretty(&baseline).expect("a baseline serializes");
            let parsed = Baseline::parse(&text, "b.json").expect("the baseline parses back");
            prop_assert_eq!(&parsed, &baseline);

            // Deterministic bytes: serializing the parsed baseline again
            // reproduces the first document exactly (SPEC §4, stable diff).
            let text_again =
                serde_json::to_string_pretty(&parsed).expect("the baseline serializes again");
            prop_assert_eq!(text_again, text);

            // Rules are sorted by id in the document (SPEC §4).
            let mut last: Option<usize> = None;
            for id in baseline.rules.keys() {
                let at = text
                    .find(&format!("\"{id}\""))
                    .expect("each rule id is written");
                prop_assert!(last.is_none_or(|previous| at > previous));
                last = Some(at);
            }

            // Absent fields stay absent: a `reason` is only present when one
            // was given, a `scopes` map only when the record has scopes.
            let document: Value = serde_json::from_str(&text).expect("the document is JSON");
            let written_rules = document["rules"]
                .as_object()
                .expect("the document carries a rules object");
            for (id, record) in &baseline.rules {
                let written = &written_rules[id];
                prop_assert_eq!(written.get("value").is_some(), record.value.is_some());
                prop_assert_eq!(written.get("reason").is_some(), record.reason.is_some());
                prop_assert_eq!(written.get("scopes").is_some(), !record.scopes.is_empty());
                if !record.scopes.is_empty() {
                    let written_scopes = written["scopes"]
                        .as_object()
                        .expect("scopes are written as an object");
                    for (scope_id, scope_record) in &record.scopes {
                        let written_scope = &written_scopes[scope_id];
                        prop_assert_eq!(
                            written_scope["value"],
                            serde_json::json!(scope_record.value)
                        );
                        prop_assert_eq!(
                            written_scope.get("reason").is_some(),
                            scope_record.reason.is_some()
                        );
                    }
                }
            }
        },
    )
    .check();
}
