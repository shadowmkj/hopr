use std::{
    fmt::Display,
    fs::{self, canonicalize},
    path::PathBuf,
};

use anyhow::{Context, Result, anyhow};
use postcard::{from_bytes, to_allocvec};
use serde::{Deserialize, Serialize};

use crate::utils::{self, DAY, HOUR, WEEK};

#[derive(Debug, Serialize, Deserialize, PartialEq, PartialOrd)]
pub struct Record {
    pub path: PathBuf,
    pub score: Rank,
    pub last_accessed: Epoch,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Database {
    pub path: PathBuf,
    pub records: Vec<Record>,
}

impl Display for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for r in &self.records {
            let _ = writeln!(f, "{:?}: {}", r.path, r.score);
        }
        Ok(())
    }
}

impl Record {
    pub fn new(path: PathBuf) -> Self {
        Record {
            path,
            score: 1.0,
            last_accessed: 0,
        }
    }

    pub fn score(&self, now: Epoch) -> Rank {
        // The older the entry, the lesser its importance.
        let duration = now.saturating_sub(self.last_accessed);
        if duration < HOUR {
            self.score * 4.0
        } else if duration < DAY {
            self.score * 2.0
        } else if duration < WEEK {
            self.score * 0.5
        } else {
            self.score * 0.25
        }
    }
}

impl Database {
    pub fn new(path: PathBuf) -> Self {
        Database {
            path,
            records: vec![],
        }
    }

    pub fn load(&mut self) -> Result<Self> {
        let file_bytes = fs::read(&self.path)
            .with_context(|| format!("while attempting to read database from {}", self.path.display()))?;
        let decoded_db: Database = from_bytes(&file_bytes)
            .context("while attempting to decode database bytes")?;
        Ok(decoded_db)
    }

    pub fn add(&mut self, file: PathBuf) {
        let file = Record::new(file);
        self.records.push(file);
    }

    pub fn save(&mut self) -> Result<()> {
        let encoded_bytes = to_allocvec(self)
            .context("while attempting to encode database")?;
        fs::write(&self.path, encoded_bytes)
            .with_context(|| format!("while attempting to write database to {}", self.path.display()))?;
        Ok(())
    }

    fn get_or_insert_record(&mut self, path: PathBuf, now: Epoch) -> Result<&Record> {
        let existing_idx = self.records.iter().position(|r| r.path == path);
        let idx = match existing_idx {
            Some(i) => {
                self.records[i].score *= 2.0;
                self.records[i].last_accessed = now;
                i
            }
            None => {
                let mut rec = Record::new(path);
                rec.last_accessed = now;
                self.records.push(rec);
                self.records.len() - 1
            }
        };
        self.save().context("while attempting to save database after record update")?;
        Ok(&self.records[idx])
    }

    pub fn query(&mut self, keywords: &[impl AsRef<str>]) -> Result<&Record> {
        let now = utils::current_time().context("while attempting to get current time")?;

        // Stage 1: Try treating the keywords as a direct path. Joining them with
        // "/" covers the common `hopr src main.rs` case. Joining with " " handles
        // filenames that contain spaces. The single-keyword branch handles absolute
        // paths passed verbatim.
        let path_slash = keywords.iter().map(|k| k.as_ref()).collect::<Vec<_>>().join("/");
        let path_space = keywords.iter().map(|k| k.as_ref()).collect::<Vec<_>>().join(" ");

        let direct_path = canonicalize(&path_slash)
            .ok()
            .or_else(|| canonicalize(&path_space).ok())
            .or_else(|| {
                if keywords.len() == 1 {
                    canonicalize(keywords[0].as_ref()).ok()
                } else {
                    None
                }
            })
            .filter(|p| p.is_file());

        if let Some(canon_path) = direct_path {
            return self.get_or_insert_record(canon_path, now);
        }

        // Stage 2: Search global history by frecency score. Binary-extension
        // paths are excluded so we never open a .png or .so by accident.
        // matches_keywords enforces strict left-to-right ordering, so
        // `hopr ABC README` cannot accidentally match /projects/DEF/README.md.
        let best_idx = self
            .records
            .iter()
            .enumerate()
            .filter(|(_, record)| {
                !utils::is_binary_file(&record.path)
                    && utils::matches_keywords(&record.path, keywords)
            })
            .max_by(|(_, a), (_, b)| a.score(now).total_cmp(&b.score(now)))
            .map(|(idx, _)| idx);

        if let Some(idx) = best_idx {
            self.records[idx].score *= 2.0;
            self.records[idx].last_accessed = now;
            self.save().context("while attempting to save database after query update")?;
            Ok(&self.records[idx])
        } else {
            Err(anyhow!("Did not find record matching query"))
        }
    }

}

pub type Epoch = u64;
pub type Rank = f64;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::{DAY, HOUR, WEEK};

    // ─── Helper ────────────────────────────────────────────────────────────────
    // Returns a unique path inside the OS temp directory for use as a database
    // file in tests that require `save()` to succeed. Callers are responsible
    // for deleting the file afterwards.
    fn tmp_db(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("hopr_test_{}.db", name))
    }

    // ─── Existing regression tests ─────────────────────────────────────────────

    #[test]
    fn test_db_query_multi_keyword_matching() {
        let mut db = Database::new(tmp_db("multi_kw"));
        db.records.push(Record {
            path: PathBuf::from("/home/user/.config/nvim/init.lua"),
            score: 1.0,
            last_accessed: 100,
        });
        db.records.push(Record {
            path: PathBuf::from("/home/user/.config/tmux/tmux.conf"),
            score: 2.0,
            last_accessed: 100,
        });
        db.records.push(Record {
            path: PathBuf::from("/home/user/tmux/notes.txt"),
            score: 5.0,
            last_accessed: 100,
        });

        // ["config", "tmux"] matches tmux.conf even though notes.txt has higher score,
        // because notes.txt does not contain "config" before "tmux".
        let matched = db.query(&["config", "tmux"]).expect("should match tmux.conf");
        assert_eq!(matched.path, PathBuf::from("/home/user/.config/tmux/tmux.conf"));

        let _ = std::fs::remove_file(tmp_db("multi_kw"));
    }

    #[test]
    fn test_db_query_frecency_ranking() {
        let mut db = Database::new(tmp_db("frecency_rank"));
        db.records.push(Record {
            path: PathBuf::from("/home/user/projects/tmux-plugin/tmux.conf"),
            score: 1.0,
            last_accessed: 100,
        });
        db.records.push(Record {
            path: PathBuf::from("/home/user/.config/tmux/tmux.conf"),
            score: 10.0,
            last_accessed: 100,
        });

        let matched = db.query(&["tmux", "conf"]).expect("should match higher score");
        assert_eq!(matched.path, PathBuf::from("/home/user/.config/tmux/tmux.conf"));

        let _ = std::fs::remove_file(tmp_db("frecency_rank"));
    }

    #[test]
    fn test_db_query_no_match() {
        let mut db = Database::new(tmp_db("no_match_old"));
        db.records.push(Record {
            path: PathBuf::from("/home/user/.config/nvim/init.lua"),
            score: 1.0,
            last_accessed: 100,
        });

        assert!(db.query(&["nonexistent_xyz_123", "path"]).is_err());
    }


    // ─── Task 4: Record::score frecency time-bucket multipliers ───────────────


    #[test]
    fn test_record_score_buckets() {
        // last_accessed = 0; "now" controls which duration bucket we land in.
        let base = 1.0_f64;
        let make = |score: f64| Record { path: PathBuf::new(), score, last_accessed: 0 };

        // duration < HOUR  →  × 4.0
        assert_eq!(make(base).score(HOUR - 1), base * 4.0);
        // HOUR ≤ duration < DAY  →  × 2.0
        assert_eq!(make(base).score(HOUR), base * 2.0);
        assert_eq!(make(base).score(DAY - 1), base * 2.0);
        // DAY ≤ duration < WEEK  →  × 0.5
        assert_eq!(make(base).score(DAY), base * 0.5);
        assert_eq!(make(base).score(WEEK - 1), base * 0.5);
        // duration ≥ WEEK  →  × 0.25
        assert_eq!(make(base).score(WEEK), base * 0.25);
        assert_eq!(make(base).score(WEEK * 2), base * 0.25);
    }

    // ─── Task 5: Database::save + load round-trip ─────────────────────────────

    #[test]
    fn test_save_load_roundtrip() {
        let db_path = tmp_db("roundtrip");
        let _ = std::fs::remove_file(&db_path); // ensure clean start

        let mut db = Database::new(db_path.clone());
        db.records.push(Record {
            path: PathBuf::from("/home/user/.config/tmux/tmux.conf"),
            score: 42.0,
            last_accessed: 12345,
        });
        db.records.push(Record {
            path: PathBuf::from("/home/user/.vimrc"),
            score: 7.5,
            last_accessed: 99999,
        });

        db.save().expect("save must succeed");

        let mut db2 = Database::new(db_path.clone());
        let loaded = db2.load().expect("load must succeed after save");

        assert_eq!(loaded.records.len(), 2);
        assert_eq!(loaded.records[0].path, PathBuf::from("/home/user/.config/tmux/tmux.conf"));
        assert_eq!(loaded.records[0].score, 42.0);
        assert_eq!(loaded.records[0].last_accessed, 12345);
        assert_eq!(loaded.records[1].path, PathBuf::from("/home/user/.vimrc"));
        assert_eq!(loaded.records[1].score, 7.5);
        assert_eq!(loaded.records[1].last_accessed, 99999);

        let _ = std::fs::remove_file(&db_path);
    }

    // ─── Task 6: Database::load graceful errors ───────────────────────────────

    #[test]
    fn test_load_missing_file() {
        let mut db = Database::new(PathBuf::from(
            "/tmp/hopr_test_file_that_does_not_exist_zzz.db",
        ));
        assert!(db.load().is_err(), "loading a missing file must return Err");
    }

    #[test]
    fn test_load_corrupt_file() {
        let db_path = tmp_db("corrupt");
        std::fs::write(&db_path, b"not valid postcard bytes").expect("write must succeed");
        let mut db = Database::new(db_path.clone());
        assert!(db.load().is_err(), "loading corrupt bytes must return Err");
        let _ = std::fs::remove_file(&db_path);
    }

    // ─── Task 7: Stage 1 — direct absolute path as single keyword ─────────────

    #[test]
    fn test_query_stage1_direct_path() {
        let db_path = tmp_db("stage1_db");
        let target_path = tmp_db("stage1_target.txt");
        std::fs::write(&target_path, b"hello hopr").expect("write target file");

        let mut db = Database::new(db_path.clone());
        // No history records — must resolve purely via the direct path stage.
        let target_str = target_path.to_string_lossy().to_string();
        let matched = db
            .query(&[target_str.as_str()])
            .expect("Stage 1 must resolve an existing absolute path");

        // Canonicalize the expected path so that macOS /private/var symlinks do not
        // cause a spurious mismatch (canonicalize resolves /var → /private/var).
        let canonical_target = std::fs::canonicalize(&target_path).expect("target must be canonicalizable");
        assert_eq!(matched.path, canonical_target);
        // Stage 1 must have added the path to history.
        assert_eq!(db.records.len(), 1);


        let _ = std::fs::remove_file(&target_path);
        let _ = std::fs::remove_file(&db_path);
    }

    // ─── Task 8: Stage 2 — frecency winner among multiple matching history records

    #[test]
    fn test_query_frecency_winner() {
        let db_path = tmp_db("frecency_winner");
        let mut db = Database::new(db_path.clone());
        db.records.push(Record {
            path: PathBuf::from("/home/user/low_score/tmux.conf"),
            score: 1.0,
            last_accessed: 0,
        });
        db.records.push(Record {
            path: PathBuf::from("/home/user/high_score/tmux.conf"),
            score: 100.0,
            last_accessed: 0,
        });

        let matched_path = {
            let m = db.query(&["tmux"]).expect("must match a history record");
            m.path.clone()
        };
        assert!(
            matched_path.to_string_lossy().contains("high_score"),
            "higher frecency score must win: got {:?}",
            matched_path
        );

        let _ = std::fs::remove_file(&db_path);
    }

    // ─── Task 9: Keyword ordering directs to the correct directory ─────────────
    //
    // History has /projects/ABC/README.md (low score) and /projects/DEF/README.md
    // (very high score).
    //   hopr ABC README  →  must open ABC file (only ABC path satisfies the ordering)
    //   hopr DEF README  →  must open DEF file

    #[test]
    fn test_query_keyword_ordering_abc_readme() {
        let db_path = tmp_db("abc_readme");
        let mut db = Database::new(db_path.clone());

        db.records.push(Record {
            path: PathBuf::from("/projects/ABC/README.md"),
            score: 1.0,
            last_accessed: 0,
        });
        // DEF has a much higher score, but "ABC" does not appear in its path.
        db.records.push(Record {
            path: PathBuf::from("/projects/DEF/README.md"),
            score: 1000.0,
            last_accessed: 0,
        });

        // ["ABC", "README"] must resolve to ABC, not DEF.
        let abc_path = {
            let m = db.query(&["ABC", "README"]).expect("must match ABC/README.md");
            m.path.clone()
        };
        assert!(
            abc_path.to_string_lossy().contains("/ABC/"),
            "expected ABC dir, got {:?}",
            abc_path
        );

        // ["DEF", "README"] must resolve to DEF.
        let def_path = {
            let m = db.query(&["DEF", "README"]).expect("must match DEF/README.md");
            m.path.clone()
        };
        assert!(
            def_path.to_string_lossy().contains("/DEF/"),
            "expected DEF dir, got {:?}",
            def_path
        );

        let _ = std::fs::remove_file(&db_path);
    }

    // ─── Task 10: Stage 2 — binary-extension records are excluded ─────────────

    #[test]
    fn test_query_excludes_binary_history() {
        let mut db = Database::new(tmp_db("binary_excl"));
        // Only matching record is a binary path — must be skipped entirely.
        db.records.push(Record {
            path: PathBuf::from("/home/user/zzz_unique_hopr_test_xyz/screenshot.png"),
            score: 9999.0,
            last_accessed: 0,
        });

        // No direct path, no non-binary history entry → must return Err.
        let result = db.query(&["zzz_unique_hopr_test_xyz"]);
        assert!(
            result.is_err(),
            "a query whose only history match is a binary file must return Err"
        );
    }

    // ─── Task 11: Score doubles on each repeated query hit ────────────────────

    #[test]
    fn test_query_score_doubles() {
        let db_path = tmp_db("score_doubles");
        let mut db = Database::new(db_path.clone());
        // Use a path unique enough that Stage 1/2 will not intercept.
        db.records.push(Record {
            path: PathBuf::from("/home/user/zconf_unique_hopr/test.conf"),
            score: 1.0,
            last_accessed: 0,
        });

        let score_after_first = {
            let m = db
                .query(&["zconf_unique_hopr", "test"])
                .expect("first hit must succeed");
            m.score
        };
        assert_eq!(score_after_first, 2.0, "score must double after first hit");

        let score_after_second = {
            let m = db
                .query(&["zconf_unique_hopr", "test"])
                .expect("second hit must succeed");
            m.score
        };
        assert_eq!(score_after_second, 4.0, "score must double again after second hit");

        let _ = std::fs::remove_file(&db_path);
    }

    // ─── Task 12: No match returns Err cleanly ────────────────────────────────

    #[test]
    fn test_query_no_match_returns_err() {
        let mut db = Database::new(tmp_db("no_match_new"));
        db.records.push(Record {
            path: PathBuf::from("/home/user/.config/nvim/init.lua"),
            score: 1.0,
            last_accessed: 0,
        });

        let result = db.query(&["zzz_totally_nonexistent_xyzzy_hopr"]);
        assert!(result.is_err(), "unmatched query must return Err");
    }

    // ─── Task 13: Database::add appends with default score ────────────────────

    #[test]
    fn test_add_record() {
        // add() does not call save(), so no real db file is needed.
        let mut db = Database::new(PathBuf::from("/tmp/hopr_test_add_unused"));
        assert_eq!(db.records.len(), 0);

        db.add(PathBuf::from("/home/user/notes.txt"));

        assert_eq!(db.records.len(), 1);
        assert_eq!(db.records[0].path, PathBuf::from("/home/user/notes.txt"));
        assert_eq!(db.records[0].score, 1.0, "new record must start at score 1.0");
        assert_eq!(db.records[0].last_accessed, 0, "new record must start with last_accessed 0");
    }

    // ─── Task 14: get_or_insert_record — insert on miss, double on hit ────────

    #[test]
    fn test_get_or_insert_record() {
        let db_path = tmp_db("get_or_insert");
        let mut db = Database::new(db_path.clone());
        let target = PathBuf::from("/home/user/config/test.toml");
        let t0: Epoch = 1_000_000;

        // First call: path is new → inserted with score 1.0
        let score_first = {
            let rec = db
                .get_or_insert_record(target.clone(), t0)
                .expect("first insert must succeed");
            rec.score
        };
        assert_eq!(score_first, 1.0, "newly inserted record must have score 1.0");
        assert_eq!(db.records.len(), 1, "exactly one record must exist after first insert");

        // Second call: same path → score doubles to 2.0, no new record added
        let score_second = {
            let rec = db
                .get_or_insert_record(target.clone(), t0 + 1)
                .expect("second access must succeed");
            rec.score
        };
        assert_eq!(score_second, 2.0, "score must double on second access");
        assert_eq!(db.records.len(), 1, "no new record must be added on second access");

        // Third call: score doubles again to 4.0
        let score_third = {
            let rec = db
                .get_or_insert_record(target.clone(), t0 + 2)
                .expect("third access must succeed");
            rec.score
        };
        assert_eq!(score_third, 4.0, "score must double again on third access");

        let _ = std::fs::remove_file(&db_path);
    }
}
