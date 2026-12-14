//! Lowercase SHA-256 digests used by repository checks and release tooling.

use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};

pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Hash a stream and return its digest and byte count.
pub fn digest_reader(mut input: impl Read) -> io::Result<(String, u64)> {
    let mut writer = HashWriter(Sha256::new());
    let bytes = io::copy(&mut input, &mut writer)?;
    Ok((hex::encode(writer.0.finalize()), bytes))
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_standard_lowercase_digest_and_stream_length() {
        let input = b"abc";
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(digest(input), expected);
        let (hash, bytes) = digest_reader(&input[..]).unwrap();
        assert_eq!(hash, expected);
        assert_eq!(bytes, 3);
    }
}
