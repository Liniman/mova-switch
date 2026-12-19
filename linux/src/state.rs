//! Private files in the state directory: the never-convert list and the first-word counts.

use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, Context, Result};
use engine::{ExceptionSet, LayoutId};

use crate::first_word::{FirstWord, Outcome};

const FILE_NAME: &str = "exceptions.tsv";
const FIRST_WORDS_FILE: &str = "first-words.tsv";
const MISSED_WORDS_FILE: &str = "missed-words.tsv";
/// Days of first-word counts kept on disk.
const KEEP_DAYS: usize = 90;

/// `$STATE_DIRECTORY` (set by systemd's `StateDirectory=`, writable under
/// `ProtectHome=read-only`), else `$XDG_STATE_HOME/mova-switch`, else
/// `~/.local/state/mova-switch`. A user unit's `StateDirectory` is the last two.
pub fn state_directory() -> Result<PathBuf> {
    if let Some(state) =
        env::var_os("STATE_DIRECTORY").and_then(|paths| env::split_paths(&paths).next())
    {
        Ok(state)
    } else if let Some(state) = env::var_os("XDG_STATE_HOME").filter(|path| !path.is_empty()) {
        Ok(PathBuf::from(state).join("mova-switch"))
    } else {
        let home = env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
        Ok(PathBuf::from(home).join(".local/state/mova-switch"))
    }
}

fn secure_directory(path: &Path) -> Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    fs::create_dir_all(directory).context("create state directory")?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
        .context("secure state directory")
}

/// Writes `text` to `path` through a temporary file, readable by the user only.
fn replace_file(path: &Path, text: &str) -> Result<()> {
    secure_directory(path)?;
    let temporary = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("create {}", temporary.display()))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("replace {}", path.display()))
}

fn read_optional(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// The local calendar date, `YYYY-MM-DD`.
pub fn local_date(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs()) as libc::time_t;
    // SAFETY: `localtime_r` only writes the `tm` it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let converted = unsafe { libc::localtime_r(&seconds, &mut tm) };
    if converted.is_null() {
        return "1970-01-01".into();
    }
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

/// Daily first-word outcome counts, one row per local date.
pub struct FirstWordStats {
    path: PathBuf,
    days: BTreeMap<String, [u64; Outcome::ALL.len()]>,
}

impl FirstWordStats {
    pub fn discover() -> Result<Self> {
        Self::load(state_directory()?.join(FIRST_WORDS_FILE))
    }

    pub fn load(path: PathBuf) -> Result<Self> {
        let mut days = BTreeMap::new();
        let text = read_optional(&path)?;
        let mut lines = text.lines();
        let columns: Vec<&str> = lines
            .next()
            .map(|header| header.split('\t').skip(1).collect())
            .unwrap_or_default();
        for line in lines {
            let mut fields = line.split('\t');
            let Some(date) = fields.next().filter(|date| date.len() == 10) else {
                continue;
            };
            let mut counts = [0; Outcome::ALL.len()];
            for (column, value) in columns.iter().zip(fields) {
                if let (Some(outcome), Ok(value)) = (
                    Outcome::ALL
                        .iter()
                        .find(|outcome| outcome.name() == *column),
                    value.parse(),
                ) {
                    counts[outcome.index()] = value;
                }
            }
            days.insert(date.to_owned(), counts);
        }
        Ok(Self { path, days })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn count(&self, date: &str) -> [u64; Outcome::ALL.len()] {
        self.days.get(date).copied().unwrap_or_default()
    }

    pub fn record(&mut self, date: &str, outcome: Outcome) -> Result<()> {
        self.days.entry(date.to_owned()).or_default()[outcome.index()] += 1;
        while self.days.len() > KEEP_DAYS {
            self.days.pop_first();
        }
        let mut text = String::from("date");
        for outcome in Outcome::ALL {
            text.push('\t');
            text.push_str(outcome.name());
        }
        text.push('\n');
        for (date, counts) in &self.days {
            text.push_str(date);
            for count in counts {
                text.push_str(&format!("\t{count}"));
            }
            text.push('\n');
        }
        replace_file(&self.path, &text)
    }

    /// The last `days` local dates ending today, oldest first, with their counts.
    pub fn recent(&self, now: SystemTime, days: u64) -> Vec<(String, [u64; Outcome::ALL.len()])> {
        (0..days)
            .rev()
            .map(|back| {
                let date = local_date(now - Duration::from_secs(back * 86_400));
                let counts = self.count(&date);
                (date, counts)
            })
            .collect()
    }
}

/// Missed first words, written only with `MOVA_LOG_WORDS=1`.
pub struct MissedWordLog {
    path: PathBuf,
}

impl MissedWordLog {
    pub fn discover() -> Result<Self> {
        Ok(Self::at(state_directory()?.join(MISSED_WORDS_FILE)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, date: &str, word: &FirstWord) -> Result<()> {
        secure_directory(&self.path)?;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        let clean = |text: String| text.replace(['\t', '\n'], " ");
        writeln!(
            file,
            "{date}\t{}\t{}\t{}",
            word.outcome.name(),
            clean(word.typed()),
            clean(word.alternate())
        )
        .with_context(|| format!("write {}", self.path.display()))
    }
}

pub struct ExceptionStore {
    path: PathBuf,
}

impl ExceptionStore {
    pub fn discover() -> Result<Self> {
        Ok(Self::at(state_directory()?.join(FILE_NAME)))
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
        let mut text = String::new();
        for (layout, word) in exceptions.iter() {
            let code = match layout {
                LayoutId::Us => "us",
                LayoutId::UkrainianPc => "ua",
            };
            text.push_str(&format!("{code}\t{word}\n"));
        }
        replace_file(&self.path, &text)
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

    // Ways the counts could go wrong: the file is readable by others; counts from an older
    // build with fewer columns are lost or shifted; a day boundary merges two days; the file
    // grows without bound; a typed word with a tab breaks the missed-word rows.
    #[test]
    fn first_word_counts_survive_restarts_and_stay_private() {
        use crate::first_word::{FirstWord, Outcome};

        let directory = env::temp_dir().join(format!("mova-switch-stats-{}", std::process::id()));
        let path = directory.join(FIRST_WORDS_FILE);
        let mut stats = FirstWordStats::load(path.clone()).unwrap();
        stats.record("2026-12-18", Outcome::Kept).unwrap();
        stats.record("2026-12-19", Outcome::RetypedByUser).unwrap();
        stats.record("2026-12-19", Outcome::RetypedByUser).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let reloaded = FirstWordStats::load(path.clone()).unwrap();
        assert_eq!(
            reloaded.count("2026-12-19")[Outcome::RetypedByUser.index()],
            2
        );
        assert_eq!(reloaded.count("2026-12-18")[Outcome::Kept.index()], 1);

        // An older file with fewer, reordered columns still loads by name.
        fs::write(&path, "date\tkept\tnot-fixed\n2026-12-01\t4\t3\nbad row\n").unwrap();
        let mut old = FirstWordStats::load(path.clone()).unwrap();
        assert_eq!(old.count("2026-12-01")[Outcome::NotFixed.index()], 3);
        assert_eq!(old.count("2026-12-01")[Outcome::Kept.index()], 4);

        for day in 1..=28 {
            for month in 1..=4 {
                old.record(&format!("2026-{month:02}-{day:02}"), Outcome::Kept)
                    .unwrap();
            }
        }
        assert_eq!(
            fs::read_to_string(&path).unwrap().lines().count(),
            KEEP_DAYS + 1
        );

        let log = MissedWordLog::at(directory.join(MISSED_WORDS_FILE));
        let word = FirstWord {
            outcome: Outcome::NotFixed,
            layout: LayoutId::Us,
            strokes: LayoutId::UkrainianPc.layout().keystrokes_for("та").unwrap(),
        };
        log.append("2026-12-19", &word).unwrap();
        assert_eq!(
            fs::read_to_string(log.path()).unwrap(),
            "2026-12-19\tnot-fixed\tnf\tта\n"
        );
        let mode = fs::metadata(log.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_file(log.path()).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&directory).unwrap();
    }

    #[test]
    fn local_dates_step_by_day() {
        let now = SystemTime::now();
        let today = local_date(now);
        assert_eq!(today.len(), 10);
        assert_ne!(local_date(now - Duration::from_secs(86_400)), today);
    }
}
