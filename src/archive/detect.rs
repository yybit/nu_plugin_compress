use std::io::{BufReader, Cursor, Read};

use bzip2::bufread::BzDecoder;
use flate2::read::MultiGzDecoder;
use xz2::bufread::XzDecoder;

pub enum Format {
    Tar,
    Zip,
}

type Reader = Box<dyn Read + Send>;

/// Identifies an archive by its leading bytes, removing a gzip, zstd, xz or bzip2 layer around
/// a tar. Returns the format and a reader positioned at the start of the archive.
pub fn detect(reader: Reader) -> std::io::Result<(Format, Reader)> {
    let (head, reader) = peek(reader)?;
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Ok((Format::Zip, reader));
    }
    if is_tar(&head) {
        return Ok((Format::Tar, reader));
    }
    let inner: Reader = if head.starts_with(&[0x1f, 0x8b]) {
        Box::new(MultiGzDecoder::new(reader))
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Box::new(zstd::stream::Decoder::new(reader)?)
    } else if head.starts_with(b"\xfd7zXZ\0") {
        Box::new(XzDecoder::new(BufReader::new(reader)))
    } else if head.starts_with(b"BZh") {
        Box::new(BzDecoder::new(BufReader::new(reader)))
    } else {
        return Err(std::io::Error::other(
            "not a zip or tar archive (tar may be compressed with gzip, zstd, xz or bzip2)",
        ));
    };
    let (head, inner) = peek(inner)?;
    if is_tar(&head) {
        Ok((Format::Tar, inner))
    } else {
        Err(std::io::Error::other(
            "compressed data is not a tar archive",
        ))
    }
}

/// A tar starts with a header whose checksum matches, or, if it holds no entries, with an
/// all-zero end-of-archive block. The checksum also covers v7 headers, which lack the "ustar"
/// magic.
fn is_tar(head: &[u8]) -> bool {
    let Ok(block) = <&[u8; 512]>::try_from(head) else {
        return false;
    };
    block.iter().all(|&b| b == 0) || checksum_matches(block)
}

/// The checksum field at 148..156 is octal and is summed as if it held spaces.
fn checksum_matches(block: &[u8; 512]) -> bool {
    let digits: String = block[148..156]
        .iter()
        .skip_while(|&&b| b == b' ')
        .take_while(|b| (b'0'..=b'7').contains(b))
        .map(|&b| b as char)
        .collect();
    let Ok(stored) = u32::from_str_radix(&digits, 8) else {
        return false;
    };
    let sum: u32 = block
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                b' ' as u32
            } else {
                b as u32
            }
        })
        .sum();
    sum == stored
}

/// Reads the first header block and returns it with a reader that still yields it.
fn peek(mut reader: Reader) -> std::io::Result<(Vec<u8>, Reader)> {
    let mut head = Vec::with_capacity(512);
    (&mut reader).take(512).read_to_end(&mut head)?;
    let reader = Box::new(Cursor::new(head.clone()).chain(reader));
    Ok((head, reader))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_of(header: tar::Header) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = header;
        header.set_path("a.txt").unwrap();
        header.set_size(2);
        header.set_cksum();
        builder.append(&header, &b"hi"[..]).unwrap();
        builder.into_inner().unwrap()
    }

    fn detects_tar(bytes: Vec<u8>) -> bool {
        matches!(detect(Box::new(Cursor::new(bytes))), Ok((Format::Tar, _)))
    }

    #[test]
    fn detects_tar_flavors() {
        assert!(detects_tar(tar_of(tar::Header::new_gnu())));
        assert!(detects_tar(tar_of(tar::Header::new_ustar())));
        assert!(detects_tar(tar_of(tar::Header::new_old())));
        assert!(detects_tar(
            tar::Builder::new(Vec::new()).into_inner().unwrap()
        ));
    }

    #[test]
    fn rejects_non_tar() {
        assert!(!detects_tar(vec![0x41; 1024]));
        assert!(!detects_tar(Vec::new()));
        let mut corrupt = tar_of(tar::Header::new_old());
        corrupt[0] ^= 1;
        assert!(!detects_tar(corrupt));
    }
}
