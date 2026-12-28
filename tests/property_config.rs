//! Property tests for `ratchet::config` with tear-pbt: every config option
//! parses back through the real parser (`parse_config_str`), including the
//! coupling rules between options (issues counters need the slow tier,
//! file_metrics and scopes need an aggregate, `since` only for the agent
//! rule that reads history).
//!
//! A failing run prints a replay token; rerun that one property with
//! `PBT_REPLAY=<token> cargo test --test property_config <name>`.
//! Saved failures land in `.tear-failures/` (git-ignored).

use ratchet::config::{
    AgentRule, Aggregate, BaselineMode, Config, Counter, Direction, FileMetric, Rule, Tier,
    VersionFile, VersionFormat, parse_config_str,
};
use ratchet::registry::{Severity, Status};
use ratchet::version::Step;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tear_pbt::prelude::*;

/// A short alphanumeric word: non-empty, no whitespace, no JSON or glob
/// metacharacters — valid wherever the parser expects a plain name.
fn word() -> Gen<String> {
    gens::alphanumeric().min_len(1).max_len(6)
}

/// One or three plain words, as an argv array.
fn words() -> Gen<Vec<String>> {
    gens::vec(word(), 1..=3)
}

fn severity_name() -> Gen<&'static str> {
    gens::constant_from(["critical", "high", "medium", "low", "info"])
}

fn status_name() -> Gen<&'static str> {
    gens::constant_from(["open", "in-progress", "fixed", "accepted", "wontfix"])
}

fn severities(names: Option<Vec<&'static str>>) -> Option<Vec<Severity>> {
    names.map(|names| {
        names
            .iter()
            .map(|name| Severity::parse(name).expect("a generated severity parses"))
            .collect()
    })
}

fn statuses(names: Option<Vec<&'static str>>) -> Option<Vec<Status>> {
    names.map(|names| {
        names
            .iter()
            .map(|name| Status::parse(name).expect("a generated status parses"))
            .collect()
    })
}

/// Inserts an optional string-list field the way a config would carry it.
fn insert_list(object: &mut Value, key: &str, names: &Option<Vec<&'static str>>) {
    if let Some(names) = names {
        object[key] = json!(names);
    }
}

/// A generated counter case: the expected counter, its JSON shape, and the
/// tier/aggregate the coupling rules demand for it.
type CounterCase = (Counter, Value, Tier, Option<Aggregate>);

fn command_case() -> Gen<CounterCase> {
    words().map(|command| {
        let value = json!({ "command": command });
        (Counter::Command { command }, value, Tier::Fast, None)
    })
}

fn file_case() -> Gen<CounterCase> {
    gens::tuple((
        word(),
        gens::option(word()),
        gens::option(gens::tuple((words(), word()))),
    ))
    .map(|(file, path, generator)| {
        let (generate, output_arg) = match generator {
            Some((generate, output_arg)) => (Some(generate), Some(output_arg)),
            None => (None, None),
        };
        let counter = Counter::File {
            file: file.clone(),
            path: path.clone(),
            generate: generate.clone(),
            output_arg: output_arg.clone(),
        };
        let mut value = json!({ "file": file });
        if let Some(path) = &path {
            value["path"] = json!(path);
        }
        if let Some(generate) = &generate {
            value["generate"] = json!(generate);
        }
        if let Some(output_arg) = &output_arg {
            value["output_arg"] = json!(output_arg);
        }
        (counter, value, Tier::Fast, None)
    })
}

fn registry_case() -> Gen<CounterCase> {
    gens::tuple((
        word(),
        gens::option(gens::vec(severity_name(), 1..=2)),
        gens::option(gens::vec(status_name(), 1..=2)),
    ))
    .map(|(registry, severity_names, status_names)| {
        let counter = Counter::Registry {
            registry: registry.clone(),
            severities: severities(severity_names.clone()),
            statuses: statuses(status_names.clone()),
        };
        let mut value = json!({ "registry": registry });
        insert_list(&mut value, "severities", &severity_names);
        insert_list(&mut value, "statuses", &status_names);
        (counter, value, Tier::Fast, None)
    })
}

fn issues_case() -> Gen<CounterCase> {
    gens::tuple((
        word(),
        word(),
        word(),
        word(),
        severity_name(),
        gens::option(gens::vec(severity_name(), 1..=2)),
        gens::option(gens::vec(status_name(), 1..=2)),
    ))
    .map(
        |(owner, repo, label, prefix, default_name, severity_names, status_names)| {
            let counter = Counter::Issues {
                repository: format!("{owner}/{repo}"),
                label: label.clone(),
                severity_prefix: prefix.clone(),
                default_severity: Severity::parse(default_name)
                    .expect("a generated severity parses"),
                severities: severities(severity_names.clone()),
                statuses: statuses(status_names.clone()),
            };
            let mut value = json!({
                "issues": {
                    "repository": format!("{owner}/{repo}"),
                    "label": label,
                    "severity_prefix": prefix,
                    "default_severity": default_name,
                }
            });
            insert_list(&mut value, "severities", &severity_names);
            insert_list(&mut value, "statuses", &status_names);
            (counter, value, Tier::Slow, None)
        },
    )
}

fn file_metric_name(metric: FileMetric) -> &'static str {
    match metric {
        FileMetric::SizeBytes => "size_bytes",
        FileMetric::LineCount => "line_count",
        FileMetric::MaxLineLength => "max_line_length",
    }
}

fn file_metrics_case() -> Gen<CounterCase> {
    gens::tuple((
        gens::vec(word(), 1..=2),
        gens::constant_from([
            FileMetric::SizeBytes,
            FileMetric::LineCount,
            FileMetric::MaxLineLength,
        ]),
        gens::bool(),
        gens::vec(word(), 0..=2),
        gens::constant_from([Aggregate::Count, Aggregate::Max]),
        gens::option(gens::constant_from([0i64, 600])),
    ))
    .map(
        |(files, metric, respect_gitignore, exclude, aggregate, over)| {
            let counter = Counter::FileMetrics {
                file_metrics: ratchet::config::FileMetrics {
                    files: files.clone(),
                    metric,
                    respect_gitignore,
                    exclude: exclude.clone(),
                    over,
                },
            };
            let mut value = json!({
                "file_metrics": {
                    "files": files,
                    "metric": file_metric_name(metric),
                    "respect_gitignore": respect_gitignore,
                    "exclude": exclude,
                }
            });
            if let Some(over) = over {
                value["file_metrics"]["over"] = json!(over);
            }
            (counter, value, Tier::Fast, Some(aggregate))
        },
    )
}

fn agent_rule_case() -> Gen<CounterCase> {
    gens::tuple((
        gens::constant_from([
            AgentRule::RuleFileName,
            AgentRule::RuleFilePresent,
            AgentRule::PlanStatusLine,
            AgentRule::GatesUntouched,
            AgentRule::UnverifiedCommits,
        ]),
        gens::bool(),
    ))
    .map(|(agent_rule, with_since)| {
        // Only the history-reading rule accepts an epoch; every other
        // rule must parse without one.
        let since = if with_since && agent_rule == AgentRule::UnverifiedCommits {
            Some("2024-01-15".to_string())
        } else {
            None
        };
        let counter = Counter::AgentRule {
            agent_rule,
            since: since.clone(),
        };
        let mut value = json!({ "agent_rule": agent_rule.as_str() });
        if let Some(since) = &since {
            value["since"] = json!(since);
        }
        (counter, value, Tier::Fast, None)
    })
}

fn counter_case() -> Gen<CounterCase> {
    gens::one_of([
        command_case(),
        file_case(),
        registry_case(),
        issues_case(),
        file_metrics_case(),
        agent_rule_case(),
    ])
}

fn aggregate_name(aggregate: Aggregate) -> &'static str {
    match aggregate {
        Aggregate::Count => "count",
        Aggregate::Max => "max",
    }
}

/// Every direction parses back as itself; an absent tier is the fast tier.
#[tear_pbt::test]
fn every_direction_and_tier_parses_back() {
    property(
        (
            gens::constant_from([Direction::Ceiling, Direction::Floor]),
            gens::option(gens::constant_from([Tier::Fast, Tier::Slow])),
            word(),
            word(),
            word(),
        ),
        |cx, (direction, tier, class, incident, unit)| {
            cx.collect(direction.as_str());
            cx.collect(if tier.is_some() {
                "tier set"
            } else {
                "tier default"
            });
            let mut rule = json!({
                "class": class,
                "incident": incident,
                "unit": unit,
                "direction": direction.as_str(),
                "count": { "command": ["true"] },
            });
            if let Some(tier) = tier {
                rule["tier"] = json!(tier.as_str());
            }
            let text = json!({ "rules": { "r": rule } }).to_string();
            let config = parse_config_str(&text).expect("a generated rule parses");
            let parsed = &config.rules["r"];
            prop_assert_eq!(parsed.class, class);
            prop_assert_eq!(parsed.incident, incident);
            prop_assert_eq!(parsed.unit, unit);
            prop_assert_eq!(parsed.direction, direction);
            prop_assert_eq!(parsed.tier, tier.unwrap_or(Tier::Fast));
        },
    )
    .check();
}

/// Every counter form parses back as the counter that was generated, with
/// the tier and aggregate its coupling rules require.
#[tear_pbt::test]
fn every_counter_form_parses_back() {
    property(
        (counter_case(), word(), word(), word()),
        |cx, ((counter, counter_json, tier, aggregate), class, incident, unit)| {
            cx.collect(match &counter {
                Counter::Command { .. } => "command",
                Counter::File { .. } => "file",
                Counter::Registry { .. } => "registry",
                Counter::Issues { .. } => "issues",
                Counter::FileMetrics { .. } => "file_metrics",
                Counter::AgentRule { .. } => "agent_rule",
            });
            let mut rule = json!({
                "class": class,
                "incident": incident,
                "unit": unit,
                "direction": "ceiling",
                "tier": tier.as_str(),
                "count": counter_json,
            });
            if let Some(aggregate) = aggregate {
                rule["aggregate"] = json!(aggregate_name(aggregate));
            }
            let text = json!({ "rules": { "r": rule } }).to_string();
            let config = parse_config_str(&text).expect("a generated rule parses");
            let parsed = &config.rules["r"];
            prop_assert_eq!(parsed.class, class);
            prop_assert_eq!(parsed.incident, incident);
            prop_assert_eq!(parsed.unit, unit);
            prop_assert_eq!(&parsed.count, &counter);
            prop_assert_eq!(parsed.tier, tier);
            prop_assert_eq!(parsed.aggregate, aggregate);
        },
    )
    .check();
}

/// A generated `generated` entry as drawn.
type GeneratedDraw = (String, Vec<String>, Option<String>, Option<Tier>);

fn generated_draw() -> Gen<GeneratedDraw> {
    gens::tuple((
        word(),
        words(),
        gens::option(word()),
        gens::option(gens::constant_from([Tier::Fast, Tier::Slow])),
    ))
}

/// A generated `verify` entry as drawn.
type VerifyDraw = (String, Vec<String>, String, Option<String>);

fn verify_draw() -> Gen<VerifyDraw> {
    gens::tuple((word(), words(), word(), gens::option(word())))
}

/// Every `generated` and `verify` entry parses back as drawn; an absent
/// tier is the fast tier.
#[tear_pbt::test]
fn every_generated_and_verify_entry_parses_back() {
    property(
        (
            gens::vec(generated_draw(), 0..=2),
            gens::vec(verify_draw(), 0..=2),
        ),
        |cx, (generated, verify)| {
            cx.collect(if generated.is_empty() {
                "no generated"
            } else {
                "generated"
            });
            cx.collect(if verify.is_empty() {
                "no verify"
            } else {
                "verify"
            });

            let mut generated_json = Vec::new();
            let mut expected_generated = Vec::new();
            for (index, (path, command, output_arg, tier)) in generated.iter().enumerate() {
                let path = format!("g{index}-{path}");
                let drawn_tier = *tier;
                let tier = drawn_tier.unwrap_or(Tier::Fast);
                let mut entry = json!({ "path": path, "command": command });
                if let Some(drawn) = drawn_tier {
                    entry["tier"] = json!(drawn.as_str());
                }
                if let Some(output_arg) = output_arg {
                    entry["output_arg"] = json!(output_arg);
                }
                generated_json.push(entry);
                expected_generated.push((path, command.clone(), output_arg.clone(), tier));
            }

            let mut verify_json = Vec::new();
            let mut expected_verify = Vec::new();
            for (index, (name, command, snapshot, output_arg)) in verify.iter().enumerate() {
                let name = format!("v{index}-{name}");
                let mut entry = json!({ "name": name, "command": command, "snapshot": snapshot });
                if let Some(output_arg) = output_arg {
                    entry["output_arg"] = json!(output_arg);
                }
                verify_json.push(entry);
                expected_verify.push((name, command.clone(), snapshot.clone(), output_arg.clone()));
            }

            let text = json!({ "generated": generated_json, "verify": verify_json }).to_string();
            let config = parse_config_str(&text).expect("generated entries parse");
            prop_assert_eq!(config.generated.len(), expected_generated.len());
            for (got, want) in config.generated.iter().zip(&expected_generated) {
                prop_assert_eq!(got.path, want.0);
                prop_assert_eq!(&got.command, &want.1);
                prop_assert_eq!(&got.output_arg, &want.2);
                prop_assert_eq!(got.tier, want.3);
            }
            prop_assert_eq!(config.verify.len(), expected_verify.len());
            for (got, want) in config.verify.iter().zip(&expected_verify) {
                prop_assert_eq!(got.name, want.0);
                prop_assert_eq!(&got.command, &want.1);
                prop_assert_eq!(got.snapshot, want.2);
                prop_assert_eq!(&got.output_arg, &want.3);
            }
        },
    )
    .check();
}

/// A generated version file: the expected value and its JSON shape.
type VersionCase = (VersionFile, Value);

fn toml_version_case() -> Gen<VersionCase> {
    gens::tuple((
        word(),
        word(),
        word(),
        gens::option(word()),
        gens::option(word()),
    ))
    .map(|(path, section, key, prefix, suffix)| {
        let file = VersionFile {
            path: path.clone(),
            format: VersionFormat::Toml,
            section: Some(section.clone()),
            key: Some(key.clone()),
            prefix: prefix.clone(),
            suffix: suffix.clone(),
        };
        let mut value = json!({ "path": path, "format": "toml", "section": section, "key": key });
        if let Some(prefix) = &prefix {
            value["prefix"] = json!(prefix);
        }
        if let Some(suffix) = &suffix {
            value["suffix"] = json!(suffix);
        }
        (file, value)
    })
}

fn json_version_case() -> Gen<VersionCase> {
    gens::tuple((
        word(),
        word(),
        gens::option(word()),
        gens::option(word()),
        gens::option(word()),
    ))
    .map(|(path, key, section, prefix, suffix)| {
        let file = VersionFile {
            path: path.clone(),
            format: VersionFormat::Json,
            section: section.clone(),
            key: Some(key.clone()),
            prefix: prefix.clone(),
            suffix: suffix.clone(),
        };
        let mut value = json!({ "path": path, "format": "json", "key": key });
        if let Some(section) = &section {
            value["section"] = json!(section);
        }
        if let Some(prefix) = &prefix {
            value["prefix"] = json!(prefix);
        }
        if let Some(suffix) = &suffix {
            value["suffix"] = json!(suffix);
        }
        (file, value)
    })
}

fn line_version_case() -> Gen<VersionCase> {
    gens::tuple((
        word(),
        word(),
        word(),
        gens::option(word()),
        gens::option(word()),
    ))
    .map(|(path, prefix, suffix, section, key)| {
        let file = VersionFile {
            path: path.clone(),
            format: VersionFormat::Line,
            section: section.clone(),
            key: key.clone(),
            prefix: Some(prefix.clone()),
            suffix: Some(suffix.clone()),
        };
        let mut value =
            json!({ "path": path, "format": "line", "prefix": prefix, "suffix": suffix });
        if let Some(section) = &section {
            value["section"] = json!(section);
        }
        if let Some(key) = &key {
            value["key"] = json!(key);
        }
        (file, value)
    })
}

fn version_case() -> Gen<VersionCase> {
    gens::one_of([
        toml_version_case(),
        json_version_case(),
        line_version_case(),
    ])
}

/// A generated release block as drawn.
type ReleaseDraw = (
    Option<String>,
    Option<String>,
    Option<String>,
    Vec<(String, Step)>,
    Option<VersionCase>,
);

fn release_case() -> Gen<ReleaseDraw> {
    gens::tuple((
        gens::option(word()),
        gens::option(word()),
        gens::option(word()),
        gens::vec(
            gens::tuple((
                word(),
                gens::constant_from([Step::None, Step::Patch, Step::Minor, Step::Major]),
            )),
            0..=2,
        ),
        gens::option(version_case()),
    ))
}

/// The top-level options parse back: name, baseline, per-tier floors and
/// the whole release block in every version-file format.  A negative floor
/// is rejected at its `tiers.<tier>.floor` path; zero and positive floors
/// parse back.
#[tear_pbt::test]
fn every_tier_and_release_option_parses_back() {
    property(
        (
            gens::option(word()),
            gens::option(word()),
            gens::option(gens::option(gens::i64_range(-3..=9))),
            gens::option(gens::option(gens::i64_range(-3..=9))),
            gens::option(release_case()),
        ),
        |cx, (name, baseline, fast_floor, slow_floor, release)| {
            cx.collect(if release.is_some() {
                "release set"
            } else {
                "release absent"
            });
            let mut root = json!({});
            if let Some(name) = &name {
                root["name"] = json!(name);
            }
            if let Some(baseline) = &baseline {
                root["baseline"] = json!(baseline);
            }
            let mut tiers = serde_json::Map::new();
            if let Some(floor) = fast_floor {
                tiers.insert(
                    "fast".to_string(),
                    match floor {
                        Some(floor) => json!({ "floor": floor }),
                        None => json!({}),
                    },
                );
            }
            if let Some(floor) = slow_floor {
                tiers.insert(
                    "slow".to_string(),
                    match floor {
                        Some(floor) => json!({ "floor": floor }),
                        None => json!({}),
                    },
                );
            }
            if !tiers.is_empty() {
                root["tiers"] = Value::Object(tiers);
            }

            let mut expected_steps: BTreeMap<String, String> = BTreeMap::new();
            let mut expected_version: Option<VersionFile> = None;
            if let Some((changelog, changelog_from, tag_prefix, steps, version)) = &release {
                let mut block = json!({});
                if let Some(changelog) = changelog {
                    block["changelog"] = json!(changelog);
                }
                if let Some(changelog_from) = changelog_from {
                    block["changelogFrom"] = json!(changelog_from);
                }
                if let Some(tag_prefix) = tag_prefix {
                    block["tagPrefix"] = json!(tag_prefix);
                }
                let mut step_map = serde_json::Map::new();
                for (index, (kind, step)) in steps.iter().enumerate() {
                    let kind = format!("k{index}-{kind}");
                    step_map.insert(kind.clone(), json!(step.as_str()));
                    expected_steps.insert(kind, step.as_str().to_string());
                }
                block["steps"] = Value::Object(step_map);
                if let Some((file, value)) = version {
                    block["version"] = value.clone();
                    expected_version = Some(file.clone());
                }
                root["release"] = block;
            }

            let negative_floor = [
                ("tiers.fast.floor", fast_floor.flatten()),
                ("tiers.slow.floor", slow_floor.flatten()),
            ]
            .into_iter()
            .find_map(|(path, floor)| (floor.is_some_and(|floor| floor < 0)).then_some(path));
            if let Some(path) = negative_floor {
                cx.collect("negative floor");
                match parse_config_str(&root.to_string()) {
                    Ok(_) => prop_assert!(false, "a negative tier floor must be rejected"),
                    Err(error) => prop_assert_eq!(error.path, path),
                }
                return;
            }

            let config = parse_config_str(&root.to_string()).expect("generated options parse");
            prop_assert_eq!(&config.name, &name);
            prop_assert_eq!(&config.baseline, &baseline);
            prop_assert_eq!(config.tiers.contains_key(&Tier::Fast), fast_floor.is_some());
            prop_assert_eq!(config.tiers.contains_key(&Tier::Slow), slow_floor.is_some());
            prop_assert_eq!(
                config.tiers.get(&Tier::Fast).and_then(|s| s.floor),
                fast_floor.flatten()
            );
            prop_assert_eq!(
                config.tiers.get(&Tier::Slow).and_then(|s| s.floor),
                slow_floor.flatten()
            );

            if release.is_none() {
                prop_assert!(config.release.is_none());
                return;
            }
            let (changelog, changelog_from, tag_prefix, _, _) = release.as_ref().expect("checked");
            let parsed = config.release.as_ref().expect("the release parses");
            prop_assert_eq!(&parsed.changelog, changelog);
            prop_assert_eq!(&parsed.changelog_from, changelog_from);
            prop_assert_eq!(&parsed.tag_prefix, tag_prefix);
            prop_assert_eq!(&parsed.steps, &expected_steps);
            match (&parsed.version, &expected_version) {
                (Some(got), Some(want)) => {
                    prop_assert_eq!(got.path, want.path);
                    prop_assert_eq!(got.format, want.format);
                    prop_assert_eq!(&got.section, &want.section);
                    prop_assert_eq!(&got.key, &want.key);
                    prop_assert_eq!(&got.prefix, &want.prefix);
                    prop_assert_eq!(&got.suffix, &want.suffix);
                }
                (None, None) => {}
                _ => prop_assert!(false, "version file presence differs"),
            }
        },
    )
    .check();
}

/// A generated scope as drawn: id, description, and exactly one selector.
type ScopeDraw = (String, String, (Option<String>, Vec<String>));

fn scope_draw() -> Gen<ScopeDraw> {
    gens::tuple((
        word(),
        word(),
        gens::one_of([
            word().map(|file| (Some(format!("{file}.rs")), Vec::new())),
            gens::vec(word(), 1..=2).map(|files| (None, files)),
        ]),
    ))
}

/// The remaining rule options parse back: `exclude`, `files`,
/// `description` and named scopes (which require an aggregate).
#[tear_pbt::test]
fn every_rule_option_parses_back() {
    property(
        (
            gens::vec(word(), 0..=2),
            gens::vec(word(), 0..=2),
            gens::option(word()),
            gens::vec(scope_draw(), 0..=2),
            word(),
            word(),
            word(),
        ),
        |cx, (exclude, files, description, scopes, class, incident, unit)| {
            cx.collect(if scopes.is_empty() {
                "no scopes"
            } else {
                "scopes"
            });
            let mut scope_json = Vec::new();
            let mut expected_scopes = Vec::new();
            for (index, (id, description, (file, scope_files))) in scopes.iter().enumerate() {
                let id = format!("s{index}-{id}");
                let file = file.as_ref().map(|file| format!("f{index}-{file}"));
                let mut entry = json!({ "id": id, "description": description });
                if let Some(file) = &file {
                    entry["file"] = json!(file);
                } else {
                    entry["files"] = json!(scope_files);
                }
                scope_json.push(entry);
                expected_scopes.push((id, description.clone(), file.clone(), scope_files.clone()));
            }

            let mut rule = json!({
                "class": class,
                "incident": incident,
                "unit": unit,
                "direction": "ceiling",
                "tier": "fast",
                "count": { "command": ["true"] },
                "aggregate": "count",
                "exclude": exclude,
                "files": files,
                "scopes": scope_json,
            });
            if let Some(description) = &description {
                rule["description"] = json!(description);
            }
            let text = json!({ "rules": { "r": rule } }).to_string();
            let config = parse_config_str(&text).expect("a generated rule parses");
            let parsed = &config.rules["r"];
            prop_assert_eq!(parsed.class, class);
            prop_assert_eq!(parsed.incident, incident);
            prop_assert_eq!(parsed.unit, unit);
            prop_assert_eq!(&parsed.exclude, &exclude);
            prop_assert_eq!(&parsed.files, &files);
            prop_assert_eq!(&parsed.description, &description);
            prop_assert_eq!(parsed.scopes.len(), expected_scopes.len());
            for (got, want) in parsed.scopes.iter().zip(&expected_scopes) {
                prop_assert_eq!(got.id, want.0);
                prop_assert_eq!(got.description, want.1);
                prop_assert_eq!(&got.file, &want.2);
                prop_assert_eq!(&got.files, &want.3);
            }
        },
    )
    .check();
}

/// Arbitrary text never panics the parser: it is accepted (with the
/// parser's own invariants intact) or rejected with an error.
#[tear_pbt::test]
fn arbitrary_text_never_panics_the_parser() {
    let alphabet = gens::one_of([
        gens::constant('{'),
        gens::constant('}'),
        gens::constant('['),
        gens::constant(']'),
        gens::constant('"'),
        gens::constant(':'),
        gens::constant(','),
        gens::constant('a'),
        gens::constant('1'),
        gens::constant('-'),
        gens::constant('_'),
        gens::constant(' '),
        gens::constant('\n'),
    ]);
    property(
        gens::string_of(alphabet, 0..=48),
        |cx, text| match parse_config_str(&text) {
            Ok(config) => {
                cx.collect("parsed");
                for rule in config.rules.values() {
                    prop_assert!(!rule.class.trim().is_empty());
                    prop_assert!(!rule.incident.trim().is_empty());
                    prop_assert!(!rule.unit.trim().is_empty());
                }
            }
            Err(_) => cx.collect("rejected"),
        },
    )
    .check();
}

/// The rule ids the `agent-rules` preset ships.
const PRESET_RULE_IDS: [&str; 7] = [
    "rule-file-name",
    "rule-file-present",
    "rule-file-max-lines",
    "source-file-max-lines",
    "plan-status-line",
    "gates-untouched",
    "unverified-commits",
];

/// The preset merges under the object's own fields: a rule the object
/// redefines wins wholesale, the preset's other rules and its name stand,
/// and an unknown preset name is an error.
#[tear_pbt::test]
fn preset_and_merge_semantics_parse_back() {
    property(
        (
            gens::constant_from(PRESET_RULE_IDS),
            word(),
            word(),
            word(),
            gens::constant_from([Direction::Ceiling, Direction::Floor]),
            gens::option(gens::constant_from([Tier::Fast, Tier::Slow])),
            word(),
        ),
        |cx, (override_id, class, incident, unit, direction, tier, unknown)| {
            cx.collect(override_id);
            let mut rule = json!({
                "class": class,
                "incident": incident,
                "unit": unit,
                "direction": direction.as_str(),
                "count": { "command": ["true"] },
            });
            if let Some(tier) = tier {
                rule["tier"] = json!(tier.as_str());
            }
            let text = json!([
                { "preset": "agent-rules" },
                { "rules": { override_id: rule } },
            ])
            .to_string();
            let config = parse_config_str(&text).expect("the preset merge parses");
            for id in PRESET_RULE_IDS {
                cx.collect("preset rule present");
                prop_assert!(config.rules.contains_key(id), "preset rule {id} is missing");
            }
            prop_assert_eq!(config.name.as_deref(), Some("agent-rules (preset)"));
            let overridden = &config.rules[override_id];
            prop_assert_eq!(overridden.class, class);
            prop_assert_eq!(overridden.incident, incident);
            prop_assert_eq!(overridden.unit, unit);
            prop_assert_eq!(overridden.direction, direction);
            prop_assert_eq!(overridden.tier, tier.unwrap_or(Tier::Fast));
            // A preset rule the object did not touch keeps its direction:
            // `rule-file-present` is the preset's only floor.
            if override_id != "rule-file-present" {
                prop_assert_eq!(
                    config.rules["rule-file-present"].direction,
                    Direction::Floor
                );
            }

            let unknown = format!("nope-{unknown}");
            let text = json!([{ "preset": unknown }]).to_string();
            prop_assert!(parse_config_str(&text).is_err());
        },
    )
    .check();
}

/// Every baseline mode parses back as itself; an absent mode is `auto`.
/// An unknown mode is rejected at the rule's `baseline` path.
#[tear_pbt::test]
fn every_baseline_mode_parses_back() {
    property(
        (
            gens::option(gens::constant_from([
                BaselineMode::Auto,
                BaselineMode::Fixed,
            ])),
            word(),
            word(),
            word(),
            word(),
        ),
        |cx, (mode, class, incident, unit, unknown)| {
            cx.collect(mode.map_or("mode default", BaselineMode::as_str));
            let mut rule = json!({
                "class": class,
                "incident": incident,
                "unit": unit,
                "direction": "ceiling",
                "count": { "command": ["true"] },
            });
            if let Some(mode) = mode {
                rule["baseline"] = json!(mode.as_str());
            }
            let text = json!({ "rules": { "r": rule } }).to_string();
            let config = parse_config_str(&text).expect("a generated rule parses");
            prop_assert_eq!(
                config.rules["r"].baseline_mode,
                mode.unwrap_or(BaselineMode::Auto)
            );
            prop_assert_eq!(config.rules["r"].class, class);
            prop_assert_eq!(config.rules["r"].incident, incident);
            prop_assert_eq!(config.rules["r"].unit, unit);

            let rule = json!({
                "class": class,
                "incident": incident,
                "unit": unit,
                "direction": "ceiling",
                "baseline": format!("nope-{unknown}"),
                "count": { "command": ["true"] },
            });
            let text = json!({ "rules": { "r": rule } }).to_string();
            match parse_config_str(&text) {
                Ok(_) => prop_assert!(false, "an unknown baseline mode must be rejected"),
                Err(error) => prop_assert_eq!(error.path, "rules.r.baseline"),
            }
        },
    )
    .check();
}

/// A serialized config parses back: every counter form round-trips through
/// `Serialize` and the real parser, so the `--debug` resolved config of
/// any rule — issues counters included — can be read back as a config.
#[tear_pbt::test]
fn every_counter_serializes_back_through_the_parser() {
    property(
        (counter_case(), word(), word(), word()),
        |cx, ((counter, _json, tier, aggregate), class, incident, unit)| {
            cx.collect(match &counter {
                Counter::Command { .. } => "command",
                Counter::File { .. } => "file",
                Counter::Registry { .. } => "registry",
                Counter::Issues { .. } => "issues",
                Counter::FileMetrics { .. } => "file_metrics",
                Counter::AgentRule { .. } => "agent_rule",
            });
            let rule = Rule {
                id: "r".to_string(),
                class,
                incident,
                unit,
                direction: Direction::Ceiling,
                baseline_mode: BaselineMode::Auto,
                tier,
                count: counter.clone(),
                exclude: Vec::new(),
                files: Vec::new(),
                description: None,
                aggregate,
                scopes: Vec::new(),
                exclude_globs: Vec::new(),
                file_globs: Vec::new(),
            };
            let config = Config {
                name: None,
                tiers: BTreeMap::new(),
                generated: Vec::new(),
                verify: Vec::new(),
                rules: BTreeMap::from([("r".to_string(), rule)]),
                baseline: None,
                release: None,
            };
            let text = serde_json::to_string(&config).expect("a config serializes");
            let parsed = parse_config_str(&text).expect("the serialized config parses back");
            prop_assert_eq!(&parsed.rules["r"].count, &counter);
            prop_assert_eq!(parsed.rules["r"].aggregate, aggregate);
        },
    )
    .check();
}
