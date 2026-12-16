use std::fmt;
use std::io;

use crate::codec::Corrupt;

/// Everything that can go wrong in GlassDB.
#[derive(Debug)]
pub enum Error {
    /// Reading or writing storage failed.
    Io(io::Error),
    /// A page did not contain what it should.
    Corrupt(String),
    /// The storage is not empty but does not start with a GlassDB header.
    NotADatabase,
    /// `max_keys` was outside the supported range.
    MaxKeysOutOfRange { got: usize, min: usize, max: usize },
    /// A key/value pair is too large to guarantee that a full node fits in a
    /// page.
    EntryTooLarge { size: usize, max: usize },
    /// An operation inside a transaction failed, so all of it was rolled
    /// back.
    TransactionAborted,
    /// The call is not allowed inside a transaction.
    InTransaction,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Corrupt(msg) => write!(f, "corrupt page: {msg}"),
            Error::NotADatabase => write!(f, "not a GlassDB file"),
            Error::MaxKeysOutOfRange { got, min, max } => {
                write!(f, "max_keys must be between {min} and {max}, got {got}")
            }
            Error::TransactionAborted => {
                write!(f, "transaction rolled back: an operation in it failed")
            }
            Error::InTransaction => write!(f, "not allowed inside a transaction"),
            Error::EntryTooLarge { size, max } => write!(
                f,
                "entry of {size} bytes is too large: with this node size the limit is {max} bytes"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<Corrupt> for Error {
    fn from(e: Corrupt) -> Self {
        Error::Corrupt(e.0)
    }
}
