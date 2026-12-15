use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;

/// A Rust target considered by the scheduler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetInfo {
    pub name: String,
    pub sources: Vec<String>,
}

/// Scheduling metadata for one target in the dependency graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub dependencies: Vec<String>,
    pub source_bytes: u64,
    pub source_count: usize,
    pub direct_dependents: usize,
    pub transitive_dependents: usize,
    pub depth: usize,
    pub height: usize,
    pub cluster: usize,
    /// Larger values mean the target is closer to the critical path.
    pub weight: u64,
}

/// The result of partitioning and weighting a dependency DAG.
#[derive(Debug, Clone)]
pub struct Schedule {
    pub nodes: HashMap<String, Node>,
    /// Dependencies before dependents, highest critical-path weight first.
    pub order: Vec<String>,
    /// Weakly connected components. Targets in different clusters have no
    /// dependency path between them.
    pub clusters: Vec<Vec<String>>,
    /// Longest dependency chain, ordered from leaf to root.
    pub critical_path: Vec<String>,
}

impl Schedule {
    pub fn node(&self, name: &str) -> Option<&Node> {
        self.nodes.get(name)
    }

    pub fn weight(&self, name: &str) -> u64 {
        self.node(name).map(|node| node.weight).unwrap_or(0)
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Ready {
    depth: usize,
    weight: u64,
    name: String,
}

impl Ord for Ready {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .depth
            .cmp(&self.depth)
            .then_with(|| self.weight.cmp(&other.weight))
            .then_with(|| other.name.cmp(&self.name))
    }
}

impl PartialOrd for Ready {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Build a weighted, partitioned schedule from target declarations and
/// `target_link_crates` edges.
pub fn plan(targets: &[TargetInfo], link_deps: &HashMap<String, Vec<String>>) -> Schedule {
    let names: HashSet<&str> = targets.iter().map(|target| target.name.as_str()).collect();
    let mut dependencies: HashMap<String, Vec<String>> = HashMap::new();
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
    let mut source_bytes = HashMap::new();
    let mut source_count = HashMap::new();

    for target in targets {
        let mut deps: Vec<String> = link_deps
            .get(&target.name)
            .into_iter()
            .flatten()
            .filter(|dependency| names.contains(dependency.as_str()))
            .cloned()
            .collect();
        deps.sort();
        deps.dedup();
        for dependency in &deps {
            dependents
                .entry(dependency.clone())
                .or_default()
                .push(target.name.clone());
        }
        let bytes = target
            .sources
            .iter()
            .filter_map(|source| fs::metadata(Path::new(source)).ok())
            .map(|metadata| metadata.len())
            .sum();
        source_bytes.insert(target.name.clone(), bytes);
        source_count.insert(target.name.clone(), target.sources.len());
        dependencies.insert(target.name.clone(), deps);
    }
    for children in dependents.values_mut() {
        children.sort();
        children.dedup();
    }

    let topological = topological_order(targets, &dependencies, &dependents);

    let mut depth: HashMap<String, usize> = HashMap::new();
    for name in &topological {
        let value = dependencies
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|dependency| depth.get(dependency))
            .copied()
            .max()
            .map(|value| value + 1)
            .unwrap_or(0);
        depth.insert(name.clone(), value);
    }

    let mut height: HashMap<String, usize> = HashMap::new();
    for name in topological.iter().rev() {
        let value = dependents
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|dependent| height.get(dependent))
            .copied()
            .max()
            .map(|value| value + 1)
            .unwrap_or(0);
        height.insert(name.clone(), value);
    }

    let mut transitive_dependents: HashMap<String, usize> = HashMap::new();
    for target in targets {
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(target.name.clone());
        while let Some(name) = queue.pop_front() {
            if let Some(children) = dependents.get(&name) {
                for child in children {
                    if seen.insert(child.clone()) {
                        queue.push_back(child.clone());
                    }
                }
            }
        }
        transitive_dependents.insert(target.name.clone(), seen.len());
    }

    let mut nodes = HashMap::new();
    for target in targets {
        let direct = dependents
            .get(&target.name)
            .map(Vec::len)
            .unwrap_or_default();
        let transitive = transitive_dependents
            .get(&target.name)
            .copied()
            .unwrap_or_default();
        let height_value = height.get(&target.name).copied().unwrap_or(0);
        let bytes = source_bytes.get(&target.name).copied().unwrap_or(0);
        let weight = (height_value as u64) * 1_000_000
            + (transitive as u64) * 10_000
            + (direct as u64) * 100
            + bytes / 1024;
        nodes.insert(
            target.name.clone(),
            Node {
                name: target.name.clone(),
                dependencies: dependencies
                    .get(&target.name)
                    .cloned()
                    .unwrap_or_default(),
                source_bytes: bytes,
                source_count: source_count.get(&target.name).copied().unwrap_or(0),
                direct_dependents: direct,
                transitive_dependents: transitive,
                depth: depth.get(&target.name).copied().unwrap_or(0),
                height: height_value,
                cluster: 0,
                weight,
            },
        );
    }

    let clusters = partition_clusters(targets, &dependencies, &dependents);
    for (cluster, members) in clusters.iter().enumerate() {
        for member in members {
            if let Some(node) = nodes.get_mut(member) {
                node.cluster = cluster;
            }
        }
    }

    let breadth_first = std::env::var("RMAKE_SCHEDULE")
        .map(|value| value.eq_ignore_ascii_case("breadth"))
        .unwrap_or(false);
    let order = priority_order(
        targets,
        &dependencies,
        &dependents,
        &nodes,
        breadth_first,
    );
    let critical_path = critical_path(&nodes);

    Schedule {
        nodes,
        order,
        clusters,
        critical_path,
    }
}

fn topological_order(
    targets: &[TargetInfo],
    dependencies: &HashMap<String, Vec<String>>,
    dependents: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut indegree: HashMap<&str, usize> = targets
        .iter()
        .map(|target| {
            (
                target.name.as_str(),
                dependencies
                    .get(&target.name)
                    .map(Vec::len)
                    .unwrap_or_default(),
            )
        })
        .collect();
    let mut ready: Vec<&str> = targets
        .iter()
        .filter(|target| indegree[target.name.as_str()] == 0)
        .map(|target| target.name.as_str())
        .collect();
    ready.sort_unstable();
    let mut order = Vec::with_capacity(targets.len());
    while let Some(name) = ready.pop() {
        order.push(name.to_string());
        if let Some(children) = dependents.get(name) {
            for child in children {
                if let Some(value) = indegree.get_mut(child.as_str()) {
                    *value -= 1;
                    if *value == 0 {
                        ready.push(child);
                        ready.sort_unstable();
                    }
                }
            }
        }
    }
    order
}

fn priority_order(
    targets: &[TargetInfo],
    dependencies: &HashMap<String, Vec<String>>,
    dependents: &HashMap<String, Vec<String>>,
    nodes: &HashMap<String, Node>,
    breadth_first: bool,
) -> Vec<String> {
    let mut indegree: HashMap<&str, usize> = targets
        .iter()
        .map(|target| {
            (
                target.name.as_str(),
                dependencies
                    .get(&target.name)
                    .map(Vec::len)
                    .unwrap_or_default(),
            )
        })
        .collect();
    let mut ready = BinaryHeap::new();
    for target in targets {
        if indegree[target.name.as_str()] == 0 {
            ready.push(Ready {
                depth: if breadth_first { nodes[&target.name].depth } else { 0 },
                weight: nodes[&target.name].weight,
                name: target.name.clone(),
            });
        }
    }
    let mut order = Vec::with_capacity(targets.len());
    while let Some(item) = ready.pop() {
        order.push(item.name.clone());
        if let Some(children) = dependents.get(&item.name) {
            for child in children {
                if let Some(value) = indegree.get_mut(child.as_str()) {
                    *value -= 1;
                    if *value == 0 {
                        ready.push(Ready {
                            depth: if breadth_first { nodes[child].depth } else { 0 },
                            weight: nodes[child].weight,
                            name: child.clone(),
                        });
                    }
                }
            }
        }
    }
    order
}

fn partition_clusters(
    targets: &[TargetInfo],
    dependencies: &HashMap<String, Vec<String>>,
    dependents: &HashMap<String, Vec<String>>,
) -> Vec<Vec<String>> {
    let mut seen = HashSet::new();
    let mut clusters = Vec::new();
    for target in targets {
        if !seen.insert(target.name.clone()) {
            continue;
        }
        let mut members = Vec::new();
        let mut queue = VecDeque::from([target.name.clone()]);
        while let Some(name) = queue.pop_front() {
            members.push(name.clone());
            for neighbour in dependencies
                .get(&name)
                .into_iter()
                .flatten()
                .chain(dependents.get(&name).into_iter().flatten())
            {
                if seen.insert(neighbour.clone()) {
                    queue.push_back(neighbour.clone());
                }
            }
        }
        members.sort();
        clusters.push(members);
    }
    clusters.sort();
    clusters
}

fn critical_path(nodes: &HashMap<String, Node>) -> Vec<String> {
    let Some(root) = nodes
        .values()
        .filter(|node| node.direct_dependents == 0)
        .max_by(|left, right| {
            left.depth
                .cmp(&right.depth)
                .then_with(|| left.weight.cmp(&right.weight))
                .then_with(|| right.name.cmp(&left.name))
        })
        .map(|node| node.name.clone())
    else {
        return Vec::new();
    };
    let mut path = vec![root.clone()];
    let mut current = root;
    while let Some(dependencies) = nodes.get(&current).map(|node| node.dependencies.clone()) {
        let Some(next) = dependencies.into_iter().max_by(|left, right| {
            nodes[left]
                .height
                .cmp(&nodes[right].height)
                .then_with(|| nodes[left].weight.cmp(&nodes[right].weight))
        }) else {
            break;
        };
        if path.contains(&next) {
            break;
        }
        path.push(next.clone());
        current = next;
    }
    path.reverse();
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, sources: &[&str]) -> TargetInfo {
        TargetInfo {
            name: name.to_string(),
            sources: sources.iter().map(|source| source.to_string()).collect(),
        }
    }

    fn deps(edges: &[(&str, &[&str])]) -> HashMap<String, Vec<String>> {
        edges
            .iter()
            .map(|(target, dependencies)| {
                (
                    target.to_string(),
                    dependencies
                        .iter()
                        .map(|dependency| dependency.to_string())
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn partitions_disjoint_subgraphs() {
        let targets = vec![
            target("graphics", &[]),
            target("audio", &[]),
            target("app_graphics", &[]),
            target("app_audio", &[]),
        ];
        let schedule = plan(
            &targets,
            &deps(&[
                ("app_graphics", &["graphics"]),
                ("app_audio", &["audio"]),
            ]),
        );
        assert_eq!(schedule.clusters.len(), 2);
        assert!(schedule
            .clusters
            .iter()
            .any(|cluster| cluster == &vec!["app_audio".to_string(), "audio".to_string()]));
        assert!(schedule
            .clusters
            .iter()
            .any(|cluster| cluster == &vec!["app_graphics".to_string(), "graphics".to_string()]));
    }

    #[test]
    fn orders_dependencies_before_dependents() {
        let targets = vec![target("leaf", &[]), target("mid", &[]), target("root", &[])];
        let schedule = plan(
            &targets,
            &deps(&[("mid", &["leaf"]), ("root", &["mid"])]),
        );
        let position = |name: &str| schedule.order.iter().position(|item| item == name).unwrap();
        assert!(position("leaf") < position("mid"));
        assert!(position("mid") < position("root"));
        assert_eq!(schedule.critical_path, vec!["leaf", "mid", "root"]);
    }

    #[test]
    fn weights_prioritize_critical_chain() {
        let targets = vec![
            target("shared", &[]),
            target("heavy", &[]),
            target("app", &[]),
            target("tool", &[]),
        ];
        let schedule = plan(
            &targets,
            &deps(&[("heavy", &["shared"]), ("app", &["shared"]), ("tool", &["heavy"])]),
        );
        assert!(schedule.weight("shared") > schedule.weight("app"));
        assert!(schedule.weight("heavy") > schedule.weight("app"));
    }

    #[test]
    fn ignores_unknown_dependencies() {
        let targets = vec![target("app", &[])];
        let schedule = plan(&targets, &deps(&[("app", &["external"])]));
        assert!(schedule.node("app").unwrap().dependencies.is_empty());
        assert_eq!(schedule.clusters, vec![vec!["app".to_string()]]);
    }
}
