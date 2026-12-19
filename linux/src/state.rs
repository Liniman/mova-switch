//! The never-convert list: words the user undid twice.

use std::{
    env, fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

use anyhow::{anyhow, Context, Result};
use engine::{ExceptionSet, LayoutId};

const FILE_NAME: &str = "exceptions.tsv";

pub struct ExceptionStore {
    path: PathBuf,
}

impl ExceptionStore {
    /// `$STATE_DIRECTORY` (set by systemd's `StateDirectory=`, writable under
    /// `ProtectHome=read-only`), else `$XDG_STATE_HOME/mova-switch`, else
    /// `~/.local/state/mova-switch`.
    pub fn discover() -> Result<Self> {
        let directory = if let Some(state) =
            env::var_os("STATE_DIRECTORY").and_then(|paths| env::split_paths(&paths).next())
        {
            state
        } else if let Some(state) = env::var_os("XDG_STATE_HOME").filter(|path| !path.is_empty()) {
            PathBuf::from(state).join("mova-switch")
        } else {
            let home = env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
            PathBuf::from(home).join(".local/state/mova-switch")
        };
        Ok(Self::at(directory.join(FILE_NAME)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Reads `us<TAB>word` and `ua<TAB>word` lines. A missing file is an empty list.
    pub fn load(&self) -> Result<ExceptionSet> {
        let mut exceptions = ExceptionSet::default();
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(exceptions),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read never-convert list {}", self.path.display()))
            }
        };
        for line in text.lines() {
            let Some((layout, word)) = line.split_once('\t') else {
                continue;
            };
            let layout = match layout {
                "us" => LayoutId::Us,
                "ua" | "ukrainian-pc" => LayoutId::UkrainianPc,
                _ => continue,
            };
            if !word.is_empty() {
                exceptions.insert(layout, word);
            }
        }
        Ok(exceptions)
    }

    /// Replaces the file atomically, readable by the user only.
    pub fn save(&self, exceptions: &ExceptionSet) -> Result<()> {
        let directory = self
            .path
            .parent()
            .ok_or_else(|| anyhow!("never-convert path has no parent"))?;
        fs::create_dir_all(directory).context("create state directory")?;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .context("secure state directory")?;
        let temporary = self.path.with_extension("tsv.tmp");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .context("create never-convert list")?;
        for (layout, word) in exceptions.iter() {
            let code = match layout {
                LayoutId::Us => "us",
                LayoutId::UkrainianPc => "ua",
            };
            writeln!(file, "{code}\t{word}").context("write never-convert list")?;
        }
        file.sync_all().context("sync never-convert list")?;
        fs::rename(&temporary, &self.path).context("replace never-convert list")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_ignores_unknown_lines() {
        let directory = env::temp_dir().join(format!("mova-switch-state-{}", std::process::id()));
        let store = ExceptionStore::at(directory.join("nested").join(FILE_NAME));
        assert!(store.load().unwrap().is_empty());

        let mut exceptions = ExceptionSet::default();
        exceptions.insert(LayoutId::Us, "ghbdsn");
        exceptions.insert(LayoutId::UkrainianPc, "руддщ");
        store.save(&exceptions).unwrap();
        let mode = fs::metadata(store.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(store.path())
            .unwrap();
        writeln!(file, "fr\tbonjour\nnot a row").unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(LayoutId::Us, "GHBDSN"));
        assert!(loaded.contains(LayoutId::UkrainianPc, "руддщ"));
        fs::remove_file(store.path()).unwrap();
        fs::remove_dir(directory.join("nested")).unwrap();
        fs::remove_dir(&directory).unwrap();
    }
}
