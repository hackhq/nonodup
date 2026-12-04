use std::collections::{BTreeMap, HashMap};

use crate::hasher::hamming_distance;
use crate::model::{
    Action, DuplicateGroup, GroupMember, MatchKind, MediaItem, MediaKind, ScoreBreakdown,
};
use crate::video::video_fingerprint_distance;

struct BkNode {
    rep_idx: usize,
    phash: u64,
    children: BTreeMap<u32, BkNode>,
}

struct BkTree {
    root: Option<BkNode>,
}

impl BkTree {
    fn new() -> Self {
        Self { root: None }
    }

    fn insert(&mut self, rep_idx: usize, phash: u64) {
        let Some(ref mut root) = self.root else {
            self.root = Some(BkNode {
                rep_idx,
                phash,
                children: BTreeMap::new(),
            });
            return;
        };

        let mut curr = root;
        loop {
            let dist = hamming_distance(curr.phash, phash);
            match curr.children.entry(dist) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(BkNode {
                        rep_idx,
                        phash,
                        children: BTreeMap::new(),
                    });
                    break;
                }
                std::collections::btree_map::Entry::Occupied(slot) => {
                    curr = slot.into_mut();
                }
            }
        }
    }

    fn query(&self, target: u64, max_dist: u32, out: &mut Vec<(usize, u32)>) {
        let Some(ref root) = self.root else {
            return;
        };
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let d = hamming_distance(node.phash, target);
            if d <= max_dist {
                out.push((node.rep_idx, d));
            }
            let low = d.saturating_sub(max_dist);
            let high = d.saturating_add(max_dist);
            for (&edge_dist, child) in node.children.range(low..=high) {
                let _ = edge_dist;
                stack.push(child);
            }
        }
    }
}

struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        let mut root = x;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        while self.parent[x] != root {
            let next = self.parent[x];
            self.parent[x] = root;
            x = next;
        }
        root
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return;
        }
        if self.rank[ra] < self.rank[rb] {
            self.parent[ra] = rb;
        } else if self.rank[ra] > self.rank[rb] {
            self.parent[rb] = ra;
        } else {
            self.parent[rb] = ra;
            self.rank[ra] += 1;
        }
    }
}

fn aspect_ratio_compatible(a: &MediaItem, b: &MediaItem) -> bool {
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 {
        return false;
    }
    let ra = a.width as f64 / a.height as f64;
    let rb = b.width as f64 / b.height as f64;
    let ratio = if ra > rb { ra / rb } else { rb / ra };
    ratio <= 1.25
}

fn video_durations_compatible(a: &MediaItem, b: &MediaItem) -> bool {
    match (&a.video_meta, &b.video_meta) {
        (Some(va), Some(vb)) => {
            let max_dur = va.duration_secs.max(vb.duration_secs);
            let tolerance = (max_dur * 0.05).max(2.0);
            (va.duration_secs - vb.duration_secs).abs() <= tolerance
        }
        _ => true,
    }
}

pub fn cluster_duplicates(
    items: &[MediaItem],
    threshold: u32,
    exact_only: bool,
) -> Vec<DuplicateGroup> {
    if items.len() < 2 {
        return Vec::new();
    }

    // 1. Group exact BLAKE3 matches into buckets so identical files share one representative.
    let mut exact_buckets: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        exact_buckets.entry(item.blake3).or_default().push(idx);
    }

    let mut dsu = DisjointSet::new(items.len());
    let mut image_reps: Vec<usize> = Vec::new();
    let mut video_reps: Vec<usize> = Vec::new();

    for bucket in exact_buckets.values() {
        let first = bucket[0];
        for &other in &bucket[1..] {
            dsu.union(first, other);
        }
        match items[first].kind {
            MediaKind::Image => image_reps.push(first),
            MediaKind::Video => video_reps.push(first),
        }
    }
    image_reps.sort_unstable();
    video_reps.sort_unstable();

    // 2. Visual matching across exact-bucket representatives using BK-Tree (skipped in --exact mode).
    if !exact_only {
        let dhash_limit = threshold.saturating_mul(2).saturating_add(6);

        // 2a. Images
        let mut img_tree = BkTree::new();
        for &rep in &image_reps {
            img_tree.insert(rep, items[rep].visual_hash.phash);
        }
        let mut matches = Vec::new();
        for &rep in &image_reps {
            let item_a = &items[rep];
            matches.clear();
            img_tree.query(item_a.visual_hash.phash, threshold, &mut matches);

            for &(other_rep, _phash_dist) in &matches {
                if other_rep <= rep {
                    continue;
                }
                let item_b = &items[other_rep];
                if !aspect_ratio_compatible(item_a, item_b) {
                    continue;
                }
                let dhash_dist =
                    hamming_distance(item_a.visual_hash.dhash, item_b.visual_hash.dhash);
                if dhash_dist <= dhash_limit {
                    dsu.union(rep, other_rep);
                }
            }
        }

        // 2b. Videos (pruned via middle-frame pHash, verified across multi-frame fingerprint + duration)
        let mut vid_tree = BkTree::new();
        for &rep in &video_reps {
            vid_tree.insert(rep, items[rep].visual_hash.phash);
        }
        let vid_query_radius = threshold.saturating_add(6).min(64);
        for &rep in &video_reps {
            let item_a = &items[rep];
            let Some(ref fp_a) = item_a.video_fingerprint else {
                continue;
            };
            matches.clear();
            vid_tree.query(item_a.visual_hash.phash, vid_query_radius, &mut matches);

            for &(other_rep, _phash_dist) in &matches {
                if other_rep <= rep {
                    continue;
                }
                let item_b = &items[other_rep];
                if !video_durations_compatible(item_a, item_b)
                    || !aspect_ratio_compatible(item_a, item_b)
                {
                    continue;
                }
                let Some(ref fp_b) = item_b.video_fingerprint else {
                    continue;
                };
                if let Some((avg_phash, avg_dhash)) = video_fingerprint_distance(fp_a, fp_b) {
                    if avg_phash <= threshold && avg_dhash <= dhash_limit {
                        dsu.union(rep, other_rep);
                    }
                }
            }
        }
    }

    // 3. Collect components with >= 2 items into DuplicateGroups.
    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..items.len() {
        let root = dsu.find(idx);
        components.entry(root).or_default().push(idx);
    }

    let mut groups = Vec::new();
    for (_root, member_indices) in components {
        if member_indices.len() < 2 {
            continue;
        }

        let first_hash = items[member_indices[0]].blake3;
        let all_exact = member_indices
            .iter()
            .all(|&idx| items[idx].blake3 == first_hash);

        let mut max_dist = 0_u32;
        if !all_exact {
            for (i, &idx_a) in member_indices.iter().enumerate() {
                for &idx_b in &member_indices[i + 1..] {
                    let d = match items[idx_a].kind {
                        MediaKind::Image => hamming_distance(
                            items[idx_a].visual_hash.phash,
                            items[idx_b].visual_hash.phash,
                        ),
                        MediaKind::Video => {
                            match (
                                &items[idx_a].video_fingerprint,
                                &items[idx_b].video_fingerprint,
                            ) {
                                (Some(fa), Some(fb)) => video_fingerprint_distance(fa, fb)
                                    .map(|(p, _)| p)
                                    .unwrap_or(0),
                                _ => hamming_distance(
                                    items[idx_a].visual_hash.phash,
                                    items[idx_b].visual_hash.phash,
                                ),
                            }
                        }
                    };
                    if d > max_dist {
                        max_dist = d;
                    }
                }
            }
        }

        let (match_kind, similarity_pct) = if all_exact {
            (MatchKind::Exact, 100)
        } else {
            let pct = ((64_u32.saturating_sub(max_dist)) * 100 / 64) as u8;
            (
                MatchKind::Visual {
                    max_distance: max_dist,
                },
                pct,
            )
        };

        let members = member_indices
            .into_iter()
            .map(|idx| GroupMember {
                item: items[idx].clone(),
                score: ScoreBreakdown {
                    series_score: 0,
                    temporal_score: 0,
                    quality_score: 0,
                    penalty: 0,
                    tiebreaker: 0,
                    total: 0,
                    reasons: Vec::new(),
                },
                action: Action::Keep,
                recommended: Action::Keep,
            })
            .collect();

        groups.push(DuplicateGroup {
            id: groups.len() + 1,
            match_kind,
            similarity_pct,
            members,
        });
    }

    groups
}
