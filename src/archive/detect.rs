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

/// POSIX and GNU tar headers carry "ustar" at offset 257.
fn is_tar(head: &[u8]) -> bool {
    head.get(257..262) == Some(b"ustar")
}

/// Reads the first header block and returns it with a reader that still yields it.
fn peek(mut reader: Reader) -> std::io::Result<(Vec<u8>, Reader)> {
    let mut head = Vec::with_capacity(512);
    (&mut reader).take(512).read_to_end(&mut head)?;
    let reader = Box::new(Cursor::new(head.clone()).chain(reader));
    Ok((head, reader))
}
