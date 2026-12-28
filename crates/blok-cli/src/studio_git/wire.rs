//! What this needs of Git's own protocol over HTTP, version 2: the branches, the objects somebody
//! asks for, and a push that moves a branch only from where it was. The same on every server
//! (GitLab, Bitbucket, Bitbucket Data Center), whose REST APIs differ and cannot do all of it.

use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory};
use reqwest::{Method, Url};
use tokio::sync::OwnedSemaphorePermit;

use super::disk::Disk;
use super::pack::{self, NewObject, Oid, Store, Work};
use super::refuse;
use super::web::{Web, away_of};

/// Of what a server sends at once, packed.
const PACK_MOST: u64 = 96 * 1024 * 1024;
/// Of its branches' names, or its word about a push.
const WORDS_MOST: usize = 1024 * 1024;
/// Of what it says about a refusal, shown to a person.
const SAID_MOST: usize = 600;
const NO_COMMIT: &str = "0000000000000000000000000000000000000000";

pub(super) struct Wire {
    pub web: Web,
    /// The repository, as `git clone` takes it.
    pub remote: Url,
    pub disk: Arc<Disk>,
}

/// What of the asked commits comes.
#[derive(Clone, Copy)]
pub(super) enum Part {
    /// They and up to so many before them, with no files.
    History(u32),
    /// Their folders, with the names of the files.
    Trees,
    /// The very objects asked for.
    Objects,
}

/// What the server did with a push.
pub(super) enum Pushed {
    Moved,
    /// Why not, in its words.
    Refused(String),
}

/// One line of the protocol, or one of its marks.
#[derive(Debug, PartialEq, Eq)]
enum Line<'a> {
    Data(&'a [u8]),
    /// `0000`, `0001` or `0002`.
    Mark,
}

/// The first line in `bytes` and how long it is; `None` when more has to come.
fn line_of(bytes: &[u8]) -> Result<Option<(Line<'_>, usize)>, ()> {
    let Some(size) = bytes.get(..4) else {
        return Ok(None);
    };
    let size = std::str::from_utf8(size).map_err(drop)?;
    let size = usize::from_str_radix(size, 16).map_err(drop)?;
    match size {
        0..=2 => Ok(Some((Line::Mark, 4))),
        3 => Err(()),
        size => Ok(bytes.get(4..size).map(|data| (Line::Data(data), size))),
    }
}

fn line(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(format!("{:04x}{text}\n", text.len() + 5).as_bytes());
}

fn trimmed(data: &[u8]) -> String {
    String::from_utf8_lossy(data).trim_end().to_owned()
}

/// Reads the answer to `fetch` as it comes: the pack goes to `file`.
struct Reading {
    file: std::fs::File,
    held: Vec<u8>,
    packing: bool,
    size: u64,
}

impl Reading {
    fn take(&mut self, chunk: &[u8], from: &Wire) -> Result<(), BlokError> {
        self.held.extend_from_slice(chunk);
        let mut at = 0;
        while let Some((line, size)) = line_of(&self.held[at..]).map_err(|()| from.strange())? {
            if let Line::Data(data) = line {
                if let Some(why) = data.strip_prefix(b"ERR ") {
                    return Err(from.refused("send the files", &trimmed(why)));
                }
                match (self.packing, data.split_first()) {
                    (false, _) => self.packing = data.starts_with(b"packfile"),
                    (true, Some((1, part))) => {
                        self.size += part.len() as u64;
                        if self.size > PACK_MOST {
                            return Err(from.too_large());
                        }
                        let io = |e: std::io::Error| {
                            crate::project::cli_io("keep the repository's files", &e)
                        };
                        self.file.write_all(part).map_err(io)?;
                    }
                    (true, Some((3, why))) => {
                        return Err(from.refused("send the files", &trimmed(why)));
                    }
                    (true, _) => {}
                }
            }
            at += size;
        }
        self.held.drain(..at);
        Ok(())
    }
}

impl Wire {
    fn strange(&self) -> BlokError {
        away_of(self.web.label, "does not answer as a Git server does.")
    }

    fn refused(&self, what: &str, why: &str) -> BlokError {
        let why: String = why.chars().take(SAID_MOST).collect();
        self.web.refused(what, &why)
    }

    fn too_large(&self) -> BlokError {
        let why = format!("{} is too large for Studio.", self.web.repository);
        refuse("git_too_large", ErrorCategory::Validation, why)
    }

    /// An address under the repository's own.
    fn address(&self, end: &str) -> Url {
        let mut url = self.remote.clone();
        if let Ok(mut parts) = url.path_segments_mut() {
            parts.pop_if_empty().extend(end.split('/'));
        }
        url
    }

    async fn post(&self, service: &str, body: Vec<u8>) -> Result<reqwest::Response, BlokError> {
        let ask = self.web.git(Method::POST, self.address(service)).await?;
        let ask = ask
            .header("Content-Type", format!("application/x-{service}-request"))
            .header("Accept", format!("application/x-{service}-result"))
            .header("Git-Protocol", "version=2")
            .body(body);
        self.web.send(ask).await
    }

    /// Refuses a server whose Git cannot send a part of a repository, and says so once.
    pub(super) async fn speaks(&self) -> Result<(), BlokError> {
        let mut url = self.address("info/refs");
        url.set_query(Some("service=git-upload-pack"));
        let ask = self.web.git(Method::GET, url).await?;
        let answer = self
            .web
            .send(ask.header("Git-Protocol", "version=2"))
            .await?;
        if !answer.status().is_success() {
            return Err(self.web.no(answer, "open the repository").await);
        }
        let said = self.web.body(answer, WORDS_MOST).await?;
        let mut lines = Lines(&said);
        let mut said = std::iter::from_fn(|| lines.next()).map(trimmed);
        let old = |why: &str| {
            let why = format!(
                "{} {why}, which Studio needs. Update the server, or edit this project on your computer.",
                self.web.label
            );
            refuse("git_unsupported", ErrorCategory::Configuration, why)
        };
        if !said.any(|line| line == "version 2") {
            return Err(old("does not speak version 2 of Git's protocol"));
        }
        let can: Vec<String> = said.collect();
        let fetch = can.iter().find_map(|line| line.strip_prefix("fetch="));
        if !fetch.is_some_and(|can| can.split(' ').any(|one| one == "filter")) {
            return Err(old(
                "does not send a part of a repository (uploadpack.allowFilter)",
            ));
        }
        if can.iter().any(|line| line == "object-format=sha256") {
            return Err(old("has this repository in SHA-256 and not in SHA-1"));
        }
        Ok(())
    }

    /// The last commit of each of `branches`, where there is one.
    pub(super) async fn tips(&self, branches: &[&str]) -> Result<Vec<Option<String>>, BlokError> {
        let mut ask = Vec::new();
        line(&mut ask, "command=ls-refs");
        line(&mut ask, "object-format=sha1");
        ask.extend_from_slice(b"0001");
        for branch in branches {
            line(&mut ask, &format!("ref-prefix refs/heads/{branch}"));
        }
        ask.extend_from_slice(b"0000");
        let answer = self.post("git-upload-pack", ask).await?;
        if !answer.status().is_success() {
            return Err(self.web.no(answer, "read the branches").await);
        }
        let said = self.web.body(answer, WORDS_MOST).await?;
        let mut lines = Lines(&said);
        let mut tips = vec![None; branches.len()];
        while let Some(data) = lines.next() {
            let text = trimmed(data);
            if let Some(why) = text.strip_prefix("ERR ") {
                return Err(self.refused("read the branches", why));
            }
            let Some((commit, name)) = text.split_once(' ') else {
                continue;
            };
            // One that only begins as a branch's name does comes too.
            let name = name.split(' ').next().unwrap_or_default();
            let name = name.strip_prefix("refs/heads/").unwrap_or_default();
            if let Some(at) = branches.iter().position(|branch| *branch == name) {
                Oid::read(commit).ok_or_else(|| self.strange())?;
                tips[at] = Some(commit.to_owned());
            }
        }
        Ok(tips)
    }

    /// `part` of the objects `wants`, in files with no name.
    pub(super) async fn fetch(&self, wants: &[Oid], part: Part) -> Result<Store, BlokError> {
        if wants.is_empty() {
            return Store::empty();
        }
        let room = self.disk.take(PACK_MOST + pack::STORE_MOST).await?;
        self.opened(wants, part, Some(room)).await
    }

    /// The same, for who has room on the disk already.
    pub(super) async fn fetch_in_room(
        &self,
        wants: &[Oid],
        part: Part,
    ) -> Result<Store, BlokError> {
        self.opened(wants, part, None).await
    }

    /// `room` goes with the files, also while they are opened for somebody who left.
    async fn opened(
        &self,
        wants: &[Oid],
        part: Part,
        room: Option<OwnedSemaphorePermit>,
    ) -> Result<Store, BlokError> {
        if wants.is_empty() {
            return Store::empty();
        }
        let mut ask = Vec::new();
        line(&mut ask, "command=fetch");
        line(&mut ask, "object-format=sha1");
        ask.extend_from_slice(b"0001");
        line(&mut ask, "no-progress");
        line(&mut ask, "ofs-delta");
        for want in wants {
            line(&mut ask, &format!("want {want}"));
        }
        match part {
            Part::History(back) => {
                line(&mut ask, &format!("deepen {back}"));
                line(&mut ask, "filter tree:0");
            }
            Part::Trees => {
                line(&mut ask, "deepen 1");
                line(&mut ask, "filter blob:none");
            }
            Part::Objects => {}
        }
        line(&mut ask, "done");
        ask.extend_from_slice(b"0000");
        let mut answer = self.post("git-upload-pack", ask).await?;
        if !answer.status().is_success() {
            return Err(self.web.no(answer, "send the files").await);
        }
        let io = |e: std::io::Error| crate::project::cli_io("keep the repository's files", &e);
        let mut reading = Reading {
            file: tempfile::tempfile().map_err(io)?,
            held: Vec::new(),
            packing: false,
            size: 0,
        };
        while let Some(chunk) = answer.chunk().await.map_err(|e| self.web.away(&e))? {
            reading.take(&chunk, self)?;
        }
        if !reading.packing || !reading.held.is_empty() {
            return Err(self.strange());
        }
        let mut file = reading.file;
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        let most = match part {
            // Twice as many come from two branches, and the server may send a few more.
            Part::History(back) => Some(back.saturating_mul(2) + 1_000),
            Part::Trees | Part::Objects => None,
        };
        let waiting = pack::Waiting::default();
        let work = Work::new(most, Arc::clone(&waiting.0));
        let read = move || Store::read(file, work).map(|store| store.in_room(room));
        let read = tokio::task::spawn_blocking(read).await;
        let read = read.map_err(|e| BlokError::unexpected(format!("{e}"), super::NODE))?;
        read.map_err(|why| match why {
            pack::Bad::TooLarge => self.too_large(),
            pack::Bad::Broken => self.strange(),
            pack::Bad::Disk(e) => io(e),
        })
    }

    /// Sends `objects` and moves `branch` from `old`, or from nothing, to `new`: the server does
    /// both or neither, and only while the branch is where it was.
    pub(super) async fn push(
        &self,
        branch: &str,
        old: Option<&str>,
        new: Oid,
        objects: &[NewObject],
    ) -> Result<Pushed, BlokError> {
        let old = old.unwrap_or(NO_COMMIT);
        let command = format!(
            "{old} {new} refs/heads/{branch}\0 report-status side-band-64k object-format=sha1 agent=blok-studio"
        );
        let mut body = Vec::new();
        line(&mut body, &command);
        body.extend_from_slice(b"0000");
        let packed = pack::write(objects);
        body.extend(packed.map_err(|e| crate::project::cli_io("pack the files", &e))?);
        let answer = self.post("git-receive-pack", body).await?;
        if !answer.status().is_success() {
            return Err(self.web.no(answer, "write to the repository").await);
        }
        let said = self.web.body(answer, WORDS_MOST).await?;
        report(&said).ok_or_else(|| self.strange())
    }
}

/// The lines of an answer that came whole.
struct Lines<'a>(&'a [u8]);

impl<'a> Lines<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            let (line, size) = line_of(self.0).ok().flatten()?;
            self.0 = &self.0[size..];
            if let Line::Data(data) = line {
                return Some(data);
            }
        }
    }
}

/// What a server says of a push of one branch. Its hooks speak beside the report.
fn report(said: &[u8]) -> Option<Pushed> {
    let (mut told, mut aside) = (Vec::new(), String::new());
    let mut lines = Lines(said);
    while let Some(data) = lines.next() {
        match data.split_first() {
            Some((1, part)) => told.extend_from_slice(part),
            Some((2 | 3, part)) => aside.push_str(&String::from_utf8_lossy(part)),
            // It kept to one channel.
            _ => {
                told = said.to_vec();
                break;
            }
        }
    }
    let mut lines = Lines(&told);
    let mut why = None;
    while let Some(data) = lines.next() {
        let text = trimmed(data);
        if text.starts_with("ok ") {
            return Some(Pushed::Moved);
        }
        let no = text.strip_prefix("ng ").and_then(|no| no.split_once(' '));
        let broken = text.strip_prefix("unpack ").filter(|how| *how != "ok");
        why = no.map(|(_, why)| why).or(broken).map(str::to_owned).or(why);
    }
    // Bitbucket draws a bucket over its reason.
    let words = |line: &&str| {
        let letters = line.chars().filter(|c| c.is_alphanumeric()).count();
        letters * 2 > line.chars().filter(|c| !c.is_whitespace()).count()
    };
    let aside: Vec<&str> = aside
        .lines()
        .filter(words)
        .flat_map(str::split_whitespace)
        .filter(|word| *word != "remote:")
        .collect();
    let why = match (why, aside.join(" ")) {
        (None, aside) if aside.is_empty() => return None,
        (why, aside) => format!("{} {aside}", why.unwrap_or_default()),
    };
    Some(Pushed::Refused(why.trim().to_owned()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Line, Pushed, line, line_of, report};

    fn told(lines: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for text in lines {
            line(&mut out, text);
        }
        out.extend_from_slice(b"0000");
        out
    }

    fn beside(channel: u8, data: &[u8]) -> Vec<u8> {
        let mut out = format!("{:04x}", data.len() + 5).into_bytes();
        out.push(channel);
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn a_line_that_did_not_come_whole_waits() {
        assert_eq!(line_of(b"00"), Ok(None));
        assert_eq!(line_of(b"0006a"), Ok(None));
        assert_eq!(line_of(b"0006ab0000"), Ok(Some((Line::Data(b"ab"), 6))));
        assert_eq!(line_of(b"0000"), Ok(Some((Line::Mark, 4))));
        assert_eq!(line_of(b"<htm"), Err(()));
        assert_eq!(line_of(b"0003"), Err(()));
    }

    #[test]
    fn a_push_moved_the_branch_or_says_why_not() {
        let fine = told(&["unpack ok", "ok refs/heads/a"]);
        assert!(matches!(report(&fine), Some(Pushed::Moved)));
        assert!(matches!(report(&beside(1, &fine)), Some(Pushed::Moved)));
        let hook = told(&["unpack ok", "ng refs/heads/a pre-receive hook declined"]);
        let mut said = beside(2, b"  %%% ,((/\n -----\nGitLab: You are not\n allowed.\n");
        said.extend(beside(1, &hook));
        let Some(Pushed::Refused(why)) = report(&said) else {
            panic!("it was refused");
        };
        assert_eq!(
            why,
            "pre-receive hook declined GitLab: You are not allowed."
        );
        assert!(report(b"<html>").is_none());
        assert!(report(&told(&["unpack ok"])).is_none());
    }
}
