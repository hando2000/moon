//! Which relations of a symbol are drawn, and where. Nothing here reads the project.

use std::collections::BTreeSet;

use gpui::SharedString;
use language::Point;
use project::ProjectPath;

/// Everything on the canvas, including the focused symbol and the "more" chips.
pub const MAX_NODES: usize = 60;
pub const MAX_DEPTH: u32 = 3;
const COLLAPSED: usize = 5;
const EXPANDED: usize = 20;
const PER_PARENT: usize = 4;

pub const NODE_WIDTH: f32 = 210.0;
const PADDING: f32 = 32.0;
const NODE_HEIGHT: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    Structure,
    Decisions,
    History,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Relation {
    Calls,
    Implements,
    References,
    CandidateTests,
    ChangesWith,
    RejectedByYou,
    Imports,
}

impl Relation {
    pub const ALL: [Self; 7] = [
        Self::Calls,
        Self::Implements,
        Self::References,
        Self::CandidateTests,
        Self::ChangesWith,
        Self::RejectedByYou,
        Self::Imports,
    ];

    pub fn layer(self) -> Layer {
        match self {
            Self::RejectedByYou => Layer::Decisions,
            Self::ChangesWith => Layer::History,
            _ => Layer::Structure,
        }
    }
}

/// Relations that sit together on the canvas. Calls go both ways, so they are two groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Callers,
    References,
    Imports,
    Callees,
    CandidateTests,
    ChangesWith,
    Implements,
    RejectNotes,
}

impl Group {
    const LEFT: [Self; 3] = [Self::Callers, Self::References, Self::Imports];
    const RIGHT: [Self; 3] = [Self::Callees, Self::CandidateTests, Self::ChangesWith];

    pub fn relation(self) -> Relation {
        match self {
            Self::Callers | Self::Callees => Relation::Calls,
            Self::References => Relation::References,
            Self::Imports => Relation::Imports,
            Self::CandidateTests => Relation::CandidateTests,
            Self::ChangesWith => Relation::ChangesWith,
            Self::Implements => Relation::Implements,
            Self::RejectNotes => Relation::RejectedByYou,
        }
    }
}

/// What a click on a node focuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: ProjectPath,
    /// `None` focuses the whole file.
    pub position: Option<Point>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub label: SharedString,
    pub kind: Option<SharedString>,
    /// `None` for a node that stands for something other than code.
    pub target: Option<Target>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub group: Group,
    pub node: Node,
    /// How many relations away from the focused symbol, from 1.
    pub hop: u32,
    /// The index of the edge one hop closer that this one continues. `None` at hop 1.
    pub parent: Option<usize>,
}

impl Edge {
    pub fn near(group: Group, node: Node) -> Self {
        Self {
            group,
            node,
            hop: 1,
            parent: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Filters {
    pub hidden_layers: BTreeSet<Layer>,
    pub hidden_relations: BTreeSet<Relation>,
    pub expanded: BTreeSet<Group>,
    pub depth: u32,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            hidden_layers: BTreeSet::new(),
            hidden_relations: [Relation::Imports].into(),
            expanded: BTreeSet::new(),
            depth: 1,
        }
    }
}

impl Filters {
    pub fn shows(&self, relation: Relation) -> bool {
        !self.hidden_relations.contains(&relation)
            && !self.hidden_layers.contains(&relation.layer())
    }

    pub fn set_depth(&mut self, depth: u32) {
        self.depth = depth.clamp(1, MAX_DEPTH);
    }
}

pub fn count(edges: &[Edge], relation: Relation, depth: u32) -> usize {
    edges
        .iter()
        .filter(|edge| edge.hop <= depth && edge.group.relation() == relation)
        .count()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Placed {
    Edge(usize),
    /// Relations of a group that are not drawn. `can_expand` is false once only the bound on the
    /// canvas keeps them away.
    More {
        group: Group,
        hidden: usize,
        can_expand: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedNode {
    pub content: Placed,
    pub group: Group,
    /// The center, from the top left of the scene.
    pub x: f32,
    pub y: f32,
    /// Where the line to it starts.
    pub from: (f32, f32),
    pub labeled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub focus: (f32, f32),
    pub nodes: Vec<PlacedNode>,
    pub width: f32,
    pub height: f32,
    pub shown: usize,
    pub total: usize,
}

struct Room(usize);

impl Room {
    fn take(&mut self, wanted: usize) -> usize {
        let taken = wanted.min(self.0);
        self.0 -= taken;
        taken
    }
}

/// The nodes of one group beside the focused symbol, then a "more" chip if some are left out.
fn near_group(edges: &[Edge], group: Group, filters: &Filters, room: &mut Room) -> Vec<Placed> {
    if !filters.shows(group.relation()) {
        return Vec::new();
    }
    let all: Vec<usize> = edges
        .iter()
        .enumerate()
        .filter(|(_, edge)| edge.hop == 1 && edge.group == group)
        .map(|(index, _)| index)
        .collect();
    let expanded = filters.expanded.contains(&group);
    let limit = if expanded { EXPANDED } else { COLLAPSED };
    // A chip that hides a single node takes as much room as the node.
    let wanted = if all.len() == limit + 1 {
        all.len()
    } else {
        all.len().min(limit)
    };
    let shown = room.take(wanted);
    let hidden = all.len() - shown;
    let mut placed: Vec<Placed> = all.into_iter().take(shown).map(Placed::Edge).collect();
    if hidden > 0 && room.take(1) == 1 {
        placed.push(Placed::More {
            group,
            hidden,
            can_expand: !expanded,
        });
    }
    placed
}

fn column_positions(count: usize) -> impl Iterator<Item = f32> {
    let gaps = count.saturating_sub(1) as f32;
    let spacing = if count > 1 {
        (440.0 / gaps).clamp(42.0, 110.0)
    } else {
        0.0
    };
    (0..count).map(move |index| (index as f32 - gaps / 2.0) * spacing)
}

/// Lays the graph out around the focused symbol, which is at the origin until the end: callers
/// to the left, what it uses to the right, what it implements above and your notes below.
pub fn layout(edges: &[Edge], filters: &Filters, available_width: f32) -> Scene {
    let mut room = Room(MAX_NODES - 1);
    let mut nodes: Vec<PlacedNode> = Vec::new();
    let column = ((available_width - NODE_WIDTH - PADDING * 2.0) / 2.0).clamp(270.0, 310.0);

    let bottom_nodes = near_group(edges, Group::RejectNotes, filters, &mut room);
    let top_nodes = near_group(edges, Group::Implements, filters, &mut room);
    let sides = [(-1.0, Group::LEFT), (1.0, Group::RIGHT)].map(|(side, groups)| {
        let placed: Vec<_> = groups
            .into_iter()
            .flat_map(|group| near_group(edges, group, filters, &mut room))
            .collect();
        (side, placed)
    });

    let group_of = |content: &Placed| match content {
        Placed::Edge(index) => edges[*index].group,
        Placed::More { group, .. } => *group,
    };
    let mut column_height: f32 = 0.0;
    for (side, placed) in sides {
        let labeled = placed.len() <= 11;
        for (y, content) in column_positions(placed.len()).zip(placed) {
            column_height = column_height.max(y.abs());
            nodes.push(PlacedNode {
                group: group_of(&content),
                labeled: labeled && matches!(content, Placed::Edge(_)),
                content,
                x: side * column,
                y,
                from: (0.0, 0.0),
            });
        }
    }

    for (side, placed) in [(-1.0, top_nodes), (1.0, bottom_nodes)] {
        let distance = if placed.len() > 1 {
            (column_height + 80.0).max(180.0)
        } else {
            175.0
        };
        let middle = placed.len().saturating_sub(1) as f32 / 2.0;
        for (index, content) in placed.into_iter().enumerate() {
            nodes.push(PlacedNode {
                group: group_of(&content),
                labeled: matches!(content, Placed::Edge(_)),
                content,
                x: (index as f32 - middle) * (NODE_WIDTH + 16.0),
                y: side * distance,
                from: (0.0, 0.0),
            });
        }
    }

    for hop in 2..=filters.depth {
        for group in [Group::Callers, Group::Callees] {
            if !filters.shows(group.relation()) {
                continue;
            }
            let parents: Vec<(usize, (f32, f32))> = nodes
                .iter()
                .filter_map(|node| match node.content {
                    Placed::Edge(index)
                        if edges[index].hop == hop - 1 && edges[index].group == group =>
                    {
                        Some((index, (node.x, node.y)))
                    }
                    _ => None,
                })
                .collect();
            let mut placed = Vec::new();
            for (parent, from) in parents {
                let children: Vec<usize> = edges
                    .iter()
                    .enumerate()
                    .filter(|(_, edge)| edge.hop == hop && edge.parent == Some(parent))
                    .map(|(index, _)| index)
                    .collect();
                let shown = room.take(children.len().min(PER_PARENT));
                placed.extend(children.into_iter().take(shown).map(|index| (index, from)));
            }
            let side = if group == Group::Callers { -1.0 } else { 1.0 };
            for (y, (index, from)) in column_positions(placed.len()).zip(placed) {
                nodes.push(PlacedNode {
                    content: Placed::Edge(index),
                    group,
                    x: side * column * hop as f32,
                    y,
                    from,
                    labeled: false,
                });
            }
        }
    }

    let edge_of = |value: f32, half: f32| (value - half, value + half);
    let (mut left, mut right) = edge_of(0.0, NODE_WIDTH / 2.0);
    let (mut top, mut bottom) = edge_of(0.0, NODE_HEIGHT);
    for node in &nodes {
        let (start, end) = edge_of(node.x, NODE_WIDTH / 2.0);
        left = left.min(start);
        right = right.max(end);
        let (start, end) = edge_of(node.y, NODE_HEIGHT / 2.0);
        top = top.min(start);
        bottom = bottom.max(end);
    }
    // Keeps the focused symbol in the middle, whatever is around it.
    let half_width = right.max(-left) + PADDING;
    let half_height = bottom.max(-top) + PADDING;
    let shift = |(x, y): (f32, f32)| (x + half_width, y + half_height);
    for node in &mut nodes {
        (node.x, node.y) = shift((node.x, node.y));
        node.from = shift(node.from);
    }
    Scene {
        focus: (half_width, half_height),
        shown: nodes
            .iter()
            .filter(|node| matches!(node.content, Placed::Edge(_)))
            .count(),
        total: edges
            .iter()
            .filter(|edge| edge.hop <= filters.depth)
            .count(),
        nodes,
        width: half_width * 2.0,
        height: half_height * 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges(group: Group, amount: usize) -> Vec<Edge> {
        (0..amount)
            .map(|index| {
                Edge::near(
                    group,
                    Node {
                        label: format!("{group:?} {index}").into(),
                        kind: None,
                        target: None,
                    },
                )
            })
            .collect()
    }

    fn every_group() -> Vec<Edge> {
        let mut all = Vec::new();
        for (group, amount) in [
            (Group::Callers, 6),
            (Group::Callees, 2),
            (Group::Implements, 1),
            (Group::CandidateTests, 1),
            (Group::ChangesWith, 1),
            (Group::RejectNotes, 1),
            (Group::Imports, 14),
        ] {
            all.extend(edges(group, amount));
        }
        all
    }

    fn drawn(scene: &Scene, relation: Relation) -> usize {
        scene
            .nodes
            .iter()
            .filter(|node| {
                node.group.relation() == relation && matches!(node.content, Placed::Edge(_))
            })
            .count()
    }

    #[test]
    fn imports_start_hidden_and_every_relation_is_counted() {
        let edges = every_group();
        let scene = layout(&edges, &Filters::default(), 740.0);
        assert_eq!((scene.shown, scene.total), (12, 26));
        assert_eq!(drawn(&scene, Relation::Imports), 0);
        assert_eq!(drawn(&scene, Relation::Calls), 8);
        assert_eq!(count(&edges, Relation::Calls, 1), 8);
        assert_eq!(count(&edges, Relation::Imports, 1), 14);
    }

    #[test]
    fn a_layer_hides_its_own_relations_only() {
        let edges = every_group();
        for (layer, gone, kept) in [
            (Layer::Structure, Relation::Calls, Relation::ChangesWith),
            (Layer::Decisions, Relation::RejectedByYou, Relation::Calls),
            (Layer::History, Relation::ChangesWith, Relation::Calls),
        ] {
            let mut filters = Filters::default();
            filters.hidden_layers.insert(layer);
            let scene = layout(&edges, &filters, 740.0);
            assert_eq!(drawn(&scene, gone), 0, "{layer:?}");
            assert!(drawn(&scene, kept) > 0, "{layer:?}");
        }
        let mut filters = Filters::default();
        filters.hidden_relations.extend(Relation::ALL);
        let scene = layout(&edges, &filters, 740.0);
        assert!(scene.nodes.is_empty());
        assert_eq!((scene.shown, scene.total), (0, 26));
    }

    #[test]
    fn a_long_group_folds_until_it_is_expanded() {
        let edges = edges(Group::Callers, 50);
        let mut filters = Filters::default();
        let more = |filters: &Filters| {
            layout(&edges, filters, 740.0)
                .nodes
                .into_iter()
                .find_map(|node| match node.content {
                    Placed::More {
                        hidden, can_expand, ..
                    } => Some((hidden, can_expand)),
                    _ => None,
                })
        };
        assert_eq!(more(&filters), Some((45, true)));
        filters.expanded.insert(Group::Callers);
        assert_eq!(more(&filters), Some((30, false)));
    }

    #[test]
    fn the_canvas_never_holds_more_than_its_bound() {
        let mut edges = Vec::new();
        for group in Group::LEFT
            .into_iter()
            .chain(Group::RIGHT)
            .chain([Group::Implements])
        {
            edges.extend(self::edges(group, 500));
        }
        for hop in 2..=MAX_DEPTH {
            let parents: Vec<_> = (0..edges.len())
                .filter(|index| edges[*index].hop == hop - 1)
                .take(20)
                .collect();
            for parent in parents {
                for mut edge in self::edges(edges[parent].group, 50) {
                    edge.hop = hop;
                    edge.parent = Some(parent);
                    edges.push(edge);
                }
            }
        }
        let filters = Filters {
            hidden_relations: BTreeSet::new(),
            expanded: Group::LEFT.into_iter().chain(Group::RIGHT).collect(),
            depth: MAX_DEPTH,
            ..Default::default()
        };
        let scene = layout(&edges, &filters, 740.0);
        assert!(scene.nodes.len() < MAX_NODES, "{}", scene.nodes.len());
        assert_eq!(scene.total, edges.len());
        for node in &scene.nodes {
            assert!(node.x >= 0.0 && node.x <= scene.width);
            assert!(node.y >= 0.0 && node.y <= scene.height);
        }
    }

    #[test]
    fn further_hops_follow_the_depth_and_continue_from_their_parent() {
        let mut edges = edges(Group::Callers, 1);
        edges.push(Edge {
            hop: 2,
            parent: Some(0),
            ..edges[0].clone()
        });
        let mut filters = Filters::default();
        assert_eq!(layout(&edges, &filters, 740.0).nodes.len(), 1);
        assert_eq!(layout(&edges, &filters, 740.0).total, 1);
        filters.set_depth(2);
        let scene = layout(&edges, &filters, 740.0);
        assert_eq!(scene.nodes.len(), 2);
        assert_eq!(scene.nodes[1].from, (scene.nodes[0].x, scene.nodes[0].y));
        assert!(scene.nodes[1].x < scene.nodes[0].x);
        filters.set_depth(9);
        assert_eq!(filters.depth, MAX_DEPTH);
        filters.set_depth(0);
        assert_eq!(filters.depth, 1);
    }

    #[test]
    fn chips_do_not_overlap() {
        for amount in [1, 3, 5, 12, 40] {
            let mut edges = Vec::new();
            for group in Group::LEFT
                .into_iter()
                .chain(Group::RIGHT)
                .chain([Group::Implements, Group::RejectNotes])
            {
                edges.extend(self::edges(group, amount));
            }
            let filters = Filters {
                hidden_relations: BTreeSet::new(),
                ..Default::default()
            };
            let scene = layout(&edges, &filters, 740.0);
            for (index, node) in scene.nodes.iter().enumerate() {
                for other in &scene.nodes[index + 1..] {
                    assert!(
                        (node.x - other.x).abs() >= NODE_WIDTH
                            || (node.y - other.y).abs() >= NODE_HEIGHT,
                        "{amount}: {node:?} {other:?}"
                    );
                }
            }
        }
    }
}
