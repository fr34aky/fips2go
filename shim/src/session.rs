//! What a private session may do at its exit, and with the wallet
//! (fips-exit, docs/private-sessions.md, *Paying: ecash first*). The node of
//! one is `config::ShimConfig::private_session`'s.
//!
//! - **It speaks with its own exit alone,** and what is kept of that is kept
//!   apart: at the same exit the lasting identity may have a package, whose
//!   key, sent from the session's address, would say who is there.
//! - **It pays with ecash, exactly,** with a token this app's wallet made in
//!   this very session: no invoice, no address, no channel, no change.
//! - **Coins an exit has seen are not shown again under another key.** A
//!   token is written down with the session it was made in
//!   (`wallet::Out::session`), and given again in that one alone. In any
//!   other, or in none, it is taken back first, which swaps its coins at the
//!   mint for new ones.
//!
//! The session is known from before its node starts until that is stopped for
//! good, and not only while a node runs: one is started again with every
//! change of the network.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

struct Session {
    tag: String,
    /// The tokens made or read again in it, by their names
    /// ([`crate::tokens::token_id`]).
    tokens: HashSet<String>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

fn held() -> std::sync::MutexGuard<'static, Option<Session>> {
    SESSION.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the session of `npub` is written down as: not the npub, which is to
/// be forgotten with it.
fn tag_of(npub: &str) -> String {
    crate::tokens::token_id(&format!("fips2go private session {npub}"))
}

/// The node about to start is a private session's, of the key `npub`; or
/// (None) it is not, or none runs any more.
pub(crate) fn set(npub: Option<&str>) {
    *held() = npub.map(|npub| Session { tag: tag_of(npub), tokens: HashSet::new() });
}

/// The session under way, as it is written down.
pub fn tag() -> Option<String> {
    held().as_ref().map(|session| session.tag.clone())
}

/// The wallet made `token`, or read it again, for the session `tag`.
#[cfg_attr(not(feature = "wallet"), allow(dead_code))]
pub(crate) fn made(tag: &str, token: &str) {
    if let Some(session) = held().as_mut().filter(|session| session.tag == tag) {
        session.tokens.insert(crate::tokens::token_id(token.trim()));
    }
}

/// Where what is kept of the exits is kept: apart, in a session, and each
/// session's by itself. An answer that comes as one ends is written after
/// the app deleted what was kept of it, and is not to be found by the next.
pub(crate) fn shop_dir(dir: &str) -> PathBuf {
    match held().as_ref() {
        Some(session) => Path::new(dir).join("session").join(&session.tag),
        None => PathBuf::from(dir),
    }
}

/// Whether the shop may do `action` with `params` at the exit `npub`, where
/// the session's exit is `exit`; why not, else. Without a session it may.
pub(crate) fn allowed(action: &str, params: &Value, npub: &str, exit: Option<&str>) -> Result<(), String> {
    let held = held();
    let Some(session) = held.as_ref() else { return Ok(()) };
    if exit != Some(npub) {
        return Err("a private session speaks with its own exit alone".into());
    }
    match action {
        "terms" | "package" | "key" | "leave" | "order" | "new_key" => Ok(()),
        "buy" => {
            if params["method"] != "cashu" {
                return Err("a private session is paid with ecash alone".into());
            }
            if !params["change"].is_null() {
                return Err("a private session is paid exactly, with no change: the mint has to be reached".into());
            }
            let token = params["token"].as_str().unwrap_or_default().trim();
            match session.tokens.contains(&crate::tokens::token_id(token)) {
                true => Ok(()),
                false => Err("a private session is paid from this app's wallet, with a token made in it".into()),
            }
        }
        _ => Err("not in a private session".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_session_pays_its_own_exit_with_tokens_made_in_it() {
        // One session for the process, which every engine that stops ends.
        let _one = crate::engine::tests::engine_test_lock();
        set(None);
        let buy = |token: &str| json!({ "method": "cashu", "token": token });
        assert!(allowed("channel_open", &json!({}), "exit", None).is_ok(), "no session, no rule");
        assert_eq!(shop_dir("/shop"), Path::new("/shop"));

        set(Some("npub1one"));
        let one = tag().unwrap();
        assert!(!one.contains("npub1one"));
        let kept = shop_dir("/shop");
        assert!(kept.starts_with("/shop/session") && kept != Path::new("/shop/session"));
        made(&one, " cashuBmine ");
        let ok = |action: &str, params: &Value| allowed(action, params, "exit", Some("exit"));
        assert!(ok("terms", &json!({})).is_ok() && ok("buy", &buy("cashuBmine")).is_ok());
        for (action, params) in [
            ("buy", buy("cashuBpasted")),
            ("buy", json!({ "method": "cashu" })),
            ("buy", json!({ "method": "bolt11" })),
            ("buy", json!({ "method": "onchain", "token": "cashuBmine" })),
            ("buy", json!({ "method": "cashu", "token": "cashuBmine", "change": { "outputs": [] } })),
            ("channel_open", json!({})),
            ("mint_keys", json!({})),
            ("something_new", json!({})),
        ] {
            assert!(ok(action, &params).is_err(), "{action} {params}");
        }
        for exit in [None, Some("another")] {
            assert!(allowed("terms", &json!({}), "exit", exit).is_err());
        }

        // The next session's tokens are its own, and one made late for the
        // last is none of them.
        set(Some("npub1two"));
        made(&one, "cashuBlate");
        assert_ne!(tag().unwrap(), one);
        assert_ne!(shop_dir("/shop"), kept, "the last one's package is not this one's");
        assert!(ok("buy", &buy("cashuBmine")).is_err() && ok("buy", &buy("cashuBlate")).is_err());
        set(None);
        assert!(tag().is_none());
    }
}
