//! Replay cache of validated decision scores: one JSON line per inference under
//! `.doclint/cache/`.
//!
//! A record holds a format version, the `inference_sha256` digest, and the score: never
//! a prompt, document text, model name, price, or credential. A record counts once its
//! newline is written, so a crash mid-append leaves a fragment that is ignored on read
//! and removed before the next append.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{InferenceKey, Score};

/// Cache file, relative to the lint root.
pub const CACHE_FILE: &str = ".doclint/cache/decisions.jsonl";
const RECORD_VERSION: u32 = 1;

/// Failure to read or extend the cache; a miss is not an error.
#[derive(Debug)]
pub enum CacheError {
    /// The cache file or its directory could not be read, locked, or written.
    Io {
        /// Cache file.
        path: PathBuf,
        /// Underlying I/O failure.
        source: io::Error,
    },
    /// A complete record is not a valid record of the supported version.
    Corrupt {
        /// Cache file.
        path: PathBuf,
        /// 1-based line of the record.
        line: usize,
    },
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(
                    f,
                    "cannot use decision cache `{}`: {source}",
                    path.display()
                )
            }
            Self::Corrupt { path, line } => write!(
                f,
                "decision cache `{}` has an invalid record on line {line}; delete the file to \
                 rebuild it",
                path.display()
            ),
        }
    }
}

impl Error for CacheError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Corrupt { .. } => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    v: u32,
    inference_sha256: String,
    noul: f64,
}

impl Record {
    fn parse(line: &[u8]) -> Option<(InferenceKey, Score)> {
        let record: Self = serde_json::from_slice(line).ok()?;
        let key = InferenceKey::from_hex(&record.inference_sha256)?;
        (record.v == RECORD_VERSION).then_some((key, Score::new(record.noul)?))
    }
}

/// Scores of earlier inferences, keyed by [`InferenceKey`].
#[derive(Debug)]
pub struct DecisionCache {
    path: PathBuf,
    scores: HashMap<InferenceKey, Score>,
}

impl DecisionCache {
    /// Loads the cache below the lint root `root`; a missing file is an empty cache.
    ///
    /// Every newline-terminated record must be valid, and the last record of a key wins.
    /// Only an unterminated final fragment is ignored.
    pub fn open(root: &Path) -> Result<Self, CacheError> {
        let path = root.join(CACHE_FILE);
        let bytes = match read_locked(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(source) => return Err(CacheError::Io { path, source }),
        };
        let mut scores = HashMap::new();
        if let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') {
            let complete = bytes.get(..end).unwrap_or_default();
            for (index, line) in complete.split(|byte| *byte == b'\n').enumerate() {
                let Some((key, score)) = Record::parse(line) else {
                    let line = index + 1;
                    return Err(CacheError::Corrupt { path, line });
                };
                scores.insert(key, score);
            }
        }
        Ok(Self { path, scores })
    }

    /// Score of an earlier identical inference, if one was recorded.
    pub fn lookup(&self, key: &InferenceKey) -> Option<Score> {
        self.scores.get(key).copied()
    }

    /// Persists a validated score, then makes it visible to [`Self::lookup`].
    pub fn record(&mut self, key: InferenceKey, score: Score) -> Result<(), CacheError> {
        let line = format!(
            "{{\"v\":{RECORD_VERSION},\"inference_sha256\":\"{key}\",\"noul\":{}}}\n",
            score.get()
        );
        self.append(line.as_bytes())
            .map_err(|source| CacheError::Io {
                path: self.path.clone(),
                source,
            })?;
        self.scores.insert(key, score);
        Ok(())
    }

    /// Appends one record under an exclusive lock, after removing a torn tail.
    fn append(&self, line: &[u8]) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut options = OpenOptions::new();
        let options = options.read(true).write(true).create(true).truncate(false);
        let mut file = options.open(&self.path)?;
        // Writers serialize here, so the boundary found below cannot move before the write.
        file.lock()?;
        let end = record_boundary(&mut file)?;
        file.set_len(end)?;
        file.seek(SeekFrom::Start(end))?;
        file.write_all(line)?;
        file.sync_data()
    }
}

/// Reads the whole file under a shared lock, so a concurrent append is seen whole or not at all.
fn read_locked(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.lock_shared()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Offset just past the last newline: the file length unless the tail is torn.
fn record_boundary(file: &mut File) -> io::Result<u64> {
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 {
        return Ok(0);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(len);
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut bytes)?;
    let boundary = bytes.iter().rposition(|byte| *byte == b'\n');
    Ok(boundary.map_or(0, |newline| newline as u64 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempTree;

    fn key(fill: char) -> InferenceKey {
        InferenceKey::from_hex(&fill.to_string().repeat(64)).expect("hex digest")
    }

    fn score(value: f64) -> Score {
        Score::new(value).expect("score")
    }

    fn record(fill: char, noul: &str) -> String {
        let digest = fill.to_string().repeat(64);
        format!("{{\"v\":1,\"inference_sha256\":\"{digest}\",\"noul\":{noul}}}\n")
    }

    #[test]
    fn records_replay_after_reopening_and_hold_only_digest_and_score() {
        let tree = TempTree::new("cache-replay");
        let mut cache = DecisionCache::open(tree.path()).expect("missing file is empty");
        assert_eq!(cache.lookup(&key('a')), None);
        assert!(!tree.path().join(".doclint").exists());

        for (fill, value) in [
            ('a', 0.0),
            ('b', 1.0),
            ('c', 0.1 + 0.2),
            ('d', 1e-7),
            ('a', 0.75),
        ] {
            cache.record(key(fill), score(value)).expect("record");
            assert_eq!(cache.lookup(&key(fill)), Some(score(value)));
        }
        let reopened = DecisionCache::open(tree.path()).expect("reopen");
        // The last record of a key wins, and every score survives the text round trip.
        for (fill, value) in [('a', 0.75), ('b', 1.0), ('c', 0.1 + 0.2), ('d', 1e-7)] {
            assert_eq!(reopened.lookup(&key(fill)), Some(score(value)));
        }
        assert_eq!(reopened.lookup(&key('e')), None);

        // Version, digest, and score are all a record ever holds.
        let stored = fs::read_to_string(tree.path().join(CACHE_FILE)).expect("cache file");
        let records = [
            record('a', "0"),
            record('b', "1"),
            record('c', "0.30000000000000004"),
            record('d', "0.0000001"),
            record('a', "0.75"),
        ];
        assert_eq!(stored, records.concat());
    }

    #[test]
    fn a_torn_tail_is_ignored_and_repaired_before_the_next_append() {
        let tree = TempTree::new("cache-torn-tail");
        let torn = &record('b', "0.5")[..40];
        for (prefix, kept) in [
            (record('a', "0.25"), Some(score(0.25))),
            (String::new(), None),
        ] {
            tree.write(CACHE_FILE, format!("{prefix}{torn}"));
            let mut cache = DecisionCache::open(tree.path()).expect("torn tail is not corruption");
            assert_eq!(
                (cache.lookup(&key('a')), cache.lookup(&key('b'))),
                (kept, None)
            );

            cache
                .record(key('c'), score(0.5))
                .expect("append after repair");
            let stored = fs::read_to_string(tree.path().join(CACHE_FILE)).expect("cache file");
            assert_eq!(stored, format!("{prefix}{}", record('c', "0.5")));
            let reopened = DecisionCache::open(tree.path()).expect("reopen");
            assert_eq!(reopened.lookup(&key('a')), kept);
            assert_eq!(reopened.lookup(&key('c')), Some(score(0.5)));
        }
    }

    #[test]
    fn an_invalid_complete_record_is_corruption_not_a_miss() {
        let tree = TempTree::new("cache-corrupt");
        let (good, digest) = (record('a', "0.25"), "a".repeat(64));
        for (bad, line) in [
            (
                "{\"v\":1,\"inference_sha256\":\"zz\",\"noul\":0.5}\n".to_owned(),
                2,
            ),
            (record('b', "0.5").replace("\"v\":1", "\"v\":2"), 2),
            (record('b', "1.5"), 2),
            (record('b', "\"0.5\""), 2),
            (record('b', "0.5").replace("}\n", ",\"state\":\"x\"}\n"), 2),
            (record('b', "0.5").replace("bbbb", "BBBB"), 2),
            (record('b', "0.5")[..40].to_owned() + "\n", 2),
            ("\n".to_owned(), 2),
            ("\u{feff}\n".to_owned(), 2),
        ] {
            // The bad record sits between two valid ones: it is complete, so never skipped.
            tree.write(CACHE_FILE, format!("{good}{bad}{good}"));
            let error = DecisionCache::open(tree.path()).expect_err("corrupt cache");
            assert!(
                matches!(&error, CacheError::Corrupt { line: at, .. } if *at == line),
                "{bad}"
            );
            let shown = error.to_string();
            assert!(
                shown.contains("invalid record on line 2; delete the file"),
                "{shown}"
            );
            assert!(!shown.contains(&digest));
        }
        tree.write(CACHE_FILE, "\n");
        let error = DecisionCache::open(tree.path()).expect_err("blank first record");
        assert!(matches!(error, CacheError::Corrupt { line: 1, .. }));
    }

    #[test]
    fn a_failed_write_is_an_error_and_leaves_memory_unchanged() {
        let tree = TempTree::new("cache-write-failure");
        let mut cache = DecisionCache::open(tree.path()).expect("open");
        tree.write(".doclint", "not a directory");
        let error = cache.record(key('a'), score(0.5)).expect_err("unwritable");
        assert!(matches!(&error, CacheError::Io { path, .. } if path.ends_with(CACHE_FILE)));
        assert!(error.source().is_some());
        assert_eq!(cache.lookup(&key('a')), None);
        // The same obstacle is a read error, not an empty cache.
        let error = DecisionCache::open(tree.path()).expect_err("unreadable");
        assert!(matches!(error, CacheError::Io { .. }));
    }
}
