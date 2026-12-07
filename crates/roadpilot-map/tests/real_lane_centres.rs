//! Opt-in test: derive the lane centres of a local **ATS** installation.
//!
//! Ignored by default and never run in CI. Reads the installation read-only,
//! writes nothing, and prints counts only.
//!
//! ```powershell
//! $env:ROADPILOT_MAP_GAME_DIR = "C:\Program Files (x86)\Steam\steamapps\common\American Truck Simulator"
//! cargo test --release -p roadpilot-map --test real_lane_centres -- --ignored --nocapture
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use roadpilot_map::{Game, LanePositions, derive_lane_centres, load_installation};

fn positions(left: &[f64], right: &[f64]) -> LanePositions {
    LanePositions {
        left: left.to_vec(),
        right: right.to_vec(),
    }
}

#[test]
#[ignore = "reads a local ATS installation; set ROADPILOT_MAP_GAME_DIR and run with --ignored"]
fn derives_the_lane_centres_of_the_installation() {
    let dir = std::env::var_os("ROADPILOT_MAP_GAME_DIR")
        .map(PathBuf::from)
        .expect("set ROADPILOT_MAP_GAME_DIR to an ATS installation folder");
    let model = load_installation(&dir, Game::Ats).expect("loads");
    let centres = derive_lane_centres(
        &model.network,
        &model.lanes,
        &model.prefabs,
        &model.template_lanes,
    );

    let mut roads_per_look: BTreeMap<&str, u64> = BTreeMap::new();
    for road in model.lanes.roads() {
        *roads_per_look.entry(road.look.as_str()).or_default() += 1;
    }
    let roads = |look: &str| roads_per_look.get(look).copied().unwrap_or(0);
    let total: u64 = roads_per_look.values().sum();

    let mut outcome: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut mirrored_would_disagree = 0u64;
    for ((look, _, _), result) in &centres {
        let name = match result {
            Ok(c) if c.template_checked => "accepted, template agrees".to_owned(),
            Ok(_) => "accepted, template not interpretable".to_owned(),
            Err(issue) => format!("{issue:?}"),
        };
        let entry = outcome.entry(name).or_default();
        entry.0 += 1;
        entry.1 += roads(look);
        // The other reading of template x: mirrored across the road.
        if let (Ok(c), Some(t)) = (result, model.template_lanes.get(look)) {
            let sorted = |p: &LanePositions, sign: f64| {
                let mut v: Vec<f64> = p.left.iter().chain(&p.right).map(|v| sign * v).collect();
                v.sort_by(f64::total_cmp);
                v
            };
            let differs = sorted(t, -1.0)
                .iter()
                .zip(sorted(&c.positions, 1.0))
                .any(|(a, b)| (a - b).abs() > 0.1);
            mirrored_would_disagree += u64::from(differs);
        }
    }
    println!(
        "{} road looks with prefab evidence, {} templates interpreted, {total} roads",
        centres.len(),
        model.template_lanes.len()
    );
    for (name, (looks, n)) in &outcome {
        println!("{name}: {looks} looks, {n} roads");
    }
    println!("looks a mirrored template x would contradict: {mirrored_would_disagree}");

    // The five looks of the R2 audit.
    for (look, expected) in [
        ("road.us_tmpl12", positions(&[], &[-2.25, 2.25])),
        ("road.us_tmpl13", positions(&[], &[-6.75, -2.25, 2.25])),
        ("road.us_tmpl1", positions(&[-7.75, -12.25], &[7.75, 12.25])),
        (
            "road.us_tmpl15",
            positions(&[-7.75, -12.25, -16.75], &[7.75, 12.25, 16.75]),
        ),
        ("road.us_tmpl11", positions(&[], &[-2.25])),
    ] {
        let found = centres
            .iter()
            .find(|((name, _, _), _)| name == look)
            .and_then(|(_, r)| r.as_ref().ok())
            .unwrap_or_else(|| panic!("{look} has no centres"));
        println!("{look}: {found:?}");
        assert_eq!(found.positions, expected, "{look}");
        assert!(found.template_checked, "{look}");
    }
}
