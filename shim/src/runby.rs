//! *Run by*: the organization that runs an exit, shown where both say it.
//!
//! An organization that offers exits, and wants to be known for them, signs
//! one list of its exits with its own Nostr key (kind 30078, `d` =
//! `fips-exit-operator-list`, replaceable: its newest list is the only one
//! that counts), and each of its exits names it in its advert (the
//! `operator` tag, [`fips_exit_proto::Advert::operator`]). An exit is shown
//! as run by the operator only where the operator's newest list names the
//! exit too: neither can claim the other alone. fips-exit's docs/reputation.md
//! (phase 5) is the design; `fips_exit_proto::operator` reads a list, and its
//! vectors (`vectors/operator.json`, copied to `exitfind_operator_vectors.json`)
//! are what every reader is held to. fips-exit's own client, `fips-exit-pay
//! find`, does the same as this module (`payd/client/src/operators.rs` and
//! `kept.rs` there), and keeps its lists in the same form.
//!
//! The lists come from the relays, each relay asked for those of the
//! operators its own adverts name ([`crate::exitfind`]), and from what is
//! kept here ([`kept`]): the newest list of each operator this phone has
//! shown as running an exit. A relay that still has an older list cannot
//! undo a taking off this phone has seen, and with no relay reached (the
//! local network alone, no internet) the link is still known, as of the kept
//! list's date. An exit heard only on the local network is shown as run by
//! its operator from a kept list alone: the relays are asked for the lists
//! that their own adverts name.
//!
//! The name and the note are the operator's word, as an advert's are: anyone
//! can call a list "Example Networks". The npub is what is checked, and the
//! user judges it as any Nostr account, in their own client.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use fips_exit_proto::MAX_SKEW_SECS;
use fips_exit_proto::operator::{self, List};
use nostr_sdk::prelude::*;
use serde_json::{Value, json};

/// The `d` tag that marks an operator's list.
pub const D_TAG: &str = operator::D_TAG;
/// Operators whose lists are kept at most: those shown last, and every one
/// that an exit in the user's own exit list names besides.
pub const OPERATORS_KEPT: usize = 100;
/// The file the lists are kept in, in the directory the app names.
const KEPT_FILE: &str = "operators";
/// A kept file larger than this is not read: 100 lists of 100 exits each are
/// some 700 KB.
const MAX_KEPT_BYTES: u64 = 2 * 1024 * 1024;
/// Held while the kept file is read, changed and written back: two searches
/// can overlap (one started from an activity that was recreated while the
/// other's thread still ran).
static KEEPING: Mutex<()> = Mutex::new(());
/// Each write's own temporary file, within this process.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// An operator's list, as a relay gave it or as it was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    /// The operator's key, hex.
    pub operator: String,
    pub created_at: u64,
    /// The list event's id, hex: of two of the same second, the lower one
    /// counts (NIP-01).
    pub id: String,
    pub list: List,
}

impl Known {
    /// Does this list replace `than`, of the same operator?
    pub fn newer(&self, than: &Known) -> bool {
        operator::newer((self.created_at, &self.id), (than.created_at, &than.id))
    }
}

/// The list in `event`, if it is one: of the kind, its content empty, in its
/// form at `now` as `fips_exit_proto` reads all of its tags (a list that
/// breaks the form is passed over, not half read), and signed by its author.
pub fn known_of(event: &Event, now: u64) -> Option<Known> {
    if event.kind != Kind::from(fips_exit_proto::KIND) || !event.content.is_empty() {
        return None;
    }
    let tags: Vec<Vec<String>> = event.tags.iter().map(|tag| tag.as_slice().to_vec()).collect();
    let created_at = event.created_at.as_secs();
    let list = List::read(&tags, created_at, now)?;
    // Checked last, as it costs the most: a list is only its signature.
    event.verify().ok()?;
    Some(Known {
        operator: event.pubkey.to_hex(),
        created_at,
        id: event.id.to_hex(),
        list,
    })
}

/// The newest list of each operator among `found`, by operator's key.
pub fn newest(found: impl IntoIterator<Item = Known>) -> HashMap<String, Known> {
    let mut newest: HashMap<String, Known> = HashMap::new();
    for known in found {
        if newest.get(&known.operator).is_none_or(|have| known.newer(have)) {
            newest.insert(known.operator.clone(), known);
        }
    }
    newest
}

/// Of the lists found now and those kept, the newer of each operator, and
/// whether it is one a relay gave now.
pub fn merged(found: HashMap<String, Known>, kept: Vec<Known>) -> HashMap<String, (Known, bool)> {
    let mut lists: HashMap<String, (Known, bool)> = found
        .into_iter()
        .map(|(operator, known)| (operator, (known, true)))
        .collect();
    for known in kept {
        match lists.get(&known.operator) {
            Some((found, _)) if !known.newer(found) => {}
            _ => {
                lists.insert(known.operator.clone(), (known, false));
            }
        }
    }
    lists
}

/// The list, and whether a relay gave it now, of the operator that runs the
/// exit whose key (hex) is `exit` and whose advert names `named`: if that
/// operator's newest list names the exit too.
pub fn run_by<'a>(
    named: Option<&str>,
    exit: &str,
    lists: &'a HashMap<String, (Known, bool)>,
) -> Option<&'a (Known, bool)> {
    lists.get(named?).filter(|(known, _)| known.list.names(exit))
}

/// A list as it is kept here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub known: Known,
    /// When its operator was last shown as running an exit.
    pub shown: u64,
    /// The user's own exits (keys, hex) whose newest advert seen names this
    /// operator ([`Named`]): what the exit signed, not what the list says, so
    /// that neither a stranger's list naming one of them nor the operator
    /// taking one off its list makes this list one to keep or not.
    /// fips-exit's own client keeps it the same, for the exits of its
    /// history (`kept.rs` there), from fr34aky/fips-exit#79 on; before it,
    /// its client keeps a list for good by what lists say, and writes
    /// neither field.
    pub runs: Vec<String>,
}

/// For each of the user's own exits (keys, hex) whose advert a search read,
/// the operator its newest advert names, or none, and that advert's date:
/// what decides each list's [`Kept::runs`]. Kept as `named` in the file, so
/// that an older advert a relay serves again does not count.
pub type Named = HashMap<String, (Option<String>, u64)>;

/// The `named` of a kept file; of one written without it, what its lists'
/// `runs` say, as of no date, so that any advert read decides again. An
/// entry out of its form is passed over.
fn named_of(kept: &Value, lists: &[Kept]) -> Named {
    let Some(named) = kept.get("named").and_then(Value::as_object) else {
        return lists
            .iter()
            .flat_map(|kept| {
                kept.runs
                    .iter()
                    .map(|exit| (exit.clone(), (Some(kept.known.operator.clone()), 0)))
            })
            .collect();
    };
    named
        .iter()
        .filter_map(|(exit, value)| {
            let at = value["at"].as_u64()?;
            let operator = match value.get("operator")? {
                Value::Null => None,
                Value::String(operator) if operator::is_key(operator) => Some(operator.clone()),
                _ => return None,
            };
            operator::is_key(exit).then(|| (exit.clone(), (operator, at)))
        })
        .collect()
}

/// A kept list, written back into a list's tags and read as a relay's would
/// be, so that what is kept is held to the same form; when its operator was
/// last shown as running an exit; and which of the user's own exits name it.
fn kept_of(value: &Value) -> Option<Kept> {
    let operator = value["operator"].as_str().filter(|key| operator::is_key(key))?;
    let id = value["id"].as_str().filter(|id| operator::is_key(id))?;
    let created_at = value["created_at"].as_u64()?;
    let mut tags = vec![vec!["d".to_string(), D_TAG.to_string()]];
    for name in ["name", "about"] {
        let text = value[name].as_str()?;
        if !text.is_empty() {
            tags.push(vec![name.to_string(), text.to_string()]);
        }
    }
    for exit in value["exits"].as_array()? {
        tags.push(vec!["p".to_string(), exit.as_str()?.to_string()]);
    }
    let list = List::read(&tags, created_at, created_at)?;
    let known = Known {
        operator: operator.to_string(),
        created_at,
        id: id.to_string(),
        list,
    };
    let runs = match value.get("runs") {
        None => Vec::new(),
        Some(runs) => runs
            .as_array()?
            .iter()
            .map(|exit| exit.as_str().filter(|key| operator::is_key(key)).map(str::to_string))
            .collect::<Option<Vec<String>>>()?,
    };
    Some(Kept {
        known,
        shown: value["shown"].as_u64()?,
        runs,
    })
}

/// The lists kept in `dir`: each as it was when kept, when its operator was
/// last shown as running an exit, and which of the user's exits name it. One
/// that is not in its form is passed over; a file that is not there, too
/// large or not what this keeps is nothing kept.
pub fn kept(dir: &Path) -> Vec<Kept> {
    state(dir).unwrap_or_default().0
}

/// The lists kept in `dir`, and what the user's exits named ([`Named`]);
/// nothing for no file. None for one that is there and cannot be read, is
/// too large or is not what this keeps.
fn state(dir: &Path) -> Option<(Vec<Kept>, Named)> {
    let file = dir.join(KEPT_FILE);
    let meta = match std::fs::metadata(&file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Default::default()),
        Err(_) => return None,
    };
    let text = Some(meta)
        .filter(|meta| meta.len() <= MAX_KEPT_BYTES)
        .and_then(|_| std::fs::read_to_string(&file).ok())?;
    let Ok(kept) = serde_json::from_str::<Value>(&text) else {
        tracing::warn!("the kept operators' lists are not what this app keeps");
        return None;
    };
    let lists: Vec<Kept> = kept["lists"]
        .as_array()
        .map(|lists| lists.iter().filter_map(kept_of).collect())
        .unwrap_or_default();
    let named = named_of(&kept, &lists);
    Some((lists, named))
}

/// Keep `lists`, which hold, where each is newer than what is kept of its
/// operator: of the operators kept already, and of those in `shown`, which
/// the search showed as running an exit at `now`. `named_by_own` is, for
/// each of the user's own exits (keys, hex) whose newest advert the search
/// saw, the operator that advert names, or none, and its date: what those
/// exits sign decides which lists they name ([`Kept::runs`], of the exits in
/// `own`), one for each exit at most. Then the [`OPERATORS_KEPT`] shown
/// last, and every one an exit of the user's names besides: operator keys
/// cost nothing, so made-up exits and operators that name each other could
/// otherwise push out the list of an exit the user relies on, and a relay
/// with its older list undo a taking off. An advert older than the one
/// already counted for its exit does not count ([`Named`]), so that one a
/// relay serves again does not move the exit back. `own_whole` says whether
/// `own` is the user's whole list, as read: where it is not, no exit
/// leaves what is named.
pub fn keep(
    dir: &Path,
    lists: &[&Known],
    shown: &[&str],
    named_by_own: &Named,
    own: &[String],
    own_whole: bool,
    now: u64,
) -> Result<(), String> {
    let failed = |what: &Path, e: std::io::Error| format!("{}: {e}", what.display());
    let _held = KEEPING.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir).map_err(|e| failed(dir, e))?;
    // A file that cannot be read is set aside, for whoever looks, not
    // written over; the lists start again.
    let (lists_kept, mut named) = match state(dir) {
        Some(state) => state,
        None => {
            let file = dir.join(KEPT_FILE);
            let aside = dir.join(format!("{KEPT_FILE}.unread"));
            std::fs::rename(&file, &aside).map_err(|e| failed(&file, e))?;
            tracing::warn!("the kept operators' lists could not be read: set aside, kept again from now");
            Default::default()
        }
    };
    let mut kept: HashMap<String, Kept> = lists_kept
        .into_iter()
        .map(|kept| (kept.known.operator.clone(), kept))
        .collect();
    for known in lists {
        match kept.get_mut(&known.operator) {
            Some(was) if known.newer(&was.known) => was.known = (*known).clone(),
            Some(_) => {}
            None if shown.contains(&known.operator.as_str()) => {
                kept.insert(
                    known.operator.clone(),
                    Kept {
                        known: (*known).clone(),
                        shown: now,
                        runs: Vec::new(),
                    },
                );
            }
            None => {}
        }
    }
    for operator in shown {
        if let Some(was) = kept.get_mut(*operator) {
            was.shown = now;
        }
    }
    // What each of the user's exits names: by its newest advert read, never
    // by one older than what was counted already. A date counted that is
    // later than any advert may be ([`MAX_SKEW_SECS`]), read while the
    // clocks were ahead, counts no more: it would hold the exit to what it
    // named then until that date came. An exit leaves it only where `own`
    // is the user's whole list: a list read only in part takes nothing away.
    named.retain(|exit, (_, at)| (!own_whole || own.contains(exit)) && *at <= now.saturating_add(MAX_SKEW_SECS));
    for (exit, (operator, at)) in named_by_own {
        if own.contains(exit) && named.get(exit).is_none_or(|(_, counted)| at >= counted) {
            named.insert(exit.clone(), (operator.clone(), *at));
        }
    }
    for kept in kept.values_mut() {
        kept.runs = named
            .iter()
            .filter(|(_, (operator, _))| operator.as_deref() == Some(kept.known.operator.as_str()))
            .map(|(exit, _)| exit.clone())
            .collect();
        kept.runs.sort();
    }
    let (mut used, mut rest): (Vec<Kept>, Vec<Kept>) = kept.into_values().partition(|kept| !kept.runs.is_empty());
    rest.sort_by(|a, b| b.shown.cmp(&a.shown).then_with(|| a.known.operator.cmp(&b.known.operator)));
    rest.truncate(OPERATORS_KEPT.saturating_sub(used.len()));
    used.append(&mut rest);
    used.sort_by(|a, b| a.known.operator.cmp(&b.known.operator));
    let lists: Vec<Value> = used
        .iter()
        .map(|kept| {
            let known = &kept.known;
            let mut list = json!({
                "operator": known.operator, "created_at": known.created_at, "id": known.id,
                "name": known.list.name, "about": known.list.about, "exits": known.list.exits, "shown": kept.shown,
            });
            if !kept.runs.is_empty() {
                list["runs"] = json!(kept.runs);
            }
            list
        })
        .collect();
    let named: serde_json::Map<String, Value> = named
        .into_iter()
        .map(|(exit, (operator, at))| (exit, json!({ "operator": operator, "at": at })))
        .collect();
    let text = format!("{}\n", json!({ "lists": lists, "named": named }));
    let file = dir.join(KEPT_FILE);
    let new = dir.join(format!(
        ".{KEPT_FILE}.{}.{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&new)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        std::fs::rename(&new, &file)
    })();
    written.map_err(|e| {
        let _ = std::fs::remove_file(&new);
        failed(&file, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("exitfind_operator_vectors.json");
    const NOW: u64 = 1_800_000_000;

    fn tags_of(value: &Value) -> Vec<Vec<String>> {
        serde_json::from_value(value.clone()).expect("tags")
    }

    /// A list signed by `keys`, with `tags`, at `created_at`.
    fn signed(keys: &Keys, tags: &[Vec<String>], created_at: u64) -> Event {
        let tags: Vec<Tag> = tags.iter().map(|tag| Tag::parse(tag.clone()).expect("a tag")).collect();
        EventBuilder::new(Kind::from(fips_exit_proto::KIND), "")
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .sign_with_keys(keys)
            .expect("signed")
    }

    fn list_tags(name: &str, exits: &[&str]) -> Vec<Vec<String>> {
        let mut tags = vec![vec!["d".to_string(), D_TAG.to_string()]];
        if !name.is_empty() {
            tags.push(vec!["name".to_string(), name.to_string()]);
        }
        tags.extend(exits.iter().map(|exit| vec!["p".to_string(), exit.to_string()]));
        tags
    }

    fn known(operator: &str, created_at: u64, id: &str, exits: &[&str]) -> Known {
        Known {
            operator: operator.repeat(64 / operator.len()),
            created_at,
            id: id.repeat(64 / id.len()),
            list: List {
                name: String::new(),
                about: String::new(),
                exits: exits.iter().map(|exit| exit.repeat(64 / exit.len())).collect(),
            },
        }
    }

    /// Every case of fips-exit's vectors, as a list event a relay gives:
    /// what is read is what the vectors say, and a signature that does not
    /// hold, a content that is not empty or another kind is passed over.
    #[test]
    fn a_list_is_read_as_the_vectors_say() {
        let vectors: Value = serde_json::from_str(VECTORS).unwrap();
        let cases = vectors["read"].as_array().unwrap();
        assert!(cases.len() >= 20, "{}", cases.len());
        let keys = Keys::generate();
        for case in cases {
            let name = case["case"].as_str().unwrap();
            let (created_at, now) = (case["created_at"].as_u64().unwrap(), case["now"].as_u64().unwrap());
            let tags = tags_of(&case["tags"]);
            // A tag nostr will not hold as one (none at all) cannot be sent.
            let Ok(parsed) = tags.iter().map(|tag| Tag::parse(tag.clone())).collect::<Result<Vec<_>, _>>() else {
                continue;
            };
            let event = EventBuilder::new(Kind::from(fips_exit_proto::KIND), "")
                .tags(parsed)
                .custom_created_at(Timestamp::from(created_at))
                .sign_with_keys(&keys)
                .unwrap();
            let read = known_of(&event, now);
            match case["list"].as_object() {
                None => assert_eq!(read, None, "{name}"),
                Some(list) => {
                    let read = read.unwrap_or_else(|| panic!("{name}: not read"));
                    assert_eq!(read.list.name, list["name"].as_str().unwrap(), "{name}");
                    assert_eq!(read.list.about, list["about"].as_str().unwrap(), "{name}");
                    let exits: Vec<String> = serde_json::from_value(list["exits"].clone()).unwrap();
                    assert_eq!(read.list.exits, exits, "{name}");
                    assert_eq!(read.operator, keys.public_key().to_hex(), "{name}");
                }
            }
        }
        let good = signed(&keys, &list_tags("Example Networks", &[&"e1".repeat(32)]), NOW);
        assert!(known_of(&good, NOW).is_some());
        let mut forged = good.clone();
        forged.tags = Tags::from_list(vec![Tag::parse(["d", D_TAG]).unwrap()]);
        assert_eq!(known_of(&forged, NOW), None, "the signature is checked");
        let with_content = EventBuilder::new(Kind::from(fips_exit_proto::KIND), "hello")
            .tags(good.tags.clone())
            .custom_created_at(Timestamp::from(NOW))
            .sign_with_keys(&keys)
            .unwrap();
        assert_eq!(known_of(&with_content, NOW), None, "a list's content is empty");
        let other_kind = EventBuilder::new(Kind::from(1u16), "")
            .tags(good.tags.clone())
            .custom_created_at(Timestamp::from(NOW))
            .sign_with_keys(&keys)
            .unwrap();
        assert_eq!(known_of(&other_kind, NOW), None, "of the kind");
    }

    /// Which of two lists of one operator replaces the other, as the vectors
    /// say: later, or of the same second and a lower id.
    #[test]
    fn the_newest_list_of_each_operator_counts() {
        let vectors: Value = serde_json::from_str(VECTORS).unwrap();
        for case in vectors["order"].as_array().unwrap() {
            let name = case["case"].as_str().unwrap();
            let of = |side: &str| Known {
                operator: "a".repeat(64),
                created_at: case[side]["created_at"].as_u64().unwrap(),
                id: case[side]["id"].as_str().unwrap().to_string(),
                list: List { name: String::new(), about: String::new(), exits: vec![] },
            };
            assert_eq!(of("list").newer(&of("than")), case["newer"].as_bool().unwrap(), "{name}");
        }
        let lists = newest([
            known("a", NOW - 10, "2", &["e1"]),
            known("a", NOW, "3", &["e2"]),
            known("a", NOW, "1", &["e3"]),
            known("b", NOW - 5, "1", &["e4"]),
        ]);
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[&"a".repeat(64)].list.exits, vec!["e3".repeat(32)]);
    }

    /// A kept list counts where it is newer than what the relays gave now,
    /// marked as kept; a relay's older list does not undo a taking off.
    #[test]
    fn a_kept_list_counts_where_it_is_newer() {
        let a = "a".repeat(64);
        let e1 = "e1".repeat(32);
        let found = newest([known("a", NOW - 100, "1", &["e1", "e2"]), known("b", NOW, "1", &["e3"])]);
        let kept = vec![known("a", NOW - 10, "1", &["e2"]), known("c", NOW - 10, "1", &["e4"])];
        let lists = merged(found, kept);
        // The kept list of a, newer, no longer names e1: a relay's older one does not bring it back.
        assert_eq!(run_by(Some(&a), &e1, &lists), None);
        let (known, current) = run_by(Some(&a), &"e2".repeat(32), &lists).unwrap();
        assert_eq!((known.created_at, *current), (NOW - 10, false));
        let (_, current) = run_by(Some(&"b".repeat(64)), &"e3".repeat(32), &lists).unwrap();
        assert!(*current, "given by a relay now");
        assert!(run_by(Some(&"c".repeat(64)), &"e4".repeat(32), &lists).is_some(), "kept alone");
        // Neither claims the other alone: an exit the list does not name, or an advert that names nobody.
        assert_eq!(run_by(Some(&"b".repeat(64)), &e1, &lists), None);
        assert_eq!(run_by(None, &"e3".repeat(32), &lists), None);
    }

    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn scratch(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("fips-runby-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Scratch(dir)
    }

    fn kept_lists(dir: &Path) -> Vec<(Known, u64)> {
        kept(dir).into_iter().map(|kept| (kept.known, kept.shown)).collect()
    }

    fn operators(dir: &Path) -> Vec<String> {
        kept(dir).into_iter().map(|kept| kept.known.operator).collect()
    }

    /// Lists are kept for operators shown, and for those kept already where
    /// a newer list arrives; at most [`OPERATORS_KEPT`], those shown longest
    /// ago going first, never one that an exit in the user's list names.
    #[test]
    fn lists_are_kept_newest_and_those_used_for_good() {
        let dir = scratch("keep");
        let none: Named = HashMap::new();
        let a = known("a", NOW - 100, "1", &["e1"]);
        let b = known("b", NOW - 100, "1", &["e2"]);
        keep(&dir.0, &[&a, &b], &[&a.operator], &none, &[], true, NOW).unwrap();
        assert_eq!(kept_lists(&dir.0), vec![(a.clone(), NOW)], "only what was shown");
        // A newer list of a kept operator is kept, shown or not; an older one is not.
        let newer = known("a", NOW - 50, "1", &["e1", "e5"]);
        keep(&dir.0, &[&newer], &[], &none, &[], true, NOW + 1).unwrap();
        keep(&dir.0, &[&a], &[], &none, &[], true, NOW + 2).unwrap();
        assert_eq!(kept_lists(&dir.0), vec![(newer.clone(), NOW)]);
        // The user's exit e5 names a in its advert: a's list is kept for good.
        let own = vec!["e5".repeat(32)];
        let named = HashMap::from([("e5".repeat(32), (Some(newer.operator.clone()), NOW))]);
        keep(&dir.0, &[], &[], &named, &own, true, NOW + 3).unwrap();
        assert_eq!(kept(&dir.0)[0].runs, own);
        // More than the most: those shown longest ago go, but not the one used,
        // in searches that do not see e5's advert.
        let many: Vec<Known> = (0..OPERATORS_KEPT + 5)
            .map(|i| Known { operator: format!("{i:064x}"), ..known("f", NOW, "1", &["e9"]) })
            .collect();
        for (i, list) in many.iter().enumerate() {
            keep(&dir.0, &[list], &[&list.operator], &none, &own, true, NOW + 10 + i as u64).unwrap();
        }
        let kept_now = operators(&dir.0);
        assert_eq!(kept_now.len(), OPERATORS_KEPT);
        assert!(kept_now.contains(&newer.operator), "the used one stays");
        assert!(!kept_now.contains(&many[0].operator), "shown longest ago");
        assert!(kept_now.contains(&many[OPERATORS_KEPT + 4].operator));
        // Taken off the user's list: a's list is one like any other.
        keep(&dir.0, &[], &[], &none, &[], true, NOW + 500).unwrap();
        assert!(kept(&dir.0).iter().all(|kept| kept.runs.is_empty()));
        // What is not in its form is passed over; a file that is not JSON is nothing kept.
        let text = std::fs::read_to_string(dir.0.join(KEPT_FILE)).unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value["lists"][0]["exits"] = json!(["not a key"]);
        value["lists"][1]["runs"] = json!(["not a key"]);
        std::fs::write(dir.0.join(KEPT_FILE), value.to_string()).unwrap();
        assert_eq!(kept(&dir.0).len(), OPERATORS_KEPT - 2);
        std::fs::write(dir.0.join(KEPT_FILE), "not json").unwrap();
        assert!(kept(&dir.0).is_empty());
        assert!(kept(&dir.0.join("none")).is_empty());
        assert!(
            std::fs::read_dir(&dir.0).unwrap().all(|entry| entry.unwrap().file_name() == KEPT_FILE),
            "no temporary file left"
        );
    }

    /// Which lists are kept for good is what the newest advert of each of
    /// the user's exits signs, not what a list says: a stranger's list that
    /// names one of them is not, however many there are; the operator taking
    /// the exit off its list does not make its newer list one to drop, which
    /// a relay's older list would then undo; an older advert of the exit's,
    /// served again, does not move it back; and one exit keeps one
    /// operator's list at most. fips-exit's client keeps the file alike
    /// from fr34aky/fips-exit#79 on.
    #[test]
    fn what_the_users_exits_sign_decides_what_is_kept_for_good() {
        let dir = scratch("signed");
        let own = vec!["e1".repeat(32)];
        let names = |operator: Option<&Known>, at: u64| -> Named {
            HashMap::from([("e1".repeat(32), (operator.map(|k| k.operator.clone()), at))])
        };
        let pinned = || -> Vec<String> {
            kept(&dir.0)
                .into_iter()
                .filter(|kept| !kept.runs.is_empty())
                .map(|kept| kept.known.operator)
                .collect()
        };
        let runs = known("a", NOW - 100, "1", &["e1"]);
        keep(&dir.0, &[&runs], &[&runs.operator], &names(Some(&runs), NOW), &own, true, NOW).unwrap();
        // Strangers whose lists name the user's exit e1, and their own exits, shown.
        let strangers: Vec<Known> = (0..OPERATORS_KEPT + 5)
            .map(|i| Known { operator: format!("{:064x}", i + 1000), ..known("f", NOW, "1", &["e1", "e9"]) })
            .collect();
        for (i, list) in strangers.iter().enumerate() {
            keep(&dir.0, &[list], &[&list.operator], &names(Some(&runs), NOW), &own, true, NOW + 1 + i as u64).unwrap();
        }
        assert_eq!(kept(&dir.0).len(), OPERATORS_KEPT, "no stranger kept for good");
        assert_eq!(pinned(), vec![runs.operator.clone()]);
        assert!(kept(&dir.0).iter().any(|kept| kept.known.operator == runs.operator && kept.runs == own));
        // Written as fips-exit's client reads it (from its #79 on): what each
        // exit named, when.
        let file: Value = serde_json::from_str(&std::fs::read_to_string(dir.0.join(KEPT_FILE)).unwrap()).unwrap();
        assert_eq!(file["named"], json!({ "e1".repeat(32): { "operator": runs.operator, "at": NOW } }));
        // The operator takes e1 off its list; e1's advert still names it.
        let taken_off = known("a", NOW + 200, "1", &["e2"]);
        keep(&dir.0, &[&taken_off], &[], &names(Some(&runs), NOW), &own, true, NOW + 200).unwrap();
        for (i, list) in strangers.iter().enumerate() {
            keep(&dir.0, &[list], &[&list.operator], &HashMap::new(), &own, true, NOW + 300 + i as u64).unwrap();
        }
        let kept_a: Vec<Kept> = kept(&dir.0).into_iter().filter(|kept| kept.known.operator == runs.operator).collect();
        assert_eq!(kept_a.len(), 1, "still kept");
        assert_eq!(kept_a[0].known, taken_off, "the newer list, which a relay's older one does not undo");
        // A newer advert names another operator: that one is kept for good
        // instead; the older advert, served again, does not move it back.
        let next = known("b", NOW, "1", &["e1"]);
        keep(&dir.0, &[&next], &[&next.operator], &names(Some(&next), NOW + 1000), &own, true, NOW + 1000).unwrap();
        assert_eq!(pinned(), vec![next.operator.clone()]);
        keep(&dir.0, &[], &[], &names(Some(&runs), NOW), &own, true, NOW + 1001).unwrap();
        assert_eq!(pinned(), vec![next.operator.clone()], "an older advert does not count");
        // One exit, one operator: naming a new one in every advert keeps one.
        for i in 0..OPERATORS_KEPT + 5 {
            let fresh = Known { operator: format!("{:064x}", i + 5000), ..known("f", NOW, "1", &["e1"]) };
            let at = NOW + 2000 + i as u64;
            keep(&dir.0, &[&fresh], &[&fresh.operator], &names(Some(&fresh), at), &own, true, at).unwrap();
            assert_eq!(pinned().len(), 1);
        }
        assert_eq!(kept(&dir.0).len(), OPERATORS_KEPT);
        // A newer advert that names nobody: none kept for good.
        keep(&dir.0, &[], &[], &names(None, NOW + 9000), &own, true, NOW + 9000).unwrap();
        assert!(pinned().is_empty());
        // e1 off the user's list: nothing named of it either.
        keep(&dir.0, &[&next], &[&next.operator], &names(Some(&next), NOW + 9500), &own, true, NOW + 9500).unwrap();
        assert_eq!(pinned(), vec![next.operator.clone()]);
        keep(&dir.0, &[], &[], &HashMap::new(), &[], true, NOW + 10_000).unwrap();
        assert!(pinned().is_empty());
        assert!(state(&dir.0).unwrap().1.is_empty());
        // A file written without "named" (an older version, or fips-exit's
        // older client): what "runs" says counts, as of no date.
        let line = json!({ "lists": [{
            "operator": "a".repeat(64), "created_at": NOW, "id": "1".repeat(64),
            "name": "", "about": "", "exits": [], "shown": NOW, "runs": own,
        }] });
        std::fs::write(dir.0.join(KEPT_FILE), format!("{line}\n")).unwrap();
        assert_eq!(state(&dir.0).unwrap().1, HashMap::from([("e1".repeat(32), (Some("a".repeat(64)), 0))]));
        keep(&dir.0, &[], &[], &HashMap::new(), &own, true, NOW + 11_000).unwrap();
        assert_eq!(pinned(), vec!["a".repeat(64)]);
        // A list read only in part takes nothing away from what is named.
        keep(&dir.0, &[], &[], &HashMap::new(), &[], false, NOW + 11_001).unwrap();
        assert_eq!(pinned(), vec!["a".repeat(64)]);
        // A date counted while the clocks were ahead counts no more once it
        // is later than any advert may be: the advert read now decides.
        let ahead = NOW + 11_002 + 10 * 86_400;
        keep(&dir.0, &[&next], &[&next.operator], &names(Some(&next), ahead), &own, true, ahead).unwrap();
        assert_eq!(pinned(), vec![next.operator.clone()]);
        keep(&dir.0, &[&runs], &[&runs.operator], &names(Some(&runs), NOW + 11_003), &own, true, NOW + 11_003).unwrap();
        assert_eq!(pinned(), vec![runs.operator.clone()], "not held to a date from the future");
        // A file that cannot be read is set aside, not written over.
        std::fs::write(dir.0.join(KEPT_FILE), "not json").unwrap();
        keep(&dir.0, &[&runs], &[&runs.operator], &names(Some(&runs), NOW + 11_004), &own, true, NOW + 11_004).unwrap();
        assert_eq!(std::fs::read_to_string(dir.0.join(format!("{KEPT_FILE}.unread"))).unwrap(), "not json");
        assert_eq!(pinned(), vec![runs.operator.clone()]);
    }

    /// Searches that overlap keep both what each found, and leave a file
    /// that reads.
    #[test]
    fn overlapping_keeps_lose_nothing() {
        let dir = scratch("overlap");
        let lists: Vec<Known> = (0..16)
            .map(|i| Known { operator: format!("{:064x}", i + 1), ..known("f", NOW, "1", &["e9"]) })
            .collect();
        std::thread::scope(|scope| {
            for list in &lists {
                let dir = &dir.0;
                scope.spawn(move || keep(dir, &[list], &[&list.operator], &HashMap::new(), &[], true, NOW).unwrap());
            }
        });
        assert_eq!(kept(&dir.0).len(), lists.len());
    }

    /// The file is the one fips-exit's own client keeps (`kept.rs` there):
    /// what it wrote is read here.
    #[test]
    fn a_list_kept_by_fips_exits_client_is_read() {
        let dir = scratch("theirs");
        std::fs::create_dir_all(&dir.0).unwrap();
        let line = json!({ "lists": [{
            "operator": "a".repeat(64), "created_at": NOW, "id": "1".repeat(64),
            "name": "Example Networks", "about": "", "exits": ["e1".repeat(32)], "shown": NOW + 5,
        }] });
        std::fs::write(dir.0.join(KEPT_FILE), format!("{line}\n")).unwrap();
        let kept_now = kept(&dir.0);
        assert_eq!(kept_now.len(), 1);
        assert_eq!(kept_now[0].known.list.name, "Example Networks");
        assert_eq!((kept_now[0].shown, kept_now[0].runs.len()), (NOW + 5, 0));
    }
}
