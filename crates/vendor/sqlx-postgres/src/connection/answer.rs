// BLOK patch (BLOK-598): what a connection with `answer-max` takes of a server it does not trust.
//
// `blokctl studio serve --tickets` reads the databases of many people in one process, and whoever
// owns one writes what they like in it. A value over `VALUE_MAX` is dropped as it arrives, with
// `TOO_LARGE` in its place, so it never is in memory; the answers of one statement stop at a weight
// that stands for what they take once read, which can be far more than their text. The server itself
// may be a program that only speaks as Postgres (BLOK-733), so what else it sends has a limit too.

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use sqlx_core::bytes::{Buf, BufMut, Bytes, BytesMut};

use crate::error::Error;
use crate::message::{BackendMessageFormat, ReceivedMessage};

/// The largest value taken whole, in bytes.
const VALUE_MAX: usize = 1024 * 1024;
/// What is read in place of a larger one: a JSON text.
const TOO_LARGE: &[u8] = b"\"[TOO LARGE]\"";
/// What an object and one more item take in memory, beside their text.
const OBJECT: usize = 600;
const ITEM: usize = 32;
/// What a row, and each of its values, take beside their text, null or not (BLOK-733).
const ROW: usize = 200;
const VALUE: usize = 48;
/// The columns of an answer: the most Postgres itself gives.
const COLUMNS_MAX: u16 = 1664;
/// The settings a server tells of, kept as long as its connection: Postgres has about 15.
const SETTINGS_MAX: usize = 100;
const SETTING_MAX: usize = 4096;

/// How long one statement may take until its last answer (BLOK-732). `statement_timeout` is asked of
/// the server, which is the customer's; a little more than what Studio asks for there.
const ANSWERS_WITHIN: Duration = Duration::from_secs(20);

/// The limit of a connection, and what the statement it runs used of it.
#[derive(Debug)]
pub(crate) struct Answers {
    max: usize,
    used: usize,
    /// A row with a large value, until all of it arrived.
    row: Option<LargeRow>,
    /// When the first answer of the statement was waited for. One that was too late leaves it as it
    /// is, so that nothing more is waited for on this connection, which the pool then closes.
    asked: Option<Instant>,
}

#[derive(Debug)]
struct LargeRow {
    /// Bytes of the message that did not arrive yet.
    left: usize,
    counted: bool,
    /// What is left of the value being read, and whether it is taken.
    value: (usize, bool),
    taken: BytesMut,
}

pub(crate) type Step = ControlFlow<ReceivedMessage, usize>;

impl Answers {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max,
            used: 0,
            row: None,
            asked: None,
        }
    }

    /// How much longer the statement's answers are waited for.
    pub(crate) fn patience(&mut self) -> Duration {
        let asked = self.asked.get_or_insert_with(Instant::now);
        ANSWERS_WITHIN.saturating_sub(asked.elapsed())
    }

    /// The next message, or how much of it to wait for. `None` leaves an ordinary one to be read as
    /// always. Whatever it takes from `buf` it keeps, so it may be left at any point.
    pub(crate) fn next(&mut self, buf: &mut BytesMut) -> Result<Option<Step>, Error> {
        if self.row.is_none() {
            let Some(mut header) = buf.get(..5) else {
                return Ok(None);
            };
            let format = BackendMessageFormat::try_from_u8(header.get_u8())?;
            let len = header.get_u32() as usize;
            if len <= VALUE_MAX {
                return Ok(None);
            }
            if format != BackendMessageFormat::DataRow {
                return Err(err_protocol!("a message of {len} bytes"));
            }
            buf.advance(5);
            self.row = Some(LargeRow {
                left: len - 4,
                counted: false,
                value: (0, false),
                taken: BytesMut::new(),
            });
        }
        let Some(row) = &mut self.row else {
            return Ok(None);
        };
        if let Some(wait) = row.read(buf)? {
            return Ok(Some(ControlFlow::Continue(wait)));
        }
        let contents = std::mem::take(&mut row.taken).freeze();
        self.row = None;
        let format = BackendMessageFormat::DataRow;
        Ok(Some(ControlFlow::Break(ReceivedMessage {
            format,
            contents,
        })))
    }

    /// Counts a message in, and refuses the one that is too much.
    pub(crate) fn count(&mut self, message: &ReceivedMessage) -> Result<(), Error> {
        match message.format {
            BackendMessageFormat::ReadyForQuery => {
                self.used = 0;
                self.asked = None;
            }
            BackendMessageFormat::DataRow => self.used += weight(&message.contents),
            BackendMessageFormat::RowDescription if columns(&message.contents) > COLUMNS_MAX => {
                return Err(err_protocol!("answer too large: over {COLUMNS_MAX} columns"));
            }
            BackendMessageFormat::ParameterStatus if message.contents.len() > SETTING_MAX => {
                return Err(err_protocol!("a setting of {} bytes", message.contents.len()));
            }
            _ => {}
        }
        if self.used > self.max {
            return Err(err_protocol!("answer too large: over {}", self.max));
        }
        Ok(())
    }

    /// Refuses one more setting, when `kept` are kept.
    pub(crate) fn takes_a_setting(kept: usize) -> Result<(), Error> {
        if kept >= SETTINGS_MAX {
            return Err(err_protocol!("over {SETTINGS_MAX} settings"));
        }
        Ok(())
    }
}

/// How many a row has, or its description.
fn columns(contents: &Bytes) -> u16 {
    contents.get(..2).map_or(0, |mut count| count.get_u16())
}

fn weight(contents: &Bytes) -> usize {
    let extra = |byte: &u8| match byte {
        b'{' => OBJECT,
        b',' | b'[' => ITEM,
        _ => 0,
    };
    let row = ROW + usize::from(columns(contents)) * VALUE;
    row + contents.len() + contents.iter().map(extra).sum::<usize>()
}

impl LargeRow {
    /// Reads what is in `buf`; how many bytes it waits for, or `None` when the row is whole.
    fn read(&mut self, buf: &mut BytesMut) -> Result<Option<usize>, Error> {
        while self.left > 0 {
            let (value, is_taken) = self.value;
            if value > 0 {
                let here = value.min(buf.len()).min(self.left);
                if here == 0 {
                    return Ok(Some(1));
                }
                let part = buf.split_to(here);
                if is_taken {
                    self.taken.put_slice(&part);
                }
                self.value.0 -= here;
                self.left -= here;
                continue;
            }
            let size = if self.counted { 4 } else { 2 };
            if self.left < size {
                return Err(err_protocol!("a row that does not add up"));
            }
            if buf.len() < size {
                return Ok(Some(size));
            }
            self.left -= size;
            if self.counted {
                self.value(buf.get_i32());
            } else {
                self.taken.put_u16(buf.get_u16());
                self.counted = true;
            }
        }
        if self.value.0 > 0 {
            return Err(err_protocol!("a row that does not add up"));
        }
        Ok(None)
    }

    /// The next value is of `len` bytes, or null.
    fn value(&mut self, len: i32) {
        let size = usize::try_from(len).unwrap_or(0);
        let is_taken = size <= VALUE_MAX;
        self.value = (size, is_taken);
        if is_taken {
            self.taken.put_i32(len);
        } else {
            self.taken.put_i32(TOO_LARGE.len() as i32);
            self.taken.put_slice(TOO_LARGE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(values: &[Option<&[u8]>]) -> Vec<u8> {
        let mut body = BytesMut::new();
        body.put_u16(values.len() as u16);
        for value in values {
            body.put_i32(value.map_or(-1, |value| value.len() as i32));
            body.put_slice(value.unwrap_or_default());
        }
        let mut whole = BytesMut::new();
        whole.put_u8(b'D');
        whole.put_u32(body.len() as u32 + 4);
        whole.put_slice(&body);
        whole.to_vec()
    }

    /// Feeds `bytes` in pieces of `piece`; the row read, and the most that was held.
    fn read(bytes: &[u8], piece: usize) -> (Bytes, usize) {
        let mut answers = Answers::new(1 << 30);
        let mut buf = BytesMut::new();
        let mut held = 0;
        for part in bytes.chunks(piece) {
            buf.extend_from_slice(part);
            match answers.next(&mut buf).unwrap() {
                Some(ControlFlow::Break(message)) => return (message.contents, held),
                Some(ControlFlow::Continue(_)) => {
                    let taken = answers.row.as_ref().map_or(0, |row| row.taken.len());
                    held = held.max(buf.len() + taken);
                }
                None => assert!(buf.len() < 5),
            }
        }
        panic!("the row never ended");
    }

    #[test]
    fn a_large_value_never_is_in_memory_and_the_rest_of_its_row_is() {
        let large = vec![b'x'; 5 * VALUE_MAX];
        let whole = vec![b'y'; VALUE_MAX];
        let sent = row(&[Some(b"run_1"), Some(&large), None, Some(&whole), Some(b"")]);
        let want = row(&[Some(b"run_1"), Some(TOO_LARGE), None, Some(&whole), Some(b"")]);
        for piece in [3, 8191, 100_000] {
            let (got, held) = read(&sent, piece);
            assert!(got == want[5..], "pieces of {piece}");
            assert!(held < 2 * VALUE_MAX, "{held}");
        }
    }

    #[test]
    fn a_row_that_lies_about_its_length_is_refused() {
        let large = vec![b'x'; 2 * VALUE_MAX];
        let mut sent = row(&[Some(&large)]);
        sent[7..11].copy_from_slice(&i32::MAX.to_be_bytes());
        let mut buf = BytesMut::from(&sent[..]);
        assert!(Answers::new(1 << 30).next(&mut buf).is_err());
        let mut buf = BytesMut::from(&b"N\x7f\xff\xff\xff"[..]);
        assert!(Answers::new(1 << 30).next(&mut buf).is_err());
    }

    fn message(format: BackendMessageFormat, contents: impl Into<Vec<u8>>) -> ReceivedMessage {
        ReceivedMessage { format, contents: Bytes::from(contents.into()) }
    }

    #[test]
    fn a_statement_has_so_much_and_the_next_one_as_much_again() {
        let mut answers = Answers::new(ROW + 2 * VALUE);
        let one = row(&[Some(&[b'a'; 30])]);
        let plain = || message(BackendMessageFormat::DataRow, &one[5..]);
        answers.count(&plain()).unwrap();
        assert!(answers.count(&plain()).is_err());
        let ready = || message(BackendMessageFormat::ReadyForQuery, *b"I");
        answers.count(&ready()).unwrap();
        answers.count(&plain()).unwrap();
        answers.count(&ready()).unwrap();
        let numbers = row(&[Some(b"[0,0,0,0]")]);
        let numbers = message(BackendMessageFormat::DataRow, &numbers[5..]);
        assert!(answers.count(&numbers).is_err(), "small to send, large to read");
        answers.count(&ready()).unwrap();
        let nulls = message(BackendMessageFormat::DataRow, &row(&[None; 3])[5..]);
        assert!(answers.count(&nulls).is_err(), "a null has its place too");
    }

    #[test]
    fn what_no_postgres_sends_is_refused() {
        let mut answers = Answers::new(1 << 30);
        let described = |columns: u16| {
            message(BackendMessageFormat::RowDescription, columns.to_be_bytes())
        };
        answers.count(&described(COLUMNS_MAX)).unwrap();
        assert!(answers.count(&described(COLUMNS_MAX + 1)).is_err());
        let setting = |size| message(BackendMessageFormat::ParameterStatus, vec![b'x'; size]);
        answers.count(&setting(SETTING_MAX)).unwrap();
        assert!(answers.count(&setting(SETTING_MAX + 1)).is_err());
        Answers::takes_a_setting(SETTINGS_MAX - 1).unwrap();
        assert!(Answers::takes_a_setting(SETTINGS_MAX).is_err());
    }
}
