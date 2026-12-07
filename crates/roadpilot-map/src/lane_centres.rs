//! Estimated lane centre positions per road look.
//!
//! A lane centre is a signed lateral offset from the road's node curve,
//! **positive to the right of the stored road direction** (start to end
//! node). It is derived from two sources of the user's game data:
//!
//! 1. **Prefab lane slots** ([`derive_lane_centres`]): where a road meets a
//!    prefab, the descriptor stores where each lane starts or ends beside the
//!    road node. This is the only source of exported values.
//! 2. **Road templates** ([`template_centres`]): the outer edges of the road
//!    surface, the shoulder spaces and `road_offset` of the look, accepted
//!    only if a line marking lies on every lane boundary. This only checks
//!    source 1; a disagreement leaves the look without values.
//!
//! No lane width is assumed. A look without enough evidence gets no values.
//! The values are estimates, see `docs/formats/scs-lane-model.md`.

use std::collections::{BTreeMap, BTreeSet};

use roadpilot_map_model::{
    ArmLink, LaneDirection, LaneNetwork, PrefabInstance, PrefabNetwork, RoadNetwork, RoadSide,
};

/// Fewest road arms with a complete set of lane slots a look needs.
pub const MIN_ARMS: usize = 5;
/// Smallest share of those arms, in percent, that must agree.
pub const MIN_AGREEMENT_PERCENT: usize = 95;
/// Fewest different prefab models among the arms, unless the template
/// confirms the result: arms of one model repeat one descriptor.
pub const MIN_MODELS: usize = 2;
/// Largest difference at which two lane positions are the same, world units.
const AGREEMENT_TOLERANCE: f64 = 0.1;
/// Largest node position error of the placement of a prefab, world units.
const FIT_TOLERANCE: f64 = 0.1;
/// Largest distance of a slot end from the cross line of its road node.
const CROSS_LINE_TOLERANCE: f64 = 0.1;
/// Two lanes of one side closer than this are not two separate lanes.
const MIN_LANE_SEPARATION: f64 = 1.0;
/// Largest distance of a marking from a lane boundary.
const MARKING_TOLERANCE: f64 = 0.1;
/// Lane widths outside this range mean the template was not understood.
const TEMPLATE_WIDTHS: std::ops::RangeInclusive<f64> = 2.0..=8.0;

/// Lane centres of one road look, per side in lane index order.
///
/// Index 0 is the lane nearest the road centre, as the road look order is
/// read (documented for ETS2, inferred for ATS). On the right side positions
/// therefore ascend with the index, on the left side they descend.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LanePositions {
    pub left: Vec<f64>,
    pub right: Vec<f64>,
}

impl LanePositions {
    fn all(&self) -> impl Iterator<Item = f64> + '_ {
        self.left.iter().chain(&self.right).copied()
    }

    fn matches(&self, other: &Self, tolerance: f64) -> bool {
        self.left.len() == other.left.len()
            && self.right.len() == other.right.len()
            && self
                .all()
                .zip(other.all())
                .all(|(a, b)| (a - b).abs() <= tolerance)
    }

    /// Whether every left lane lies left of every right lane.
    fn sides_are_separate(&self) -> bool {
        let max_left = self.left.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let min_right = self.right.iter().copied().fold(f64::INFINITY, f64::min);
        max_left < min_right
    }
}

/// Why a look has no lane centres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LaneCentreIssue {
    /// Fewer than [`MIN_ARMS`] usable arms.
    TooFewArms,
    /// Fewer than [`MIN_AGREEMENT_PERCENT`] of the arms agree.
    ConflictingArms,
    /// Fewer than [`MIN_MODELS`] prefab models and no template confirmation.
    SinglePrefabModel,
    /// The template of the look gives other positions.
    TemplateDisagrees,
    /// A left lane would lie right of a right lane.
    SidesOverlap,
}

/// The result for one road look.
#[derive(Debug, Clone, PartialEq)]
pub struct LookCentres {
    pub positions: LanePositions,
    /// The template gives the same positions. `false` means that the template
    /// could not be interpreted, so the prefab slots are the only source.
    pub template_checked: bool,
    /// Arms that supported the result.
    pub arms: usize,
}

/// A look is identified by its name and its lane counts (left, right).
pub type LookKey = (String, usize, usize);

// --- Template source --------------------------------------------------------

/// The values of a `road_look` unit that place its template.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TemplateLook {
    pub lanes_left: usize,
    pub lanes_right: usize,
    pub road_offset: f64,
    pub shoulder_left: Option<f64>,
    pub shoulder_right: Option<f64>,
    pub template_left: Option<String>,
    pub template_right: Option<String>,
    /// The look has `template_repeat`, which is not interpreted.
    pub repeats: bool,
}

/// The cross-section of a template: template x across the road, positive to
/// the right of the road direction (checked against the prefab slots of the
/// local ATS installation; the mirrored reading contradicts them).
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateSection {
    /// Outer edges of the road surface meshes.
    pub surface_min: f64,
    pub surface_max: f64,
    /// Centres of the line markings of any variant.
    pub markings: Vec<f64>,
}

impl TemplateSection {
    /// Lane centres between `from` and `to`, if a marking lies on every one
    /// of the `lanes + 1` boundaries of equally wide lanes.
    fn lanes_between(&self, from: f64, to: f64, lanes: usize) -> Option<Vec<f64>> {
        let count = u32::try_from(lanes).ok()?;
        let width = (to - from) / f64::from(count);
        if !TEMPLATE_WIDTHS.contains(&width) {
            return None;
        }
        (0..=count)
            .all(|i| {
                let boundary = from + f64::from(i) * width;
                self.markings
                    .iter()
                    .any(|m| (m - boundary).abs() <= MARKING_TOLERANCE)
            })
            .then(|| {
                (0..count)
                    .map(|i| from + (f64::from(i) + 0.5) * width)
                    .collect()
            })
    }
}

/// Lane centres from the template of a look, without any prefab data.
/// `None` if the template cannot be interpreted.
///
/// A look with lanes and a template on both sides places each half from the
/// road offset outwards. Any other look is read as one cross-section between
/// the two shoulder spaces.
#[must_use]
pub fn template_centres(
    look: &TemplateLook,
    section: impl Fn(&str) -> Option<TemplateSection>,
) -> Option<LanePositions> {
    let (left, right) = (look.lanes_left, look.lanes_right);
    if look.repeats || left + right == 0 {
        return None;
    }
    if let (true, Some(l), Some(r)) = (
        left > 0 && right > 0,
        &look.template_left,
        &look.template_right,
    ) {
        let half = |path: &str, shoulder: Option<f64>, lanes: usize| {
            let s = section(path)?;
            s.lanes_between(0.0, s.surface_max - shoulder?, lanes)
        };
        let offset = look.road_offset;
        return Some(LanePositions {
            left: half(l, look.shoulder_left, left)?
                .iter()
                .map(|v| -(offset + v))
                .collect(),
            right: half(r, look.shoulder_right, right)?
                .iter()
                .map(|v| offset + v)
                .collect(),
        });
    }
    if look.road_offset != 0.0 {
        return None;
    }
    let path = look
        .template_right
        .as_ref()
        .or(look.template_left.as_ref())?;
    let s = section(path)?;
    let mut all = s.lanes_between(
        s.surface_min + look.shoulder_left?,
        s.surface_max - look.shoulder_right?,
        left + right,
    )?;
    let right_lanes = all.split_off(left);
    all.reverse();
    Some(LanePositions {
        left: all,
        right: right_lanes,
    })
}

// --- Prefab source ----------------------------------------------------------

/// Horizontal rotation and translation from descriptor to world coordinates.
struct Placement {
    cos: f64,
    sin: f64,
    local: [f64; 2],
    world: [f64; 2],
}

impl Placement {
    /// Fits the descriptor nodes onto the instance nodes (`(x, z)` pairs in
    /// instance order). `None` with fewer than two nodes or if a node is off
    /// by more than [`FIT_TOLERANCE`].
    fn fit(local: &[[f64; 2]], world: &[[f64; 2]]) -> Option<Self> {
        let n = u32::try_from(local.len()).ok()?;
        if n < 2 || local.len() != world.len() {
            return None;
        }
        let centre = |points: &[[f64; 2]]| {
            let sum = points
                .iter()
                .fold([0.0, 0.0], |a, p| [a[0] + p[0], a[1] + p[1]]);
            [sum[0] / f64::from(n), sum[1] / f64::from(n)]
        };
        let (lc, wc) = (centre(local), centre(world));
        let (mut c, mut s) = (0.0, 0.0);
        for (a, b) in local.iter().zip(world) {
            let (ax, az) = (a[0] - lc[0], a[1] - lc[1]);
            let (bx, bz) = (b[0] - wc[0], b[1] - wc[1]);
            c += ax * bx + az * bz;
            s += ax * bz - az * bx;
        }
        let angle = f64::atan2(s, c);
        let placement = Self {
            cos: angle.cos(),
            sin: angle.sin(),
            local: lc,
            world: wc,
        };
        local
            .iter()
            .zip(world)
            .all(|(a, b)| {
                let p = placement.apply(*a);
                (p[0] - b[0]).hypot(p[1] - b[1]) <= FIT_TOLERANCE
            })
            .then_some(placement)
    }

    fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        let (x, z) = (p[0] - self.local[0], p[1] - self.local[1]);
        [
            self.world[0] + self.cos * x - self.sin * z,
            self.world[1] + self.sin * x + self.cos * z,
        ]
    }
}

fn horizontal(p: [f32; 3]) -> [f64; 2] {
    [f64::from(p[0]), f64::from(p[2])]
}

#[derive(Default)]
struct Evidence {
    arms: Vec<LanePositions>,
    models: BTreeSet<String>,
}

/// What every road arm of one prefab instance says about its road's look.
fn collect(
    network: &RoadNetwork,
    lanes: &LaneNetwork,
    prefabs: &PrefabNetwork,
    instance: &PrefabInstance,
    evidence: &mut BTreeMap<LookKey, Evidence>,
) -> Option<()> {
    let definition = prefabs.definition(&instance.model)?;
    let local: Vec<[f64; 2]> = (0..instance.nodes.len())
        .map(|i| {
            let node = definition.nodes.get(instance.definition_node(i)?)?;
            Some(horizontal(node.position))
        })
        .collect::<Option<_>>()?;
    let world: Vec<[f64; 2]> = instance
        .nodes
        .iter()
        .map(|&id| {
            let p = network.node(id)?.position.world();
            Some([p[0], p[2]])
        })
        .collect::<Option<_>>()?;
    let placement = Placement::fit(&local, &world)?;

    for arm in prefabs.arms(network, instance.id) {
        let ArmLink::Road {
            road,
            road_ends_here,
        } = arm.link
        else {
            continue;
        };
        let (Some(road_lanes), Some(node), Some(definition_node)) = (
            lanes.road(road),
            network.node(arm.node),
            arm.definition_node,
        ) else {
            continue;
        };
        let Some(slots) = definition.nodes.get(definition_node) else {
            continue;
        };
        let forward = node.rotation.forward();
        let length = forward[0].hypot(forward[2]);
        if length.is_nan() || length <= 1e-9 {
            continue;
        }
        let (tx, tz) = (forward[0] / length, forward[2] / length);
        let node_at = node.position.world();

        // Lanes into the prefab use input slots (their curve starts at the
        // node), lanes out of it output slots (their curve ends there).
        let (inbound, outbound) = if road_ends_here {
            (LaneDirection::Forward, LaneDirection::Backward)
        } else {
            (LaneDirection::Backward, LaneDirection::Forward)
        };
        let mut positions = LanePositions::default();
        let mut usable = true;
        for (direction, curves, at_start) in [
            (inbound, slots.input_slots, true),
            (outbound, slots.output_slots, false),
        ] {
            let members = road_lanes.lanes_in(direction);
            let offsets: Vec<f64> = curves
                .iter()
                .flatten()
                .filter_map(|&c| {
                    let shape = definition.curves.get(usize::from(c))?.shape;
                    let end = if at_start { shape.start } else { shape.end };
                    let p = placement.apply(horizontal(end));
                    let (dx, dz) = (p[0] - node_at[0], p[1] - node_at[2]);
                    let along = dx * tx + dz * tz;
                    (along.abs() <= CROSS_LINE_TOLERANCE).then_some(dz * tx - dx * tz)
                })
                .collect();
            if offsets.len() != members.len() || offsets.len() != curves.iter().flatten().count() {
                usable = false;
                break;
            }
            let Some(side) = members.first().map(|l| l.id.side) else {
                continue;
            };
            let mut sorted = offsets;
            sorted.sort_by(f64::total_cmp);
            if sorted.windows(2).any(|w| w[1] - w[0] < MIN_LANE_SEPARATION) {
                usable = false;
                break;
            }
            match side {
                RoadSide::Right => positions.right = sorted,
                RoadSide::Left => {
                    sorted.reverse();
                    positions.left = sorted;
                }
            }
        }
        let count = |side| {
            road_lanes
                .lanes()
                .iter()
                .filter(|l| l.id.side == side)
                .count()
        };
        let (left, right) = (count(RoadSide::Left), count(RoadSide::Right));
        // A road without a traffic side has no lane directions, so its slot
        // counts cannot be checked and it gives no evidence.
        if usable
            && left + right > 0
            && positions.left.len() == left
            && positions.right.len() == right
        {
            let entry = evidence
                .entry((road_lanes.look.clone(), left, right))
                .or_default();
            entry.arms.push(positions);
            entry.models.insert(instance.model.clone());
        }
    }
    Some(())
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}

/// Rounds to 0.01 world units; `+ 0.0` turns `-0` into `0`.
fn rounded(v: f64) -> f64 {
    (v * 100.0).round() / 100.0 + 0.0
}

fn judge(
    evidence: &Evidence,
    template: Option<&LanePositions>,
) -> Result<LookCentres, LaneCentreIssue> {
    let arms = evidence.arms.len();
    if arms < MIN_ARMS {
        return Err(LaneCentreIssue::TooFewArms);
    }
    let first = &evidence.arms[0];
    let column =
        |pick: &dyn Fn(&LanePositions) -> f64| median(evidence.arms.iter().map(pick).collect());
    let middle = LanePositions {
        left: (0..first.left.len())
            .map(|i| column(&|p| p.left[i]))
            .collect(),
        right: (0..first.right.len())
            .map(|i| column(&|p| p.right[i]))
            .collect(),
    };
    let agreeing = evidence
        .arms
        .iter()
        .filter(|a| a.matches(&middle, AGREEMENT_TOLERANCE))
        .count();
    if agreeing * 100 < arms * MIN_AGREEMENT_PERCENT {
        return Err(LaneCentreIssue::ConflictingArms);
    }
    if !middle.sides_are_separate() {
        return Err(LaneCentreIssue::SidesOverlap);
    }
    let template_checked = match template {
        Some(t) if t.matches(&middle, AGREEMENT_TOLERANCE) => true,
        Some(_) => return Err(LaneCentreIssue::TemplateDisagrees),
        None => false,
    };
    if !template_checked && evidence.models.len() < MIN_MODELS {
        return Err(LaneCentreIssue::SinglePrefabModel);
    }
    Ok(LookCentres {
        positions: LanePositions {
            left: middle.left.iter().map(|&v| rounded(v)).collect(),
            right: middle.right.iter().map(|&v| rounded(v)).collect(),
        },
        template_checked,
        arms,
    })
}

/// Derives lane centres for every road look that has road arms at prefabs.
/// `templates` holds the template positions of the looks whose template
/// could be interpreted, by look name.
#[must_use]
pub fn derive_lane_centres(
    network: &RoadNetwork,
    lanes: &LaneNetwork,
    prefabs: &PrefabNetwork,
    templates: &BTreeMap<String, LanePositions>,
) -> BTreeMap<LookKey, Result<LookCentres, LaneCentreIssue>> {
    let mut evidence = BTreeMap::new();
    for instance in prefabs.instances() {
        // An instance that cannot be placed gives no evidence.
        let _ = collect(network, lanes, prefabs, instance, &mut evidence);
    }
    evidence
        .into_iter()
        .map(|(key, e): (LookKey, Evidence)| {
            let result = judge(&e, templates.get(&key.0));
            (key, result)
        })
        .collect()
}
