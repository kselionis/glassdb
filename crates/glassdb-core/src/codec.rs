//! Turning keys and values into bytes and back.
//!
//! All integers are little-endian. Variable-length data is prefixed with its
//! length as a `u16`, which is plenty: nothing can be larger than a page.

use std::fmt;

/// A page's bytes could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Corrupt(pub String);

impl fmt::Display for Corrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "corrupt page: {}", self.0)
    }
}

impl std::error::Error for Corrupt {}

/// A cursor over bytes being decoded.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Corrupt> {
        if n > self.bytes.len() {
            return Err(Corrupt(format!(
                "needed {n} more bytes, only {} left",
                self.bytes.len()
            )));
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Corrupt> {
        Ok(self.take(N)?.try_into().expect("take returned N bytes"))
    }

    pub fn u8(&mut self) -> Result<u8, Corrupt> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Result<u16, Corrupt> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Result<u32, Corrupt> {
        self.array().map(u32::from_le_bytes)
    }

    pub fn u64(&mut self) -> Result<u64, Corrupt> {
        self.array().map(u64::from_le_bytes)
    }
}

/// A type that can be stored in a page.
pub trait Codec: Sized {
    /// Appends the encoding of `self` to `out`.
    fn encode(&self, out: &mut Vec<u8>);

    /// Decodes one value from the front of `input`.
    fn decode(input: &mut Reader<'_>) -> Result<Self, Corrupt>;

    /// Size of the encoding in bytes.
    fn encoded_len(&self) -> usize {
        let mut out = Vec::new();
        self.encode(&mut out);
        out.len()
    }
}

macro_rules! int_codec {
    ($($t:ty),*) => {$(
        impl Codec for $t {
            fn encode(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }

            fn decode(input: &mut Reader<'_>) -> Result<Self, Corrupt> {
                input.array().map(<$t>::from_le_bytes)
            }

            fn encoded_len(&self) -> usize {
                std::mem::size_of::<$t>()
            }
        }
    )*};
}

int_codec!(u8, u16, u32, u64, i8, i16, i32, i64);

impl Codec for Vec<u8> {
    fn encode(&self, out: &mut Vec<u8>) {
        let len = u16::try_from(self.len()).expect("value longer than a page");
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(self);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, Corrupt> {
        let len = input.u16()? as usize;
        Ok(input.take(len)?.to_vec())
    }

    fn encoded_len(&self) -> usize {
        2 + self.len()
    }
}

impl Codec for String {
    fn encode(&self, out: &mut Vec<u8>) {
        let len = u16::try_from(self.len()).expect("value longer than a page");
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(self.as_bytes());
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, Corrupt> {
        let len = input.u16()? as usize;
        String::from_utf8(input.take(len)?.to_vec()).map_err(|e| Corrupt(e.to_string()))
    }

    fn encoded_len(&self) -> usize {
        2 + self.len()
    }
}

impl Codec for () {
    fn encode(&self, _out: &mut Vec<u8>) {}

    fn decode(_input: &mut Reader<'_>) -> Result<Self, Corrupt> {
        Ok(())
    }

    fn encoded_len(&self) -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Codec + PartialEq + fmt::Debug>(value: T) {
        let mut out = Vec::new();
        value.encode(&mut out);
        assert_eq!(out.len(), value.encoded_len());
        let mut reader = Reader::new(&out);
        assert_eq!(T::decode(&mut reader).unwrap(), value);
        assert!(reader.take(1).is_err(), "decode consumed everything");
    }

    #[test]
    fn round_trips() {
        round_trip(-42i32);
        round_trip(i64::MIN);
        round_trip(u32::MAX);
        round_trip(String::from("γειά σου"));
        round_trip(String::new());
        round_trip(vec![0u8, 1, 255]);
        round_trip(());
    }

    #[test]
    fn little_endian() {
        let mut out = Vec::new();
        0x0102_0304i32.encode(&mut out);
        assert_eq!(out, [4, 3, 2, 1]);
    }

    #[test]
    fn truncated_input_is_an_error() {
        assert!(i32::decode(&mut Reader::new(&[1, 2])).is_err());
        assert!(String::decode(&mut Reader::new(&[5, 0, b'a'])).is_err());
        assert!(String::decode(&mut Reader::new(&[1, 0, 0xff])).is_err());
    }
}
