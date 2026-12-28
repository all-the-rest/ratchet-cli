//! Property tests for the `check` verdict with tear-pbt.
//!
//! `count_status` itself is pinned inside `src/check.rs`. This property
//! covers what surrounds it in the real `check` run (SPEC §5.2): a missing
//! baseline, a count past a ceiling or under a floor, monotonicity against
//! the committed baseline (which takes precedence unless the working
//! record carries a reason), and the auto-baseline improvement a green run
//! proposes — fixed rules and `--no-ratchet` never propose one.
//!
//! The count comes from a `file` counter over one small JSON file that is
//! rewritten per generated case, so no subprocess is involved.
//!
//! A failing run prints a replay token; rerun that one property with
//! `PBT_REPLAY=<token> cargo test --test property_check <name>`.

mod common;

use common::TempDir;
use ratchet::baseline::{BASELINE_VERSION, Baseline, BaselineRecord};
use ratchet::check::{BaselineUpdate, RuleStatus, Selection, check};
use ratchet::config::{BaselineMode, Direction, parse_config_str};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use tear_pbt::prelude::*;

fn baseline_with(value: Option<i64>, reason: Option<String>) -> Baseline {
    Baseline {
        version: BASELINE_VERSION,
        rules: BTreeMap::from([(
            "r".to_string(),
            BaselineRecord {
                value,
                reason,
                scopes: BTreeMap::new(),
            },
        )]),
    }
}

/// The verdict matrix of one flat rule: direction, baseline mode, count,
/// working baseline, committed baseline, reason and `--no-ratchet` drawn
/// independently over `0..=9` (negative values are tracked in issue #57).
#[tear_pbt::test]
fn check_verdict_matrix_matches_the_spec() {
    let dir = TempDir::new().expect("a temporary directory");
    let root = dir.path().to_path_buf();
    let count_file = root.join("count.json");

    property(
        (
            gens::constant_from([Direction::Ceiling, Direction::Floor]),
            gens::constant_from([BaselineMode::Auto, BaselineMode::Fixed]),
            gens::i64_range(0..=9),
            gens::option(gens::i64_range(0..=9)),
            gens::option(gens::i64_range(0..=9)),
            gens::constant_from([None, Some("reviewed"), Some("  ")]),
            gens::bool(),
        ),
        |cx, (direction, mode, count, baseline_value, committed_value, reason, no_ratchet)| {
            fs::write(&count_file, count.to_string()).expect("the count file is written");

            let text = json!({
                "rules": {
                    "r": {
                        "class": "c",
                        "incident": "i",
                        "unit": "u",
                        "direction": direction.as_str(),
                        "baseline": mode.as_str(),
                        "count": { "file": "count.json" },
                    }
                }
            })
            .to_string();
            let config = parse_config_str(&text).expect("the generated config parses");
            let baseline = baseline_with(baseline_value, reason.map(str::to_string));
            let committed = committed_value.map(|value| baseline_with(Some(value), None));
            let selection = Selection {
                no_ratchet,
                ..Selection::default()
            };
            let report = check(&config, &baseline, committed.as_ref(), &root, &selection);

            prop_assert_eq!(report.rules.len(), 1);
            let result = &report.rules[0];
            prop_assert_eq!(result.count, Some(count));
            prop_assert_eq!(result.recorded_baseline, baseline_value);

            // The count verdict the spec assigns (SPEC §5.2 step 3).
            let count_status = match baseline_value {
                None => RuleStatus::MissingBaseline,
                Some(value) => match direction {
                    Direction::Ceiling if count > value => RuleStatus::OverBaseline,
                    Direction::Floor if count < value => RuleStatus::UnderFloor,
                    _ => RuleStatus::Ok,
                },
            };
            // The monotonicity verdict against the committed baseline; it
            // takes precedence unless the working record carries a reason.
            let violation = match (baseline_value, committed_value) {
                (Some(value), Some(committed)) => match direction {
                    Direction::Ceiling if value > committed => Some(RuleStatus::BaselineRaised),
                    Direction::Floor if value < committed => Some(RuleStatus::BaselineLowered),
                    _ => None,
                },
                _ => None,
            };
            let reasoned = reason.is_some_and(|reason| !reason.trim().is_empty());
            let expected = match violation {
                Some(verdict) if !reasoned => verdict,
                _ => count_status,
            };
            cx.collect(direction.as_str());
            cx.collect(mode.as_str());
            cx.collect(expected.as_str());

            prop_assert_eq!(result.status, expected);
            // One executed rule and nothing else stale or broken: the run
            // is green exactly when the rule respects its baseline.
            prop_assert_eq!(report.ok, expected == RuleStatus::Ok);
            // A non-`ok` rule entry carries its reason (SPEC §6.3); an `ok`
            // entry carries none.
            prop_assert_eq!(result.detail.is_some(), expected != RuleStatus::Ok);
            // The committed value is reported only when both baselines
            // exist to be compared.
            let want_committed = match (baseline_value, committed_value) {
                (Some(_), Some(committed)) => Some(committed),
                _ => None,
            };
            prop_assert_eq!(result.committed, want_committed);
            // A reasoned move against the direction is named as deliberate.
            if violation.is_some() && reasoned {
                prop_assert!(
                    report
                        .notes
                        .iter()
                        .any(|note| note.contains("deliberately"))
                );
            }

            // An auto baseline advances to a strictly better count on a
            // green verdict — and only then; the displayed baseline is the
            // improved value exactly when an update is proposed.
            let improves = match (direction, baseline_value) {
                (Direction::Ceiling, Some(value)) => count < value,
                (Direction::Floor, Some(value)) => count > value,
                _ => false,
            };
            let want_update =
                expected == RuleStatus::Ok && mode == BaselineMode::Auto && !no_ratchet && improves;
            let want_updates = if want_update {
                vec![BaselineUpdate {
                    id: "r".to_string(),
                    scope: None,
                    value: count,
                }]
            } else {
                Vec::new()
            };
            prop_assert_eq!(&report.baseline_updates, &want_updates);
            prop_assert_eq!(
                result.baseline,
                if want_update {
                    Some(count)
                } else {
                    baseline_value
                }
            );
        },
    )
    .check();
}
