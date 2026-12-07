//! Shared, backend-agnostic Tab Pinning & Tab Grouping model for Editor and Terminal tabs.
//!
//! Enforces two clean layout invariants:
//! 1. Ungrouped pinned tabs always stay at the left edge of the tab strip.
//! 2. Members of any [`TabGroup`] always form a single contiguous block (with pinned members
//!    first inside the group), and empty groups are pruned automatically.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// Clean-room color palette for tab groups `(i18n_suffix, hex_color)`.
pub const TAB_GROUP_COLORS: [(&str, &str); 8] = [
    ("blue", "#4E9AF1"),
    ("teal", "#3FB6A8"),
    ("green", "#52B76A"),
    ("amber", "#E0A83B"),
    ("orange", "#E07A4E"),
    ("red", "#E05C6B"),
    ("purple", "#A378E8"),
    ("pink", "#D968A4"),
];

/// Returns a deterministic default color from [`TAB_GROUP_COLORS`] for the `index`-th created group.
pub fn default_group_color(index: usize) -> &'static str {
    TAB_GROUP_COLORS[index % TAB_GROUP_COLORS.len()].1
}

/// Named, color-coded collapsible tab group (used by both Editor tabs and Terminal tabs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub collapsed: bool,
}

/// Minimal metadata contract allowing shared ordering/grouping algorithms over any tab struct.
pub trait TabMeta {
    fn is_pinned(&self) -> bool;
    fn set_pinned(&mut self, pinned: bool);
    fn group_id(&self) -> Option<&str>;
    fn set_group_id(&mut self, gid: Option<String>);
}

/// Computes the target insertion index after removing item `from` when dropping on `target`
/// (before or after its midpoint) within a list of length `len`.
pub fn compute_tab_drop_index(from: usize, target: usize, after: bool, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let raw = if after { target + 1 } else { target };
    let adjusted = if from < raw { raw - 1 } else { raw };
    adjusted.min(len - 1)
}

/// Remaps an index `idx` when an item is moved from `from` to `to` via `remove(from); insert(to)`.
pub fn remap_index_after_move(idx: usize, from: usize, to: usize) -> usize {
    if idx == from {
        to
    } else if from < to && idx > from && idx <= to {
        idx - 1
    } else if to < from && idx >= to && idx < from {
        idx + 1
    } else {
        idx
    }
}

/// Normalizes `tabs` order so that:
/// - ungrouped pinned tabs come first (preserving their relative order);
/// - each group forms a single contiguous block (anchored at its earliest member's position),
///   with pinned members of that group before unpinned members;
/// - groups with zero remaining tabs are pruned from `groups`;
/// - every tracked index in `tracked` is remapped to point to the exact same tab.
pub fn normalize_tab_order<T: TabMeta>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    tracked: &mut [Option<usize>],
) {
    let valid_groups: HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
    // Clear dangling group references first.
    let mut dangling = Vec::new();
    for (i, t) in tabs.iter().enumerate() {
        if let Some(gid) = t.group_id() {
            if !valid_groups.contains(gid) {
                dangling.push(i);
            }
        }
    }
    for i in dangling {
        tabs[i].set_group_id(None);
    }

    let len = tabs.len();
    let mut new_order: Vec<usize> = Vec::with_capacity(len);
    let mut placed = vec![false; len];

    // 1. Leading ungrouped pinned tabs.
    for (i, t) in tabs.iter().enumerate() {
        if t.is_pinned() && t.group_id().is_none() {
            new_order.push(i);
            placed[i] = true;
        }
    }

    // 2. Remaining tabs in encounter order, emitting each group contiguously at first encounter.
    let mut emitted_groups: HashSet<String> = HashSet::new();
    for i in 0..len {
        if placed[i] {
            continue;
        }
        if let Some(gid) = tabs[i].group_id().map(str::to_string) {
            if emitted_groups.insert(gid.clone()) {
                // Pinned members of `gid` first, then unpinned members of `gid`.
                for (j, t) in tabs.iter().enumerate() {
                    if !placed[j] && t.is_pinned() && t.group_id() == Some(gid.as_str()) {
                        new_order.push(j);
                        placed[j] = true;
                    }
                }
                for (j, t) in tabs.iter().enumerate() {
                    if !placed[j] && !t.is_pinned() && t.group_id() == Some(gid.as_str()) {
                        new_order.push(j);
                        placed[j] = true;
                    }
                }
            }
        } else {
            new_order.push(i);
            placed[i] = true;
        }
    }

    // Apply permutation if order changed.
    let order_changed = new_order
        .iter()
        .enumerate()
        .any(|(new_i, &old_i)| new_i != old_i);
    if order_changed {
        let mut old_to_new: HashMap<usize, usize> = HashMap::with_capacity(len);
        for (new_i, &old_i) in new_order.iter().enumerate() {
            old_to_new.insert(old_i, new_i);
        }
        let mut slots: Vec<Option<T>> = tabs.drain(..).map(Some).collect();
        for old_i in new_order {
            if let Some(item) = slots[old_i].take() {
                tabs.push(item);
            }
        }
        for slot in tracked.iter_mut() {
            if let Some(old_i) = *slot {
                *slot = old_to_new.get(&old_i).copied();
            }
        }
    }

    // Prune empty groups.
    let live_groups: HashSet<String> = tabs
        .iter()
        .filter_map(|t| t.group_id().map(str::to_string))
        .collect();
    groups.retain(|g| live_groups.contains(&g.id));
}

/// Moves tab `from` to `to` (resulting from drag-and-drop), optionally adopting `adopt_group`
/// (from the drop target), then normalizes pinning/group contiguity and remaps `tracked`.
pub fn move_tab_with_groups<T: TabMeta>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    from: usize,
    to: usize,
    adopt_group: Option<Option<String>>,
    tracked: &mut [Option<usize>],
) -> bool {
    let len = tabs.len();
    if from >= len || to >= len {
        return false;
    }
    let group_will_change = adopt_group
        .as_ref()
        .is_some_and(|g| tabs[from].group_id() != g.as_deref());
    if from == to && !group_will_change {
        return false;
    }
    let mut tab = tabs.remove(from);
    if let Some(gid) = adopt_group {
        tab.set_group_id(gid);
    }
    tabs.insert(to, tab);
    for slot in tracked.iter_mut() {
        if let Some(idx) = *slot {
            *slot = Some(remap_index_after_move(idx, from, to));
        }
    }
    normalize_tab_order(tabs, groups, tracked);
    true
}

/// Removes tab at `idx` from its current group, positioning it right after its former group
/// (or into the pinned zone if pinned), and prunes the group if now empty.
pub fn remove_tab_from_group<T: TabMeta>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    idx: usize,
    tracked: &mut [Option<usize>],
) -> bool {
    let Some(old_gid) = tabs.get(idx).and_then(|t| t.group_id().map(str::to_string)) else {
        return false;
    };
    let last_in_group = tabs
        .iter()
        .rposition(|t| t.group_id() == Some(old_gid.as_str()))
        .unwrap_or(idx);
    tabs[idx].set_group_id(None);
    if !tabs[idx].is_pinned() && idx < last_in_group {
        let tab = tabs.remove(idx);
        tabs.insert(last_in_group, tab);
        for slot in tracked.iter_mut() {
            if let Some(cur) = *slot {
                *slot = Some(remap_index_after_move(cur, idx, last_in_group));
            }
        }
    }
    normalize_tab_order(tabs, groups, tracked);
    true
}

/// Assigns tab at `idx` to `gid` (uncollapsing the target group) and normalizes ordering.
pub fn assign_tab_to_group<T: TabMeta>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    idx: usize,
    gid: &str,
    tracked: &mut [Option<usize>],
) -> bool {
    if idx >= tabs.len() || !groups.iter().any(|g| g.id == gid) {
        return false;
    }
    if let Some(g) = groups.iter_mut().find(|g| g.id == gid) {
        g.collapsed = false;
    }
    let last_in_group = tabs.iter().rposition(|t| t.group_id() == Some(gid));
    tabs[idx].set_group_id(Some(gid.to_string()));
    if let Some(last) = last_in_group {
        let to = if idx < last {
            last
        } else {
            (last + 1).min(tabs.len() - 1)
        };
        if idx != to {
            let tab = tabs.remove(idx);
            tabs.insert(to, tab);
            for slot in tracked.iter_mut() {
                if let Some(cur) = *slot {
                    *slot = Some(remap_index_after_move(cur, idx, to));
                }
            }
        }
    }
    normalize_tab_order(tabs, groups, tracked);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MockTab {
        name: &'static str,
        pinned: bool,
        group: Option<String>,
    }

    impl MockTab {
        fn new(name: &'static str) -> Self {
            Self {
                name,
                pinned: false,
                group: None,
            }
        }
    }

    impl TabMeta for MockTab {
        fn is_pinned(&self) -> bool {
            self.pinned
        }
        fn set_pinned(&mut self, pinned: bool) {
            self.pinned = pinned;
        }
        fn group_id(&self) -> Option<&str> {
            self.group.as_deref()
        }
        fn set_group_id(&mut self, gid: Option<String>) {
            self.group = gid;
        }
    }

    #[test]
    fn normalizes_pinned_and_grouped_tabs_and_remaps_tracked_indices() {
        let mut tabs = vec![
            MockTab::new("a"),
            MockTab::new("b"),
            MockTab::new("c"),
            MockTab::new("d"),
        ];
        let mut groups = vec![TabGroup {
            id: "g1".into(),
            name: "API".into(),
            color: TAB_GROUP_COLORS[0].1.into(),
            collapsed: false,
        }];
        let mut tracked = [Some(2), Some(3)]; // active = c, secondary = d

        // Pin `c` -> moves to front, active tracks `c` (now 0).
        tabs[2].set_pinned(true);
        normalize_tab_order(&mut tabs, &mut groups, &mut tracked);
        let names: Vec<&str> = tabs.iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["c", "a", "b", "d"]);
        assert_eq!(tracked, [Some(0), Some(3)]);
        // Empty g1 was pruned because no tab belonged to it yet.
        assert!(groups.is_empty());

        // Create g1 and assign `b` (idx 2) and `d` (idx 3), then pin `d`.
        groups.push(TabGroup {
            id: "g1".into(),
            name: "API".into(),
            color: TAB_GROUP_COLORS[0].1.into(),
            collapsed: true,
        });
        assert!(assign_tab_to_group(
            &mut tabs,
            &mut groups,
            2,
            "g1",
            &mut tracked
        ));
        assert!(!groups[0].collapsed);
        assert!(assign_tab_to_group(
            &mut tabs,
            &mut groups,
            3,
            "g1",
            &mut tracked
        ));
        tabs[3].set_pinned(true);
        normalize_tab_order(&mut tabs, &mut groups, &mut tracked);
        let names: Vec<&str> = tabs.iter().map(|t| t.name).collect();
        // `c` stays leading pinned, `a` ungrouped, then `g1` block has pinned `d` before unpinned `b`.
        assert_eq!(names, vec!["c", "a", "d", "b"]);
        assert_eq!(tracked, [Some(0), Some(2)]);

        // Removing `d` and `b` from g1 prunes g1 and puts pinned `d` in leading pinned section.
        assert!(remove_tab_from_group(
            &mut tabs,
            &mut groups,
            2,
            &mut tracked
        ));
        let names: Vec<&str> = tabs.iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["c", "d", "a", "b"]);
        assert_eq!(tracked, [Some(0), Some(1)]);
        assert!(remove_tab_from_group(
            &mut tabs,
            &mut groups,
            3,
            &mut tracked
        ));
        assert!(groups.is_empty());
    }
}
