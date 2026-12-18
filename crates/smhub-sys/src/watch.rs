//! Waiting for file system changes with inotify instead of polling (decision D17).

use std::path::PathBuf;

use futures_util::StreamExt;
use inotify::{Inotify, WatchMask};
use tokio::sync::mpsc;

/// Watch paths (files or folders) and send a unit on every change, beginning with the first one
/// after this returns. The task ends when the receiver is dropped. Paths that do not exist are
/// skipped.
pub fn watch(paths: Vec<PathBuf>, mask: WatchMask) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel(8);
    let Ok(ino) = Inotify::init() else {
        tracing::warn!("inotify is not available");
        return rx;
    };
    let mut any = false;
    for p in &paths {
        if ino.watches().add(p, mask).is_ok() {
            any = true;
        }
    }
    if !any {
        return rx;
    }
    tokio::spawn(async move {
        let buf = vec![0u8; 4096];
        let Ok(mut stream) = ino.into_event_stream(buf) else { return };
        while let Some(ev) = stream.next().await {
            if ev.is_err() {
                break;
            }
            match tx.try_send(()) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(())) => {}
                Err(mpsc::error::TrySendError::Closed(())) => break,
            }
        }
    });
    rx
}

/// The usual mask for "a file in this folder or the file itself changed".
pub fn changes() -> WatchMask {
    WatchMask::MODIFY | WatchMask::CREATE | WatchMask::DELETE | WatchMask::MOVED_TO | WatchMask::MOVED_FROM | WatchMask::CLOSE_WRITE
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A change right after `watch` returns arrives, before the task that passes it on has run:
    /// who watches first and reads then misses nothing.
    #[tokio::test]
    async fn watching_begins_before_it_returns() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("smhub-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        for n in 0..50 {
            let mut rx = watch(vec![dir.clone()], changes());
            std::fs::write(dir.join(format!("f{n}")), "x")?;
            assert!(matches!(tokio::time::timeout(Duration::from_secs(5), rx.recv()).await, Ok(Some(()))), "change {n} was missed");
        }
        // nothing to watch: the channel is closed, nobody waits
        assert!(watch(vec![dir.join("none")], changes()).recv().await.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
