#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-systemd-sysusers: sysusers.d management.
//!
//! Parses the systemd-sysusers format (`u`/`g`/`m`/`r` records), manages
//! a drop-in file under sysusers.d, and applies it with the real
//! `systemd-sysusers` binary.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Record kinds from sysusers.d(5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SysusersRecord {
    /// `u[!] name uid [gecos] [home] [shell]` — create/update a user.
    /// `locked` is the `!` modifier: only apply when the entity is absent.
    User {
        name: String,
        locked: bool,
        /// ID field: numeric UID, `uid:gid`, `uid:name`, absolute path,
        /// or empty for auto-allocation.
        uid: String,
        gecos: String,
        home: String,
        shell: String,
    },
    /// `g[!] name gid` — create a group.
    Group {
        name: String,
        locked: bool,
        gid: String,
    },
    /// `m[!] user group` — add user to supplementary group.
    Member {
        user: String,
        locked: bool,
        group: String,
    },
    /// `r - low-high` — allocate a subordinate UID/GID range.
    Range { low: u32, high: u32 },
}

impl SysusersRecord {
    /// Render back to a sysusers.d line.
    pub fn to_line(&self) -> String {
        match self {
            Self::User {
                name,
                locked,
                uid,
                gecos,
                home,
                shell,
            } => {
                // sysusers.d convention: `-` marks an unset field; the uid
                // slot is always present so later fields stay positional.
                let field = |v: &str| {
                    if v.is_empty() {
                        "-".to_string()
                    } else if v.contains(char::is_whitespace) {
                        format!("\"{v}\"")
                    } else {
                        v.to_string()
                    }
                };
                let uid_s = if uid.is_empty() {
                    "-".into()
                } else {
                    uid.clone()
                };
                // Emit trailing fields only up to the last non-empty one.
                let tail = [gecos, home, shell];
                let last = tail.iter().rposition(|v| !v.is_empty());
                let ty = if *locked { "u!" } else { "u" };
                let mut parts = vec![ty.to_string(), name.clone(), uid_s];
                if let Some(n) = last {
                    for v in &tail[..=n] {
                        parts.push(field(v));
                    }
                }
                parts.join(" ")
            }
            Self::Group { name, locked, gid } => {
                let ty = if *locked { "g!" } else { "g" };
                if gid.is_empty() {
                    format!("{ty} {name} -")
                } else {
                    format!("{ty} {name} {gid}")
                }
            }
            Self::Member {
                user,
                locked,
                group,
            } => {
                let ty = if *locked { "m!" } else { "m" };
                format!("{ty} {user} {group}")
            }
            Self::Range { low, high } => format!("r - {low}-{high}"),
        }
    }
}

/// Split a sysusers.d line into fields, honoring double-quoted spans
/// (gecos may contain spaces). Quotes are stripped; `""` inside a quoted
/// field is not supported (sysusers doesn't use it either).
fn tokenize(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut has_content = false;
    for c in line.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                has_content = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if has_content || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has_content = false;
                }
            }
            c => {
                cur.push(c);
                has_content = true;
            }
        }
    }
    if has_content || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parse sysusers.d text. `#` comments and blank lines skipped.
/// Quoted fields (gecos) keep their quotes stripped for simplicity —
/// sysusers accepts both; we normalize to unquoted on write.
pub fn parse_conf(text: &str) -> Result<Vec<SysusersRecord>, String> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let lineno = i + 1;
        let mut toks = tokenize(line).into_iter();
        let raw_kind = toks.next().unwrap_or_default();
        let (kind, locked) = match raw_kind.strip_suffix('!') {
            Some(k) => (k.to_string(), true),
            None => (raw_kind.clone(), false),
        };
        let dash = |v: Option<String>| -> String {
            match v.as_deref() {
                None | Some("") | Some("-") => String::new(),
                Some(s) => s.to_string(),
            }
        };
        let rec = match kind.as_str() {
            "u" => {
                let name = toks
                    .next()
                    .ok_or_else(|| format!("{lineno}: u needs a name"))?;
                // Positional fields: uid, gecos, home, shell. `-`/empty
                // means unset; gecos may be quoted with spaces.
                let rest: Vec<String> = toks.by_ref().collect();
                if rest.len() > 4 {
                    return Err(format!("{lineno}: too many fields for u record"));
                }
                SysusersRecord::User {
                    name,
                    locked,
                    uid: dash(rest.first().cloned()),
                    gecos: dash(rest.get(1).cloned()),
                    home: dash(rest.get(2).cloned()),
                    shell: dash(rest.get(3).cloned()),
                }
            }
            "g" => {
                let name = toks
                    .next()
                    .ok_or_else(|| format!("{lineno}: g needs a name"))?;
                let gid = dash(toks.next());
                SysusersRecord::Group { name, locked, gid }
            }
            "m" => {
                let user = toks
                    .next()
                    .ok_or_else(|| format!("{lineno}: m needs a user"))?;
                let group = toks
                    .next()
                    .ok_or_else(|| format!("{lineno}: m needs a group"))?;
                SysusersRecord::Member {
                    user,
                    locked,
                    group,
                }
            }
            "r" => {
                if locked {
                    return Err(format!("{lineno}: '!' not permitted on r lines"));
                }
                // sysusers.d(5): `r - lowest-highest` — name slot is `-`,
                // the ID field carries a single `low-high` range token.
                let rest: Vec<String> = toks.by_ref().collect();
                if rest.len() > 2 {
                    return Err(format!("{lineno}: r takes no extra fields"));
                }
                let name = rest.first().map(String::as_str).unwrap_or("");
                if name != "-" {
                    return Err(format!("{lineno}: r name field must be '-'"));
                }
                let range = rest
                    .get(1)
                    .ok_or_else(|| format!("{lineno}: r needs an ID range"))?;
                let (lo, hi) = range
                    .split_once('-')
                    .ok_or_else(|| format!("{lineno}: r range must be low-high"))?;
                let (Ok(low), Ok(high)) = (lo.parse::<u32>(), hi.parse::<u32>()) else {
                    return Err(format!("{lineno}: r range must be numeric"));
                };
                if low > high {
                    return Err(format!("{lineno}: r low {low} > high {high}"));
                }
                SysusersRecord::Range { low, high }
            }
            _ => return Err(format!("{lineno}: unknown record type {kind:?}")),
        };
        out.push(rec);
    }
    Ok(out)
}

/// Render records to sysusers.d text.
pub fn render_conf(records: &[SysusersRecord]) -> String {
    let mut out =
        String::from("# SigmaOS sysusers drop-in\n# Managed by sigmaos-systemd-sysusers.\n");
    for r in records {
        out.push_str(&r.to_line());
        out.push('\n');
    }
    out
}

/// sysusers.d(5) ID field: empty (auto), numeric UID/GID, `id:group`,
/// `id:name`, or an absolute path whose owner supplies the ID.
fn valid_id_field(v: &str) -> bool {
    if v.is_empty() || v.starts_with('/') {
        return true;
    }
    let mut parts = v.split(':');
    let id = parts.next().unwrap_or("");
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => parts.next().is_none(),
        Some(g) => {
            parts.next().is_none()
                && !g.is_empty()
                && g.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        }
    }
}

/// sysusers manages system users too; validation stays syntactic.
/// manages system users too; validation stays syntactic.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
}

/// Persistent store for one sysusers.d file.
pub struct SysusersStore {
    path: PathBuf,
}

impl SysusersStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Default managed drop-in.
    pub fn system() -> Self {
        let path = std::env::var("SIGMAOS_SYSUSERS_CONF")
            .unwrap_or_else(|_| "/etc/sysusers.d/99-sigmaos.conf".into());
        Self::new(path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> io::Result<String> {
        match fs::read_to_string(&self.path) {
            Ok(s) => Ok(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }

    pub fn records(&self) -> Result<Vec<SysusersRecord>, String> {
        parse_conf(&self.read().map_err(|e| e.to_string())?)
    }

    /// Replace all records (full-file write; sysusers.d files are small).
    pub fn write_records(&self, records: &[SysusersRecord]) -> Result<(), String> {
        for r in records {
            validate_record(r)?;
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = self.path.with_extension("conf.tmp");
        fs::write(&tmp, render_conf(records)).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(&self.path) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

fn validate_record(r: &SysusersRecord) -> Result<(), String> {
    match r {
        SysusersRecord::User { name, uid, .. } => {
            if !valid_name(name) {
                return Err(format!("invalid user name {name:?}"));
            }
            if !valid_id_field(uid) {
                return Err(format!("invalid uid field {uid:?}"));
            }
        }
        SysusersRecord::Group { name, gid, .. } => {
            if !valid_name(name) {
                return Err(format!("invalid group name {name:?}"));
            }
            if !valid_id_field(gid) {
                return Err(format!("invalid gid field {gid:?}"));
            }
        }
        SysusersRecord::Member { user, group, .. } => {
            if !valid_name(user) || !valid_name(group) {
                return Err("invalid member names".into());
            }
        }
        SysusersRecord::Range { .. } => {}
    }
    Ok(())
}

/// systemd-sysusers binary path.
pub fn sysusers_bin() -> PathBuf {
    std::env::var("SIGMAOS_SYSUSERS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/usr/bin/systemd-sysusers"))
}

/// Apply the store's file with real `systemd-sysusers`.
pub fn apply(store: &SysusersStore) -> Result<(), String> {
    let out = Command::new(sysusers_bin())
        .arg(store.path())
        .output()
        .map_err(|e| format!("cannot run systemd-sysusers: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "systemd-sysusers {}: {}",
            store.path().display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Dry-run/inspect: parse every sysusers.d file in a directory.
pub fn parse_dir(dir: &Path) -> Result<Vec<(PathBuf, Vec<SysusersRecord>)>, String> {
    let mut out = Vec::new();
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.to_string()),
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // systemd reads *.conf in sysusers.d.
        if !name.ends_with(".conf") {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let records = parse_conf(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        out.push((path, records));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_record_types() {
        let text = "# c\nu root 0 \"root\" /root /bin/bash\n\
                    g users 100\nu! alice \"\" /home/alice /bin/sh\n\
                    m alice users\nr - 100000-165535\n";
        let recs = parse_conf(text).unwrap();
        assert_eq!(recs.len(), 5);
        match &recs[0] {
            SysusersRecord::User {
                name,
                locked,
                uid,
                gecos,
                home,
                shell,
            } => {
                assert_eq!(name, "root");
                assert!(!locked);
                assert_eq!(uid, "0");
                assert_eq!(gecos, "root");
                assert_eq!(home, "/root");
                assert_eq!(shell, "/bin/bash");
            }
            _ => panic!("expected user"),
        }
        assert!(matches!(&recs[3], SysusersRecord::Member { .. }));
        assert!(matches!(
            &recs[4],
            SysusersRecord::Range {
                low: 100000,
                high: 165535
            }
        ));
    }

    #[test]
    fn parse_errors() {
        assert!(parse_conf("x foo").is_err());
        assert!(parse_conf("u").is_err());
        assert!(parse_conf("m onlyuser").is_err());
        assert!(parse_conf("r - 5-2").is_err());
        assert!(parse_conf("r - x-y").is_err());
        assert!(parse_conf("r! - 1-2").is_err());
        assert!(parse_conf("r - 1-2 extra").is_err());
        assert!(parse_conf("r somename 1-2").is_err());
    }

    #[test]
    fn render_roundtrip() {
        let recs = vec![
            SysusersRecord::User {
                name: "svc".into(),
                locked: false,
                uid: "".into(),
                gecos: "Service".into(),
                home: "/var/lib/svc".into(),
                shell: "/usr/sbin/nologin".into(),
            },
            SysusersRecord::Group {
                name: "svc".into(),
                locked: true,
                gid: "".into(),
            },
            SysusersRecord::Member {
                user: "svc".into(),
                locked: false,
                group: "svc".into(),
            },
        ];
        let text = render_conf(&recs);
        let parsed = parse_conf(&text).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].to_line(), recs[0].to_line());
    }

    #[test]
    fn store_write_and_parse_dir() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ssysusers-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("sysusers.d")).unwrap();
        let conf = dir.join("sysusers.d/99-test.conf");
        let store = SysusersStore::new(&conf);
        store
            .write_records(&[SysusersRecord::Group {
                name: "testgrp".into(),
                locked: false,
                gid: "".into(),
            }])
            .unwrap();
        let files = parse_dir(&dir.join("sysusers.d")).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].1.len(), 1);
        // Invalid record rejected.
        assert!(store
            .write_records(&[SysusersRecord::User {
                name: "BAD NAME".into(),
                locked: false,
                uid: "".into(),
                gecos: "".into(),
                home: "".into(),
                shell: "".into(),
            }])
            .is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
