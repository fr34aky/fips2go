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
    lasting: u64,
    #[serde(default)]
    session: u64,
}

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

    /// What the file says; where there is none, as right after an update
    /// from an app that kept none, or it cannot be read, what the history
    /// knows of the lasting identity (`true`: it is from there, and is to be
    /// written down).
    fn kept(&self) -> (BTreeMap<String, Last>, bool) {
        match std::fs::read(&self.file).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
            Ok(all) => return (all, false),
            Err(e) if self.file.exists() => tracing::warn!("which exits were used could not be read: {e}"),
            Err(_) => {}
        }
        let mut all: BTreeMap<String, Last> = BTreeMap::new();
        for went in self.history.as_deref().map(crate::history::sessions_in).unwrap_or_default() {
            if let Some(npub) = went.npub {
                let last = all.entry(npub).or_default();
                last.lasting = last.lasting.max(went.end);
            }
        }
        (all, self.history.is_some())
    }

    /// As it counts at `now`. A time that is still to come was written under
    /// a clock that was wrong: it counts as now, and is written down as
    /// that, or it would be now at every look till it came.
    /// So is what the history said, which a session's node is not told of.
    fn read(&self, now: u64) -> BTreeMap<String, Last> {
        let (mut all, mut news) = self.kept();
        for last in all.values_mut() {
            for at in [&mut last.lasting, &mut last.session] {
                news |= *at > now;
                *at = (*at).min(now);
                if at.saturating_add(QUIET) <= now {
                    *at = 0;
                }
            }
        }
        all.retain(|_, last| *last != Last::default());
        if news && let Err(e) = self.write(&all) {
            tracing::warn!("{e}");
        }
        all
    }

    fn write(&self, all: &BTreeMap<String, Last>) -> Result<(), String> {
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
        let mut all = self.read(now);
        let last = all.entry(exit.to_string()).or_default();
        match session {
            true => last.session = now,
            false => last.lasting = now,
        }
        self.write(&all)
    }

    /// The exits a session (or, without `session`, the lasting identity) is
    /// not to use at `now`, and until when.
    pub fn barred(&self, session: bool, now: u64) -> BTreeMap<String, u64> {
        let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.read(now)
            .into_iter()
            .map(|(exit, last)| (exit, if session { last.lasting } else { last.session }))
            .filter(|(_, at)| *at > 0)
            .map(|(exit, at)| (exit, at.saturating_add(QUIET)))
            .collect()
    }

    /// `exit` is to be used now: refused where the other kind of key was
    /// there of late, or, for a session, where it cannot be written down
    /// (a full disk is no reason to take the lasting identity's exit away).
    pub fn take(&self, exit: &str, session: bool, now: u64) -> Result<(), String> {
        if self.barred(session, now).contains_key(exit) {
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
        assert_eq!(used.barred(true, NOW + 62), BTreeMap::from([("a".into(), NOW + 60 + QUIET)]));
        assert_eq!(used.barred(false, NOW + 62), BTreeMap::from([("b".into(), NOW + 61 + QUIET)]));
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
        assert_eq!(used.barred(true, NOW)["a"], NOW + QUIET);
        used.note("b", false, NOW).unwrap();
        used.take("a", true, NOW + QUIET).unwrap();
        // Nor where nothing but the question is asked in between.
        used.note("c", false, NOW * 2).unwrap();
        assert!(used.take("c", true, NOW).is_err());
        assert_eq!(used.barred(true, NOW + 60)["c"], NOW + QUIET);
        used.take("c", true, NOW + QUIET).unwrap();
        let _ = std::fs::remove_file(&used.file);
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
            assert_eq!(used.barred(true, NOW), BTreeMap::from([("npub1late".into(), NOW - 60 + QUIET)]));
            assert!(used.take("npub1late", true, NOW).is_err() && used.barred(false, NOW).is_empty());
        }
        used.history = None;
        used.take("npub1old", true, NOW).unwrap();
        assert!(used.take("npub1late", true, NOW).is_err(), "written down with the rest");
        let _ = (std::fs::remove_file(&history), std::fs::remove_file(&used.file));
    }
}
