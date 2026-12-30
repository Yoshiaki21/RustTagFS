use std::io::{BufReader, ErrorKind, Read, SeekFrom};

use crate::{MetaError, ReadSeek, Result};

/// 位置を指定して読む入力。
///
/// 構造をたどるときは数バイトずつ飛び飛びに読むので、先読みは小さくする。
pub(crate) struct Source<'a> {
    inner: BufReader<&'a mut dyn ReadSeek>,
    pos: u64,
    len: u64,
}

impl<'a> Source<'a> {
    pub fn new(inner: &'a mut dyn ReadSeek) -> Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        inner.seek(SeekFrom::Start(0))?;
        Ok(Self {
            inner: BufReader::with_capacity(512, inner),
            pos: 0,
            len,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset != self.pos {
            self.inner.seek_relative(offset as i64 - self.pos as i64)?;
            self.pos = offset;
        }
        match self.inner.read_exact(buf) {
            Ok(()) => {
                self.pos += buf.len() as u64;
                Ok(())
            }
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Err(MetaError::Broken("途中で切れています")),
            Err(e) => Err(e.into()),
        }
    }

    pub fn array<const N: usize>(&mut self, offset: u64) -> Result<[u8; N]> {
        let mut buf = [0; N];
        self.read_at(offset, &mut buf)?;
        Ok(buf)
    }

    pub fn u32(&mut self, offset: u64) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array(offset)?))
    }

    /// 長さがファイルの範囲内であることを確かめてから読む。
    pub fn vec(&mut self, offset: u64, len: u64) -> Result<Vec<u8>> {
        if offset.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(MetaError::Broken("途中で切れています"));
        }
        let mut buf = vec![0; len as usize];
        self.read_at(offset, &mut buf)?;
        Ok(buf)
    }
}
