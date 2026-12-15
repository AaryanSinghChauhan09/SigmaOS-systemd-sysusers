#![forbid(unsafe_code)]
//! SigmaOS-systemd-sysusers CLI — sysusers.d management.
//!
//!   sysusers list [file|dir]          Records (file) or per-file (dir)
//!   sysusers check [file|dir]         Parse-validate
//!   sysusers user add <name> [uid] [gecos] [home] [shell]
//!   sysusers group add <name> [gid]
//!   sysusers member add <user> <group>
//!   sysusers range add <low> <high>
//!   sysusers apply                    Run systemd-sysusers on the store
//!   sysusers rm <line-no>             Remove record N from the store
//!
//! Store: /etc/sysusers.d/99-sigmaos.conf or $SIGMAOS_SYSUSERS_CONF.

use std::path::PathBuf;
use std::process::ExitCode;

use systemd_sysusers::{apply, parse_conf, parse_dir, render_conf, SysusersRecord, SysusersStore};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-systemd-sysusers: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-systemd-sysusers <command>\n\
         \n\
         commands:\n\
         \x20 list [file|dir]\n\
         \x20 check [file|dir]\n\
         \x20 user add <name> [uid] [gecos] [home] [shell]\n\
         \x20 group add <name> [gid]\n\
         \x20 member add <user> <group>\n\
         \x20 range add <low> <high>\n\
         \x20 apply\n\
         \x20 rm <line-no>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn store() -> SysusersStore {
    SysusersStore::system()
}

/// Target for list/check: a file path or a directory of *.conf files.
fn inspect_target(arg: Option<&String>) -> Result<Target, String> {
    let path = arg
        .map(PathBuf::from)
        .unwrap_or_else(|| store().path().to_path_buf());
    if path.is_dir() {
        Ok(Target::Dir(path))
    } else {
        Ok(Target::File(path))
    }
}

enum Target {
    File(PathBuf),
    Dir(PathBuf),
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        help();
    }
    let store = store();
    match args[0].as_str() {
        "list" => match inspect_target(args.get(1)) {
            Ok(Target::File(p)) => {
                let text = match std::fs::read_to_string(&p) {
                    Ok(t) => t,
                    Err(e) => return fail(format!("{}: {e}", p.display())),
                };
                match parse_conf(&text) {
                    Ok(recs) => {
                        for (i, r) in recs.iter().enumerate() {
                            println!("{:>3}  {}", i + 1, r.to_line());
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("{}: {e}", p.display())),
                }
            }
            Ok(Target::Dir(d)) => match parse_dir(&d) {
                Ok(files) => {
                    for (path, recs) in &files {
                        println!("{}:", path.display());
                        for r in recs {
                            println!("    {}", r.to_line());
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            },
            Err(e) => fail(e),
        },
        "check" => match inspect_target(args.get(1)) {
            Ok(Target::File(p)) => {
                let text = match std::fs::read_to_string(&p) {
                    Ok(t) => t,
                    Err(e) => return fail(format!("{}: {e}", p.display())),
                };
                match parse_conf(&text) {
                    Ok(recs) => {
                        println!("{}: {} records, syntax ok", p.display(), recs.len());
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("{}: {e}", p.display())),
                }
            }
            Ok(Target::Dir(d)) => match parse_dir(&d) {
                Ok(files) => {
                    let n: usize = files.iter().map(|(_, r)| r.len()).sum();
                    println!(
                        "{}: {} files, {} records, syntax ok",
                        d.display(),
                        files.len(),
                        n
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            },
            Err(e) => fail(e),
        },
        "user" => {
            if args.get(1).map(String::as_str) != Some("add") {
                return fail("usage: user add <name> [uid] [gecos] [home] [shell]");
            }
            let Some(name) = args.get(2) else {
                return fail("user add needs a name");
            };
            let f = |i: usize| args.get(i).cloned().unwrap_or_default();
            let rec = SysusersRecord::User {
                name: name.clone(),
                locked: false,
                uid: f(3),
                gecos: f(4),
                home: f(5),
                shell: f(6),
            };
            match store.records().and_then(|mut r| {
                r.push(rec.clone());
                store.write_records(&r)
            }) {
                Ok(()) => {
                    println!("{}", rec.to_line());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "group" => {
            if args.get(1).map(String::as_str) != Some("add") {
                return fail("usage: group add <name> [gid]");
            }
            let Some(name) = args.get(2) else {
                return fail("group add needs a name");
            };
            let rec = SysusersRecord::Group {
                name: name.clone(),
                locked: false,
                gid: args.get(3).cloned().unwrap_or_default(),
            };
            match store.records().and_then(|mut r| {
                r.push(rec.clone());
                store.write_records(&r)
            }) {
                Ok(()) => {
                    println!("{}", rec.to_line());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "member" => {
            if args.get(1).map(String::as_str) != Some("add") {
                return fail("usage: member add <user> <group>");
            }
            let (Some(u), Some(g)) = (args.get(2), args.get(3)) else {
                return fail("member add needs <user> <group>");
            };
            let rec = SysusersRecord::Member {
                user: u.clone(),
                locked: false,
                group: g.clone(),
            };
            match store.records().and_then(|mut r| {
                r.push(rec.clone());
                store.write_records(&r)
            }) {
                Ok(()) => {
                    println!("{}", rec.to_line());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "range" => {
            if args.get(1).map(String::as_str) != Some("add") {
                return fail("usage: range add <low> <high>");
            }
            let (Some(lo), Some(hi)) = (args.get(2), args.get(3)) else {
                return fail("range add needs <low> <high>");
            };
            let (Ok(low), Ok(high)) = (lo.parse::<u32>(), hi.parse::<u32>()) else {
                return fail("range bounds must be integers");
            };
            let rec = SysusersRecord::Range { low, high };
            match store.records().and_then(|mut r| {
                r.push(rec.clone());
                store.write_records(&r)
            }) {
                Ok(()) => {
                    println!("{}", rec.to_line());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "apply" => match apply(&store) {
            Ok(()) => {
                println!("systemd-sysusers applied {}", store.path().display());
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "rm" => {
            let Some(n) = args.get(1).and_then(|s| s.parse::<usize>().ok()) else {
                return fail("usage: rm <line-no>");
            };
            if n == 0 {
                return fail("line numbers start at 1");
            }
            match store.records().and_then(|mut r| {
                if n > r.len() {
                    return Err(format!("only {} records", r.len()));
                }
                r.remove(n - 1);
                store.write_records(&r)
            }) {
                Ok(()) => {
                    println!("record {n} removed");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "show" => {
            // Convenience: print the managed file's rendered form.
            match store.records() {
                Ok(recs) => {
                    print!("{}", render_conf(&recs));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
