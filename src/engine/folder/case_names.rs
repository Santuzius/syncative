//! Names that differ only in upper and lower case. A side that ignores case (FAT, Android's shared storage, Dropbox, OneDrive and others, see [`crate::domain::remote::ProviderKind::ignores_case`]) holds one item under all of them, while the planner compares paths exactly. Without this step a case-only rename read as a new file plus a deleted one there, and deleting the old name deleted the file under the new one.
//!
//! A side that ignores the case of ASCII letters counts as ignoring that of every letter. FAT and Android's shared storage ignore it only for some (Android for ASCII, Linux's FAT for those of its code page, so `Ä` but not `Д`), which can't be told in general, and erring this way is safe: two names taken for one are held for the user to rename at worst, while one item taken for two names reads a rename as a new file plus a deleted one. [`unify`] runs on the snapshot before planning when either side ignores case. Per set of paths that differ only in case:
//! - A side lists one item under two names it can't keep apart only from a stale view (the database's name next to a newer one from the change log): the one name the database doesn't know stands. Any other set of such names stays, and is held as below.
//! - Both sides hold the item under different names: the side whose name still matches the database's gets renamed to the other side's, which is the user's rename. Without a row to tell, the side that keeps case apart gives the name. The item and everything below it waits for the next pass.
//! - A side holds several names the other side can't keep apart: the one the other side has (or the database knows, or the first) syncs, the others are held and put to the user, who renames them or leaves them out of the sync.
//! - Otherwise the entries of both sides and their row go under one key, so the planner sees one item.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use super::planner::ancestor_in_set;
use super::snapshot::Snapshot;

/// What [`unify`] found for the planner and the applier.
#[derive(Debug, Default)]
pub(super) struct CaseNames {
    pub renames: Vec<CaseRename>,
    pub clashes: Vec<CaseClash>,
    /// Paths left alone this pass, each with everything below it: the items renamed and the names that clash.
    pub held: HashSet<String>,
}

/// One side's name brought in line with the other's.
#[derive(Debug)]
pub(super) struct CaseRename {
    /// The side renamed.
    pub local: bool,
    /// The item's path now: absolute for a local item, else the remote path.
    pub from: String,
    /// The new name, as a remote path.
    pub to: String,
    pub is_dir: bool,
    /// Every remote path of the item's spellings, whose rows (and those of everything below them) move to `to`.
    pub old: Vec<String>,
}

/// A name the side that ignores case can't keep apart from `kept`, which syncs instead.
#[derive(Debug)]
pub(super) struct CaseClash {
    /// The remote path of the name held back.
    pub path: String,
    pub kept: String,
    /// Whether the name held back is a local one (the remote ignores case) or a remote one (this folder ignores case).
    pub local: bool,
}

/// The spellings of one path on each side and in the database.
#[derive(Default)]
struct Spellings {
    local: Vec<String>,
    remote: Vec<String>,
    db: Vec<String>,
}

impl Spellings {
    fn all(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .local
            .iter()
            .chain(&self.remote)
            .chain(&self.db)
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

pub(super) fn fold(path: &str) -> String {
    path.to_lowercase()
}

/// Puts the snapshot's items that differ only in case under one key where a side ignores case, and fills [`Snapshot::case`]; see the module documentation.
pub(super) fn unify(snapshot: &mut Snapshot) {
    let (local_ci, remote_ci) = (snapshot.local_ignores_case, snapshot.remote_ignores_case);
    if !local_ci && !remote_ci {
        return;
    }
    let mut by_fold: HashMap<String, Spellings> = HashMap::new();
    for key in snapshot.local.keys() {
        by_fold
            .entry(fold(key))
            .or_default()
            .local
            .push(key.clone());
    }
    for key in snapshot.remote.keys() {
        by_fold
            .entry(fold(key))
            .or_default()
            .remote
            .push(key.clone());
    }
    for key in snapshot.db.keys() {
        by_fold.entry(fold(key)).or_default().db.push(key.clone());
    }
    let mut sets: Vec<(String, Spellings)> = by_fold
        .into_iter()
        .filter(|(_, s)| s.all().len() > 1)
        .collect();
    if sets.is_empty() {
        return;
    }
    // Folders before what is in them, so a held or renamed folder holds its contents.
    sets.sort_by(|(a, _), (b, _)| (a.matches('/').count(), a).cmp(&(b.matches('/').count(), b)));
    let mut case = CaseNames::default();
    for (_, mut s) in sets {
        s.local.sort();
        s.remote.sort();
        s.db.sort();
        let all = s.all();
        if all.iter().any(|p| ancestor_in_set(p, &case.held)) {
            case.held.extend(all);
            continue;
        }
        if local_ci {
            s.local = without_stale(&s.local, &s.db);
        }
        if remote_ci {
            s.remote = without_stale(&s.remote, &s.db);
        }
        // A side has several names left, which it keeps apart: the other side can hold only one.
        hold_clashes(&mut s.local, &s.remote, &s.db, true, &mut case);
        hold_clashes(&mut s.remote, &s.local, &s.db, false, &mut case);
        let local = s.local.first().cloned();
        let remote = s.remote.first().cloned();
        let key = match (&local, &remote) {
            (Some(l), Some(r)) if l != r => {
                let l_dir = snapshot.local[l].is_dir;
                let r_dir = snapshot.remote[r].is_dir;
                // The user's rename is the name the database doesn't know; without a row the side that keeps case apart gives the name, and of two sides that ignore case the local one.
                let rename_local = if s.db.contains(r) && !s.db.contains(l) {
                    false
                } else if s.db.contains(l) && !s.db.contains(r) {
                    true
                } else {
                    local_ci && !remote_ci
                };
                if l_dir == r_dir {
                    case.renames.push(if rename_local {
                        CaseRename {
                            local: true,
                            from: snapshot.local[l].absolute_path.clone(),
                            to: r.clone(),
                            is_dir: l_dir,
                            old: all.clone(),
                        }
                    } else {
                        CaseRename {
                            local: false,
                            from: r.clone(),
                            to: l.clone(),
                            is_dir: r_dir,
                            old: all.clone(),
                        }
                    });
                    case.held.extend(all);
                    continue;
                }
                // A file on one side, a folder on the other: one key, so the planner puts it to the user.
                if rename_local { r.clone() } else { l.clone() }
            }
            (Some(l), _) => l.clone(),
            (None, Some(r)) => r.clone(),
            (None, None) => continue,
        };
        if let Some(l) = local.filter(|l| *l != key)
            && let Some(entry) = snapshot.local.remove(&l)
        {
            snapshot.local.insert(key.clone(), entry);
        }
        if let Some(r) = remote.as_ref().filter(|r| **r != key)
            && let Some(mut item) = snapshot.remote.remove(r)
        {
            item.path = key.clone();
            snapshot.remote.insert(key.clone(), item);
        }
        // The row goes along only when both sides hold the item; with one side alone, the row of another spelling stands for a name gone on both sides, and is forgotten.
        if snapshot.local.contains_key(&key)
            && snapshot.remote.contains_key(&key)
            && !snapshot.db.contains_key(&key)
            && let Some(d) = s.db.first()
            && let Some(row) = snapshot.db.remove(d)
        {
            snapshot.db.insert(key, row);
        }
    }
    snapshot.case = case;
}

/// Keeps one of `names`, the spellings of a side that keeps case apart: the one `other` has, else the one the database knows, else the first. The others are held with a clash.
fn hold_clashes(
    names: &mut Vec<String>,
    other: &[String],
    db: &[String],
    local: bool,
    case: &mut CaseNames,
) {
    if names.len() < 2 {
        return;
    }
    let kept = names
        .iter()
        .find(|n| other.contains(n))
        .or_else(|| names.iter().find(|n| db.contains(n)))
        .unwrap_or(&names[0])
        .clone();
    for name in names.iter().filter(|n| **n != kept) {
        case.held.insert(name.clone());
        case.clashes.push(CaseClash {
            path: name.clone(),
            kept: kept.clone(),
            local,
        });
    }
    *names = vec![kept];
}

/// `names`, the spellings a side that ignores case lists, without those of a stale view: when exactly one of them is new to the database, the others are the item's old name. Anything else, such as two names the database knows both, may be two items (on a disk that keeps the case of some letters apart) and stays.
fn without_stale(names: &[String], db: &[String]) -> Vec<String> {
    let new: Vec<&String> = names.iter().filter(|n| !db.contains(n)).collect();
    if names.len() > 1 && new.len() == 1 {
        vec![new[0].clone()]
    } else {
        names.to_vec()
    }
}

/// Whether the file system of `dir` treats names that differ only in the case of ASCII letters as one name, as FAT and Android's shared storage do. Asks with the first of `samples` (paths in `dir`) whose name has ASCII letters, else with `dir` itself, else with a file it creates there and removes.
pub(super) fn ignores_case(dir: &Path, samples: impl IntoIterator<Item = PathBuf>) -> bool {
    if let Some(answer) = samples
        .into_iter()
        .find_map(|p| same_file_in_other_case(&p))
    {
        return answer;
    }
    // The folder's own name, unless it is where another file system is mounted: then its name belongs to the one above.
    if let Some(parent) = dir.parent()
        && same_device(dir, parent)
        && let Some(answer) = same_file_in_other_case(dir)
    {
        return answer;
    }
    let probe = dir.join(".syncative-case-probe");
    if std::fs::write(&probe, b"").is_err() {
        return false;
    }
    let answer = same_file_in_other_case(&probe).unwrap_or(false);
    let _ = std::fs::remove_file(&probe);
    answer
}

/// Whether `path`'s name with the case of its ASCII letters swapped leads to the same file; `None` when its name has no ASCII letters or the check fails. Other letters stay, as a file system may keep their case apart while ignoring that of ASCII letters.
fn same_file_in_other_case(path: &Path) -> Option<bool> {
    let name = path.file_name()?.to_str()?;
    let swapped: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    if swapped == name {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    match std::fs::symlink_metadata(path.with_file_name(&swapped)) {
        Ok(other) => Some(same_inode(&meta, &other)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

#[cfg(unix)]
fn same_inode(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_a: &std::fs::Metadata, _b: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_device(_a: &Path, _b: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_stale_name_gives_way_to_the_one_new_name() {
        let listed = names(&["a.txt", "A.txt"]);
        assert_eq!(
            without_stale(&listed, &names(&["a.txt"])),
            names(&["A.txt"])
        );
    }

    #[test]
    fn names_the_database_knows_both_stay() {
        let listed = names(&["д.txt", "Д.txt"]);
        assert_eq!(without_stale(&listed, &listed), listed);
        assert_eq!(without_stale(&listed, &[]), listed);
    }

    #[test]
    fn a_folder_on_this_disk_keeps_case_apart() {
        let dir = std::env::temp_dir().join(format!("syncative-case-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Д-Sample.txt"), b"").unwrap();
        let with_sample = ignores_case(&dir, [dir.join("Д-Sample.txt")]);
        let without_samples = ignores_case(&dir, []);
        std::fs::remove_dir_all(&dir).unwrap();
        // The test runs on a file system that keeps case apart (ext4, tmpfs).
        assert!(!with_sample);
        assert!(!without_samples);
    }
}
