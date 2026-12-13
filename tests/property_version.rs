//! Property tests for `ratchet::version` with tear-pbt.
//!
//! The generator ranges are deliberately small (0..=9): boundaries and
//! collisions are common, and a failure shrinks to a minimal version.
//! A failing run prints a replay token; rerun that one property with
//! `PBT_REPLAY=<token> cargo test --test property_version <name>`.
//! Saved failures land in `.tear-failures/` (git-ignored).

use ratchet::version::{Step, Version, parse_tag};
use tear_pbt::prelude::*;

/// `MAJOR.MINOR.PATCH` survives a round trip through text, in both
/// spellings the release tooling uses: the bare version and the `v` tag.
#[tear_pbt::test]
fn version_display_parse_roundtrip() {
    property(
        (
            gens::u64_range(0..=9),
            gens::u64_range(0..=9),
            gens::u64_range(0..=9),
        ),
        |cx, (major, minor, patch)| {
            cx.collect(if patch == 0 {
                "patch is zero"
            } else {
                "patch is non-zero"
            });
            let text = format!("{major}.{minor}.{patch}");
            let version = Version::parse(&text).expect("a generated version parses");
            prop_assert_eq!(version.major(), major);
            prop_assert_eq!(version.minor(), minor);
            prop_assert_eq!(version.patch(), patch);
            prop_assert_eq!(version.to_string(), text);
            prop_assert_eq!(
                parse_tag(&format!("v{text}"), "v").expect("a generated tag parses"),
                version
            );
        },
    )
    .check();
}

/// A step moves exactly one part and resets the parts below it; every step
/// except `none` makes the version greater, and a step's name parses back
/// to the step.
#[tear_pbt::test]
fn version_bump_moves_one_part_and_resets_below() {
    property(
        (
            gens::u64_range(0..=9),
            gens::u64_range(0..=9),
            gens::u64_range(0..=9),
            gens::constant_from([Step::None, Step::Patch, Step::Minor, Step::Major]),
        ),
        |cx, (major, minor, patch, step)| {
            cx.collect(step.as_str());
            let version = Version::parse(&format!("{major}.{minor}.{patch}"))
                .expect("a generated version parses");
            prop_assert_eq!(
                Step::parse(step.as_str()).expect("a step name parses"),
                step
            );

            let bumped = version.bump(step);
            let (want_major, want_minor, want_patch) = match step {
                Step::None => (major, minor, patch),
                Step::Patch => (major, minor, patch + 1),
                Step::Minor => (major, minor + 1, 0),
                Step::Major => (major + 1, 0, 0),
            };
            prop_assert_eq!(bumped.major(), want_major);
            prop_assert_eq!(bumped.minor(), want_minor);
            prop_assert_eq!(bumped.patch(), want_patch);
            if step == Step::None {
                prop_assert_eq!(bumped, version);
            } else {
                prop_assert!(bumped > version);
            }
        },
    )
    .check();
}
