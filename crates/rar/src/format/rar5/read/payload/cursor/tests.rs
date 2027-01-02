use super::*;
use crate::engine::ArchiveStream;
use std::io::{self, Cursor, Read, Seek, Write};

struct Source {
    data: Cursor<Vec<u8>>,
    reads: usize,
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(buf.len() <= BLOCK_SIZE);
        self.reads += 1;
        if self.reads == 2 {
            return Err(ErrorKind::Interrupted.into());
        }
        let len = buf.len().min(8191);
        self.data.read(&mut buf[..len])
    }
}

impl Seek for Source {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.data.seek(pos)
    }
}

impl Write for Source {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        unreachable!()
    }
    fn flush(&mut self) -> io::Result<()> {
        unreachable!()
    }
}

impl ChunkReader for Source {
    fn volume(&mut self, vol: usize) -> RarResult<&mut dyn ArchiveStream> {
        assert_eq!(vol, 0);
        Ok(self)
    }
}

fn chunk(start: usize, data: &[u8], is_final: bool) -> DataChunk {
    DataChunk {
        volume_index: 0,
        data_offset: start as u64,
        packed_size: data.len() as u64,
        crc32_val: Some(crc32fast::hash(data)),
        is_final,
        extra_data: Vec::new(),
    }
}

const LIMITS: PayloadLimits = PayloadLimits {
    max_packed: 1024 * 1024,
    max_kdf_strength: 0,
    allow_truncated: false,
};

#[test]
fn bounded_reads_cross_fragments_and_retry_interrupted_io() {
    let prefix = vec![7; 3 * BLOCK_SIZE + 7];
    let chunks = [chunk(4, &prefix, false), chunk(0, b"tail", true)];
    let mut src = Source {
        data: Cursor::new([&b"tail"[..], &prefix].concat()),
        reads: 0,
    };
    let mut input = PackedInput::new(&mut src, &chunks, "test", LIMITS, None).unwrap();
    assert_eq!(input.buffer().len(), BLOCK_SIZE);
    // The request can span old chunks; no single read scales with either size.
    let mut out = vec![0; input.len() as usize];
    assert_eq!(input.fill(&mut out).unwrap(), out.len());
    input.require_complete().unwrap();
    assert_eq!(out[..prefix.len()], prefix);
    assert_eq!(&out[prefix.len()..], b"tail");
}

#[test]
fn truncated_fragment_never_resumes_at_the_next_header() {
    let mut src = Source {
        data: Cursor::new(b"nextcut".to_vec()),
        reads: 0,
    };
    let chunks = [chunk(4, b"cut short", false), chunk(0, b"next", true)];
    for allow_truncated in [false, true] {
        let limits = PayloadLimits {
            allow_truncated,
            ..LIMITS
        };
        let mut input = PackedInput::new(&mut src, &chunks, "test", limits, None).unwrap();
        let mut buf = input.buffer();
        let result = input.fill(&mut buf);
        if allow_truncated {
            assert_eq!(result.unwrap(), 3);
            assert_eq!(&buf[..3], b"cut");
            assert_eq!(input.fill(&mut buf).unwrap(), 0);
        } else {
            assert!(matches!(result, Err(RarError::Format(_))));
        }
        assert!(input.require_complete().is_err());
    }
}
