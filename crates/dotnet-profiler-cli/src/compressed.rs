//! Reads a capture whether it is plain JSON or compressed by `scripts/pack_artifacts.py`: zstd,
//! or gzip where the zstd CLI is missing. The leading magic bytes choose the decoder, not the
//! file name, so a renamed file still reads.

use std::io::{self, BufRead, BufReader, Read};

use flate2::bufread::MultiGzDecoder;
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// A skippable frame's magic is 0x184D2A50 to 0x184D2A5F, little-endian.
const SKIPPABLE_MAGIC_HIGH: [u8; 3] = [0x2A, 0x4D, 0x18];
const GZIP_MAGIC: [u8; 2] = [0x1F, 0x8B];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Plain,
    Zstd,
    Gzip,
}

impl Format {
    fn sniff(head: &[u8]) -> Self {
        let skippable =
            head.len() == 4 && head[0] & 0xF0 == 0x50 && head[1..] == SKIPPABLE_MAGIC_HIGH;
        if head.starts_with(&ZSTD_MAGIC) || skippable {
            Self::Zstd
        } else if head.starts_with(&GZIP_MAGIC) {
            Self::Gzip
        } else {
            Self::Plain
        }
    }
}

/// `source`'s bytes, decompressed if they start with a zstd or gzip header.
pub fn decompressing<'a>(mut source: impl Read + 'a) -> io::Result<Box<dyn Read + 'a>> {
    let mut head = Vec::with_capacity(ZSTD_MAGIC.len());
    (&mut source)
        .take(ZSTD_MAGIC.len() as u64)
        .read_to_end(&mut head)?;
    let format = Format::sniff(&head);
    let source = BufReader::new(io::Cursor::new(head).chain(source));
    Ok(match format {
        Format::Plain => Box::new(source),
        // Every member, as `gzip -d` reads a concatenation of gzip files.
        Format::Gzip => Box::new(MultiGzDecoder::new(source)),
        Format::Zstd => Box::new(ZstdFrames {
            source,
            decoder: FrameDecoder::new(),
        }),
    })
}

/// Decodes each frame of a zstd stream in turn and skips skippable frames, as `zstd -d` does;
/// ruzstd's `StreamingDecoder` stops after the first frame. The decoder is between frames when
/// it has finished one and handed out all of its bytes (or has not started), and the stream ends
/// when the source is empty at that point.
struct ZstdFrames<R> {
    source: R,
    decoder: FrameDecoder,
}

impl<R: BufRead> ZstdFrames<R> {
    fn between_frames(&self) -> bool {
        self.decoder.is_finished() && self.decoder.can_collect() == 0
    }

    /// Rejects a finished frame whose content checksum does not match what was decoded.
    fn check_finished_frame(&self) -> io::Result<()> {
        match (
            self.decoder.get_checksum_from_data(),
            self.decoder.get_calculated_checksum(),
        ) {
            (Some(stored), Some(decoded)) if stored != decoded => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "zstd frame checksum {stored:08x} does not match its content ({decoded:08x})"
                ),
            )),
            _ => Ok(()),
        }
    }

    fn start_frame(&mut self) -> io::Result<()> {
        match self.decoder.reset(&mut self.source) {
            Ok(()) => Ok(()),
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                length,
                ..
            })) => {
                let length = u64::from(length);
                let skipped = io::copy(&mut (&mut self.source).take(length), &mut io::sink())?;
                if skipped < length {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated skippable zstd frame",
                    ));
                }
                Ok(())
            }
            Err(error) => Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        }
    }
}

impl<R: BufRead> Read for ZstdFrames<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.between_frames() {
                self.check_finished_frame()?;
                if self.source.fill_buf()?.is_empty() {
                    return Ok(0);
                }
                self.start_frame()?;
                continue;
            }
            // The decoder holds back a window's worth of output until the frame ends, so decode
            // until enough is collectable or nothing more is coming.
            while self.decoder.can_collect() < buf.len() && !self.decoder.is_finished() {
                let wanted = buf.len() - self.decoder.can_collect();
                self.decoder
                    .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBytes(wanted))
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            }
            let read = self.decoder.read(buf)?;
            if read > 0 {
                return Ok(read);
            }
            // An empty frame: go on to the next.
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};

    use super::*;

    fn decoded(bytes: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        decompressing(bytes)?.read_to_end(&mut out)?;
        Ok(out)
    }

    fn zstd(content: &[u8]) -> Vec<u8> {
        compress_to_vec(content, CompressionLevel::Fastest)
    }

    fn gzip(content: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(content).unwrap();
        encoder.finish().unwrap()
    }

    /// Larger than ruzstd's window and BufReader's buffer, so reads span blocks.
    fn content(seed: &str) -> Vec<u8> {
        (0..40_000)
            .flat_map(|i| format!("{{\"{seed}\":{i}}}\n").into_bytes())
            .collect()
    }

    #[test]
    fn plain_input_passes_through() {
        assert_eq!(decoded(b"").unwrap(), b"");
        assert_eq!(decoded(b"{}").unwrap(), b"{}");
        assert_eq!(decoded(&content("plain")).unwrap(), content("plain"));
    }

    #[test]
    fn zstd_frames_are_decoded_in_order() {
        let mut stream = zstd(&content("a"));
        // A skippable frame (magic 0x184D2A50, 3 bytes of payload) and an empty frame between.
        stream.extend_from_slice(&[0x50, 0x2A, 0x4D, 0x18, 3, 0, 0, 0, 1, 2, 3]);
        stream.extend(zstd(b""));
        stream.extend(zstd(&content("b")));
        let mut expected = content("a");
        expected.extend(content("b"));
        assert_eq!(decoded(&stream).unwrap(), expected);
    }

    #[test]
    fn gzip_members_are_decoded_in_order() {
        let mut stream = gzip(&content("a"));
        stream.extend(gzip(&content("b")));
        let mut expected = content("a");
        expected.extend(content("b"));
        assert_eq!(decoded(&stream).unwrap(), expected);
    }

    #[test]
    fn a_leading_skippable_frame_is_zstd() {
        let mut stream = vec![0x5F, 0x2A, 0x4D, 0x18, 2, 0, 0, 0, 9, 9];
        stream.extend(zstd(b"{}"));
        assert_eq!(decoded(&stream).unwrap(), b"{}");
    }

    #[test]
    fn damaged_streams_fail() {
        let whole = zstd(&content("cut"));
        assert!(decoded(&whole[..whole.len() / 2]).is_err());
        let mut checksum = whole.clone();
        *checksum.last_mut().unwrap() ^= 1;
        let error = decoded(&checksum).unwrap_err();
        assert!(error.to_string().contains("checksum"), "{error}");
        // The skippable frame claims 255 bytes and holds 4.
        assert!(decoded(&[0x50, 0x2A, 0x4D, 0x18, 0xFF, 0, 0, 0, 1, 2, 3, 4]).is_err());
        let whole = gzip(&content("cut"));
        assert!(decoded(&whole[..whole.len() / 2]).is_err());
    }
}
