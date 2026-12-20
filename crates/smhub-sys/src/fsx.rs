//! File helpers: atomic replacement, optional reads, ownership.

use std::io::Write;
use std::path::Path;

use smhub_model::{Error, Result};

/// Read a file to a string; `None` when it does not exist.
pub fn read_opt(path: &Path) -> Result<Option<String>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::internal(format!("read {}: {e}", path.display()))),
    }
}

/// Read a file to a string, trimming it; `None` when missing or empty.
pub fn read_trim(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let t = s.trim();
    if t.is_empty() { None } else { Some(t.to_owned()) }
}

/// Replace a file atomically: write a temporary file next to it, flush it, rename it over the
/// old one. Keeps the old file's mode and owner when there was one: the daemon runs as root, and an
/// app that runs as another user must still be able to read and write its own file. A link stays a
/// link, and the file it names is replaced (see `link_target`).
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic_inner(path, data, None)
}

/// Like `write_atomic`, for secrets: the file has `mode` from the moment it exists, so its
/// content is never readable by others, not even briefly.
pub fn write_atomic_private(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    write_atomic_inner(path, data, Some(mode))
}

/// The file a link names, for somebody who keeps an app's settings in another place. Followed only
/// when root made the link or the file belongs to whoever made it: the daemon runs as root, and an
/// app must not lead it to a file that is not the app's. Any other link is replaced by the file.
fn link_target(path: &Path) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let link = std::fs::symlink_metadata(path).ok().filter(|m| m.file_type().is_symlink())?;
    let file = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    if link.uid() != 0 && link.uid() != file.uid() {
        return None;
    }
    std::fs::canonicalize(path).ok()
}

fn write_atomic_inner(path: &Path, data: &[u8], create_mode: Option<u32>) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let target = link_target(path);
    let path = target.as_deref().unwrap_or(path);
    let dir = path.parent().ok_or_else(|| Error::internal(format!("no folder for {}", path.display())))?;
    std::fs::create_dir_all(dir).map_err(|e| Error::internal(format!("create {}: {e}", dir.display())))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.smhubd-{}", std::process::id()));
    let old = std::fs::metadata(path).ok();
    let mode = create_mode.or_else(|| old.as_ref().map(|m| m.permissions().mode()));
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(create_mode.unwrap_or(0o666)).open(&tmp)?;
        f.write_all(data)?;
        if let Some(o) = &old {
            let new = f.metadata()?;
            if (new.uid(), new.gid()) != (o.uid(), o.gid()) {
                std::os::unix::fs::fchown(&f, Some(o.uid()), Some(o.gid()))?;
            }
        }
        // after the owner: changing that may clear bits of the mode
        if let Some(m) = mode {
            f.set_permissions(std::fs::Permissions::from_mode(m))?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::internal(format!("write {}: {e}", path.display())));
    }
    Ok(())
}

/// Write a file plainly (truncate and write), as the old backend did for most files.
pub fn write_plain(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::internal(format!("create {}: {e}", dir.display())))?;
    }
    std::fs::write(path, data).map_err(|e| Error::internal(format!("write {}: {e}", path.display())))
}

/// User and group ids of an account from `/etc/passwd`.
pub fn user_ids(passwd: &Path, user: &str) -> Option<(u32, u32, String)> {
    let text = std::fs::read_to_string(passwd).ok()?;
    for line in text.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() >= 6 && f[0] == user {
            return Some((f[2].parse().ok()?, f[3].parse().ok()?, f[5].to_owned()));
        }
    }
    None
}

/// Change the owner of a path; errors are logged, not returned.
pub fn chown(path: &Path, uid: u32, gid: u32) {
    if let Err(e) = std::os::unix::fs::chown(path, Some(uid), Some(gid)) {
        tracing::warn!("chown {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::*;

    #[test]
    fn replacing_a_file_keeps_its_owner_and_mode() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("smhub-fsx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("app.yaml");
        std::fs::write(&file, "a")?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        // only root may give a file away; without it the owner is the same before and after
        let given = std::os::unix::fs::chown(&file, Some(1000), Some(1001)).is_ok();
        let before = std::fs::metadata(&file)?;
        assert!(write_atomic(&file, b"b").is_ok());
        let after = std::fs::metadata(&file)?;
        assert_eq!(std::fs::read(&file)?, b"b");
        assert_ne!(before.ino(), after.ino());
        assert_eq!((after.uid(), after.gid(), after.mode()), (before.uid(), before.gid(), before.mode()));
        if given {
            assert_eq!((after.uid(), after.gid()), (1000, 1001));
        }
        // a secret takes the mode it is given, and keeps the owner as well
        assert!(write_atomic_private(&file, b"c", 0o640).is_ok());
        let after = std::fs::metadata(&file)?;
        assert_eq!((after.uid(), after.gid(), after.mode() & 0o777), (before.uid(), before.gid(), 0o640));
        // nothing else is left in the folder
        assert_eq!(std::fs::read_dir(&dir)?.count(), 1);
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_link_stays_a_link_unless_it_leads_to_somebody_elses_file() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("smhub-fsx-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("elsewhere"))?;
        let real = dir.join("elsewhere/app.yaml");
        let link = dir.join("app.yaml");
        std::fs::write(&real, "a")?;
        std::os::unix::fs::symlink("elsewhere/app.yaml", &link)?;
        assert!(write_atomic(&link, b"b").is_ok());
        assert!(std::fs::symlink_metadata(&link)?.file_type().is_symlink());
        assert_eq!(std::fs::read(&real)?, b"b");
        // an app's own link to its own file is followed, one to another user's file is not
        if std::os::unix::fs::lchown(&link, Some(1000), Some(1000)).is_ok() {
            std::os::unix::fs::chown(&real, Some(1000), Some(1000))?;
            assert!(write_atomic(&link, b"c").is_ok());
            assert_eq!(std::fs::read(&real)?, b"c");
            std::os::unix::fs::chown(&real, Some(0), Some(0))?;
            assert!(write_atomic(&link, b"d").is_ok());
            assert_eq!(std::fs::read(&real)?, b"c");
            assert!(std::fs::symlink_metadata(&link)?.is_file());
        }
        // a link to nothing is replaced
        let dead = dir.join("dead.yaml");
        std::os::unix::fs::symlink("gone/app.yaml", &dead)?;
        assert!(write_atomic(&dead, b"e").is_ok());
        assert_eq!(std::fs::read(&dead)?, b"e");
        std::fs::remove_dir_all(&dir)
    }
}
