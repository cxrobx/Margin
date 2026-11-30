//! Folders nest up to three levels (`shared/folders.mjs`), and the note and
//! tab orders (`shared/order.mjs`).

use crate::model::{Divider, Folder, Note};
use std::collections::{HashMap, HashSet};

pub const MAX_FOLDER_DEPTH: usize = 3;

pub fn children_of<'a>(folders: &'a [Folder], parent: Option<&str>) -> Vec<&'a Folder> {
    folders.iter().filter(|f| f.parent_id.as_deref() == parent).collect()
}

/// The folders from the top level down to `id`, or none for All, Pinned and Trash.
pub fn folder_path<'a>(folders: &'a [Folder], id: &str) -> Vec<&'a Folder> {
    let by_id: HashMap<&str, &Folder> = folders.iter().map(|f| (f.id.as_str(), f)).collect();
    let mut path = Vec::new();
    let mut current = by_id.get(id).copied();
    while let Some(f) = current {
        if path.len() > folders.len() {
            break;
        }
        path.insert(0, f);
        current = f.parent_id.as_deref().and_then(|p| by_id.get(p).copied());
    }
    path
}

pub fn folder_depth(folders: &[Folder], id: &str) -> usize {
    folder_path(folders, id).len()
}

pub fn descendant_ids(folders: &[Folder], id: &str) -> HashSet<String> {
    let mut ids = HashSet::from([id.to_string()]);
    let mut grew = true;
    while grew {
        grew = false;
        for f in folders {
            if let Some(p) = &f.parent_id {
                if ids.contains(p) && !ids.contains(&f.id) {
                    ids.insert(f.id.clone());
                    grew = true;
                }
            }
        }
    }
    ids
}

pub fn subtree_height(folders: &[Folder], id: &str) -> usize {
    1 + children_of(folders, Some(id)).iter().map(|c| subtree_height(folders, &c.id)).max().unwrap_or(0)
}

/// Where `id` may move: never into itself or a descendant, never past the depth cap.
pub fn can_place(folders: &[Folder], id: Option<&str>, parent: Option<&str>) -> bool {
    let Some(parent) = parent else { return true };
    if !folders.iter().any(|f| f.id == parent) {
        return false;
    }
    if let Some(id) = id {
        if descendant_ids(folders, id).contains(parent) {
            return false;
        }
    }
    folder_depth(folders, parent) + id.map_or(1, |id| subtree_height(folders, id)) <= MAX_FOLDER_DEPTH
}

pub fn validate_folder_tree(folders: &[Folder]) -> Result<(), String> {
    let ids: HashSet<&str> = folders.iter().map(|f| f.id.as_str()).collect();
    for f in folders {
        if let Some(p) = &f.parent_id {
            if !ids.contains(p.as_str()) {
                return Err(format!("The folder “{}” refers to a missing parent folder.", f.name));
            }
        }
        if f.id == "inbox" && f.parent_id.is_some() {
            return Err("The Inbox must stay at the top level.".into());
        }
        let mut seen = HashSet::new();
        let mut current = Some(f);
        while let Some(c) = current {
            let Some(p) = &c.parent_id else { break };
            if !seen.insert(c.id.clone()) {
                return Err(format!("The folder “{}” is inside itself.", f.name));
            }
            current = folders.iter().find(|v| &v.id == p);
        }
        if folder_depth(folders, &f.id) > MAX_FOLDER_DEPTH {
            return Err(format!("Folders nest up to {MAX_FOLDER_DEPTH} levels deep."));
        }
    }
    Ok(())
}

/// A name no sibling already uses, for folders that move up when a parent is removed.
pub fn unique_name(siblings: &[&Folder], name: &str, suffix: &str) -> String {
    let taken: HashSet<String> = siblings.iter().map(|f| f.name.to_lowercase()).collect();
    if !taken.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    let mut index = 1;
    loop {
        let n = if index > 1 { format!(" {index}") } else { String::new() };
        let candidate = format!("{} ({suffix}{n})", crate::model::slice16(name, 180));
        if !taken.contains(&candidate.to_lowercase()) {
            return candidate;
        }
        index += 1;
    }
}

/// Every folder in tab order, parents before their children.
pub fn folder_tree(folders: &[Folder]) -> Vec<&Folder> {
    fn visit<'a>(folders: &'a [Folder], parent: Option<&str>, out: &mut Vec<&'a Folder>) {
        for f in children_of(folders, parent) {
            out.push(f);
            visit(folders, Some(&f.id), out);
        }
    }
    let mut out = Vec::new();
    visit(folders, None, &mut out);
    out
}

// ---------- order ----------

/// Keep the original pinned/recent order until the first manual move.
pub fn order_notes<'a>(notes: impl IntoIterator<Item = &'a Note>, order: &[String]) -> Vec<&'a Note> {
    let positions: HashMap<&str, usize> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut out: Vec<&Note> = notes.into_iter().collect();
    let pos = |n: &Note| positions.get(n.id.as_str()).copied().unwrap_or(order.len());
    out.sort_by(|a, b| pos(a).cmp(&pos(b)).then(b.pinned.cmp(&a.pinned)).then(b.updated_at.cmp(&a.updated_at)));
    out
}

/// "all" first, then the folders, in the saved tab order.
pub fn order_tabs(folders: &[Folder], order: &[String]) -> Vec<String> {
    let positions: HashMap<&str, usize> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut tabs: Vec<String> = std::iter::once("all".to_string()).chain(folders.iter().map(|f| f.id.clone())).collect();
    tabs.sort_by_key(|id| positions.get(id.as_str()).copied().unwrap_or(order.len()));
    tabs
}

pub fn move_item(ids: &[String], id: &str, target: &str, placement: &str) -> Result<Vec<String>, String> {
    if placement != "before" && placement != "after" {
        return Err("Choose before or after the drop target.".into());
    }
    if !ids.iter().any(|v| v == id) || !ids.iter().any(|v| v == target) {
        return Err("The item was removed. Try dragging again.".into());
    }
    if id == target {
        return Ok(ids.to_vec());
    }
    let mut next: Vec<String> = ids.iter().filter(|v| *v != id).cloned().collect();
    let at = next.iter().position(|v| v == target).unwrap() + usize::from(placement == "after");
    next.insert(at, id.to_string());
    Ok(next)
}

/// Note ids with section dividers placed among them by their noteOrder
/// positions, as `withDividers` does. Items without a position stay put.
pub fn with_dividers(items: &[String], dividers: &[Divider], order: &[String]) -> Vec<String> {
    let positions: HashMap<&str, usize> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut placed: Vec<&Divider> = dividers.iter().filter(|d| positions.contains_key(d.id.as_str())).collect();
    placed.sort_by_key(|d| positions[d.id.as_str()]);
    let mut out = Vec::new();
    let mut next = 0;
    for item in items {
        let position = positions.get(item.as_str()).copied().unwrap_or(usize::MAX);
        while next < placed.len() && positions[placed[next].id.as_str()] < position {
            out.push(placed[next].id.clone());
            next += 1;
        }
        out.push(item.clone());
    }
    out.extend(placed[next..].iter().map(|d| d.id.clone()));
    out
}

/// Sort folders into the order of `tab_order`, keeping unknown ones stable.
pub fn sort_folders(folders: &mut [Folder], tab_order: &[String]) {
    let positions: HashMap<&str, usize> = tab_order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    folders.sort_by_key(|f| positions.get(f.id.as_str()).copied().unwrap_or(usize::MAX));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: &str, parent: Option<&str>) -> Folder {
        Folder { id: id.into(), name: id.into(), color: "paper".into(), parent_id: parent.map(Into::into), icon: None, icon_color: None }
    }

    #[test]
    fn nesting_is_capped_and_loops_are_refused() {
        let folders = vec![f("a", None), f("b", Some("a")), f("c", Some("b")), f("d", None)];
        assert!(!can_place(&folders, None, Some("c")), "a fourth level");
        assert!(can_place(&folders, None, Some("b")));
        assert!(!can_place(&folders, Some("a"), Some("c")), "inside its own descendant");
        assert!(!can_place(&folders, Some("a"), Some("d")), "would be four deep");
        assert!(validate_folder_tree(&folders).is_ok());
        assert!(validate_folder_tree(&[f("x", Some("y"))]).is_err());
    }

    #[test]
    fn moving_and_dividers() {
        let ids: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(move_item(&ids, "c", "a", "before").unwrap(), ["c", "a", "b"]);
        assert_eq!(move_item(&ids, "a", "c", "after").unwrap(), ["b", "c", "a"]);
        assert!(move_item(&ids, "a", "z", "after").is_err());
        let d = Divider { id: "d".into(), view: "all".into(), label: String::new() };
        let order: Vec<String> = ["a", "d", "b"].iter().map(|s| s.to_string()).collect();
        assert_eq!(with_dividers(&ids, &[d], &order), ["a", "d", "b", "c"]);
    }

    #[test]
    fn unique_names_add_a_suffix() {
        let a = f("Notes", None);
        assert_eq!(unique_name(&[&a], "Notes", "from Work"), "Notes (from Work)");
        assert_eq!(unique_name(&[&a], "Other", "from Work"), "Other");
    }
}
