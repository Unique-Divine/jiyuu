use super::*;

const A: &str =
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str =
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn conflict(reason: Reason) -> Conflict<'static> {
    Conflict {
        reason,
        active: Peer {
            version: "2.3.1",
            build: A,
            cache: B,
            protocol: 1,
        },
        requested: Peer {
            version: "2.4.0",
            build: B,
            cache: A,
            protocol: 2,
        },
    }
}

#[test]
fn the_rendezvous_key_is_the_one_installed_builds_use() {
    assert_eq!(format!("{:016x}", rendezvous_key()), "c888acc3ae367a1e");
}

#[test]
fn every_refusal_a_daemon_restart_fixes_names_both_sides_and_the_command() {
    let message = conflict(Reason::Protocol).message().unwrap();
    assert_eq!(
        message,
        "this client (Mori 2.4.0, daemon protocol 2) cannot use the running \
         daemon (Mori 2.3.1, daemon protocol 1). Run `mori daemon stop`, then \
         retry."
    );
    for reason in [Reason::Version, Reason::Build] {
        let message = conflict(reason).message().unwrap();
        assert!(message.contains("Mori 2.4.0, build bbbbbbbbbbbb)"));
        assert!(message.contains("Mori 2.3.1, build aaaaaaaaaaaa)"));
        assert!(message.contains("`mori daemon stop`"));
    }
}

#[test]
fn the_longest_message_fits_the_wire_field() {
    let version = "v".repeat(63);
    for reason in [Reason::Version, Reason::Protocol, Reason::CacheRoot] {
        let mut longest = conflict(reason);
        longest.active.version = &version;
        longest.requested.version = &version;
        longest.active.protocol = u32::MAX;
        longest.requested.protocol = u32::MAX;
        assert!(longest.message().unwrap().len() < 512);
    }
}

#[test]
fn unprintable_or_malformed_identities_are_never_shown_or_logged() {
    let long = "v".repeat(64);
    for version in ["", "2.4\n", "2.4\u{e9}", &long] {
        let mut bad = conflict(Reason::Protocol);
        bad.requested.version = version;
        assert_eq!(bad.message(), None, "{version:?}");
        assert_eq!(bad.record(0), None, "{version:?}");
    }
    for build in ["", "not-a-sha256", &A.to_uppercase()] {
        let mut bad = conflict(Reason::Protocol);
        bad.active.build = build;
        assert_eq!(bad.message(), None, "{build:?}");
    }
    let mut unknown = conflict(Reason::CacheRoot);
    unknown.active.cache = "";
    assert_eq!(unknown.message(), None);
}

#[test]
fn only_known_wire_statuses_are_conflicts() {
    let known: Vec<_> = (-1..=8)
        .filter(|&status| Reason::from_status(status).is_some())
        .collect();
    assert_eq!(known, [2, 3, 4, 7]);
}

#[test]
fn a_file_that_shrinks_while_it_is_hashed_has_no_fingerprint() {
    let path =
        std::env::temp_dir().join(format!("mori-read-{}", std::process::id()));
    let bytes: Vec<u8> = (0..150_000u32).map(|at| at as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut read: Vec<u8> = Vec::new();
    assert!(read_exactly(&file, 150_000, |part| read.extend(part)));
    assert!(read == bytes);
    assert!(!read_exactly(&file, 150_001, |_| {}));
}
