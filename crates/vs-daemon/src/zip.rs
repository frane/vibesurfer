//! Just enough zip for HAR archives and Playwright traces: write
//! deflated entries, read stored or deflated ones.

use std::io::{Read, Write};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A zip of `files` (name, bytes), each deflated.
pub fn write(files: &[(String, Vec<u8>)]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let mut z = DeflateEncoder::new(Vec::new(), Compression::default());
        z.write_all(data)?;
        let z = z.finish()?;
        let crc = crc32fast::hash(data);
        let too_big = || std::io::Error::other("zip: entry over 4 GiB");
        let (zlen, len, nlen) = (
            u32::try_from(z.len()).map_err(|_| too_big())?,
            u32::try_from(data.len()).map_err(|_| too_big())?,
            u16::try_from(name.len()).map_err(|_| too_big())?,
        );
        let offset = u32::try_from(out.len()).map_err(|_| too_big())?;
        // Local header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&zlen.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&z);
        // Central directory record.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&8u16.to_le_bytes());
        central.extend_from_slice(&[0; 4]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&zlen.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&nlen.to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let count =
        u16::try_from(files.len()).map_err(|_| std::io::Error::other("zip: too many entries"))?;
    let (cd_off, cd_len) = (
        u32::try_from(out.len()).unwrap_or(u32::MAX),
        u32::try_from(central.len()).unwrap_or(u32::MAX),
    );
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

/// The entries of a zip, stored or deflated; `None` when it is not one.
#[must_use]
pub fn read(buf: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut eocd = buf.len().checked_sub(22)?;
    while u32le(buf, eocd)? != 0x0605_4b50 {
        eocd = eocd.checked_sub(1)?;
    }
    let count = u16le(buf, eocd + 10)?;
    let mut p = u32le(buf, eocd + 16)? as usize;
    let mut out = Vec::new();
    for _ in 0..count {
        let method = u16le(buf, p + 10)?;
        let size = u32le(buf, p + 20)? as usize;
        let (nlen, xlen, clen) = (
            u16le(buf, p + 28)? as usize,
            u16le(buf, p + 30)? as usize,
            u16le(buf, p + 32)? as usize,
        );
        let local = u32le(buf, p + 42)? as usize;
        let name = String::from_utf8_lossy(buf.get(p + 46..p + 46 + nlen)?).into_owned();
        let start =
            local + 30 + u16le(buf, local + 26)? as usize + u16le(buf, local + 28)? as usize;
        let data = buf.get(start..start + size)?;
        let bytes = if method == 8 {
            let mut v = Vec::new();
            DeflateDecoder::new(data).read_to_end(&mut v).ok()?;
            v
        } else {
            data.to_vec()
        };
        out.push((name, bytes));
        p += 46 + nlen + xlen + clen;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trips() {
        let files = vec![
            ("a.txt".to_string(), b"hello hello hello".to_vec()),
            ("dir/b.bin".to_string(), vec![0, 1, 2, 3]),
        ];
        let z = super::write(&files).unwrap();
        assert_eq!(super::read(&z).unwrap(), files);
        assert!(super::read(b"not a zip at all, sorry").is_none());
    }
}
