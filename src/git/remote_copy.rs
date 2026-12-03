//! Remote repositories looked at without being cloned into the user's
//! folders.
//!
//! A remote copy is a bare repository in Rama's own folder holding the
//! commits and the folder trees but no file contents (`--filter=blob:none`):
//! a fraction of a clone, and nothing on disk to edit. Git fetches a file's
//! contents the first time something shows it, a diff, and keeps it. The
//! copy's branches are the remote's (`refs/heads/*` follows the remote's
//! heads), so the graph reads the remote as it is, and a fetch brings it up
//! to date.
//!
//! Rama opens a copy read-only: nothing that writes is offered on one.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::command::git;

/// The filter a copy is made with, and fetched with after.
const FILTER: &str = "--filter=blob:none";
/// Where a copy's branches are kept: as the remote's own heads.
const FOLLOW_HEADS: &str = "+refs/heads/*:refs/heads/*";

/// The folder every copy lives under.
pub fn root() -> PathBuf {
    crate::settings::remotes_dir()
}

/// Whether `path` is a remote copy rather than a checkout.
pub fn is_copy(path: &str) -> bool {
    Path::new(path).starts_with(root())
}

/// Where the copy of `url` lives: `github.com/owner/repo` under [`root`],
/// so the same repository is one copy whichever way its URL is spelt.
pub fn folder_for(url: &str) -> Option<PathBuf> {
    let relative = match super::forge::hosted(url) {
        Some(hosted) => format!("{}/{}/{}", hosted.host, hosted.owner, hosted.repo),
        None => plain_location(url)?,
    };
    let mut folder = root();
    for segment in relative.split('/') {
        // A URL is input: nothing in it may climb out of the copies' folder.
        if segment.is_empty() || segment == "." || segment == ".." {
            continue;
        }
        folder.push(segment);
    }
    (folder != root()).then_some(folder)
}

/// A URL Rama knows no forge for, as a relative path: scheme, user and port
/// dropped, every character that is not plain replaced.
fn plain_location(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, rest)| rest);
    let rest = rest.replacen(':', "/", 1);
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    let safe: String = rest
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' | '/' => character,
            _ => '_',
        })
        .collect();
    let safe = safe.trim_matches('/').to_string();
    (!safe.is_empty()).then_some(safe)
}

/// The copy of `url`: made if there is none, brought up to date if there is.
/// Returns its folder.
pub fn open(url: &str) -> Result<PathBuf> {
    let url = url.trim();
    if url.is_empty() {
        bail!("no repository url");
    }
    let Some(folder) = folder_for(url) else {
        bail!("`{url}` does not name a repository");
    };
    if folder.join("HEAD").is_file() {
        update(&folder)?;
        return Ok(folder);
    }
    let parent = folder.parent().expect("a copy's folder is under the root");
    std::fs::create_dir_all(parent)?;
    // Made beside its place and moved in once whole, so a clone cut short
    // never looks like a copy.
    let partial = folder.with_extension("partial");
    if partial.exists() {
        std::fs::remove_dir_all(&partial)?;
    }
    let made = (|| -> Result<()> {
        let target = partial.to_string_lossy();
        git(
            parent,
            &["clone", "--bare", "--quiet", FILTER, "--", url, &target],
        )?;
        git(&partial, &["config", "remote.origin.fetch", FOLLOW_HEADS])?;
        Ok(())
    })();
    if let Err(error) = made {
        std::fs::remove_dir_all(&partial).ok();
        return Err(error);
    }
    std::fs::rename(&partial, &folder)?;
    Ok(folder)
}

/// Bring a copy up to date: the remote's branches as they are now, gone
/// ones dropped, and its tags.
pub fn update(folder: &Path) -> Result<()> {
    git(
        folder,
        &["fetch", "--quiet", "--prune", "--tags", FILTER, "origin"],
    )?;
    Ok(())
}

/// Where the copy came from.
pub fn url_of(folder: &Path) -> Option<String> {
    git(folder, &["remote", "get-url", "origin"])
        .ok()
        .filter(|url| !url.is_empty())
}

/// What the copy takes on disk, in bytes.
pub fn size(folder: &Path) -> u64 {
    fn walk(path: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(path) else {
            return 0;
        };
        entries
            .flatten()
            .map(|entry| match entry.file_type() {
                Ok(kind) if kind.is_dir() => walk(&entry.path()),
                Ok(_) => entry.metadata().map_or(0, |meta| meta.len()),
                Err(_) => 0,
            })
            .sum()
    }
    walk(folder)
}

/// A size the way a list says it: `840 KB`, `2.2 MB`, `1.3 GB`.
pub fn short_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let bytes = bytes as f64;
    if bytes < KB * KB {
        format!("{:.0} KB", (bytes / KB).max(1.0))
    } else if bytes < KB * KB * KB {
        format!("{:.1} MB", bytes / (KB * KB))
    } else {
        format!("{:.1} GB", bytes / (KB * KB * KB))
    }
}

/// Delete a copy. Refused for anything outside the copies' folder: this
/// removes a whole tree, and a path is never trusted to be one of ours.
pub fn remove(folder: &Path) -> Result<()> {
    if !folder.starts_with(root()) || folder == root() {
        bail!("{} is not a remote copy", folder.display());
    }
    std::fs::remove_dir_all(folder)?;
    // Leave no empty owner and host folders behind.
    let mut parent = folder.parent();
    while let Some(dir) = parent.filter(|dir| *dir != root() && dir.starts_with(root())) {
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_repo::TestRepo;

    #[test]
    fn a_repository_has_one_folder_whatever_its_url() {
        let https = folder_for("https://github.com/Owner/Repo.git").unwrap();
        let ssh = folder_for("git@github.com:Owner/Repo.git").unwrap();
        assert_eq!(https, ssh);
        assert!(https.starts_with(root()));
        assert!(
            https.ends_with("github.com/Owner/Repo") || https.ends_with("github.com/owner/repo")
        );
    }

    #[test]
    fn an_unknown_host_is_kept_inside_the_copies_folder() {
        let folder = folder_for("ssh://me@git.example.com:2222/../../team/app.git").unwrap();
        assert!(folder.starts_with(root()));
        assert!(!folder.to_string_lossy().contains(".."));
        assert!(folder_for("   ").is_none());
    }

    #[test]
    fn a_copy_holds_the_history_follows_the_remote_and_goes_away() {
        let remote = TestRepo::new();
        remote.commit("first");
        remote.git(&["branch", "feature"]);
        let url = format!("file://{}", remote.path().display());

        let folder = open(&url).expect("the copy");
        assert!(is_copy(&folder.to_string_lossy()));
        let log = git(&folder, &["log", "--format=%s", "--all"]).unwrap();
        assert_eq!(log.trim(), "first");
        // No working tree: a copy is bare.
        let bare = git(&folder, &["rev-parse", "--is-bare-repository"]).unwrap();
        assert_eq!(bare.trim(), "true");

        // The remote moves on, and a branch goes: opening again follows.
        remote.commit("second");
        remote.git(&["branch", "-D", "feature"]);
        let again = open(&url).expect("the copy again");
        assert_eq!(again, folder);
        let log = git(&folder, &["log", "--format=%s", "--all"]).unwrap();
        assert!(log.starts_with("second"));
        let heads = git(
            &folder,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )
        .unwrap();
        assert!(
            !heads.contains("feature"),
            "a branch gone from the remote is gone here"
        );
        assert_eq!(url_of(&folder).as_deref(), Some(url.as_str()));
        assert!(size(&folder) > 0);

        remove(&folder).expect("removed");
        assert!(!folder.exists());
    }

    #[test]
    fn only_a_copy_can_be_removed() {
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(remove(elsewhere.path()).is_err());
        assert!(elsewhere.path().exists());
        assert!(remove(&root()).is_err());
    }

    #[test]
    fn sizes_read_short() {
        assert_eq!(short_size(500), "1 KB");
        assert_eq!(short_size(860 * 1024), "860 KB");
        assert_eq!(short_size(2_306_867), "2.2 MB");
        assert_eq!(short_size(1_395_864_371), "1.3 GB");
    }
}
