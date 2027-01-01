//! §7: requests to a contact's service and to a mailbox. Both see random queue addresses
//! and ciphertext; the contact's service also knows the keys.

use zeroize::Zeroizing;

use crate::crypto::{TAG, short_hash};
use crate::wire::{Reader, pad};
use crate::{Error, Result};

pub const ENVELOPE: usize = 2768;
pub const CHUNK: usize = 16384 + 16;
/// Frame sizes: 6 and 34 Tor cells. By size a write cannot be told from a poll.
pub const SMALL: usize = 6 * 498;
pub const LARGE: usize = 34 * 498;
/// This is how much bigger a sealed request is than an open one, not counting the tag: kind, hint, nonce and
/// time. The time is already under encryption.
pub const SEALED: usize = 1 + 48 + 12 + TIME;
pub const TIME: usize = 4;
/// This many numbers closed for writing fit into one request of the owner.
pub const MAX_BLOCKED: usize = 256;
/// Words about 50 posts of 15 bytes each, sealed: always of one length, or it would tell how many there are.
pub const MARKS: usize = 1 + 50 * 15 + TAG;

pub type Token = [u8; 32];
pub type RecordId = [u8; 8];
/// The pass of the mailbox owner and the ticket of the one who writes into it (§8).
pub type Pass = [u8; 48];
pub type Ticket = [u8; 48];
pub type Hint = [u8; 48];
pub type ChunkId = [u8; 32];
/// The first bytes of a pass and of all its tickets: whose mailbox it is.
pub type PassName = [u8; 16];
/// A mailbox draws it when it starts: everything it held before is gone.
pub type Born = [u8; 8];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// `ticket` is needed only by a mailbox: the right to write into it (§8).
    Put {
        ticket: Ticket,
        tok: Token,
        envelope: Vec<u8>,
    },
    /// `ack` is the last record received by this poll. When empty, the reply waits up to `wait` seconds.
    Poll {
        tok: Token,
        ack: RecordId,
        wait: u16,
    },
    ChunkPut {
        ticket: Ticket,
        id: ChunkId,
        index: u16,
        /// How many there are in the file: its room is taken as a whole.
        count: u16,
        chunk: Vec<u8>,
    },
    ChunkGet {
        id: ChunkId,
        index: u16,
    },
    /// The file is assembled, the chunks are not needed any more.
    ChunkDrop {
        id: ChunkId,
    },
    /// The next record of everything that was left for the owner of the box. The box takes nothing more from `blocked`:
    /// it does not store this itself, so the list comes every time.
    Fetch {
        pass: Pass,
        ack: RecordId,
        wait: u16,
        blocked: Vec<u64>,
        /// What the owner knows of this start of the mailbox. Another one is named instead of a letter; zeros ask nothing.
        born: Born,
    },
    /// A chunk of a story: one copy for everybody who has the key. Only the owner puts them, so whoever is shown the story
    /// cannot put anything in its place.
    StoryPut {
        ticket: Ticket,
        id: ChunkId,
        index: u16,
        count: u16,
        /// The start of the mailbox that has the chunks before this one. Another one names itself and takes nothing.
        born: Born,
        chunk: Vec<u8>,
    },
    StoryGet {
        owner: PassName,
        id: ChunkId,
        index: u16,
    },
    StoryDrop {
        ticket: Ticket,
        id: ChunkId,
    },
    /// A reader of a channel tells its owner which posts they have seen and what they think of them, without a name (§13).
    Mark {
        id: ChunkId,
        nonce: [u8; 12],
        body: Vec<u8>,
    },
    /// Another request carried by an outsider: they see only the address of the service (§11).
    /// By `hint` the service finds the key.
    Sealed {
        hint: Hint,
        nonce: [u8; 12],
        body: Vec<u8>,
    },
}

impl Request {
    /// Sizes of the request and the reply.
    fn sizes(op: u8) -> Result<(usize, usize)> {
        match op {
            1 | 2 | 5 | 6 | 11 => Ok((SMALL, SMALL)),
            3 | 9 => Ok((LARGE, SMALL)),
            4 | 10 | 12 => Ok((SMALL, LARGE)),
            // Only the one who opened the request knows the size of the reply.
            7 => Ok((SEALED + SMALL + TAG, 0)),
            8 => Ok((SEALED + LARGE + TAG, 0)),
            _ => Err(Error::Format),
        }
    }

    fn op(&self) -> u8 {
        match self {
            Self::Put { .. } => 1,
            Self::Poll { .. } => 2,
            Self::ChunkPut { .. } => 3,
            Self::ChunkGet { .. } => 4,
            Self::ChunkDrop { .. } => 5,
            Self::Fetch { .. } => 6,
            Self::Sealed { body, .. } if body.len() == TIME + SMALL + TAG => 7,
            Self::Sealed { .. } => 8,
            Self::StoryPut { .. } => 9,
            Self::StoryGet { .. } => 10,
            Self::StoryDrop { .. } => 11,
            Self::Mark { .. } => 12,
        }
    }

    /// The size of a frame by its first byte: memory is allocated only for a known request.
    pub fn size(op: u8) -> Result<usize> {
        Ok(Self::sizes(op)?.0)
    }

    pub fn reply_size(&self) -> usize {
        Self::sizes(self.op()).map_or(SMALL, |s| s.1)
    }

    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        let op = self.op();
        let size = Self::size(op)?;
        // Of the full size at once: a buffer that grows leaves copies of a pass behind.
        let mut raw = Zeroizing::new(Vec::with_capacity(size));
        raw.push(op);
        let mut put = |parts: &[&[u8]]| parts.iter().for_each(|p| raw.extend_from_slice(p));
        match self {
            Self::Put { ticket, tok, envelope } => put(&[ticket, tok, envelope]),
            Self::Poll { tok, ack, wait } => put(&[tok, ack, &wait.to_be_bytes()]),
            Self::ChunkPut { ticket, id, index, count, chunk } => {
                put(&[ticket, id, &index.to_be_bytes(), &count.to_be_bytes(), chunk]);
            }
            Self::StoryPut { ticket, id, index, count, born, chunk } => {
                put(&[ticket, id, &index.to_be_bytes(), &count.to_be_bytes(), born, chunk]);
            }
            Self::ChunkGet { id, index } => put(&[id, &index.to_be_bytes()]),
            Self::ChunkDrop { id } => put(&[id]),
            Self::StoryGet { owner, id, index } => put(&[owner, id, &index.to_be_bytes()]),
            Self::StoryDrop { ticket, id } => put(&[ticket, id]),
            Self::Fetch { pass, ack, wait, blocked, born } => {
                if blocked.len() > MAX_BLOCKED {
                    return Err(Error::Limit);
                }
                let count = u16::try_from(blocked.len()).map_err(|_| Error::Limit)?;
                put(&[pass, ack, &wait.to_be_bytes(), born, &count.to_be_bytes()]);
                blocked.iter().for_each(|w| put(&[&w.to_be_bytes()]));
            }
            Self::Sealed { hint, nonce, body } => put(&[hint, nonce, body]),
            // A shorter one would not open: the zeros behind it would belong to it.
            Self::Mark { body, .. } if body.len() != MARKS => return Err(Error::Limit),
            Self::Mark { id, nonce, body } => put(&[id, nonce, body]),
        }
        if raw.len() > size {
            return Err(Error::Limit);
        }
        raw.resize(size, 0);
        Ok(raw)
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        let op = r.u8()?;
        if raw.len() != Self::size(op)? {
            return Err(Error::Format);
        }
        Ok(match op {
            1 => Self::Put {
                ticket: r.array()?,
                tok: r.array()?,
                envelope: r.take(ENVELOPE)?.to_vec(),
            },
            2 => Self::Poll { tok: r.array()?, ack: r.array()?, wait: r.u16()? },
            3 => Self::ChunkPut {
                ticket: r.array()?,
                id: r.array()?,
                index: r.u16()?,
                count: r.u16()?,
                chunk: r.take(CHUNK)?.to_vec(),
            },
            4 => Self::ChunkGet { id: r.array()?, index: r.u16()? },
            5 => Self::ChunkDrop { id: r.array()? },
            9 => Self::StoryPut {
                ticket: r.array()?,
                id: r.array()?,
                index: r.u16()?,
                count: r.u16()?,
                born: r.array()?,
                chunk: r.take(CHUNK)?.to_vec(),
            },
            10 => Self::StoryGet { owner: r.array()?, id: r.array()?, index: r.u16()? },
            11 => Self::StoryDrop { ticket: r.array()?, id: r.array()? },
            12 => Self::Mark { id: r.array()?, nonce: r.array()?, body: r.take(MARKS)?.to_vec() },
            7 | 8 => Self::Sealed { hint: r.array()?, nonce: r.array()?, body: r.rest().to_vec() },
            6 => {
                let (pass, ack, wait) = (r.array()?, r.array()?, r.u16()?);
                let (born, count) = (r.array()?, r.u16()?);
                if usize::from(count) > MAX_BLOCKED {
                    return Err(Error::Limit);
                }
                let writer = |_| Ok(u64::from_be_bytes(r.array()?));
                Self::Fetch {
                    pass,
                    ack,
                    wait,
                    blocked: (0..count).map(writer).collect::<Result<_>>()?,
                    born,
                }
            }
            _ => return Err(Error::Format),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Response {
    /// For a write: accepted; for a read: empty.
    Empty,
    Record(Vec<u8>),
    Refused,
    /// To the owner of a mailbox: it has started anew since.
    Born(Born),
}

impl Response {
    pub fn encode(&self, size: usize) -> Result<Vec<u8>> {
        let raw = match self {
            Self::Empty => vec![0],
            Self::Record(data) => [&[1], &data[..]].concat(),
            Self::Refused => vec![2],
            Self::Born(born) => [&[3], &born[..]].concat(),
        };
        pad(raw, size)
    }

    pub fn decode(raw: &[u8], size: usize) -> Result<Self> {
        if raw.len() != size {
            return Err(Error::Format);
        }
        let mut r = Reader::new(raw);
        match r.u8()? {
            0 => Ok(Self::Empty),
            1 => {
                let len = if size == LARGE { CHUNK } else { ENVELOPE };
                Ok(Self::Record(r.take(len)?.to_vec()))
            }
            2 => Ok(Self::Refused),
            3 => Ok(Self::Born(r.array()?)),
            _ => Err(Error::Format),
        }
    }
}

/// The name of a record is the start of its hash.
pub fn record_id(data: &[u8]) -> RecordId {
    short_hash(&[data])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        let (tok, id, pass, ticket) = ([1; 32], [2; 32], [3; 48], [4; 48]);
        for r in [
            Request::Put { ticket, tok, envelope: vec![3; ENVELOPE] },
            Request::Poll { tok, ack: [4; 8], wait: 300 },
            Request::ChunkPut { ticket, id, index: 7, count: 9, chunk: vec![5; CHUNK] },
            Request::ChunkGet { id, index: 127 },
            Request::ChunkDrop { id },
            Request::StoryPut {
                ticket,
                id,
                index: 7,
                count: 9,
                born: [6; 8],
                chunk: vec![5; CHUNK],
            },
            Request::StoryGet { owner: [6; 16], id, index: 511 },
            Request::StoryDrop { ticket, id },
            Request::Mark { id, nonce: [5; 12], body: vec![6; MARKS] },
            Request::Fetch { pass, ack: [4; 8], wait: 0, blocked: vec![], born: [7; 8] },
            Request::Fetch {
                pass,
                ack: [4; 8],
                wait: 9,
                blocked: vec![u64::MAX; MAX_BLOCKED],
                born: [7; 8],
            },
            Request::Sealed { hint: pass, nonce: [5; 12], body: vec![6; TIME + SMALL + TAG] },
            Request::Sealed { hint: pass, nonce: [5; 12], body: vec![6; TIME + LARGE + TAG] },
        ] {
            let raw = r.encode().unwrap();
            assert_eq!(raw.len(), Request::size(raw[0]).unwrap());
            assert_eq!(Request::decode(&raw).unwrap(), r);
            assert!(Request::decode(&raw[..raw.len() - 1]).is_err());
            assert!(Request::decode(&[&raw[..], &[0]].concat()).is_err());
        }
        assert!(Request::decode(&[0; SMALL]).is_err() && Request::decode(&[]).is_err());
        assert!(Request::Put { ticket, tok, envelope: vec![0; SMALL] }.encode().is_err());
        assert!(Request::Mark { id, nonce: [0; 12], body: vec![0; MARKS - 1] }.encode().is_err());
        let many = Request::Fetch {
            pass,
            ack: [4; 8],
            wait: 0,
            blocked: vec![1; MAX_BLOCKED + 1],
            born: [7; 8],
        };
        assert!(many.encode().is_err());
        let full = Request::Fetch {
            pass,
            ack: [4; 8],
            wait: 0,
            blocked: vec![1; MAX_BLOCKED],
            born: [7; 8],
        };
        let mut raw = full.encode().unwrap();
        raw[67..69].copy_from_slice(&(MAX_BLOCKED as u16 + 1).to_be_bytes());
        assert!(Request::decode(&raw).is_err());
    }

    #[test]
    fn responses_round_trip() {
        for (size, len) in [(SMALL, ENVELOPE), (LARGE, CHUNK)] {
            let born = Response::Born([4; 8]);
            for r in [Response::Empty, Response::Refused, born, Response::Record(vec![1; len])] {
                let raw = r.encode(size).unwrap();
                assert_eq!(Response::decode(&raw, size).unwrap(), r);
                assert!(Response::decode(&raw[1..], size).is_err());
            }
            assert!(Response::decode(&vec![9; size], size).is_err());
        }
    }
}
