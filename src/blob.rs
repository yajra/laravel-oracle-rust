//! Seekable BLOBs that can outlive the OCI cursor and Laravel worker.
use crate::{Decode, Error, Result, Value};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Mutex},
};

/// An anonymous temporary file, released with the last clone. Each clone
/// has its own offset. No OCI handles cross threads or escape their session.
#[derive(Clone)]
pub struct BlobStream {
    file: Arc<Mutex<File>>,
    offset: u64,
}

impl BlobStream {
    /// Copy from the current position using bounded memory.
    pub fn new(mut source: impl Read) -> Result<Self> {
        let mut file = tempfile::tempfile().map_err(io_error)?;
        io::copy(&mut source, &mut file).map_err(io_error)?;
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
            offset: 0,
        })
    }

    pub(crate) fn bind(&self, db: &oracle::Connection) -> Result<oracle::sql_type::Blob> {
        let mut blob = oracle::sql_type::Blob::new(db)?;
        io::copy(&mut self.clone(), &mut blob).map_err(io_error)?;
        Ok(blob)
    }
}

fn io_error(e: io::Error) -> Error {
    match e.downcast::<oracle::Error>() {
        Ok(e) => e.into(),
        Err(e) => Error::Decode(format!("streaming BLOB: {e}")),
    }
}

impl Read for BlobStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("BLOB lock poisoned"))?;
        file.seek(SeekFrom::Start(self.offset))?;
        let n = file.read(buf)?;
        self.offset += n as u64;
        Ok(n)
    }
}

impl Seek for BlobStream {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("BLOB lock poisoned"))?;
        file.seek(SeekFrom::Start(self.offset))?;
        self.offset = file.seek(position)?;
        Ok(self.offset)
    }
}

impl std::fmt::Debug for BlobStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[LOB]")
    }
}

impl PartialEq for BlobStream {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.file, &other.file) && self.offset == other.offset
    }
}

impl From<BlobStream> for Value {
    fn from(stream: BlobStream) -> Self {
        Self::Blob(stream)
    }
}

impl Decode for BlobStream {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Blob(stream) => Ok(stream.clone()),
            _ => Err(Error::Decode("expected a BLOB stream".into())),
        }
    }
}
