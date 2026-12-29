//! When each exit was last used, and under which kind of key (fips-exit,
//! docs/private-sessions.md, *A session*). The same apps going on to the
//! same places at one exit, first under one npub and then under another,
//! show it that the two are one. So an exit the lasting identity used takes
//! no private session for [`QUIET`], nor one that had a session the lasting
//! identity: neither its traffic nor a word with its shop.
//!
//! Kept in the app's own files (`exits_used_path`): the times alone, and
//! those only for as long as they count. Written as an exit is taken, every
//! [`EVERY`] while it is, and as it is left, so that an app that is killed
//! is wrong by that much at most.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long an exit used under one kind of key is left alone by the other.
pub const QUIET: u64 = 6 * 60 * 60;
const EVERY: Duration = Duration::from_secs(300);

/// One change of the file at a time.
static ONE: Mutex<()> = Mutex::new(());

/// When an exit was last used (unix seconds): by the lasting identity, and
/// by a private session.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Last {
    #[serde(default)]
    lasting: At,
    #[serde(default)]
    session: At,
}

/// A time, and where it was still to come when it was looked at, when that
/// was first: this clock is behind, or the one it was written under was
/// ahead. Which of the two is not known, so the time stays as it is, and
/// counts from that first look till it has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(from = "Written", into = "Written")]
struct At {
    time: u64,
    ahead_at: u64,
}

/// A time alone, as almost all are, is written as its number.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum Written {
    Time(u64),
    Ahead(u64, u64),
}

impl From<Written> for At {
    fn from(written: Written) -> At {
        match written {
            Written::Time(time) => At { time, ahead_at: 0 },
            Written::Ahead(time, ahead_at) => At { time, ahead_at },
        }
    }
}

impl From<At> for Written {
    fn from(at: At) -> Written {
        match at.ahead_at {
            0 => Written::Time(at.time),
            ahead_at => Written::Ahead(at.time, ahead_at),
        }
    }
}

impl At {
    /// Looked at, at `now`.
    fn seen(self, now: u64) -> At {
        let ahead_at = match self.time > now {
            true if self.ahead_at == 0 || self.ahead_at > now => now,
            true => self.ahead_at,
            false => 0,
        };
        let at = At { ahead_at, ..self };
        if at.counts().saturating_add(QUIET) <= now { At::default() } else { at }
    }

    /// The exit is in use at `now`.
    fn used(self, now: u64) -> At {
        match self.time > now {
            true => At { ahead_at: now, ..self },
            false => At { time: now, ahead_at: 0 },
        }
    }

    /// From when [`QUIET`] runs; 0 where it was not used.
    fn counts(self) -> u64 {
        if self.ahead_at > 0 { self.ahead_at } else { self.time }
    }
}

type Exits = BTreeMap<String, Last>;

pub struct Used {
    file: PathBuf,
    /// The history of the lasting identity's sessions through exits
    /// ([`crate::history`]), where one is kept.
    history: Option<PathBuf>,
}

impl Used {
    pub fn at(file: &Path, history: Option<&Path>) -> Used {
        Used { file: file.to_path_buf(), history: history.map(Path::to_path_buf) }
    }

    /// What the file says. Where there is none, as right after an update from
    /// an app that kept none, or it is broken, what the history knows of the
    /// lasting identity. One that cannot be read just now is an error: it may
    /// be read the next time, and is not to be written over.
    /// `true`: it is from the history, and is to be written down.
    fn kept(&self) -> Result<(Exits, bool), String> {
        match std::fs::read(&self.file) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(all) => return Ok((all, false)),
                Err(e) => tracing::warn!("which exits were used is not known, the file is broken: {e}"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("which exits were used could not be read: {e}")),
        }
        let mut all = Exits::new();
        for went in self.history.as_deref().map(crate::history::sessions_in).unwrap_or_default() {
            if let Some(npub) = went.npub {
                let last = &mut all.entry(npub).or_default().lasting;
                last.time = last.time.max(went.end);
            }
        }
        Ok((all, self.history.is_some()))
    }

    /// As it counts at `now`; and whether from the history, as [`Used::kept`].
    fn read(&self, now: u64) -> Result<(Exits, bool), String> {
        let (mut all, found) = self.kept()?;
        for last in all.values_mut() {
            *last = Last { lasting: last.lasting.seen(now), session: last.session.seen(now) };
        }
        all.retain(|_, last| *last != Last::default());
        Ok((all, found))
    }

    fn write(&self, all: &Exits) -> Result<(), String> {
        let new = self.file.with_extension("new");
        let written = (|| {
            use std::io::Write;
            let mut out = std::fs::File::create(&new)?;
            out.write_all(&serde_json::to_vec(all)?)?;
            out.sync_all()?;
            std::fs::rename(&new, &self.file)
        })();
        written.map_err(|e| format!("which exits were used could not be written down: {e}"))
    }

    /// `exit` is in use at `now`, by a session or not.
    pub fn note(&self, exit: &str, session: bool, now: u64) -> Result<(), String> {
        let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (mut all, _) = self.read(now)?;
        let last = all.entry(exit.to_string()).or_default();
        let last = if session { &mut last.session } else { &mut last.lasting };
        *last = last.used(now);
        self.write(&all)
    }

    /// The exits a session (or, without `session`, the lasting identity) is
    /// not to use at `now`, and until when. What was first seen of them at
    /// this look (a time to come, or what the history said, which a session's
    /// node is not told of) is written down.
    pub fn barred(&self, session: bool, now: u64) -> Result<BTreeMap<String, u64>, String> {
        let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (all, found) = self.read(now)?;
        let ahead = all.values().any(|last| last.lasting.ahead_at.max(last.session.ahead_at) == now);
        if (ahead || found)
            && let Err(e) = self.write(&all)
        {
            tracing::warn!("{e}");
        }
        Ok(all
            .into_iter()
            .map(|(exit, last)| (exit, if session { last.lasting } else { last.session }.counts()))
            .filter(|(_, at)| *at > 0)
            .map(|(exit, at)| (exit, at.saturating_add(QUIET)))
            .collect())
    }

    /// `exit` is to be used now: refused where the other kind of key was
    /// there of late, or, for a session, where it cannot be read or written
    /// down (a full disk is no reason to take the lasting identity's exit away).
    pub fn take(&self, exit: &str, session: bool, now: u64) -> Result<(), String> {
        let barred = match self.barred(session, now) {
            Err(e) if !session => {
                tracing::warn!("{e}");
                return Ok(());
            }
            barred => barred?,
        };
        if barred.contains_key(exit) {
            return Err(match session {
                true => "this exit was used under the phone's usual npub of late: it takes no private session yet",
                false => "this exit carried a private session of late: under the usual npub it would know the two as one",
            }
            .into());
        }
        match self.note(exit, session, now) {
            Err(e) if !session => {
                tracing::warn!("{e}");
                Ok(())
            }
            noted => noted,
        }
    }
}

/// Write down, till `running` is off, that the exit `selected` says is in
/// use: woken (`unpark`) when either changes.
pub fn spawn(
    used: Used,
    session: bool,
    selected: impl Fn() -> Option<String> + Send + 'static,
    running: Arc<AtomicBool>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("fips-exits-used".into()).spawn(move || {
        loop {
            if let Some(exit) = selected()
                && let Err(e) = used.note(&exit, session, crate::history::unix_now())
            {
                tracing::warn!("{e}");
            }
            if !running.load(Ordering::SeqCst) {
                return;
            }
            std::thread::park_timeout(EVERY);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn used(name: &str) -> Used {
        let file = std::env::temp_dir().join(format!("fips2go-exits-used-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        Used::at(&file, None)
    }

    #[test]
    fn an_exit_is_left_alone_by_the_other_kind_of_key() {
        let used = used("kinds");
        used.take("a", false, NOW).unwrap();
        used.take("a", false, NOW + 60).unwrap();
        assert!(used.take("a", true, NOW + 61).is_err());
        used.take("b", true, NOW + 61).unwrap();
        assert!(used.take("b", false, NOW + 62).is_err());
        assert_eq!(used.barred(true, NOW + 62).unwrap(), BTreeMap::from([("a".into(), NOW + 60 + QUIET)]));
        assert_eq!(used.barred(false, NOW + 62).unwrap(), BTreeMap::from([("b".into(), NOW + 61 + QUIET)]));
        // A refusal is no use of it; and the time runs from the last use.
        assert!(used.take("a", true, NOW + 59 + QUIET).is_err());
        used.take("a", true, NOW + 60 + QUIET).unwrap();
        // What counts no more is not kept.
        used.note("c", true, NOW + 9 * QUIET).unwrap();
        let kept = std::fs::read_to_string(&used.file).unwrap();
        assert!(!kept.contains("\"a\"") && !kept.contains("\"b\""), "{kept}");
        let _ = std::fs::remove_file(&used.file);
    }

    /// Written under a clock that was years ahead, it does not bar the exit
    /// for years.
    #[test]
    fn a_wrong_clock_bars_no_exit_for_good() {
        let used = used("clock");
        used.note("a", false, NOW * 2).unwrap();
        assert_eq!(used.barred(true, NOW).unwrap()["a"], NOW + QUIET);
        used.note("b", false, NOW).unwrap();
        used.take("a", true, NOW + QUIET).unwrap();
        // Nor where nothing but the question is asked in between.
        used.note("c", false, NOW * 2).unwrap();
        assert!(used.take("c", true, NOW).is_err());
        assert_eq!(used.barred(true, NOW + 60).unwrap()["c"], NOW + QUIET);
        used.take("c", true, NOW + QUIET).unwrap();
        let _ = std::fs::remove_file(&used.file);
    }

    /// A phone that starts with its clock behind, and is asked before it is
    /// set right, forgets nothing.
    #[test]
    fn a_clock_that_is_behind_for_a_while_frees_no_exit() {
        let used = used("behind");
        used.note("a", false, NOW).unwrap();
        for old in [1000, 2000] {
            assert_eq!(used.barred(true, old).unwrap()["a"], 1000 + QUIET);
        }
        used.note("a", false, 3000).unwrap();
        assert_eq!(used.barred(true, 3001).unwrap()["a"], 3000 + QUIET);
        assert_eq!(used.barred(true, NOW + 60).unwrap()["a"], NOW + QUIET);
        used.note("b", false, NOW + 60).unwrap();
        assert!(std::fs::read_to_string(&used.file).unwrap().contains(&format!("\"lasting\":{NOW},")), "a number, as before");
        let _ = std::fs::remove_file(&used.file);
    }

    /// What cannot be read now is not written over, and takes no session.
    #[test]
    fn a_file_that_cannot_be_read_is_left_as_it_is() {
        let used = used("unread");
        std::fs::create_dir(&used.file).unwrap();
        assert!(used.barred(true, NOW).is_err() && used.take("a", true, NOW).is_err());
        used.take("a", false, NOW).unwrap();
        assert!(used.file.is_dir());
        std::fs::remove_dir(&used.file).unwrap();
    }

    /// Right after an update there is no file yet, and one may be broken:
    /// the history says where the lasting identity was.
    #[test]
    fn with_no_file_the_history_says_which_exits_were_used() {
        let mut used = used("history");
        let history = used.file.with_extension("history");
        let line = |exit: &str, end: u64| format!("start={} end={end} exit=fd12:3456::1 npub={exit} reached=1\n", end - 60);
        std::fs::write(&history, line("npub1late", NOW - 60) + &line("npub1old", NOW - QUIET)).unwrap();
        used.history = Some(history.clone());
        for broken in [false, true] {
            if broken {
                std::fs::write(&used.file, "{\"npub1").unwrap();
            }
            assert_eq!(used.barred(true, NOW).unwrap(), BTreeMap::from([("npub1late".into(), NOW - 60 + QUIET)]));
            assert!(used.take("npub1late", true, NOW).is_err() && used.barred(false, NOW).unwrap().is_empty());
        }
        used.history = None;
        used.take("npub1old", true, NOW).unwrap();
        assert!(used.take("npub1late", true, NOW).is_err(), "written down with the rest");
        let _ = (std::fs::remove_file(&history), std::fs::remove_file(&used.file));
    }
}
