//! Puts files shared from other apps into a synced folder, so the folder's next sync uploads them and nothing is downloaded again.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    domain::{
        ports::{BackendClient, Cancel, Repository},
        remote::Remote,
        sync::SyncDir,
    },
    services::share::free_name,
    util,
};

use super::{
    case_names, editor_temp, local_names,
    snapshot::{LeftOut, path_is_excluded},
};

/// Copies `file` into the local folder of `folder`, a remote folder that `sync_dir` holds, under its own name or the first free "name (n)", and returns the copy's path. Called right after a sync of `sync_dir`, so its local names are the remote's too; the remote is still asked, as an excluded or held back name exists only there. An error leaves nothing behind.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_shared(
    file: &Path,
    folder: &str,
    remote: &Remote,
    sync_dir: &SyncDir,
    all_sync_dirs: &[SyncDir],
    repo: &dyn Repository,
    client: &dyn BackendClient,
    cancel: &Cancel,
) -> Result<PathBuf, String> {
    let own = file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("no readable file name")?;
    // The walk of the local folder passes over such names, so the copy would never go up.
    if editor_temp::is_editor_temp(own) {
        return Err("its name is one of a temporary file".to_owned());
    }
    let left_out = LeftOut::load(sync_dir, repo, all_sync_dirs);
    let dir = local_folder(sync_dir, folder, &left_out).map_err(|err| err.to_string())?;
    let local_names = folded_names(&dir).map_err(|err| err.to_string())?;
    let mut stat_error = None;
    let name = free_name(own, |candidate| {
        if local_names.contains(&case_names::fold(&local_names::to_local(candidate))) {
            return true;
        }
        let path = if folder.is_empty() {
            candidate.to_owned()
        } else {
            format!("{folder}/{candidate}")
        };
        match client.stat(&remote.name, &path, cancel) {
            Ok(found) => found.is_some(),
            Err(err) => {
                stat_error = Some(err);
                false
            }
        }
    });
    if let Some(err) = stat_error {
        return Err(err);
    }
    let target = dir.join(&*local_names::to_local(&name));
    // The `.nomedia` of a hidden folder is left out by its own path.
    if path_is_excluded(&target.to_string_lossy(), &left_out.local_prefixes) {
        return Err("the folder leaves it out".to_owned());
    }
    // Named like a download in progress: a walk passes over it and removes one left behind.
    let part = dir.join(format!(".syncative-shared-{}.part", std::process::id()));
    copy_with_time(file, &part)
        .and_then(|()| fs::rename(&part, &target))
        .map_err(|err| {
            let _ = fs::remove_file(&part);
            err.to_string()
        })?;
    Ok(target)
}

/// The local folder of remote folder `folder`, created below the sync folder's own where it is missing.
fn local_folder(sync_dir: &SyncDir, folder: &str, left_out: &LeftOut) -> io::Result<PathBuf> {
    let mut dir = PathBuf::from(&sync_dir.local_path);
    // Never created here: it may lie on a drive that isn't mounted.
    if !dir.is_dir() {
        return Err(io::Error::other("the synced folder is missing"));
    }
    if folder == sync_dir.remote_path {
        return Ok(dir);
    }
    let relative = local_names::to_local(sync_dir.relative(folder));
    if path_is_excluded(
        &format!("{}/{relative}", sync_dir.local_path),
        &left_out.local_prefixes,
    ) {
        return Err(io::Error::other("the folder is left out of the sync"));
    }
    for part in relative.split('/') {
        let next = dir.join(part);
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_dir() => {}
            // Also a link: nothing behind it is synced.
            Ok(_) => return Err(io::Error::other(format!("'{part}' is no folder"))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if folded_names(&dir)?.contains(&case_names::fold(part)) {
                    return Err(io::Error::other(format!(
                        "'{part}' has another spelling here"
                    )));
                }
                fs::create_dir(&next)?;
            }
            Err(err) => return Err(err),
        }
        dir = next;
    }
    Ok(dir)
}

/// The names in `dir` without their case, as either side may ignore it.
fn folded_names(dir: &Path) -> io::Result<HashSet<String>> {
    fs::read_dir(dir)?
        .map(|entry| Ok(case_names::fold(&entry?.file_name().to_string_lossy())))
        .collect()
}

/// Copies `file` to `to` with its modification time. Fails when `file` is saved meanwhile, as the copy may then mix two versions.
fn copy_with_time(file: &Path, to: &Path) -> io::Result<()> {
    let before = util::file_state(file);
    // Not `fs::copy`: it takes over the file's permissions, which a download doesn't, and Android's shared storage may refuse them.
    let mut copy = fs::File::create(to)?;
    io::copy(&mut fs::File::open(file)?, &mut copy)?;
    if let Some(state) = before {
        copy.set_modified(state.modified)?;
    }
    if util::file_state(file) != before {
        return Err(io::Error::other("it changed while it was copied"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{ports::cancel_never, sync::SyncDirId},
        test_support::{FakeBackend, FakeRepo, TempDir, remote, remote_item, sync_dir},
        util::await_future,
    };

    struct Rig {
        source: TempDir,
        local: TempDir,
        repo: FakeRepo,
        client: FakeBackend,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                source: TempDir::new("place_src"),
                local: TempDir::new("place"),
                repo: FakeRepo::new(),
                client: FakeBackend::default(),
            }
        }

        /// Shares a file `name` into remote folder `folder`; the sync folder holds the whole remote.
        fn share(&self, name: &str, folder: &str) -> Result<String, String> {
            let file = self.source.write_file(name, b"shared");
            let inner = sync_dir(2, 1, "/nowhere", "Inner");
            let dirs = [sync_dir(1, 1, self.local.as_str(), ""), inner];
            let placed = place_shared(
                &file,
                folder,
                &remote(1, "One"),
                &dirs[0],
                &dirs,
                &self.repo,
                &self.client,
                &cancel_never(),
            )?;
            assert_eq!(fs::read(&placed).unwrap(), b"shared");
            assert_eq!(util::file_state(&placed), util::file_state(&file));
            let relative = placed.strip_prefix(&self.local.path).unwrap();
            Ok(relative.to_str().unwrap().to_owned())
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.local.path)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn a_shared_file_gets_a_name_free_on_both_sides() {
        let rig = Rig::new();
        assert_eq!(rig.share("a.txt", "").unwrap(), "a.txt");
        assert_eq!(rig.share("a.txt", "").unwrap(), "a (1).txt");
        // Taken in other case, which some remotes and file systems don't keep apart.
        assert_eq!(rig.share("A.txt", "").unwrap(), "A (2).txt");
        let item = remote_item("New/b.txt", false, 0);
        rig.client.set_stat("New/b.txt", Ok(Some(item)));
        assert_eq!(rig.share("b.txt", "New").unwrap(), "New/b (1).txt");
        assert_eq!(rig.names(), ["A (2).txt", "New", "a (1).txt", "a.txt"]);
    }

    #[test]
    fn what_the_folder_does_not_sync_is_refused() {
        let rig = Rig::new();
        await_future(rig.repo.insert_exclusion(SyncDirId(1), "Videos".to_owned())).unwrap();
        rig.local.write_file("photos/a.jpg", b"a");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&rig.source.path, rig.local.path.join("link")).unwrap();
        for (name, folder) in [
            ("a.txt", "Videos"),
            ("a.txt", "Videos/Raw"),
            ("a.txt", "Inner"),
            ("a.txt", "Photos"),
            ("a.txt", "link"),
            ("a.part", ""),
        ] {
            assert!(rig.share(name, folder).is_err(), "{name} in '{folder}'");
        }
        assert_eq!(rig.names(), ["link", "photos"]);
    }

    #[test]
    fn nothing_is_copied_when_the_remote_cannot_say_or_the_folder_is_missing() {
        let rig = Rig::new();
        rig.client.set_stat("a.txt", Err("timeout".to_owned()));
        assert_eq!(rig.share("a.txt", "").unwrap_err(), "timeout");
        assert!(rig.names().is_empty());
        fs::remove_dir(&rig.local.path).unwrap();
        assert!(rig.share("b.txt", "").is_err());
        assert!(!rig.local.path.exists());
    }
}
