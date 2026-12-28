//! Git's objects as they travel: a pack that came is opened into a file of this process, and one
//! that goes is made in memory. What comes is a server's word, so sizes are counted, not believed.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use blok_domain::BlokError;
use flate2::bufread::ZlibDecoder;
use sha1::{Digest, Sha1};
use tokio::sync::OwnedSemaphorePermit;

/// Of all the objects of a pack, opened.
pub(super) const STORE_MOST: u64 = 160 * 1024 * 1024;
/// A larger one is left out: no workflow, and no folder anybody looks at.
const OBJECT_MOST: u64 = 8 * 1024 * 1024;
const OBJECTS_MOST: u32 = 300_000;
/// Of all that is opened, read again as a base and made, kept or not: a pack of a few bytes may ask
/// for the same large object a hundred thousand times (BLOK-722).
const WORK_MOST: u64 = 1024 * 1024 * 1024;
const TIME_MOST: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Oid(pub [u8; 20]);

impl Oid {
    pub(super) fn read(text: &str) -> Option<Self> {
        let mut oid = [0; 20];
        let bytes = text.as_bytes();
        if bytes.len() != 40 || !bytes.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        for (at, byte) in oid.iter_mut().enumerate() {
            *byte = u8::from_str_radix(text.get(at * 2..at * 2 + 2)?, 16).ok()?;
        }
        Some(Self(oid))
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Commit,
    Tree,
    Blob,
    Tag,
}

impl Kind {
    const fn word(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tree => "tree",
            Self::Blob => "blob",
            Self::Tag => "tag",
        }
    }

    const fn number(self) -> u8 {
        match self {
            Self::Commit => 1,
            Self::Tree => 2,
            Self::Blob => 3,
            Self::Tag => 4,
        }
    }
}

fn oid_of(kind: Kind, body: &[u8]) -> Oid {
    let mut hash = Sha1::new();
    hash.update(format!("{} {}\0", kind.word(), body.len()));
    hash.update(body);
    Oid(hash.finalize().into())
}

/// Why a pack does not open.
#[derive(Debug)]
pub(super) enum Bad {
    Broken,
    TooLarge,
    Disk(io::Error),
}

/// What opening one pack may still cost.
pub(super) struct Work {
    left: u64,
    objects: u32,
    until: Instant,
    stopped: Arc<AtomicBool>,
}

impl Work {
    /// Of a pack of up to `objects`, until `stopped`.
    pub(super) fn new(objects: Option<u32>, stopped: Arc<AtomicBool>) -> Self {
        Self {
            left: WORK_MOST,
            objects: objects.unwrap_or(OBJECTS_MOST).min(OBJECTS_MOST),
            until: Instant::now() + TIME_MOST,
            stopped,
        }
    }

    fn spend(&mut self, bytes: u64) -> Result<(), Bad> {
        self.left = self.left.checked_sub(bytes).ok_or(Bad::TooLarge)?;
        if Instant::now() > self.until || self.stopped.load(Ordering::Relaxed) {
            return Err(Bad::TooLarge);
        }
        Ok(())
    }
}

/// Ends the work of whoever no longer waits for it: a thread is not stopped by itself.
#[derive(Default)]
pub(super) struct Waiting(pub Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
struct Place {
    kind: Kind,
    at: u64,
    size: usize,
}

/// The objects that came, in a file with no name.
pub(super) struct Store {
    file: Mutex<File>,
    end: u64,
    by_name: HashMap<Oid, Place>,
    /// Its room on the disk, for as long as the file is there.
    _room: Option<OwnedSemaphorePermit>,
}

/// The pack, while it is read.
struct Source {
    file: BufReader<File>,
    work: Work,
}

impl Source {
    fn exactly<const N: usize>(&mut self) -> Result<[u8; N], Bad> {
        let mut bytes = [0; N];
        self.file.read_exact(&mut bytes).map_err(|_| Bad::Broken)?;
        Ok(bytes)
    }

    fn at(&mut self) -> Result<u64, Bad> {
        self.file.stream_position().map_err(Bad::Disk)
    }

    /// The type of the next object, and its size.
    fn head(&mut self) -> Result<(u8, u64), Bad> {
        let [first] = self.exactly()?;
        let mut size = u64::from(first & 15);
        let (mut more, mut shift) = (first & 128 != 0, 4);
        while more {
            let [byte] = self.exactly()?;
            if shift > 53 {
                return Err(Bad::Broken);
            }
            size |= u64::from(byte & 127) << shift;
            (more, shift) = (byte & 128 != 0, shift + 7);
        }
        Ok((first >> 4 & 7, size))
    }

    /// How far back the object is that a delta is made from.
    fn back(&mut self) -> Result<u64, Bad> {
        let [mut byte] = self.exactly()?;
        let mut back = u64::from(byte & 127);
        while byte & 128 != 0 {
            [byte] = self.exactly()?;
            let more = back.checked_add(1).and_then(|b| b.checked_mul(128));
            back = more.ok_or(Bad::Broken)? | u64::from(byte & 127);
        }
        Ok(back)
    }

    /// What is packed next, of `size` bytes once opened; `None` when that is too much to keep.
    fn open(&mut self, size: u64) -> Result<Option<Vec<u8>>, Bad> {
        // An empty buffer at the end of the file, and not a broken stream.
        self.file.fill_buf().map_err(Bad::Disk)?;
        let mut packed = ZlibDecoder::new(&mut self.file);
        if size > OBJECT_MOST {
            // Its size is only what it says: a part at a time.
            loop {
                let went = io::copy(&mut (&mut packed).take(OBJECT_MOST), &mut io::sink());
                match went.map_err(|_| Bad::Broken)? {
                    0 => return Ok(None),
                    went => self.work.spend(went)?,
                }
            }
        }
        self.work.spend(size)?;
        let mut body = Vec::new();
        let read = (&mut packed).take(size + 1).read_to_end(&mut body);
        read.map_err(|_| Bad::Broken)?;
        if body.len() as u64 != size {
            return Err(Bad::Broken);
        }
        // The reader stops after its checksum only once it was told there is no more.
        match packed.read(&mut [0]) {
            Ok(0) => Ok(Some(body)),
            _ => Err(Bad::Broken),
        }
    }
}

impl Store {
    fn new() -> io::Result<Self> {
        Ok(Self {
            file: Mutex::new(tempfile::tempfile()?),
            end: 0,
            by_name: HashMap::new(),
            _room: None,
        })
    }

    pub(super) fn empty() -> Result<Self, BlokError> {
        Self::new().map_err(|e| crate::project::cli_io("keep the repository's files", &e))
    }

    /// The store that has `room` until it goes.
    pub(super) fn in_room(self, room: Option<OwnedSemaphorePermit>) -> Self {
        Self {
            _room: room,
            ..self
        }
    }

    /// Opens the pack in `file`.
    pub(super) fn read(file: File, work: Work) -> Result<Self, Bad> {
        let mut from = Source {
            file: BufReader::with_capacity(64 * 1024, file),
            work,
        };
        let head: [u8; 8] = from.exactly()?;
        if head != *b"PACK\0\0\0\x02" {
            return Err(Bad::Broken);
        }
        let count = u32::from_be_bytes(from.exactly()?);
        if count > from.work.objects {
            return Err(Bad::TooLarge);
        }
        let mut store = Self::new().map_err(Bad::Disk)?;
        // Where each object is in the pack: a delta names its base by that.
        let mut names: HashMap<u64, Oid> = HashMap::new();
        let mut waiting: HashMap<Oid, Vec<Place>> = HashMap::new();
        for _ in 0..count {
            let offset = from.at()?;
            let (kind, size) = from.head()?;
            let kind = match kind {
                1 => Kind::Commit,
                2 => Kind::Tree,
                3 => Kind::Blob,
                4 => Kind::Tag,
                6 | 7 => {
                    store.delta(&mut from, (kind, size, offset), &mut names, &mut waiting)?;
                    continue;
                }
                _ => return Err(Bad::Broken),
            };
            if let Some(body) = from.open(size)? {
                names.insert(offset, store.put(kind, &body)?);
            }
        }
        store.settle(waiting, &mut from.work)?;
        Ok(store)
    }

    fn delta(
        &mut self,
        from: &mut Source,
        (kind, size, offset): (u8, u64, u64),
        names: &mut HashMap<u64, Oid>,
        waiting: &mut HashMap<Oid, Vec<Place>>,
    ) -> Result<(), Bad> {
        let base = if kind == 7 {
            Some(Oid(from.exactly()?))
        } else {
            let back = from.back()?;
            let at = offset.checked_sub(back).ok_or(Bad::Broken)?;
            names.get(&at).copied()
        };
        let how = from.open(size)?;
        // One made from something left out is left out too.
        let (Some(base), Some(how)) = (base, how) else {
            return Ok(());
        };
        if self.by_name.contains_key(&base) {
            if let Some((kind, body)) = self.changed(base, &how, &mut from.work)? {
                names.insert(offset, self.put(kind, &body)?);
            }
            return Ok(());
        }
        let how = self.keep(Kind::Blob, &how)?;
        waiting.entry(base).or_default().push(how);
        Ok(())
    }

    /// Those whose base came after them, each once: a base that came asks for the ones made of it.
    fn settle(
        &mut self,
        mut waiting: HashMap<Oid, Vec<Place>>,
        work: &mut Work,
    ) -> Result<(), Bad> {
        let known = waiting
            .keys()
            .filter(|base| self.by_name.contains_key(base));
        let mut came: Vec<Oid> = known.copied().collect();
        while let Some(base) = came.pop() {
            for one in waiting.remove(&base).unwrap_or_default() {
                work.spend(one.size as u64)?;
                let how = self.at(one).map_err(Bad::Disk)?;
                if let Some((kind, body)) = self.changed(base, &how, work)? {
                    came.push(self.put(kind, &body)?);
                }
            }
        }
        Ok(())
    }

    /// The object `base` after `how`.
    fn changed(
        &self,
        base: Oid,
        how: &[u8],
        work: &mut Work,
    ) -> Result<Option<(Kind, Vec<u8>)>, Bad> {
        let Some(place) = self.by_name.get(&base).copied() else {
            return Ok(None);
        };
        work.spend(place.size as u64)?;
        let base = self.at(place).map_err(Bad::Disk)?;
        let made = apply(&base, how)?;
        work.spend(made.as_ref().map_or(0, Vec::len) as u64)?;
        Ok(made.map(|body| (place.kind, body)))
    }

    fn keep(&mut self, kind: Kind, body: &[u8]) -> Result<Place, Bad> {
        let place = Place {
            kind,
            at: self.end,
            size: body.len(),
        };
        self.end += body.len() as u64;
        if self.end > STORE_MOST {
            return Err(Bad::TooLarge);
        }
        let file = self.file.get_mut().unwrap_or_else(PoisonError::into_inner);
        file.seek(SeekFrom::Start(place.at)).map_err(Bad::Disk)?;
        file.write_all(body).map_err(Bad::Disk)?;
        Ok(place)
    }

    fn put(&mut self, kind: Kind, body: &[u8]) -> Result<Oid, Bad> {
        let name = oid_of(kind, body);
        if !self.by_name.contains_key(&name) {
            let place = self.keep(kind, body)?;
            self.by_name.insert(name, place);
        }
        Ok(name)
    }

    fn at(&self, place: Place) -> io::Result<Vec<u8>> {
        let mut body = vec![0; place.size];
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        file.seek(SeekFrom::Start(place.at))?;
        file.read_exact(&mut body)?;
        Ok(body)
    }

    /// The object `name`, where it came and is of that kind.
    pub(super) fn get(&self, name: Oid, kind: Kind) -> Option<Vec<u8>> {
        let place = self.by_name.get(&name).filter(|place| place.kind == kind)?;
        self.at(*place).ok()
    }

    pub(super) fn names(&self, kind: Kind) -> impl Iterator<Item = Oid> + '_ {
        let of = self.by_name.iter().filter(move |(_, at)| at.kind == kind);
        of.map(|(name, _)| *name)
    }
}

/// A size at the start of a delta, seven bits at a time.
fn size_of(how: &mut &[u8]) -> Result<u64, Bad> {
    let (mut size, mut shift) = (0, 0);
    loop {
        let (byte, rest) = how.split_first().ok_or(Bad::Broken)?;
        if shift > 56 {
            return Err(Bad::Broken);
        }
        size |= u64::from(byte & 127) << shift;
        (*how, shift) = (rest, shift + 7);
        if byte & 128 == 0 {
            return Ok(size);
        }
    }
}

/// `base` after the instructions `how`; `None` when that is too large to keep.
fn apply(base: &[u8], mut how: &[u8]) -> Result<Option<Vec<u8>>, Bad> {
    if size_of(&mut how)? != base.len() as u64 {
        return Err(Bad::Broken);
    }
    let size = size_of(&mut how)?;
    if size > OBJECT_MOST {
        return Ok(None);
    }
    let size = usize::try_from(size).map_err(|_| Bad::Broken)?;
    let mut made = Vec::with_capacity(size);
    while let Some((&step, rest)) = how.split_first() {
        how = rest;
        let part = if step & 128 == 0 {
            // `step` bytes that follow; none is not an instruction.
            let part = how.get(..usize::from(step)).filter(|part| !part.is_empty());
            how = how.get(usize::from(step)..).unwrap_or_default();
            part
        } else {
            let mut number = |bits: std::ops::Range<u32>| {
                let mut value = 0;
                for (at, bit) in bits.enumerate() {
                    if step >> bit & 1 == 1 {
                        let (byte, rest) = how.split_first().ok_or(Bad::Broken)?;
                        value |= usize::from(*byte) << (8 * at);
                        how = rest;
                    }
                }
                Ok(value)
            };
            let (from, long) = (number(0..4)?, number(4..7)?);
            let long = if long == 0 { 0x10000 } else { long };
            base.get(from..from.saturating_add(long))
        };
        made.extend_from_slice(part.ok_or(Bad::Broken)?);
        if made.len() > size {
            return Err(Bad::Broken);
        }
    }
    if made.len() != size {
        return Err(Bad::Broken);
    }
    Ok(Some(made))
}

/// An object to be sent.
#[derive(Debug)]
pub(super) struct NewObject {
    pub name: Oid,
    kind: Kind,
    body: Vec<u8>,
}

impl NewObject {
    pub(super) fn new(kind: Kind, body: Vec<u8>) -> Self {
        Self {
            name: oid_of(kind, &body),
            kind,
            body,
        }
    }

    pub(super) fn body(&self) -> &[u8] {
        &self.body
    }
}

/// The pack of `objects`, each whole.
pub(super) fn write(objects: &[NewObject]) -> io::Result<Vec<u8>> {
    let mut pack = b"PACK\0\0\0\x02".to_vec();
    let count = u32::try_from(objects.len()).unwrap_or(u32::MAX);
    pack.extend_from_slice(&count.to_be_bytes());
    for one in objects {
        let mut size = one.body.len();
        let mut byte = one.kind.number() << 4 | low(size, 15);
        size >>= 4;
        while size > 0 {
            pack.push(byte | 128);
            byte = low(size, 127);
            size >>= 7;
        }
        pack.push(byte);
        let mut packed = flate2::write::ZlibEncoder::new(pack, flate2::Compression::default());
        packed.write_all(&one.body)?;
        pack = packed.finish()?;
    }
    let sum = Sha1::digest(&pack);
    pack.extend_from_slice(&sum);
    Ok(pack)
}

/// The bits of `size` under `mask`.
fn low(size: usize, mask: u8) -> u8 {
    u8::try_from(size & usize::from(mask)).unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::{Seek, SeekFrom, Write};
    use std::process::{Command, Stdio};

    use super::{Bad, Kind, NewObject, Oid, Store, Waiting, Work, apply, write};

    fn opened(pack: &[u8]) -> Result<Store, Bad> {
        let waiting = Waiting::default();
        Store::read(file(pack), Work::new(None, waiting.0.clone()))
    }

    fn file(bytes: &[u8]) -> std::fs::File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file
    }

    #[test]
    fn what_is_packed_opens_the_same() {
        let long = "a line of a workflow\n".repeat(10_000);
        let objects = [
            NewObject::new(Kind::Blob, Vec::new()),
            NewObject::new(Kind::Blob, b"what is up, doc?".to_vec()),
            NewObject::new(Kind::Blob, long.into_bytes()),
        ];
        let known = "bd9dbf5aae1a3862dd1526723246b20206e5fc37";
        assert_eq!(objects[1].name.to_string(), known);
        assert_eq!(Oid::read(known), Some(objects[1].name));
        assert_eq!(Oid::read(&known.replace('b', "é")), None);
        let store = opened(&write(&objects).unwrap()).unwrap();
        for one in &objects {
            assert_eq!(store.get(one.name, Kind::Blob).unwrap(), one.body);
            assert!(store.get(one.name, Kind::Tree).is_none());
        }
    }

    #[test]
    fn a_pack_of_gits_own_with_deltas_opens() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str], input: &[u8]| {
            let mut child = Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            child.wait_with_output().unwrap().stdout
        };
        git(&["init", "-q"], b"");
        let texts: Vec<String> = (0..20)
            .map(|n| {
                let lines = (0..500).map(|line| format!("{} {line}\n", line * 7919 % 1013));
                lines.collect::<String>() + &format!("the end of {n}\n")
            })
            .collect();
        let mut names = String::new();
        for text in &texts {
            let name = git(&["hash-object", "-w", "--stdin"], text.as_bytes());
            names.push_str(std::str::from_utf8(&name).unwrap());
        }
        for how in [&["--delta-base-offset"][..], &[]] {
            let mut args = vec!["pack-objects", "--stdout", "-q"];
            args.extend(how);
            let pack = git(&args, names.as_bytes());
            let all: usize = texts.iter().map(String::len).sum();
            assert!(pack.len() < all / 10, "it has deltas");
            let store = opened(&pack).unwrap();
            for (name, text) in names.lines().zip(&texts) {
                let body = store.get(Oid::read(name).unwrap(), Kind::Blob).unwrap();
                assert_eq!(body, text.as_bytes());
            }
            // Cut anywhere, it is refused and nothing breaks.
            for end in (0..pack.len() - 21).step_by(37) {
                assert!(opened(&pack[..end]).is_err(), "{end}");
            }
        }
    }

    #[test]
    fn a_delta_never_reads_outside_its_base() {
        let base = b"0123456789";
        let made = apply(base, &[10, 5, 0b1001_0001, 2, 3, 2, b'a', b'b']);
        assert_eq!(made.unwrap().unwrap(), b"234ab");
        for how in [
            &[10, 5, 0b1001_0001, 8, 5][..],
            &[9, 1, 1, b'a'],
            &[10, 1, 2, b'a', b'b'],
            &[10, 3, 1, b'a'],
            &[10, 1, 0],
            &[10, 1, 5, b'a'],
            &[10],
            &[],
        ] {
            assert!(matches!(apply(base, how), Err(Bad::Broken)), "{how:?}");
        }
        let huge = [10, 0x80, 0x80, 0x80, 0x80, 1];
        assert!(apply(base, &huge).unwrap().is_none());
    }

    #[test]
    fn a_pack_that_promises_too_much_is_refused() {
        let mut pack = b"PACK\0\0\0\x02".to_vec();
        pack.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(opened(&pack), Err(Bad::TooLarge)));
        assert!(matches!(opened(b"<html>"), Err(Bad::Broken)));
    }
}
