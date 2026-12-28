//! What a Git server that wants to stop a Studio of many projects sends (BLOK-721, BLOK-722). Each
//! runs in a process of its own, for what it takes to be its own: the most memory, and the time.

use std::collections::HashMap;
use std::io::{Seek, Write};
use std::process::Command;
use std::time::Instant;

use flate2::Compression;
use flate2::write::ZlibEncoder;

use super::pack::{Bad, Kind, NewObject, Oid, Store, Waiting, Work, write};
use super::trees::{self, Trees};

const MB: usize = 1024 * 1024;
const ALONE: &str = "BLOK_TEST_HOSTILE";

/// `field` of this process, in MB.
fn memory(field: &str) -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix(field));
    let kb = line.and_then(|line| line.split_whitespace().nth(1)?.parse::<usize>().ok());
    kb.unwrap_or_default() / 1024
}

/// Runs `work` of the test `name` alone: `most` MB over what the process had, and `seconds`.
fn alone(name: &str, (most, seconds): (usize, u64), work: impl FnOnce()) {
    if std::env::var(ALONE).is_ok_and(|one| one == name) {
        let (had, began) = (memory("VmRSS"), Instant::now());
        work();
        let (peak, took) = (memory("VmHWM").saturating_sub(had), began.elapsed());
        println!("{name}: {peak} MB, {took:?}");
        assert!(peak <= most, "{peak} MB at its peak, over {most}");
        assert!(took.as_secs() < seconds, "it took {took:?}");
        return;
    }
    let test = format!("studio_git::hostile::{name}");
    let mut alone = Command::new(std::env::current_exe().unwrap());
    let alone = alone
        .args(["--exact", &test, "--nocapture"])
        .env(ALONE, name);
    let ran = alone.output().unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    let why = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{said}{why}");
    // A name that is no test runs nothing, and that passes too.
    assert!(said.contains(&format!("{name}: ")), "{said}");
    println!("{said}");
}

fn read(pack: &[u8]) -> Result<Store, Bad> {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(pack).unwrap();
    file.rewind().unwrap();
    let waiting = Waiting::default();
    Store::read(file, Work::new(None, waiting.0.clone()))
}

fn number(mut size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let more = size > 127;
        out.push(u8::try_from(size & 127).unwrap() | if more { 128 } else { 0 });
        size >>= 7;
        if !more {
            return out;
        }
    }
}

/// `pack` with, after its `had` objects, the deltas `made`: each the base it names and how.
fn with_deltas(mut pack: Vec<u8>, had: usize, made: &[(Oid, Vec<u8>)]) -> Vec<u8> {
    pack.truncate(pack.len() - 20);
    let count = u32::try_from(had + made.len()).unwrap();
    pack[8..12].copy_from_slice(&count.to_be_bytes());
    for (base, how) in made {
        let (first, rest) = (how.len() & 15, how.len() >> 4);
        let more = if rest > 0 { 128 } else { 0 };
        pack.push(7 << 4 | more | u8::try_from(first).unwrap());
        if rest > 0 {
            pack.extend(number(rest));
        }
        pack.extend_from_slice(&base.0);
        let mut packed = ZlibEncoder::new(pack, Compression::default());
        packed.write_all(how).unwrap();
        pack = packed.finish().unwrap();
    }
    pack.extend_from_slice(&[0; 20]);
    pack
}

/// The whole of a base of `size` bytes, copied.
fn whole(size: usize) -> Vec<u8> {
    let mut how = [number(size), number(size)].concat();
    let mut at = 0;
    while at < size {
        let long = (size - at).min(0x10000);
        how.push(0b1011_1111);
        how.extend_from_slice(&u32::try_from(at).unwrap().to_le_bytes());
        how.extend_from_slice(&u16::try_from(long & 0xffff).unwrap().to_le_bytes());
        at += long;
    }
    how
}

fn folder(entries: impl IntoIterator<Item = (&'static str, String, Oid)>) -> NewObject {
    let mut body = Vec::new();
    for (mode, name, oid) in entries {
        body.extend_from_slice(format!("{mode} {name}\0").as_bytes());
        body.extend_from_slice(&oid.0);
    }
    NewObject::new(Kind::Tree, body)
}

const FILE: Oid = Oid([1; 20]);

#[test]
fn deltas_that_all_make_the_same_object() {
    alone("deltas_that_all_make_the_same_object", (64, 40), || {
        let large = NewObject::new(Kind::Blob, vec![b'a'; 8 * MB]);
        let made = vec![(large.name, whole(8 * MB)); 2_000];
        let pack = with_deltas(write(&[large]).unwrap(), 1, &made);
        assert!(pack.len() < MB, "{}", pack.len());
        assert!(matches!(read(&pack), Err(Bad::TooLarge)));
    });
}

#[test]
fn deltas_whose_bases_come_after_them() {
    alone("deltas_whose_bases_come_after_them", (64, 15), || {
        // Each adds a byte to the one before, and the first comes last.
        let mut last = NewObject::new(Kind::Blob, vec![b'a'; 20]);
        let (first, mut made) = (last.name, Vec::new());
        for n in 0..10_000_usize {
            let mut text = last.body().to_vec();
            text.truncate(20);
            text.extend_from_slice(format!("{n:06}").as_bytes());
            let mut how = [number(last.body().len()), number(26)].concat();
            how.extend_from_slice(&[0b1001_0000, 20, 6]);
            how.extend_from_slice(&text[20..]);
            made.push((last.name, how));
            last = NewObject::new(Kind::Blob, text);
        }
        made.reverse();
        let base = NewObject::new(Kind::Blob, vec![b'a'; 20]);
        assert_eq!(base.name, first);
        let store = read(&with_deltas(write(&[base]).unwrap(), 1, &made)).unwrap();
        assert!(store.get(last.name, Kind::Blob).is_some());
    });
}

#[test]
fn a_folder_that_is_there_again_and_again() {
    alone("a_folder_that_is_there_again_and_again", (80, 10), || {
        let mut all = vec![folder(
            (0..20_000).map(|n| ("100644", format!("f{n:06}"), FILE)),
        )];
        for _ in 0..3 {
            let inside = all.last().unwrap().name;
            all.push(folder(
                (0..20).map(|n| ("40000", format!("d{n:02}"), inside)),
            ));
        }
        let root = all.last().unwrap().name;
        let store = read(&write(&all).unwrap()).unwrap();
        let all = Trees::new(&store).files(root, &|_| true);
        assert_eq!(all.unwrap_err().code, "git_too_large");
    });
}

#[test]
fn names_that_are_long_in_folders_that_are_deep() {
    alone(
        "names_that_are_long_in_folders_that_are_deep",
        (80, 10),
        || {
            let files = (0..4_000).map(|n| ("100644", format!("f{n:06}"), FILE));
            let mut all = vec![folder(files)];
            for n in 0..20 {
                let inside = all.last().unwrap().name;
                let name = format!("{n}{}", "x".repeat(100_000));
                all.push(folder([("40000", name, inside)]));
            }
            let empty = folder([]);
            let (root, none) = (all.last().unwrap().name, empty.name);
            all.push(empty);
            let store = read(&write(&all).unwrap()).unwrap();
            let files = Trees::new(&store).files(root, &|_| true);
            assert_eq!(files.unwrap_err().code, "git_too_large");
            let changed = Trees::new(&store).changed(none, root);
            assert_eq!(changed.unwrap_err().code, "git_too_large");
        },
    );
}

fn commit(parents: &[Oid], message: &[u8]) -> NewObject {
    let mut body = format!("tree {FILE}\n").into_bytes();
    for parent in parents {
        body.extend_from_slice(format!("parent {parent}\n").as_bytes());
    }
    body.extend_from_slice(b"author Ana <ana@example.com> 1766880000 -0300\n\n");
    body.extend_from_slice(message);
    NewObject::new(Kind::Commit, body)
}

#[test]
fn commits_with_a_message_of_megabytes() {
    alone("commits_with_a_message_of_megabytes", (80, 25), || {
        let (mut packs, mut last) = (Vec::new(), None);
        for n in 0..6_u8 {
            // Not text, so each byte would take three.
            let mut message = vec![0xff; 8 * MB - 1024];
            message[0] = n;
            let one = commit(last.as_slice(), &message);
            last = Some(one.name);
            let pack = write(&[one]).unwrap();
            packs.extend_from_slice(&pack[12..pack.len() - 20]);
        }
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x06".to_vec();
        pack.append(&mut packs);
        pack.extend_from_slice(&[0; 20]);
        let store = read(&pack).unwrap();
        let known = trees::history(&store).unwrap();
        assert_eq!(known.len(), 6);
        assert!(known.values().all(|one| one.title.len() <= 900));
    });
}

#[test]
fn commits_with_more_parents_than_anybody_joins() {
    alone(
        "commits_with_more_parents_than_anybody_joins",
        (80, 60),
        || {
            let some = |many: u32, from: u32| -> Vec<Oid> {
                let one = |n: u32| {
                    let mut oid = [7; 20];
                    oid[..4].copy_from_slice(&n.to_be_bytes());
                    Oid(oid)
                };
                (from..from + many).map(one).collect()
            };
            // One of 174,000, and many of as many as one may have.
            let large = commit(&some(174_000, 0), b"");
            let store = read(&write(&[large]).unwrap()).unwrap();
            assert!(trees::history(&store).is_err());
            let all: Vec<_> = (0..6_000).map(|n| commit(&some(100, n), b"")).collect();
            let store = read(&write(&all).unwrap()).unwrap();
            let why = trees::history(&store).unwrap_err();
            assert_eq!(why.code, "git_too_large");
        },
    );
}

#[test]
fn branches_that_meet_at_every_commit() {
    alone("branches_that_meet_at_every_commit", (80, 10), || {
        let name = |side: u8, n: u32| {
            let mut oid = [side; 20];
            oid[..4].copy_from_slice(&n.to_be_bytes());
            Oid(oid)
        };
        let one = |side, n: u32, parents| {
            let of = trees::Commit {
                name: name(side, n),
                tree: FILE,
                parents,
                by: String::new(),
                at: i64::from(n),
                title: String::new(),
            };
            (of.name, of)
        };
        let known: HashMap<Oid, trees::Commit> = (1..50_000)
            .flat_map(|n| {
                let ours = vec![name(1, n - 1), name(2, n - 1)];
                [one(2, n, vec![name(2, n - 1)]), one(1, n, ours)]
            })
            .collect();
        let apart = trees::apart(&known, name(2, 49_999), name(1, 49_999)).unwrap();
        assert_eq!(apart.from, name(2, 49_998));
    });
}
