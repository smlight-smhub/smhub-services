//! SSH access: three `sshd_config` directives, edited line by line with sshd's own reading rules,
//! and the device user's `authorized_keys` (reference §4.10, §16). Unlike the old code, the key
//! file and folder get the owner and modes sshd expects.

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smhub_model::{Error, Result};

use crate::{DEVICE_USER, Sys, fsx};

pub const SSHD_CONFIG: &str = "/etc/ssh/sshd_config";

#[derive(Debug, Clone, Serialize)]
pub struct Key {
    pub fingerprint: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub comment: Option<String>,
    #[serde(skip)]
    pub line: String,
    /// Whether the key keeps the way in open on its own (`options_count`). Only these count for
    /// the lock-out rules.
    #[serde(skip)]
    pub counts: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SshAccess {
    pub password_auth: bool,
    pub root_login: RootLogin,
    pub pubkey_auth: bool,
}

/// Whether root may sign in over SSH: `PermitRootLogin` `yes`, `prohibit-password` (keys only;
/// also read from `without-password` and `forced-commands-only`, and sshd's default when the
/// file has no line) or `no`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootLogin {
    On,
    KeyOnly,
    Off,
}

impl RootLogin {
    /// The state a `PermitRootLogin` value gives (`None`: no line, sshd's default).
    pub fn from_sshd(value: Option<&str>) -> Self {
        match value.map(str::to_ascii_lowercase).as_deref() {
            Some("yes") => Self::On,
            None | Some("prohibit-password" | "without-password" | "forced-commands-only") => Self::KeyOnly,
            Some(_) => Self::Off,
        }
    }

    fn sshd_value(self) -> &'static str {
        match self {
            Self::On => "yes",
            Self::KeyOnly => "prohibit-password",
            Self::Off => "no",
        }
    }
}

/// Refuse an SSH change that would leave the device user without a way in: both ways off, or
/// password sign-in off without a usable key (`usable_keys`, see `Key::counts`). Root's keys
/// are not the hub's to manage (only the device user's file is), so root's own way in is not
/// guarded: "key only" is more open than "off", which these rules already allow. "Key only"
/// is refused while key sign-in is off, as root could then not sign in at all.
pub fn check_ssh_change(current: &SshAccess, password: Option<bool>, root: Option<RootLogin>, pubkey: Option<bool>, usable_keys: usize) -> Result<()> {
    let pw = password.unwrap_or(current.password_auth);
    let pk = pubkey.unwrap_or(current.pubkey_auth);
    if !pw && !pk {
        return Err(Error::invalid("password_auth", "keep at least one way to sign in over SSH"));
    }
    if !pw && usable_keys == 0 {
        return Err(Error::invalid("password_auth", "add a public key before switching password sign-in off"));
    }
    if root == Some(RootLogin::KeyOnly) && !pk {
        return Err(Error::invalid("root_login", "root can sign in only with a key, and key sign-in is off; turn key sign-in on first"));
    }
    Ok(())
}

const KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// Reads the SSH wire format: big-endian lengths, then bytes.
struct Wire<'a>(&'a [u8]);

impl<'a> Wire<'a> {
    fn string(&mut self) -> Option<&'a [u8]> {
        let (len, rest) = self.0.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
        if len > rest.len() {
            return None;
        }
        let (s, rest) = rest.split_at(len);
        self.0 = rest;
        Some(s)
    }

    fn end(&self) -> bool {
        self.0.is_empty()
    }
}

fn ecdsa_point(w: &mut Wire<'_>, curve: &str) -> Option<()> {
    let len = match curve {
        "nistp256" => 65,
        "nistp384" => 97,
        "nistp521" => 133,
        _ => return None,
    };
    let q = (w.string()? == curve.as_bytes()).then(|| w.string()).flatten()?;
    (q.len() == len && q.first() == Some(&4)).then_some(())
}

fn sk_application(w: &mut Wire<'_>) -> Option<()> {
    let app = w.string()?;
    (!app.is_empty() && !app.contains(&0) && std::str::from_utf8(app).is_ok()).then_some(())
}

/// Whether a key blob is a well-formed public key of `kind`: the type inside matches and the
/// key has the length its type needs.
fn blob_ok(kind: &str, blob: &[u8]) -> bool {
    let mut w = Wire(blob);
    if w.string() != Some(kind.as_bytes()) {
        return false;
    }
    let ok = match kind {
        "ssh-ed25519" => w.string().is_some_and(|k| k.len() == 32),
        "ssh-rsa" => {
            let e = w.string();
            let n = w.string();
            e.is_some_and(|e| !e.is_empty()) && n.is_some_and(|n| n.len() > 1)
        }
        "ecdsa-sha2-nistp256" => ecdsa_point(&mut w, "nistp256").is_some(),
        "ecdsa-sha2-nistp384" => ecdsa_point(&mut w, "nistp384").is_some(),
        "ecdsa-sha2-nistp521" => ecdsa_point(&mut w, "nistp521").is_some(),
        "sk-ssh-ed25519@openssh.com" => w.string().is_some_and(|k| k.len() == 32) && sk_application(&mut w).is_some(),
        "sk-ecdsa-sha2-nistp256@openssh.com" => ecdsa_point(&mut w, "nistp256").is_some() && sk_application(&mut w).is_some(),
        _ => false,
    };
    ok && w.end()
}

fn is_sep(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Split off the first field (separators are ASCII space and tab only).
fn field(s: &str) -> (&str, &str) {
    match s.find(is_sep) {
        Some(i) => (&s[..i], s[i..].trim_start_matches(is_sep)),
        None => (s, ""),
    }
}

/// Where the options before a key end: the first space or tab outside double quotes.
fn options_end(s: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
        } else if c == '"' {
            quoted = true;
        } else if is_sep(c) {
            return (i > 0).then_some(i);
        }
    }
    None
}

/// Options sshd knows, without a value and with one. With any other option, or one written wrongly,
/// sshd does not take the key at all.
const FLAGS: &[&str] = &["agent-forwarding", "port-forwarding", "pty", "user-rc", "x11-forwarding", "restrict", "no-touch-required", "verify-required"];
const WITH_VALUE: &[&str] = &["command", "environment", "from", "permitlisten", "permitopen", "principals", "tunnel"];

/// Whether a key with these options keeps the way in open on its own: all of them are known and
/// well formed, and none can end the key's use (`cert-authority`, `expiry-time`).
fn options_count(opts: &str) -> bool {
    let mut items = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in opts.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                items.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(i) = items.last_mut() {
            i.push(c);
        }
    }
    !quoted
        && items.iter().all(|i| match i.split_once('=') {
            Some((k, v)) => WITH_VALUE.contains(&k.to_ascii_lowercase().as_str()) && v.len() > 2 && v.starts_with('"') && v.ends_with('"'),
            None => {
                let k = i.to_ascii_lowercase();
                let name = k.strip_prefix("no-").filter(|n| FLAGS[..5].contains(n)).unwrap_or(&k);
                FLAGS.contains(&name)
            }
        })
}

/// Parse one `authorized_keys` line. `options` allows options before the key type (as a file may
/// hold them); a key someone adds has none. Certificates and malformed keys are not keys.
pub fn parse_key_line(line: &str, options: bool) -> Option<Key> {
    let l = line.trim_matches(|c| is_sep(c) || c == '\r');
    if l.is_empty() || l.starts_with('#') || l.contains(['\n', '\r']) {
        return None;
    }
    let (first, _) = field(l);
    let (opts, rest) = if KEY_TYPES.contains(&first) {
        (None, l)
    } else if options {
        let end = options_end(l)?;
        (Some(&l[..end]), l[end..].trim_start_matches(is_sep))
    } else {
        return None;
    };
    let (kind, rest) = field(rest);
    if !KEY_TYPES.contains(&kind) {
        return None;
    }
    let (b64, comment) = field(rest);
    let blob = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    if !blob_ok(kind, &blob) {
        return None;
    }
    let fp = base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&blob));
    let counts = opts.is_none_or(options_count);
    let comment = Some(comment.trim_end_matches(is_sep).to_owned()).filter(|c| !c.is_empty());
    Some(Key { fingerprint: format!("SHA256:{fp}"), kind: kind.to_owned(), comment, line: l.to_owned(), counts })
}

/// Parse a key someone adds: one line, no options.
pub fn parse_key(line: &str) -> Option<Key> {
    parse_key_line(line, false)
}

/// One active `sshd_config` line: the keyword in lower case, and its first argument without
/// simple double quotes. sshd allows `Keyword value` and `Keyword=value`.
fn directive(line: &str) -> Option<(String, String)> {
    let t = line.trim_matches(|c| is_sep(c) || c == '\r');
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let end = t.find(|c| is_sep(c) || c == '=').unwrap_or(t.len());
    let rest = t[end..].trim_start_matches(is_sep);
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start_matches(is_sep);
    let value = match rest.strip_prefix('"') {
        Some(q) => q.split('"').next().unwrap_or(""),
        None => field(rest).0,
    };
    Some((t[..end].to_ascii_lowercase(), value.to_owned()))
}

/// The global value of a directive: the first one before any `Match` line (sshd's rule).
fn global(lines: &[&str], keyword: &str) -> Option<String> {
    let k = keyword.to_ascii_lowercase();
    lines.iter().filter_map(|l| directive(l)).take_while(|(kw, _)| kw != "match").find(|(kw, _)| *kw == k).map(|(_, v)| v)
}

/// The patterns of an `Include` line, quotes off.
fn include_patterns(line: &str) -> Vec<String> {
    let t = line.trim_matches(|c| is_sep(c) || c == '\r');
    let rest = t.get("include".len()..).unwrap_or("").trim_start_matches(|c| is_sep(c) || c == '=');
    rest.split(is_sep).map(|p| p.trim_matches('"').to_owned()).filter(|p| !p.is_empty()).collect()
}

/// Whether a file name fits a pattern with `*` and `?`.
fn fits_pattern(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.split_first(), name.split_first()) {
        (None, None) => true,
        (Some((b'*', p)), _) => (0..=name.len()).any(|i| fits_pattern(p, &name[i..])),
        (Some((b'?', p)), Some((_, n))) => fits_pattern(p, n),
        (Some((a, p)), Some((b, n))) => a == b && fits_pattern(p, n),
        _ => false,
    }
}

/// Set a global directive in `lines`. An existing global line is changed in place (keyword,
/// spacing and indentation kept); else a commented-out `#Keyword` line in the global part is
/// turned on; else a new line goes before the first `Include` or `Match`, or at the end.
/// A value sshd has by default adds no line, unless an included file may say otherwise.
fn set_directive(lines: &mut Vec<String>, keyword: &str, value: &str) {
    let k = keyword.to_ascii_lowercase();
    let parsed: Vec<Option<(String, String)>> = lines.iter().map(|l| directive(l)).collect();
    let match_at = parsed.iter().position(|d| d.as_ref().is_some_and(|(kw, _)| kw == "match")).unwrap_or(lines.len());
    let include_at = parsed[..match_at].iter().position(|d| d.as_ref().is_some_and(|(kw, _)| kw == "include"));
    let global_end = include_at.unwrap_or(match_at);
    let cr = |l: &str| if l.ends_with('\r') { "\r" } else { "" };
    let found = parsed[..match_at].iter().position(|d| d.as_ref().is_some_and(|(kw, _)| *kw == k));
    // without a line sshd uses its default: yes for the two sign-in ways, prohibit-password
    // (key only) for root
    if found.is_none() && include_at.is_none() && value == if k == "permitrootlogin" { "prohibit-password" } else { "yes" } {
        return;
    }
    if let Some(i) = found {
        if i < global_end {
            let line = &lines[i];
            let indent = line.len() - line.trim_start_matches(is_sep).len();
            let body = &line[indent..];
            let kw_end = body.find(|c| is_sep(c) || c == '=').unwrap_or(body.len());
            let after = &body[kw_end..];
            let sep_len = after.len() - after.trim_start_matches(|c| is_sep(c) || c == '=').len();
            let sep = if sep_len == 0 { " " } else { &after[..sep_len] };
            lines[i] = format!("{}{}{sep}{value}{}", &line[..indent], &body[..kw_end], cr(line));
            return;
        }
    }
    let commented = lines[..global_end].iter().position(|l| {
        l.trim_start_matches(is_sep).strip_prefix('#').is_some_and(|c| {
            let (word, _) = c.split_once(|ch| is_sep(ch) || ch == '=' || ch == '\r').unwrap_or((c, ""));
            word.eq_ignore_ascii_case(keyword)
        })
    });
    match commented {
        Some(i) => {
            let end = cr(&lines[i]);
            lines[i] = format!("{keyword} {value}{end}");
        }
        None => lines.insert(global_end, format!("{keyword} {value}")),
    }
}

/// `text` with the given directives set; equal to `text` when nothing changes.
/// A root state the file already gives is not written again, so `without-password` and
/// `forced-commands-only` stay until the user picks another state.
pub fn edit_sshd_config(text: &str, password: Option<bool>, root: Option<RootLogin>, pubkey: Option<bool>) -> String {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let before: Vec<String> = if text.is_empty() { Vec::new() } else { body.split('\n').map(str::to_owned).collect() };
    let mut lines = before.clone();
    let yn = |b: bool| if b { "yes" } else { "no" };
    for (k, v) in [("PasswordAuthentication", password), ("PubkeyAuthentication", pubkey)] {
        if let Some(v) = v {
            set_directive(&mut lines, k, yn(v));
        }
    }
    if let Some(r) = root {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let now = global(&refs, "PermitRootLogin");
        // without a line of its own, an included file may say otherwise
        let open = now.is_none() && refs.iter().filter_map(|l| directive(l)).take_while(|(k, _)| k != "match").any(|(k, _)| k == "include");
        if open || RootLogin::from_sshd(now.as_deref()) != r {
            set_directive(&mut lines, "PermitRootLogin", r.sshd_value());
        }
    }
    if lines == before {
        return text.to_owned();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// What the file allows, read as sshd reads it.
pub fn read_sshd_access(text: &str) -> SshAccess {
    let lines: Vec<&str> = text.split('\n').collect();
    let get = |k: &str| global(&lines, k).map(|v| v.to_ascii_lowercase());
    SshAccess {
        password_auth: get("PasswordAuthentication").is_none_or(|v| v != "no"),
        root_login: RootLogin::from_sshd(get("PermitRootLogin").as_deref()),
        pubkey_auth: get("PubkeyAuthentication").is_none_or(|v| v != "no"),
    }
}

impl Sys {
    fn home(&self) -> (std::path::PathBuf, Option<(u32, u32)>) {
        match fsx::user_ids(&self.p("/etc/passwd"), DEVICE_USER) {
            Some((u, g, home)) => (self.p(&home), Some((u, g))),
            None => (self.p(&format!("/home/{DEVICE_USER}")), None),
        }
    }

    fn keys_file(&self) -> std::path::PathBuf {
        self.home().0.join(".ssh/authorized_keys")
    }

    pub fn ssh_access(&self) -> SshAccess {
        let text = fsx::read_opt(&self.p(SSHD_CONFIG)).ok().flatten().unwrap_or_default();
        read_sshd_access(&self.with_includes(&text, 0))
    }

    /// The global part of `text` with the files its `Include` lines name in their place, as sshd
    /// reads it: in the order of their names, relative to `/etc/ssh`.
    fn with_includes(&self, text: &str, depth: u8) -> String {
        let mut out = String::new();
        for line in text.split('\n') {
            match directive(line).map(|(k, _)| k).as_deref() {
                Some("match") => break,
                Some("include") if depth < 4 => {
                    for p in include_patterns(line) {
                        let p = if p.starts_with('/') { p } else { format!("/etc/ssh/{p}") };
                        let (dir, name) = p.rsplit_once('/').unwrap_or(("", &p));
                        let mut files: Vec<_> = std::fs::read_dir(self.p(if dir.is_empty() { "/" } else { dir }))
                            .map(|r| r.flatten().filter(|e| fits_pattern(name.as_bytes(), e.file_name().as_encoded_bytes())).map(|e| e.path()).collect())
                            .unwrap_or_default();
                        files.sort();
                        for f in files {
                            out.push_str(&self.with_includes(&fsx::read_opt(&f).ok().flatten().unwrap_or_default(), depth + 1));
                        }
                    }
                }
                _ => {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out
    }

    /// Set the directives that were given and restart sshd; returns whether the file changed.
    /// The file is replaced atomically; when sshd does not restart, the old file is put back,
    /// sshd restarted again, and the first error returned.
    pub async fn set_ssh_access(&self, password: Option<bool>, root: Option<RootLogin>, pubkey: Option<bool>) -> Result<bool> {
        let path = self.p(SSHD_CONFIG);
        let old = fsx::read_opt(&path)?.ok_or_else(|| Error::Unavailable("sshd_config not found".into()))?;
        let new = edit_sshd_config(&old, password, root, pubkey);
        if new == old {
            return Ok(false);
        }
        fsx::write_atomic(&path, new.as_bytes())?;
        if !self.service_exists("sshd") {
            return Ok(true);
        }
        if let Err(e) = self.service_action("sshd", "restart").await {
            tracing::warn!("sshd did not restart with the new settings, putting the old ones back: {e}");
            if let Err(w) = fsx::write_atomic(&path, old.as_bytes()) {
                tracing::error!("could not put the old sshd_config back: {w}");
            } else if let Err(r) = self.service_action("sshd", "restart").await {
                tracing::error!("sshd did not restart with the old settings either: {r}");
            }
            return Err(e);
        }
        Ok(true)
    }

    /// The keys in the device user's file, options allowed.
    pub fn ssh_keys(&self) -> Vec<Key> {
        fsx::read_opt(&self.keys_file()).ok().flatten().unwrap_or_default().lines().filter_map(|l| parse_key_line(l, true)).collect()
    }

    /// How many keys keep the way in open (see `Key::counts`).
    pub fn ssh_usable_keys(&self) -> usize {
        self.ssh_keys().iter().filter(|k| k.counts).count()
    }

    fn write_keys(&self, lines: &[String]) -> Result<()> {
        let (_, ids) = self.home();
        let file = self.keys_file();
        let dir = file.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        std::fs::create_dir_all(&dir)?;
        let mut text = lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        fsx::write_atomic_private(&file, text.as_bytes(), 0o600)?;
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        if let Some((u, g)) = ids {
            fsx::chown(&dir, u, g);
            fsx::chown(&file, u, g);
        }
        Ok(())
    }

    fn key_lines(&self) -> Result<Vec<String>> {
        Ok(fsx::read_opt(&self.keys_file())?.unwrap_or_default().lines().map(str::to_owned).collect())
    }

    pub fn ssh_add_key(&self, line: &str) -> Result<()> {
        let l = line.trim();
        if l.contains(['\n', '\r']) {
            return Err(Error::invalid("key", "paste one key on one line"));
        }
        let k = match parse_key(l) {
            Some(k) => k,
            None if parse_key_line(l, true).is_some() => return Err(Error::invalid("key", "paste the key without options before it")),
            None => return Err(Error::invalid("key", "not an SSH public key (e.g. ssh-ed25519 AAAA... name)")),
        };
        if self.ssh_keys().iter().any(|e| e.fingerprint == k.fingerprint) {
            return Err(Error::Conflict("this key is already added".into()));
        }
        let mut lines = self.key_lines()?;
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        lines.push(k.line);
        self.write_keys(&lines)
    }

    /// Remove a key. Refused when password sign-in is off and no usable key would remain.
    pub fn ssh_delete_key(&self, fingerprint: &str) -> Result<()> {
        let mut found = false;
        let mut left = 0;
        let mut lines = Vec::new();
        for l in self.key_lines()? {
            match parse_key_line(&l, true) {
                Some(k) if k.fingerprint == fingerprint => found = true,
                k => {
                    left += usize::from(k.is_some_and(|k| k.counts));
                    lines.push(l);
                }
            }
        }
        if !found {
            return Err(Error::not_found("key"));
        }
        if left == 0 && !self.ssh_access().password_auth {
            return Err(Error::invalid("fingerprint", "this is the last key and password sign-in is off; turn password sign-in on first"));
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        self.write_keys(&lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl me@pc";
    const ED2: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH+NGJCrnXUrKrSWWFd8ADVnW646HGOcLB/19cdF8/al t@ed25519";
    const P256: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBHHPPX6bqtzXZkQlCaosb1aOmYJSzUZXlcbNxNjKmvRijBzAeS9zxxZsOEt4yvCjnOZfzbsxbxWVY90MmPQ02H8= t@p256";
    const P384: &str = "ecdsa-sha2-nistp384 AAAAE2VjZHNhLXNoYTItbmlzdHAzODQAAAAIbmlzdHAzODQAAABhBLUciZLDRtXZGx8Lj7lPWqCYim0tUESBvJN6zy80b+ZW7Ew7dtaz5qO+5Sk86fE+eWZ7hd5JXN+GLhUElgY1eQvoO63QBMoIyDtzD/binv/0ec4Cw7fzNLAOXnglgFP/Vw== t@p384";
    const P521: &str = "ecdsa-sha2-nistp521 AAAAE2VjZHNhLXNoYTItbmlzdHA1MjEAAAAIbmlzdHA1MjEAAACFBAEwO6uYDczYdVr5t74KKxLTwsiwEEjlUakpI+bOECQd4OH08okrIGezer2S/YkWPbg/glm3Omxdp9jqogeeAtE3mgAejc2xqBcCs0w3k7ZlBxp4u3SrY0htr+gfGwnUDbKRJq+wAE5BN3LHe42V5plxO3RJpp61a53vNr0wigC8HJRJpg== t@p521";
    const RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQC5cmXjfDnecn08X6M7Muw0NVZu9mbxWL8PaPtXFH+IF8e36CJRyWc2j3Y04XdOE5OmwlVrnFgpEVS4mMW0JDT1Ihnex81IGjupGFK7lzD4Dcs3IflHCx/Ku8RbG2yT6L+8PAwrPL9AQxDWACO9hoT2V6NGLYNlgHFw0k3sUgfADQ== t@rsa";
    const CERT: &str = "ecdsa-sha2-nistp256-cert-v01@openssh.com AAAAKGVjZHNhLXNoYTItbmlzdHAyNTYtY2VydC12MDFAb3BlbnNzaC5jb20AAAAgu0RxxuR9RJh+RrETLBbqEz2UqHJ5WGi1hyuzXaoM5IQAAAAIbmlzdHAyNTYAAABBBHHPPX6bqtzXZkQlCaosb1aOmYJSzUZXlcbNxNjKmvRijBzAeS9zxxZsOEt4yvCjnOZfzbsxbxWVY90MmPQ02H8AAAAAAAAAAAAAAAEAAAAEdGVzdAAAAAsAAAAHc21saWdodAAAAAAAAAAA//////////8AAAAAAAAAggAAABVwZXJtaXQtWDExLWZvcndhcmRpbmcAAAAAAAAAF3Blcm1pdC1hZ2VudC1mb3J3YXJkaW5nAAAAAAAAABZwZXJtaXQtcG9ydC1mb3J3YXJkaW5nAAAAAAAAAApwZXJtaXQtcHR5AAAAAAAAAA5wZXJtaXQtdXNlci1yYwAAAAAAAAAAAAAAMwAAAAtzc2gtZWQyNTUxOQAAACB/jRiQq511Kyq0llhXfAA1Z1uuOhxjnCwf9fXHRfP2pQAAAFMAAAALc3NoLWVkMjU1MTkAAABAh7U6lrfUjWvxP0HdzNaAMtNmEt8nsd6XTCi3UoXIK7Zg24WhnW0szIJqj5iz/t7oOtKpsDbapJlj77m/pFVBCA== t@p256";

    fn wire(parts: &[&[u8]]) -> String {
        let mut b = Vec::new();
        for p in parts {
            b.extend_from_slice(&u32::try_from(p.len()).unwrap_or(0).to_be_bytes());
            b.extend_from_slice(p);
        }
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    #[test]
    fn key() {
        let k = parse_key(ED);
        assert!(k.as_ref().is_some_and(|k| k.fingerprint.starts_with("SHA256:") && k.counts));
        assert_eq!(k.and_then(|k| k.comment), Some("me@pc".into()));
        assert!(parse_key("not a key").is_none());
    }

    #[test]
    fn every_type_is_read() {
        for (line, kind) in [(ED2, "ssh-ed25519"), (P256, "ecdsa-sha2-nistp256"), (P384, "ecdsa-sha2-nistp384"), (P521, "ecdsa-sha2-nistp521"), (RSA, "ssh-rsa")] {
            assert_eq!(parse_key(line).map(|k| k.kind), Some(kind.to_owned()), "{kind}");
        }
        let point = [&[4u8][..], &[7u8; 64][..]].concat();
        let sk_ed = format!("sk-ssh-ed25519@openssh.com {} fido", wire(&[b"sk-ssh-ed25519@openssh.com", &[1u8; 32], b"ssh:"]));
        let sk_ec = format!("sk-ecdsa-sha2-nistp256@openssh.com {}", wire(&[b"sk-ecdsa-sha2-nistp256@openssh.com", b"nistp256", &point, b"ssh:"]));
        assert!(parse_key(&sk_ed).is_some());
        assert!(parse_key(&sk_ec).is_some());
        // the sk types need their application string
        assert!(parse_key(&format!("sk-ssh-ed25519@openssh.com {}", wire(&[b"sk-ssh-ed25519@openssh.com", &[1u8; 32]]))).is_none());
        assert!(parse_key(&format!("sk-ssh-ed25519@openssh.com {}", wire(&[b"sk-ssh-ed25519@openssh.com", &[1u8; 32], b""]))).is_none());
    }

    #[test]
    fn malformed_keys_are_not_keys() {
        let ed_blob = field(field(ED).1).0;
        let p256_blob = field(field(P256).1).0;
        // a known type with any base64
        assert!(parse_key("ssh-ed25519 AAAA").is_none());
        assert!(parse_key("ssh-ed25519 aGVsbG8gd29ybGQ= x").is_none());
        // the type inside differs from the one in front
        assert!(parse_key(&format!("ssh-rsa {ed_blob}")).is_none());
        assert!(parse_key(&format!("ecdsa-sha2-nistp384 {p256_blob}")).is_none());
        // wrong lengths, trailing bytes
        assert!(parse_key(&format!("ssh-ed25519 {}", wire(&[b"ssh-ed25519", &[1u8; 31]]))).is_none());
        assert!(parse_key(&format!("ssh-ed25519 {}", wire(&[b"ssh-ed25519", &[1u8; 32], b"x"]))).is_none());
        assert!(parse_key(&format!("ssh-rsa {}", wire(&[b"ssh-rsa", b"\x01\x00\x01"]))).is_none());
        assert!(parse_key(&format!("ecdsa-sha2-nistp256 {}", wire(&[b"ecdsa-sha2-nistp256", b"nistp256", &[4u8; 64]]))).is_none());
        // separators are ASCII space and tab only; nothing before the type when adding
        assert!(parse_key(&ED.replacen(' ', "\u{a0}", 1)).is_none());
        assert!(parse_key(&ED.replacen(' ', "\t", 1)).is_some());
        assert!(parse_key(&format!("junk {ED}")).is_none());
        assert!(parse_key(&format!("{ED}\rx")).is_none());
        // certificates are not keys
        assert!(parse_key(CERT).is_none());
        assert!(parse_key_line(CERT, true).is_none());
        assert!(parse_key("ssh-dss AAAAB3NzaC1kc3MAAACBAP x").is_none());
    }

    #[test]
    fn options_when_reading() {
        let k = parse_key_line(&format!("from=\"192.168.1.0/24\",command=\"echo a b\" {ED}"), true);
        assert!(k.as_ref().is_some_and(|k| k.counts && k.kind == "ssh-ed25519"));
        assert_eq!(k.and_then(|k| k.comment), Some("me@pc".into()));
        assert!(parse_key_line(&format!("cert-authority {ED}"), true).is_some_and(|k| !k.counts));
        assert!(parse_key_line(&format!("expiry-time=\"20260101\" {ED}"), true).is_some_and(|k| !k.counts));
        assert!(parse_key_line(&format!("command=\"unterminated {ED}"), true).is_none());
        // sshd does not take a key with an option it does not know, or one written wrongly
        for (o, counts) in [
            ("restrict,pty", true),
            ("no-pty,No-X11-Forwarding", true),
            ("from=\"a,b\",command=\"say \\\"hi\\\", now\"", true),
            ("no-touch-required", true),
            ("nonsense", false),
            ("no-restrict", false),
            ("from=10.0.0.1", false),
            ("from=\"\"", false),
            ("from", false),
            ("pty=\"x\"", false),
            ("pty,", false),
        ] {
            assert_eq!(parse_key_line(&format!("{o} {ED}"), true).map(|k| k.counts), Some(counts), "{o}");
        }
    }

    #[test]
    fn included_files_are_read_as_sshd_reads_them() {
        let root = std::env::temp_dir().join(format!("smhub-ssh-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("etc/ssh/sshd_config.d");
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let put = |p: &str, t: &str| std::fs::write(root.join("etc/ssh").join(p), t).unwrap_or_default();
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin yes\nPasswordAuthentication yes\n";
        put("sshd_config", main);
        let sys = Sys::new(&root, None);
        assert!(sys.ssh_access().password_auth);
        // the first one wins, by name; what is after a Match is not global; other names are not read
        put("sshd_config.d/10-a.conf", "PasswordAuthentication no\nMatch User x\nPubkeyAuthentication no\n");
        put("sshd_config.d/20-b.conf", "PasswordAuthentication yes\nPermitRootLogin no\n");
        put("sshd_config.d/00-c.txt", "PubkeyAuthentication no\n");
        let a = sys.ssh_access();
        assert!(!a.password_auth && a.root_login == RootLogin::Off && a.pubkey_auth);
        // a change goes before the Include, also when it is sshd's default
        let on = edit_sshd_config(main, Some(true), Some(RootLogin::KeyOnly), None);
        assert_eq!(on, "PasswordAuthentication yes\nPermitRootLogin prohibit-password\nInclude /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin yes\nPasswordAuthentication yes\n");
        put("sshd_config", &on);
        let a = sys.ssh_access();
        assert!(a.password_auth && a.root_login == RootLogin::KeyOnly);
        // a file that includes itself ends
        put("loop", "Include loop\nPasswordAuthentication no\n");
        put("sshd_config", "Include loop\n");
        assert!(!sys.ssh_access().password_auth);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_sshd_config_as_sshd() {
        let a = read_sshd_access("passwordauthentication no\nPERMITROOTLOGIN yes\n");
        assert!(!a.password_auth && a.root_login == RootLogin::On && a.pubkey_auth);
        // first one wins; after Match nothing is global
        let a = read_sshd_access("PermitRootLogin no\nPermitRootLogin yes\nMatch User x\n\tPasswordAuthentication no\n\tPubkeyAuthentication no\n");
        assert!(a.password_auth && a.root_login == RootLogin::Off && a.pubkey_auth);
        let a = read_sshd_access("PasswordAuthentication=no\nPermitRootLogin \"yes\"\n");
        assert!(!a.password_auth && a.root_login == RootLogin::On);
        for v in ["prohibit-password", "without-password", "forced-commands-only", "Prohibit-Password"] {
            assert_eq!(read_sshd_access(&format!("PermitRootLogin {v}\n")).root_login, RootLogin::KeyOnly);
        }
        // sshd's default without a line
        assert_eq!(read_sshd_access("").root_login, RootLogin::KeyOnly);
        assert!(read_sshd_access("").password_auth);
    }

    /// The relevant lines of the hub's stock /etc/ssh/sshd_config.
    const STOCK: &str = "#\t$OpenBSD: sshd_config,v 1.104 2021/07/02 05:11:21 dtucker Exp $\n\n# Authentication:\n\n#LoginGraceTime 2m\nPermitRootLogin yes\n#StrictModes yes\n#MaxAuthTries 6\n#MaxSessions 10\n\n#PubkeyAuthentication yes\n\nAuthorizedKeysFile\t/mnt/misc/factory/authorized_keys /mnt/sdcard/authorized_keys .ssh/authorized_keys\n\n# To disable tunneled clear text passwords, change to no here!\n#PasswordAuthentication yes\n#PermitEmptyPasswords no\n\n# override default of no subsystems\nSubsystem\tsftp\t/usr/libexec/sftp-server\n\n# Example of overriding settings on a per-user basis\n#Match User anoncvs\n#\tX11Forwarding no\n#\tAllowTcpForwarding no\n";

    #[test]
    fn edits_the_stock_file() {
        assert_eq!(edit_sshd_config(STOCK, Some(true), Some(RootLogin::On), None), STOCK);
        let out = edit_sshd_config(STOCK, Some(false), Some(RootLogin::Off), Some(true));
        let want = STOCK
            .replace("\nPermitRootLogin yes\n", "\nPermitRootLogin no\n")
            .replace("#PasswordAuthentication yes\n", "PasswordAuthentication no\n");
        assert_eq!(out, want);
        let a = read_sshd_access(&out);
        assert!(!a.password_auth && a.root_login == RootLogin::Off && a.pubkey_auth);
        let out = edit_sshd_config(STOCK, None, Some(RootLogin::KeyOnly), None);
        assert_eq!(out, STOCK.replace("\nPermitRootLogin yes\n", "\nPermitRootLogin prohibit-password\n"));
        assert_eq!(read_sshd_access(&out).root_login, RootLogin::KeyOnly);
    }

    #[test]
    fn edits_in_place_and_inserts_before_match_or_include() {
        assert_eq!(edit_sshd_config("passwordauthentication  yes\n", Some(false), None, None), "passwordauthentication  no\n");
        assert_eq!(edit_sshd_config("PasswordAuthentication=yes\r\n", Some(false), None, None), "PasswordAuthentication=no\r\n");
        assert_eq!(
            edit_sshd_config("Port 22\nMatch User a\n\tPasswordAuthentication yes\n", Some(false), None, None),
            "Port 22\nPasswordAuthentication no\nMatch User a\n\tPasswordAuthentication yes\n"
        );
        assert_eq!(
            edit_sshd_config("Include /etc/ssh/sshd_config.d/*.conf\nPasswordAuthentication yes\n", Some(false), None, None),
            "PasswordAuthentication no\nInclude /etc/ssh/sshd_config.d/*.conf\nPasswordAuthentication yes\n"
        );
        assert_eq!(edit_sshd_config("Port 22", Some(false), None, None), "Port 22\nPasswordAuthentication no\n");
        assert_eq!(edit_sshd_config("", None, Some(RootLogin::On), None), "PermitRootLogin yes\n");
        // sshd's defaults add no line
        assert_eq!(edit_sshd_config("Port 22\n", Some(true), Some(RootLogin::KeyOnly), Some(true)), "Port 22\n");
        assert_eq!(edit_sshd_config("Port 22\n", None, Some(RootLogin::Off), None), "Port 22\nPermitRootLogin no\n");
    }

    #[test]
    fn root_key_only_keeps_the_files_own_word() {
        for v in ["prohibit-password", "without-password", "forced-commands-only"] {
            let text = format!("PermitRootLogin {v}\n");
            assert_eq!(edit_sshd_config(&text, None, Some(RootLogin::KeyOnly), None), text);
            // a change of something else leaves the line alone too
            assert_eq!(edit_sshd_config(&text, Some(false), None, None), format!("{text}PasswordAuthentication no\n"));
            assert_eq!(edit_sshd_config(&text, None, Some(RootLogin::Off), None), "PermitRootLogin no\n");
            assert_eq!(edit_sshd_config(&text, None, Some(RootLogin::On), None), "PermitRootLogin yes\n");
        }
        assert_eq!(edit_sshd_config("PermitRootLogin no\n", None, Some(RootLogin::KeyOnly), None), "PermitRootLogin prohibit-password\n");
    }

    #[test]
    fn changes_that_would_lock_out_are_refused() {
        let access = |pw, root, pk| SshAccess { password_auth: pw, root_login: root, pubkey_auth: pk };
        let field = |r: Result<()>| match r {
            Err(Error::Invalid { field, .. }) => field,
            _ => None,
        };
        let open = access(true, RootLogin::On, true);
        // the existing rules
        assert_eq!(field(check_ssh_change(&open, Some(false), None, Some(false), 1)).as_deref(), Some("password_auth"));
        assert_eq!(field(check_ssh_change(&open, Some(false), None, None, 0)).as_deref(), Some("password_auth"));
        assert!(check_ssh_change(&open, Some(false), None, None, 1).is_ok());
        // key only: allowed whenever off would be; root's keys are not the hub's to count
        assert!(check_ssh_change(&open, None, Some(RootLogin::KeyOnly), None, 0).is_ok());
        assert!(check_ssh_change(&access(false, RootLogin::On, true), None, Some(RootLogin::KeyOnly), None, 1).is_ok());
        assert!(check_ssh_change(&open, None, Some(RootLogin::Off), None, 0).is_ok());
        // key only with key sign-in off, now or in the same change, lets root in no way at all
        let no_keys = access(true, RootLogin::On, false);
        assert_eq!(field(check_ssh_change(&no_keys, None, Some(RootLogin::KeyOnly), None, 1)).as_deref(), Some("root_login"));
        assert_eq!(field(check_ssh_change(&open, None, Some(RootLogin::KeyOnly), Some(false), 1)).as_deref(), Some("root_login"));
        // and key only cannot get around the device user's rules
        assert_eq!(field(check_ssh_change(&open, Some(false), Some(RootLogin::KeyOnly), None, 0)).as_deref(), Some("password_auth"));
        // turning keys off while root is already key only is the same as root off: allowed
        assert!(check_ssh_change(&access(true, RootLogin::KeyOnly, true), None, None, Some(false), 0).is_ok());
    }

    fn fake_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("smhub-ssh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etc/ssh")).unwrap_or_default();
        root
    }

    #[cfg(unix)]
    #[test]
    fn keys_in_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = fake_root("keys");
        let sys = Sys::new(&root, None);
        let file = root.join(format!("home/{DEVICE_USER}/.ssh/authorized_keys"));
        std::fs::create_dir_all(file.parent().unwrap_or(&root)).unwrap_or_default();
        std::fs::write(&file, format!("# mine\n{CERT}\nssh-ed25519 AAAA broken\nrestrict {ED2}\n")).unwrap_or_default();
        assert_eq!(sys.ssh_keys().len(), 1);
        assert!(sys.ssh_add_key(&format!("no-pty {ED}")).is_err());
        assert!(sys.ssh_add_key(ED).is_ok());
        assert!(matches!(sys.ssh_add_key(ED), Err(Error::Conflict(_))));
        assert_eq!(std::fs::metadata(&file).map(|m| m.permissions().mode() & 0o777).ok(), Some(0o600));
        assert_eq!(sys.ssh_usable_keys(), 2);
        // password sign-in off: the last usable key stays
        std::fs::write(root.join("etc/ssh/sshd_config"), "PasswordAuthentication no\n").unwrap_or_default();
        let fps: Vec<String> = sys.ssh_keys().into_iter().map(|k| k.fingerprint).collect();
        assert!(sys.ssh_delete_key(&fps[0]).is_ok());
        assert!(matches!(sys.ssh_delete_key(&fps[1]), Err(Error::Invalid { .. })));
        assert!(matches!(sys.ssh_delete_key("SHA256:none"), Err(Error::NotFound(_))));
        // password sign-in on: it may go; lines that are not keys stay untouched
        std::fs::write(root.join("etc/ssh/sshd_config"), "PasswordAuthentication yes\n").unwrap_or_default();
        assert!(sys.ssh_delete_key(&fps[1]).is_ok());
        assert_eq!(std::fs::read_to_string(&file).ok(), Some(format!("# mine\n{CERT}\nssh-ed25519 AAAA broken\n")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_restart_puts_the_old_file_back() {
        use std::os::unix::fs::PermissionsExt;
        let root = fake_root("restart");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_default();
        std::fs::create_dir_all(root.join("etc/init.d")).unwrap_or_default();
        std::fs::write(root.join("etc/init.d/sshd"), "").unwrap_or_default();
        let rc = bin.join("rc-service");
        let log = root.join("calls");
        let script = |code: u8| format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit {code}\n", log.display());
        crate::testing::script(&rc, &script(1)).unwrap_or_default();
        let conf = root.join("etc/ssh/sshd_config");
        std::fs::write(&conf, STOCK).unwrap_or_default();
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o644)).unwrap_or_default();
        let sys = Sys::new(&root, Some(&bin));
        assert!(sys.set_ssh_access(Some(false), None, None).await.is_err());
        assert_eq!(std::fs::read_to_string(&conf).ok().as_deref(), Some(STOCK));
        assert_eq!(std::fs::read_to_string(&log).ok().as_deref(), Some("sshd restart\nsshd restart\n"));
        crate::testing::script(&rc, &script(0)).unwrap_or_default();
        assert!(matches!(sys.set_ssh_access(Some(false), None, None).await, Ok(true)));
        assert!(!sys.ssh_access().password_auth);
        assert_eq!(std::fs::metadata(&conf).map(|m| m.permissions().mode() & 0o777).ok(), Some(0o644));
        assert!(matches!(sys.set_ssh_access(Some(false), None, None).await, Ok(false)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
