//! Tests of the lane centre derivation and its export on hand-built models
//! (no game data).

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;

use roadpilot_map::export::ExportMetadata;
use roadpilot_map::map_package::{LaneCentreRecord, LanesRecord, MapPackage, Quality, Side};
use roadpilot_map::model::{
    Lane, LaneConfig, LaneId, LaneNetwork, LaneType, NavigationGraph, Node, NodeId, NodeLink,
    OffsetsState, PREFAB_LANE_SLOTS, Position, PrefabCurve, PrefabCurveShape, PrefabDefinition,
    PrefabDefinitionNode, PrefabId, PrefabInstance, PrefabNetwork, PrefabResolution, Road, RoadId,
    RoadLanes, RoadNetwork, RoadSide, Rotation, TrafficSide, TrafficSideIssue, TrafficSideState,
};
use roadpilot_map::{
    Game, InstallationModel, LaneCentreIssue, LanePositions, LookCentres, PackageOptions,
    TemplateLook, TemplateSection, derive_lane_centres, template_centres, write_package,
};

const LOOK: &str = "road.test";

// ---- World builder ----

/// One road ending (or starting) at a two-node prefab.
#[derive(Clone)]
struct Arm {
    /// Lane positions right of the stored direction, by lane index.
    left: Vec<f64>,
    right: Vec<f64>,
    model: String,
    /// Direction of the road, radians counterclockwise from north.
    heading: f64,
    /// Rotation of the descriptor frame against the world.
    frame: f64,
    road_ends_at_prefab: bool,
    origin: u8,
    traffic: TrafficSideState,
}

fn arm(left: &[f64], right: &[f64]) -> Arm {
    Arm {
        left: left.to_vec(),
        right: right.to_vec(),
        model: "prefab.a".to_owned(),
        heading: 0.0,
        frame: 0.0,
        road_ends_at_prefab: true,
        origin: 0,
        traffic: TrafficSideState::Known(TrafficSide::Right),
    }
}

/// Five arms over two prefab models with different headings, descriptor
/// frames, road directions and origins.
fn arms(left: &[f64], right: &[f64]) -> Vec<Arm> {
    (0..5u32)
        .map(|i| Arm {
            model: format!("prefab.{}", i % 2),
            heading: f64::from(i) * 0.7,
            frame: f64::from(i % 2) * 2.1,
            road_ends_at_prefab: i % 2 == 0,
            origin: u8::from(i % 2 == 1),
            ..arm(left, right)
        })
        .collect()
}

fn fixed(v: f64) -> i32 {
    (v * 256.0).round() as i32
}

fn world(arms: &[Arm]) -> InstallationModel {
    let (mut nodes, mut roads, mut lanes, mut instances) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut definitions: BTreeMap<String, PrefabDefinition> = BTreeMap::new();
    for (i, a) in arms.iter().enumerate() {
        let id = (i as u64 + 1) * 100;
        let (road_id, near, far, other, prefab) = (id, id + 1, id + 2, id + 3, id + 4);
        let direction = [-a.heading.sin(), -a.heading.cos()];
        let right = [-direction[1], direction[0]];
        // The road node at the prefab, the road's other node, and the second
        // prefab node 20 units beyond the first.
        let at = [fixed(i as f64 * 500.0), fixed(1000.0)];
        let at_world = [f64::from(at[0]) / 256.0, f64::from(at[1]) / 256.0];
        let sign = if a.road_ends_at_prefab { 1.0 } else { -1.0 };
        let shifted = |along: f64| {
            [
                fixed(at_world[0] + sign * along * direction[0]),
                0,
                fixed(at_world[1] + sign * along * direction[1]),
            ]
        };
        let rotation = Rotation {
            w: (a.heading / 2.0).cos() as f32,
            x: 0.0,
            y: (a.heading / 2.0).sin() as f32,
            z: 0.0,
        };
        let node = |id, position, backward, forward| Node {
            id: NodeId(id),
            position: Position { fixed: position },
            rotation,
            backward,
            forward,
        };
        let road_link = NodeLink::Road(RoadId(road_id));
        let prefab_link = NodeLink::Item(prefab);
        let near_position = [at[0], 0, at[1]];
        let (start, end) = if a.road_ends_at_prefab {
            nodes.push(node(far, shifted(-100.0), NodeLink::None, road_link));
            nodes.push(node(near, near_position, road_link, prefab_link));
            (far, near)
        } else {
            nodes.push(node(near, near_position, prefab_link, road_link));
            nodes.push(node(far, shifted(-100.0), road_link, NodeLink::None));
            (near, far)
        };
        let other_position = shifted(20.0);
        nodes.push(node(other, other_position, NodeLink::None, prefab_link));
        roads.push(Road {
            id: RoadId(road_id),
            start_node: NodeId(start),
            end_node: NodeId(end),
            look_token: 0,
            stored_length: 100.0,
        });
        let lane = |side, index: usize| Lane {
            id: LaneId {
                road: RoadId(road_id),
                side,
                index: index as u16,
            },
            lane_type: LaneType::Known("traffic_lane.a".to_owned()),
            offset: None,
            width: None,
        };
        lanes.push(RoadLanes {
            road: RoadId(road_id),
            look: LOOK.to_owned(),
            traffic_side: a.traffic,
            config: LaneConfig::Resolved(
                (0..a.left.len())
                    .map(|k| lane(RoadSide::Left, k))
                    .chain((0..a.right.len()).map(|k| lane(RoadSide::Right, k)))
                    .collect(),
            ),
            offsets_left: OffsetsState::NotStored,
            offsets_right: OffsetsState::NotStored,
            stored_size_left: None,
            stored_size_right: None,
        });

        // The descriptor: world coordinates turned by `-frame` around `at`.
        let local = |p: [f64; 2]| {
            let (x, z) = (p[0] - at_world[0], p[1] - at_world[1]);
            let (c, s) = (a.frame.cos(), a.frame.sin());
            [(c * x + s * z) as f32, 0.0, (-s * x + c * z) as f32]
        };
        let mut curves = Vec::new();
        let mut inputs = [None; PREFAB_LANE_SLOTS];
        let mut outputs = [None; PREFAB_LANE_SLOTS];
        let (inbound, outbound) = if a.road_ends_at_prefab {
            (&a.right, &a.left)
        } else {
            (&a.left, &a.right)
        };
        for (slots, offsets, is_input) in [
            (&mut inputs, inbound, true),
            (&mut outputs, outbound, false),
        ] {
            // Slots in reverse order: the derivation must not rely on it.
            for (slot, offset) in offsets.iter().rev().enumerate() {
                let end = local([
                    at_world[0] + offset * right[0],
                    at_world[1] + offset * right[1],
                ]);
                slots[slot] = Some(curves.len() as u16);
                curves.push(PrefabCurve {
                    shape: PrefabCurveShape {
                        start: if is_input { end } else { [0.0; 3] },
                        end: if is_input { [0.0; 3] } else { end },
                        start_rotation: [1.0, 0.0, 0.0, 0.0],
                        end_rotation: [1.0, 0.0, 0.0, 0.0],
                        length: 20.0,
                    },
                    next: Vec::new(),
                    prev: Vec::new(),
                    traffic_rule: None,
                });
            }
        }
        let other_world = [
            f64::from(other_position[0]) / 256.0,
            f64::from(other_position[2]) / 256.0,
        ];
        let mut def_nodes = vec![
            PrefabDefinitionNode {
                position: local(at_world),
                input_slots: inputs,
                output_slots: outputs,
            },
            PrefabDefinitionNode {
                position: local(other_world),
                input_slots: [None; PREFAB_LANE_SLOTS],
                output_slots: [None; PREFAB_LANE_SLOTS],
            },
        ];
        // Instance node i is definition node (i + origin) % 2.
        if a.origin == 1 {
            def_nodes.reverse();
        }
        // Positions differ per arm, so each arm has its own definition.
        let model = format!("{}.{i}", a.model);
        definitions.insert(
            model.clone(),
            PrefabDefinition {
                model: model.clone(),
                nodes: def_nodes,
                curves,
                semaphores: Vec::new(),
            },
        );
        instances.push(PrefabInstance {
            id: PrefabId(prefab),
            model,
            nodes: vec![NodeId(near), NodeId(other)],
            origin: a.origin,
            resolution: PrefabResolution::Resolved,
        });
    }
    let network = RoadNetwork::new(nodes, roads).expect("roads");
    let lanes = LaneNetwork::new(&network, lanes).expect("lanes");
    let prefabs =
        PrefabNetwork::new(&network, definitions.into_values(), instances).expect("prefabs");
    let graph = NavigationGraph::build(&network, &lanes, &prefabs).expect("graph");
    InstallationModel {
        template_lanes: BTreeMap::new(),
        game: Game::Ats,
        network,
        lanes,
        prefabs,
        graph,
        archives: vec!["base_map.scs".to_owned()],
        skipped_archives: 0,
    }
}

fn derive(model: &InstallationModel) -> Result<LookCentres, LaneCentreIssue> {
    let all = derive_lane_centres(
        &model.network,
        &model.lanes,
        &model.prefabs,
        &model.template_lanes,
    );
    assert_eq!(all.len(), 1, "{all:?}");
    all.into_values().next().expect("one look")
}

fn positions(left: &[f64], right: &[f64]) -> LanePositions {
    LanePositions {
        left: left.to_vec(),
        right: right.to_vec(),
    }
}

// ---- Prefab derivation ----

#[test]
fn derives_both_sides_with_the_sign_and_order_of_the_road() {
    let model = world(&arms(&[-7.75, -12.25], &[7.75, 12.25]));
    let got = derive(&model).expect("accepted");
    assert_eq!(got.positions, positions(&[-7.75, -12.25], &[7.75, 12.25]));
    assert_eq!(got.arms, 5);
    assert!(!got.template_checked);
}

#[test]
fn derives_one_way_looks_that_are_not_centred_on_the_node_curve() {
    for right in [&[-2.25, 2.25][..], &[-6.75, -2.25, 2.25][..], &[-2.25][..]] {
        let got = derive(&world(&arms(&[], right))).expect("accepted");
        assert_eq!(got.positions, positions(&[], right));
    }
}

#[test]
fn keeps_every_spacing_without_assuming_a_width() {
    for (left, right) in [
        (vec![-2.0, -6.0], vec![2.0, 6.0]),
        (vec![-2.25, -6.75], vec![2.25, 6.75]),
        (vec![-3.0, -9.0], vec![3.0, 9.0]),
    ] {
        let got = derive(&world(&arms(&left, &right))).expect("accepted");
        assert_eq!(got.positions, positions(&left, &right));
    }
}

#[test]
fn too_few_arms_give_no_centres() {
    let mut few = arms(&[], &[2.25]);
    few.pop();
    assert_eq!(derive(&world(&few)), Err(LaneCentreIssue::TooFewArms));
}

#[test]
fn conflicting_arms_give_no_centres() {
    let mut mixed = arms(&[], &[2.25]);
    mixed[4].right = vec![2.0];
    assert_eq!(
        derive(&world(&mixed)),
        Err(LaneCentreIssue::ConflictingArms)
    );
    // One stray arm in twenty is within the agreement limit.
    let mut mostly: Vec<Arm> = (0..4).flat_map(|_| arms(&[], &[2.25])).collect();
    mostly[7].right = vec![2.0];
    let got = derive(&world(&mostly)).expect("95 % agree");
    assert_eq!(got.positions, positions(&[], &[2.25]));
    mostly[8].right = vec![2.0];
    assert_eq!(
        derive(&world(&mostly)),
        Err(LaneCentreIssue::ConflictingArms)
    );
}

#[test]
fn one_prefab_model_is_not_enough_without_the_template() {
    // Arms of one model repeat one descriptor.
    let shared = five_of_one_model();
    assert_eq!(derive(&shared), Err(LaneCentreIssue::SinglePrefabModel));
    let mut checked = shared;
    checked
        .template_lanes
        .insert(LOOK.to_owned(), positions(&[], &[2.25]));
    let got = derive(&checked).expect("template confirms");
    assert!(got.template_checked);
}

/// Five identical placements that all use one descriptor.
fn five_of_one_model() -> InstallationModel {
    let same: Vec<Arm> = (0..5).map(|_| arm(&[], &[2.25])).collect();
    let mut world = world(&same);
    let definition = world
        .prefabs
        .definitions()
        .next()
        .expect("definition")
        .clone();
    let instances: Vec<PrefabInstance> = world
        .prefabs
        .instances()
        .map(|i| PrefabInstance {
            model: definition.model.clone(),
            ..i.clone()
        })
        .collect();
    world.prefabs = PrefabNetwork::new(&world.network, [definition], instances).expect("prefabs");
    world
}

#[test]
fn a_disagreeing_template_removes_the_look() {
    let mut model = world(&arms(&[], &[-2.25, 2.25]));
    model
        .template_lanes
        .insert(LOOK.to_owned(), positions(&[], &[-2.0, 2.0]));
    assert_eq!(derive(&model), Err(LaneCentreIssue::TemplateDisagrees));
}

#[test]
fn roads_without_a_traffic_side_give_no_evidence() {
    let unknown: Vec<Arm> = arms(&[], &[2.25])
        .into_iter()
        .map(|a| Arm {
            traffic: TrafficSideState::Unknown(TrafficSideIssue::NoCountry),
            ..a
        })
        .collect();
    let model = world(&unknown);
    let all = derive_lane_centres(
        &model.network,
        &model.lanes,
        &model.prefabs,
        &model.template_lanes,
    );
    assert!(all.is_empty(), "{all:?}");
}

// ---- Template derivation ----

fn section(min: f64, max: f64, markings: &[f64]) -> TemplateSection {
    TemplateSection {
        surface_min: min,
        surface_max: max,
        markings: markings.to_vec(),
    }
}

fn one_sided(lanes: usize) -> TemplateLook {
    TemplateLook {
        lanes_right: lanes,
        shoulder_left: Some(1.0),
        shoulder_right: Some(3.5),
        template_right: Some("t".to_owned()),
        ..TemplateLook::default()
    }
}

#[test]
fn reads_one_way_templates() {
    let two = section(-5.5, 8.0, &[-4.5, 0.0, 4.5]);
    assert_eq!(
        template_centres(&one_sided(2), |_| Some(two.clone())),
        Some(positions(&[], &[-2.25, 2.25]))
    );
    let three = section(-10.0, 8.0, &[-9.0, -4.5, 0.0, 4.5]);
    assert_eq!(
        template_centres(&one_sided(3), |_| Some(three.clone())),
        Some(positions(&[], &[-6.75, -2.25, 2.25]))
    );
}

#[test]
fn reads_half_templates_from_the_road_offset_outwards() {
    for (lanes, max, expected) in [
        (2, 12.5, &[7.75, 12.25][..]),
        (3, 17.0, &[7.75, 12.25, 16.75][..]),
    ] {
        let markings: Vec<f64> = (0..=lanes).map(|i| i as f64 * 4.5).collect();
        let half = section(-1.0, max, &markings);
        let look = TemplateLook {
            lanes_left: lanes,
            lanes_right: lanes,
            road_offset: 5.5,
            shoulder_left: Some(3.5),
            shoulder_right: Some(3.5),
            template_left: Some("t".to_owned()),
            template_right: Some("t".to_owned()),
            repeats: false,
        };
        let got = template_centres(&look, |_| Some(half.clone())).expect("interpreted");
        assert_eq!(got.right, expected);
        assert_eq!(got.left, expected.iter().map(|v| -v).collect::<Vec<_>>());
    }
}

#[test]
fn reads_two_way_templates_in_one_piece() {
    let road = section(-7.0, 7.0, &[-4.0, 0.0, 4.0]);
    let look = TemplateLook {
        lanes_left: 1,
        lanes_right: 1,
        shoulder_left: Some(3.0),
        shoulder_right: Some(3.0),
        template_right: Some("t".to_owned()),
        ..TemplateLook::default()
    };
    assert_eq!(
        template_centres(&look, |_| Some(road.clone())),
        Some(positions(&[-2.0], &[2.0]))
    );
}

#[test]
fn does_not_interpret_templates_it_cannot_understand() {
    let good = section(-5.5, 8.0, &[-4.5, 0.0, 4.5]);
    let read =
        |look: TemplateLook, s: &TemplateSection| template_centres(&look, |_| Some(s.clone()));
    // No template data at all.
    assert_eq!(template_centres(&one_sided(2), |_| None), None);
    // A boundary without a marking.
    let unmarked = section(-5.5, 8.0, &[-4.5, 4.5]);
    assert_eq!(read(one_sided(2), &unmarked), None);
    for look in [
        TemplateLook {
            shoulder_left: None,
            ..one_sided(2)
        },
        TemplateLook {
            repeats: true,
            ..one_sided(2)
        },
        TemplateLook {
            road_offset: 1.0,
            ..one_sided(2)
        },
        one_sided(0),
        // Nine lanes would be 1 unit wide.
        one_sided(9),
    ] {
        assert_eq!(read(look, &good), None);
    }
}

// ---- Export ----

fn write(model: &InstallationModel, name: &str) -> (PathBuf, roadpilot_map::PackageStats) {
    let root = std::env::temp_dir().join(format!(
        "roadpilot-map-lane-centres-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("temp dir");
    let meta = ExportMetadata {
        game: model.game,
        map: None,
        game_version: None,
        archives: None,
    };
    let stats = write_package(
        &root.join("pkg"),
        None,
        model,
        &meta,
        PackageOptions::default(),
    )
    .expect("package");
    (root, stats)
}

fn lane_values(root: &std::path::Path) -> Vec<(Side, u16, Quality, Option<LaneCentreRecord>)> {
    let package = MapPackage::open(&root.join("pkg")).expect("opens");
    match &package.data().roads[0].lanes {
        LanesRecord::Resolved(lanes) => lanes
            .iter()
            .map(|l| (l.side, l.index, l.geometry, l.center))
            .collect(),
        LanesRecord::Unresolved(r) => panic!("{r}"),
    }
}

#[test]
fn the_package_carries_centres_as_estimates() {
    let model = world(&arms(&[-2.0], &[2.0]));
    let (root, stats) = write(&model, "export");
    assert_eq!(stats.lanes_with_center, 10);
    assert_eq!(stats.looks_with_center, 1);
    assert!(stats.looks_rejected.is_empty());
    let centre = |offset| {
        Some(LaneCentreRecord {
            offset,
            template_checked: false,
        })
    };
    assert_eq!(
        lane_values(&root),
        [
            (Side::Left, 0, Quality::Estimated, centre(-2.0)),
            (Side::Right, 0, Quality::Estimated, centre(2.0)),
        ]
    );
    let package = MapPackage::open(&root.join("pkg")).expect("opens");
    let manifest = package.manifest();
    assert_eq!(manifest.lane_position, Quality::Estimated);
    assert_eq!((manifest.schema_minor, manifest.content_revision), (2, 3));
    let has = |code: &str| manifest.limitations.iter().any(|c| c == code);
    assert!(has("lane_positions_are_estimated_and_incomplete"));
    assert!(!has("lane_positions_are_unavailable"));
    assert!(has("lane_widths_are_not_stored"));
    let geometry = fs::read_to_string(root.join("pkg/geometry.jsonl")).expect("geometry");
    assert!(geometry.contains(
        "\"width\":null,\"geometry\":\"estimated\",\"center_offset\":-2,\
         \"center_offset_template_checked\":false}"
    ));

    // A manifest that does not fit the lanes is rejected.
    let manifest_path = root.join("pkg/manifest.json");
    let text = fs::read_to_string(&manifest_path).expect("manifest");
    for wrong in ["unavailable", "confirmed"] {
        let changed = text.replace(
            "\"lane_position\":\"estimated\"",
            &format!("\"lane_position\":\"{wrong}\""),
        );
        assert_ne!(changed, text);
        fs::write(&manifest_path, changed).expect("write");
        assert!(MapPackage::open(&root.join("pkg")).is_err(), "{wrong}");
    }
    fs::write(&manifest_path, &text).expect("restore");

    // The same models give the same bytes.
    let (again, _) = write(&model, "export-again");
    for file in ["manifest.json", "geometry.jsonl", "navigation.jsonl"] {
        assert_eq!(
            fs::read(root.join("pkg").join(file)).expect("first"),
            fs::read(again.join("pkg").join(file)).expect("second"),
            "{file}"
        );
    }
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&again).expect("cleanup");
}

#[test]
fn unsupported_looks_and_ets2_stay_unavailable() {
    let mut few = arms(&[], &[2.25]);
    few.truncate(2);
    let mut ets2 = world(&arms(&[], &[2.25]));
    ets2.game = Game::Ets2;
    for (name, model) in [("few", world(&few)), ("ets2", ets2)] {
        let (root, stats) = write(&model, name);
        assert_eq!(stats.lanes_with_center, 0, "{name}");
        assert_eq!(
            lane_values(&root),
            [(Side::Right, 0, Quality::Unavailable, None)]
        );
        let package = MapPackage::open(&root.join("pkg")).expect("opens");
        assert_eq!(package.manifest().lane_position, Quality::Unavailable);
        let geometry = fs::read_to_string(root.join("pkg/geometry.jsonl")).expect("geometry");
        assert!(!geometry.contains("center_offset"), "{name}");
        fs::remove_dir_all(&root).expect("cleanup");
    }
}

#[test]
fn roads_with_a_doubtful_side_convention_get_no_centres() {
    let mut mixed = arms(&[], &[2.25]);
    mixed.push(Arm {
        traffic: TrafficSideState::Unknown(TrafficSideIssue::LookConflict),
        ..arm(&[], &[2.25])
    });
    // A road without a country gets the centres of its look.
    mixed.push(Arm {
        traffic: TrafficSideState::Unknown(TrafficSideIssue::NoCountry),
        ..arm(&[], &[2.25])
    });
    let (root, stats) = write(&world(&mixed), "conflict");
    assert_eq!(stats.lanes_with_center, 6);
    let package = MapPackage::open(&root.join("pkg")).expect("opens");
    let has_centre: Vec<bool> = package
        .data()
        .roads
        .iter()
        .map(|r| match &r.lanes {
            LanesRecord::Resolved(l) => l.iter().all(|l| l.center.is_some()),
            LanesRecord::Unresolved(_) => false,
        })
        .collect();
    assert_eq!(has_centre, [true, true, true, true, true, false, true]);
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn descriptor_frames_may_be_turned_any_way() {
    for step in 0..8u32 {
        let turned: Vec<Arm> = arms(&[-2.25], &[2.25])
            .into_iter()
            .map(|a| Arm {
                frame: f64::from(step) * PI / 4.0 + 0.1,
                ..a
            })
            .collect();
        let got = derive(&world(&turned)).expect("accepted");
        assert_eq!(got.positions, positions(&[-2.25], &[2.25]), "{step}");
    }
}

#[test]
fn centres_change_no_other_lane_field() {
    let with = world(&arms(&[-2.0], &[2.0]));
    let mut without = world(&arms(&[-2.0], &[2.0]));
    without.game = Game::Ets2;
    let (a, _) = write(&with, "fields-with");
    let (b, _) = write(&without, "fields-without");
    let open = |root: &PathBuf| MapPackage::open(&root.join("pkg")).expect("opens");
    let (with, without) = (open(&a), open(&b));
    let mut roads = with.data().roads.clone();
    for road in &mut roads {
        let LanesRecord::Resolved(lanes) = &mut road.lanes else {
            panic!("lanes");
        };
        for lane in lanes {
            assert!(lane.center.take().is_some());
            lane.geometry = Quality::Unavailable;
        }
    }
    // Apart from the centre and its quality every road is the same.
    assert_eq!(roads, without.data().roads);
    let text = fs::read_to_string(a.join("pkg/geometry.jsonl")).expect("geometry");
    assert_eq!(text.matches("\"width\":null").count(), 10);
    assert_eq!(text.matches("\"width\":").count(), 10);
    fs::remove_dir_all(&a).expect("cleanup");
    fs::remove_dir_all(&b).expect("cleanup");
}

#[test]
fn a_package_of_the_previous_schema_still_opens() {
    // A package without centres is what schema 1.1 wrote, apart from the
    // version numbers. These are not part of the manifest's content id.
    let mut model = world(&arms(&[], &[2.25]));
    model.game = Game::Ets2;
    let (root, _) = write(&model, "previous");
    let path = root.join("pkg/manifest.json");
    let manifest = fs::read_to_string(&path).expect("manifest");
    let old = manifest
        .replace("\"minor\":2", "\"minor\":1")
        .replace("\"content_revision\":3", "\"content_revision\":2");
    assert_ne!(old, manifest);
    fs::write(&path, old).expect("write");
    let package = MapPackage::open(&root.join("pkg")).expect("opens");
    assert_eq!(package.manifest().schema_minor, 1);
    assert_eq!(package.manifest().lane_position, Quality::Unavailable);
    fs::remove_dir_all(&root).expect("cleanup");
}

/// The map crate revision RoadPilot pins: its reader predates `center_offset`.
const PINNED_READER: &str = "77e60941c00ed156c1526f891b10c443a46af0fd";

fn run(command: &mut std::process::Command) {
    let status = command.status().expect("the program starts");
    assert!(status.success(), "{command:?} failed");
}

/// Builds the reader of [`PINNED_READER`] from this repository's history in a
/// temporary folder and lets it open a package with lane centres.
#[test]
#[ignore = "needs git history, tar and a nested cargo build; run with --ignored"]
fn the_pinned_reader_opens_a_package_with_centres() {
    use std::process::Command;

    let (root, stats) = write(&world(&arms(&[-2.0], &[2.0])), "pinned-reader");
    assert!(stats.lanes_with_center > 0);
    let source = root.join("source");
    fs::create_dir_all(&source).expect("source folder");
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    run(Command::new("git")
        .current_dir(&repository)
        .args(["archive", "--format=tar", "-o"])
        .arg(source.join("old.tar"))
        .arg(PINNED_READER));
    run(Command::new("tar")
        .current_dir(&source)
        .args(["-xf", "old.tar"]));

    let reader = root.join("reader");
    fs::create_dir_all(reader.join("src")).expect("reader folder");
    fs::write(
        reader.join("Cargo.toml"),
        "[package]
name = \"pinned-reader\"
version = \"0.0.0\"
edition = \"2024\"

         [dependencies]
         roadpilot-map-package = { path = \"../source/crates/roadpilot-map-package\" }

         [workspace]
",
    )
    .expect("manifest");
    fs::write(
        reader.join("src/main.rs"),
        "fn main() {
             let dir = std::env::args_os().nth(1).expect(\"package\");
             roadpilot_map_package::MapPackage::open(std::path::Path::new(&dir)).expect(\"opens\");
         }
",
    )
    .expect("main");
    run(Command::new(env!("CARGO"))
        .current_dir(&reader)
        .env("CARGO_TARGET_DIR", reader.join("target"))
        .args(["run", "--offline", "--quiet", "--"])
        .arg(root.join("pkg")));
    fs::remove_dir_all(&root).expect("cleanup");
}
