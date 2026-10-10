//! Reading the change set of a commit from a git repository, without running git.

use std::path::Path;

use gix::object::tree::diff::ChangeDetached;

/// One changed file of a commit, with its contents before and after it.
/// An added file has an empty `old`, a deleted one an empty `new`.
#[derive(Debug, Clone)]
pub struct ChangedFile {
    pub path: String,
    pub old: String,
    pub new: String,
}

impl ChangedFile {
    pub fn as_pair(&self) -> crate::FilePair<'_> {
        crate::FilePair {
            path: &self.path,
            old: &self.old,
            new: &self.new,
        }
    }
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// The text files changed by `revisions`, sorted by path: a commit compared to its
/// first parent, or `from..to` comparing the trees of two commits. Renames are not
/// tracked, so a renamed file is a deletion and an addition; binary files are left out.
pub fn commit_changes(repository: &Path, revisions: &str) -> Result<Vec<ChangedFile>, Error> {
    let repo = gix::discover(repository)?;
    let commit_of = |revision: &str| -> Result<gix::Commit<'_>, Error> {
        Ok(repo
            .rev_parse_single(revision)?
            .object()?
            .peel_to_commit()?)
    };
    let (old_tree, new_tree) = match revisions.split_once("..") {
        Some((from, to)) => (Some(commit_of(from)?.tree()?), commit_of(to)?.tree()?),
        None => {
            let commit = commit_of(revisions)?;
            let old_tree = match commit.parent_ids().next() {
                Some(parent) => Some(parent.object()?.peel_to_commit()?.tree()?),
                None => None,
            };
            (old_tree, commit.tree()?)
        }
    };
    let changes = repo.diff_tree_to_tree(
        old_tree.as_ref(),
        Some(&new_tree),
        Some(gix::diff::Options::default()),
    )?;

    let read = |id: gix::ObjectId| -> Result<Option<String>, Error> {
        let blob = repo.find_blob(id)?;
        if blob.data.contains(&0) {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&blob.data).into_owned()))
    };
    let mut files = Vec::new();
    for change in changes {
        let (location, old, new) = match change {
            ChangeDetached::Addition {
                location,
                entry_mode,
                id,
                ..
            } if entry_mode.is_blob() => (location, None, Some(id)),
            ChangeDetached::Deletion {
                location,
                entry_mode,
                id,
                ..
            } if entry_mode.is_blob() => (location, Some(id), None),
            ChangeDetached::Modification {
                location,
                previous_entry_mode,
                previous_id,
                entry_mode,
                id,
            } if previous_entry_mode.is_blob() || entry_mode.is_blob() => (
                location,
                previous_entry_mode.is_blob().then_some(previous_id),
                entry_mode.is_blob().then_some(id),
            ),
            _ => continue,
        };
        let old = match old {
            Some(id) => read(id)?,
            None => Some(String::new()),
        };
        let new = match new {
            Some(id) => read(id)?,
            None => Some(String::new()),
        };
        if let (Some(old), Some(new)) = (old, new) {
            files.push(ChangedFile {
                path: location.to_string(),
                old,
                new,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}
