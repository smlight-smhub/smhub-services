//! For tests only; `smhub-api`'s tests include this file too.

use std::io::{Error, Result, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// Write an executable stand-in for a command.
///
/// A child process writes it. If the test program itself had the file open for writing, a
/// process that another test starts in that moment would inherit the open file, and running the
/// script would fail with "Text file busy".
pub fn script(path: &Path, text: &str) -> Result<()> {
    let mut c = Command::new("sh").args(["-c", "cat > \"$0\" && chmod 755 \"$0\""]).arg(path).stdin(Stdio::piped()).spawn()?;
    if let Some(mut i) = c.stdin.take() {
        i.write_all(text.as_bytes())?;
    }
    if c.wait()?.success() { Ok(()) } else { Err(Error::other(format!("could not write {}", path.display()))) }
}
