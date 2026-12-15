//! Private state: a 0700 directory of bounded JSON files, replaced atomically.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const MAX_FILE: u64 = 2 * 1024 * 1024;

pub struct State(PathBuf);

impl State {
    pub fn open(path: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700).create(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_dir()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err("AutoRouter state directory is not private".into());
        }
        Ok(Self(path))
    }

    pub fn lock_preferences(&self) -> Result<File> {
        use std::os::unix::fs::OpenOptionsExt;

        let lock = File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.0.join("preferences.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn load<T: for<'a> Deserialize<'a>>(&self, name: &str) -> Result<Option<T>> {
        let path = self.0.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !meta.is_file()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.permissions().mode() & 0o077 != 0
            || meta.len() > MAX_FILE
        {
            return Err("AutoRouter state file is not a bounded private file".into());
        }
        let mut data = Vec::new();
        File::open(path)?
            .take(MAX_FILE + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > MAX_FILE {
            return Err("AutoRouter state file exceeds the size limit".into());
        }
        Ok(Some(
            serde_json::from_slice(&data).map_err(|_| "Malformed AutoRouter state file")?,
        ))
    }

    pub fn save(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let data = serde_json::to_vec(value)?;
        if data.len() as u64 > MAX_FILE {
            return Err("AutoRouter state exceeds the size limit".into());
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.0)?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist(self.0.join(name))?;
        File::open(&self.0)?.sync_all()?;
        Ok(())
    }
}
