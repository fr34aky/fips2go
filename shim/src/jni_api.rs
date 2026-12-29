//! JNI surface for `org.fips.android.FipsNative` (Kotlin `external fun`s).
//!
//! Compiled on every platform (the `jni` crate is portable) so host builds
//! type-check it; only the Android app actually loads it. All entry points
//! catch errors and return them as strings — nothing panics across the FFI
//! boundary.

use jni::JNIEnv;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring};
use std::sync::Arc;

/// Build the socket-protect hook from the Java callback object (the
/// `FipsVpnService`): the fd of each of the node's UDP listen sockets and of
/// every socket the shim dials is passed to its `protectFd(int): Boolean`
/// method. Fires from arbitrary Rust threads, so
/// the hook owns a `JavaVM` reference and attaches on demand.
fn protect_hook_from(env: &mut JNIEnv, callback: &JObject) -> Option<crate::SocketProtect> {
    if callback.is_null() {
        return None;
    }
    let vm = env.get_java_vm().ok()?;
    let callback = env.new_global_ref(callback).ok()?;
    Some(Arc::new(move |fd| {
        match vm.attach_current_thread_permanently() {
            Ok(mut env) => {
                let result = env.call_method(
                    callback.as_obj(),
                    "protectFd",
                    "(I)Z",
                    &[JValue::Int(fd as jint)],
                );
                match result {
                    Ok(value) => {
                        if !value.z().unwrap_or(false) {
                            tracing::warn!(fd, "VpnService.protect returned false");
                        }
                    }
                    Err(e) => {
                        if env.exception_check().unwrap_or(false) {
                            let _ = env.exception_clear();
                        }
                        tracing::warn!(fd, error = %e, "protectFd call failed");
                    }
                }
            }
            Err(e) => tracing::warn!(fd, error = %e, "JVM attach failed in protect hook"),
        }
    }))
}

/// Run `f`, turning a panic into `fallback`. Every export goes through this
/// or its own `catch_unwind`: a panic that unwinds out of an
/// `extern "system"` fn aborts the process — with the VPN up.
fn guarded<T>(fallback: impl FnOnce() -> T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| fallback())
}

fn error_json(what: &str) -> String {
    serde_json::json!({ "error": format!("panic in {what}") }).to_string()
}

fn to_jstring(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn from_jstring(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A Java string as the text it is, or nothing if it cannot be read. For
/// what is sent on to somebody else: [`from_jstring`] reads Java's modified
/// UTF-8 as UTF-8, which turns a character outside the BMP (an emoji) into
/// replacement characters, and gives an empty string for one it cannot read.
fn jstring_text(env: &mut JNIEnv, s: &JString) -> Option<String> {
    env.get_string(s).ok().map(String::from)
}

/// `deriveIdentity(nsec)` → JSON `{nsec, npub, address, inner_ipv4}` of that
/// key, or `{"error": "..."}`, for an empty key too: it never makes one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_deriveIdentity(
    mut env: JNIEnv,
    _class: JClass,
    nsec: JString,
) -> jstring {
    let nsec = from_jstring(&mut env, &nsec);
    let json = guarded(
        || error_json("deriveIdentity"),
        || match crate::config::derive_identity(&nsec) {
            Ok(info) => serde_json::to_string(&info).unwrap_or_default(),
            Err(e) => serde_json::json!({ "error": e }).to_string(),
        },
    );
    to_jstring(&env, &json)
}

/// `generateIdentity()` → JSON `{nsec, npub, address, inner_ipv4}` of a new
/// key: the one way to make an identity.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_generateIdentity(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let json = guarded(
        || error_json("generateIdentity"),
        || serde_json::to_string(&crate::config::generate_identity()).unwrap_or_default(),
    );
    to_jstring(&env, &json)
}

/// `start(configJson, tunFd, callback)` → `""` on success, error message
/// otherwise. `callback.protectFd(int)` is invoked for each UDP listen
/// socket of the node and every socket the shim dials itself.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_start(
    mut env: JNIEnv,
    _class: JClass,
    config_json: JString,
    tun_fd: jint,
    callback: JObject,
) -> jstring {
    let config = from_jstring(&mut env, &config_json);
    let protect = protect_hook_from(&mut env, &callback);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::engine::start(&config, tun_fd, protect)
    }));
    let message = match result {
        Ok(Ok(_info)) => String::new(),
        Ok(Err(e)) => e,
        Err(_) => "panic in engine start".to_string(),
    };
    to_jstring(&env, &message)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_stop(_env: JNIEnv, _class: JClass) {
    let _ = std::panic::catch_unwind(crate::engine::stop);
}

/// `dnsServer()` → the in-tunnel DNS server address to hand
/// `VpnService.Builder.addDnsServer` (the `fd00::/8` sentinel, not the node
/// address — see `engine::DNS_SENTINEL`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_dnsServer(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    to_jstring(&env, &crate::engine::dns_server_string())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_isRunning(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    guarded(|| false, crate::engine::is_running) as jboolean
}

/// `onNetworkChanged(tunFd, configJson)` — follow a rebind: a tunnel
/// re-established with different routes or allowed apps (same config: the
/// pump moves onto `tunFd`, the node keeps running) or a FIPS Hotspot that
/// came or went (changed config: the node restarts on `tunFd`). `configJson`
/// is the freshly regenerated shim config (empty/null keeps the previous
/// one). Blocking; call off the main thread. No-op when not running.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_onNetworkChanged(
    mut env: JNIEnv,
    _class: JClass,
    tun_fd: jint,
    config_json: JString,
) {
    let config = if config_json.is_null() {
        String::new()
    } else {
        from_jstring(&mut env, &config_json)
    };
    let _ = std::panic::catch_unwind(|| {
        let config = (!config.trim().is_empty()).then_some(config.as_str());
        if let Err(e) = crate::engine::network_changed(tun_fd, config) {
            tracing::warn!(error = %e, "onNetworkChanged failed");
        }
    });
}

/// `networkHint()`: wake the medium-change detector now (see
/// [`crate::engine::network_hint`]). Non-blocking; no-op when not running.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_networkHint(_env: JNIEnv, _class: JClass) {
    let _ = std::panic::catch_unwind(crate::engine::network_hint);
}

/// `namesOnline(online)`: the public-names resolver's Internet flag (see
/// [`crate::engine::names_online`]). Non-blocking; no-op when not running.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_namesOnline(
    _env: JNIEnv,
    _class: JClass,
    online: jni::sys::jboolean,
) {
    let _ = std::panic::catch_unwind(|| crate::engine::names_online(online != 0));
}

/// `status()` → JSON (see [`crate::engine::status_json`]).
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_status(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    // A panic reads as "not running", the one shape every caller handles.
    let json = guarded(
        || r#"{"running":false,"error":"panic in status"}"#.to_string(),
        crate::engine::status_json,
    );
    to_jstring(&env, &json)
}

/// `resolveNpub(npub)` → JSON `{npub, address}` (the `.fips` mesh address) or
/// `{"error": "..."}`. Pure computation; works whether or not the node runs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_resolveNpub(
    mut env: JNIEnv,
    _class: JClass,
    npub: JString,
) -> jstring {
    let npub = from_jstring(&mut env, &npub);
    let json = guarded(
        || error_json("resolveNpub"),
        || match crate::config::resolve_npub(&npub) {
            Ok((npub, address)) => {
                serde_json::json!({ "npub": npub, "address": address }).to_string()
            }
            Err(e) => serde_json::json!({ "error": e }).to_string(),
        },
    );
    to_jstring(&env, &json)
}

/// `recentLogs(maxLines)` → the most recent node log lines, newline-joined.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_recentLogs(
    env: JNIEnv,
    _class: JClass,
    max_lines: jint,
) -> jstring {
    let max = max_lines.max(0) as usize;
    to_jstring(&env, &guarded(String::new, || crate::logbuf::recent(max)))
}

/// `connectPeer(npub, address)` → the node's `connect` command response
/// (`{"status":"ok"|"error", ...}`). Manual UDP dial of an mDNS-seen peer;
/// blocking, call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_connectPeer(
    mut env: JNIEnv,
    _class: JClass,
    npub: JString,
    address: JString,
) -> jstring {
    let npub = from_jstring(&mut env, &npub);
    let address = from_jstring(&mut env, &address);
    let json = std::panic::catch_unwind(|| crate::engine::connect_peer_json(&npub, &address))
        .unwrap_or_else(|_| {
            serde_json::json!({ "status": "error", "message": "panic in connect" }).to_string()
        });
    to_jstring(&env, &json)
}

/// `meshHttpGet(npub, port, path, headersJson, timeoutMs)` → see
/// [`crate::engine::mesh_http_get_json`]. Blocking; call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_meshHttpGet(
    mut env: JNIEnv,
    _class: JClass,
    npub: JString,
    port: jint,
    path: JString,
    headers_json: JString,
    timeout_ms: jint,
) -> jstring {
    let npub = from_jstring(&mut env, &npub);
    let path = from_jstring(&mut env, &path);
    let headers = from_jstring(&mut env, &headers_json);
    let port = u16::try_from(port).unwrap_or(0);
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(1000, 120_000) as u64);
    let json = std::panic::catch_unwind(|| {
        crate::engine::mesh_http_get_json(&npub, port, &path, &headers, timeout)
    })
    .unwrap_or_else(|_| {
        serde_json::json!({
            "error": "panic in meshHttpGet",
            "unreachable": false,
            "restarted": false,
            "sent": true,
        })
        .to_string()
    });
    to_jstring(&env, &json)
}

/// `meshHttpRequest(method, npub, port, path, headersJson, body, timeoutMs)`
/// → see [`crate::engine::mesh_http_json`]. Blocking; call off the main
/// thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_meshHttpRequest(
    mut env: JNIEnv,
    _class: JClass,
    method: JString,
    npub: JString,
    port: jint,
    path: JString,
    headers_json: JString,
    body: JString,
    timeout_ms: jint,
) -> jstring {
    let method = from_jstring(&mut env, &method);
    let npub = from_jstring(&mut env, &npub);
    // What goes to the far side as it is: read as the text it is, and not
    // sent at all if it cannot be read (an empty body would be another
    // request than the caller's).
    let said = (
        jstring_text(&mut env, &path),
        jstring_text(&mut env, &headers_json),
        jstring_text(&mut env, &body),
    );
    let (Some(path), Some(headers), Some(body)) = said else {
        let unread = serde_json::json!({
            "error": "the request could not be read",
            "unreachable": false,
            "restarted": false,
            "sent": false,
        });
        return to_jstring(&env, &unread.to_string());
    };
    let port = u16::try_from(port).unwrap_or(0);
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(1000, 120_000) as u64);
    let json = std::panic::catch_unwind(|| {
        crate::engine::mesh_http_json(&method, &npub, port, &path, &headers, &body, timeout)
    })
    .unwrap_or_else(|_| {
        // Whether anything had gone is not known after a panic: said so.
        serde_json::json!({
            "error": "panic in meshHttpRequest",
            "unreachable": false,
            "restarted": false,
            "sent": true,
        })
        .to_string()
    });
    to_jstring(&env, &json)
}

/// `shop(action, npub, port, paramsJson, dir, timeoutMs)` → see
/// [`crate::engine::shop_json`]. Blocking; call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_shop(
    mut env: JNIEnv,
    _class: JClass,
    action: JString,
    npub: JString,
    port: jint,
    params_json: JString,
    dir: JString,
    timeout_ms: jint,
) -> jstring {
    let action = from_jstring(&mut env, &action);
    let npub = from_jstring(&mut env, &npub);
    let dir = from_jstring(&mut env, &dir);
    // A token goes to the exit as it is: read as the text it is.
    let Some(params) = jstring_text(&mut env, &params_json) else {
        let unread =
            serde_json::json!({ "error": "the request could not be read", "waiting": false });
        return to_jstring(&env, &unread.to_string());
    };
    let port = u16::try_from(port).unwrap_or(0);
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(1000, 120_000) as u64);
    let json = std::panic::catch_unwind(|| {
        crate::engine::shop_json(&action, &npub, port, &params, &dir, timeout)
    })
    .unwrap_or_else(|_| {
        // What became of a request is not known after a panic.
        serde_json::json!({ "error": "panic in shop", "waiting": true }).to_string()
    });
    to_jstring(&env, &json)
}

/// `reports(action, paramsJson, dir)` → JSON, see [`crate::report::json`]:
/// what this phone keeps to report a problem with at an exit (`list`), a
/// report made (`make`), what is due sent to the public relays (`send`),
/// and when the job that sends is to run (`next`, in every answer but
/// `list`'s). Needs no running node: the app's own connections leave by the
/// phone's network, never through an exit. `send` blocks, some seconds for
/// each report due; the rest read and write the shop's files. Call off the
/// main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_reports(
    mut env: JNIEnv,
    _class: JClass,
    action: JString,
    params_json: JString,
    dir: JString,
) -> jstring {
    let action = from_jstring(&mut env, &action);
    let params = from_jstring(&mut env, &params_json);
    let dir = from_jstring(&mut env, &dir);
    let json = std::panic::catch_unwind(|| {
        if dir.is_empty() {
            return serde_json::json!({ "error": "no directory", "code": "failed" }).to_string();
        }
        // Reports go out from the lasting identity's node, or with none up.
        if action == "send" && crate::session::tag().is_some() {
            return serde_json::json!({ "error": crate::engine::NOT_IN_A_SESSION, "code": "failed" }).to_string();
        }
        let params: serde_json::Value = serde_json::from_str(&params).unwrap_or_else(|_| serde_json::json!({}));
        let now = crate::history::unix_now();
        crate::report::json(&action, &params, std::path::Path::new(&dir), now).to_string()
    })
    .unwrap_or_else(|_| serde_json::json!({ "error": "panic in reports", "code": "failed" }).to_string());
    to_jstring(&env, &json)
}

/// `exitsBarred(path, history, session)` → see [`crate::engine::exits_barred_json`].
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_exitsBarred(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
    history: JString,
    session: jboolean,
) -> jstring {
    let path = from_jstring(&mut env, &path);
    let history = from_jstring(&mut env, &history);
    let json = guarded(|| "{}".to_string(), || crate::engine::exits_barred_json(&path, &history, session != 0));
    to_jstring(&env, &json)
}

/// `features()` → what this build has: `{"wallet": bool}`. The app asks
/// before it shows anything of a wallet; the wallet's own export exists only
/// in a build with it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_features(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let json = serde_json::json!({
        "wallet": cfg!(feature = "wallet"),
        "channels": cfg!(feature = "channels"),
        "sell": cfg!(feature = "sell"),
    });
    to_jstring(&env, &json.to_string())
}

/// `sell(action, paramsJson)` → see [`crate::sell::act`]. Only in a build
/// with the `sell` feature. Blocking; call off the main thread.
#[cfg(feature = "sell")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_sell(
    mut env: JNIEnv,
    _class: JClass,
    action: JString,
    params_json: JString,
) -> jstring {
    let action = from_jstring(&mut env, &action);
    let Some(params) = jstring_text(&mut env, &params_json) else {
        let unread = serde_json::json!({ "error": "what was asked could not be read" });
        return to_jstring(&env, &unread.to_string());
    };
    let json = std::panic::catch_unwind(|| {
        let params: serde_json::Value = serde_json::from_str(&params).unwrap_or_default();
        crate::sell::act(&action, &params).to_string()
    })
    .unwrap_or_else(|_| serde_json::json!({ "error": "panic in sell" }).to_string());
    to_jstring(&env, &json)
}

/// `wallet(action, paramsJson, dir, words)` → see [`crate::wallet::act`].
/// Only in a build with the `wallet` feature. Blocking; call off the main
/// thread.
#[cfg(feature = "wallet")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_wallet(
    mut env: JNIEnv,
    _class: JClass,
    action: JString,
    params_json: JString,
    dir: JString,
    words: JString,
) -> jstring {
    let action = from_jstring(&mut env, &action);
    let dir = from_jstring(&mut env, &dir);
    // Sent on to a mint, or the wallet's money: read as the text they are.
    let (Some(params), Some(words)) = (
        jstring_text(&mut env, &params_json),
        jstring_text(&mut env, &words),
    ) else {
        let unread = serde_json::json!({ "error": "what was asked could not be read" });
        return to_jstring(&env, &unread.to_string());
    };
    let json = std::panic::catch_unwind(|| {
        let params: serde_json::Value = serde_json::from_str(&params).unwrap_or_default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        crate::wallet::act_now(std::path::Path::new(&dir), &words, &action, params, now).to_string()
    })
    .unwrap_or_else(|_| serde_json::json!({ "error": "panic in wallet" }).to_string());
    to_jstring(&env, &json)
}

/// `query(command, paramsJson)` → any snapshot-served `show_*` result.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_query(
    mut env: JNIEnv,
    _class: JClass,
    command: JString,
    params_json: JString,
) -> jstring {
    let command = from_jstring(&mut env, &command);
    let params = from_jstring(&mut env, &params_json);
    let json = guarded(
        || r#"{"status":"error","message":"panic in query"}"#.to_string(),
        || crate::engine::query_json(&command, &params),
    );
    to_jstring(&env, &json)
}

/// `exitProbe(timeoutMs)` → JSON, see [`crate::engine::exit_probe_json`].
/// Blocking (up to twice the timeout); call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_exitProbe(
    env: JNIEnv,
    _class: JClass,
    timeout_ms: jint,
) -> jstring {
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(500, 10_000) as u64);
    let json = std::panic::catch_unwind(|| crate::engine::exit_probe_json(timeout))
        .unwrap_or_else(|_| serde_json::json!({ "error": "panic in exitProbe" }).to_string());
    to_jstring(&env, &json)
}

/// `findExits(timeoutMs, country, lanInterfacesJson, keepDir, shopDir, ownExitsJson)` →
/// JSON, see [`crate::engine::find_exits_json`]. Blocking; call off the main
/// thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_findExits(
    mut env: JNIEnv,
    _class: JClass,
    timeout_ms: jint,
    country: JString,
    lan_interfaces_json: JString,
    keep_dir: JString,
    shop_dir: JString,
    own_exits_json: JString,
) -> jstring {
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(1000, 30_000) as u64);
    let country = from_jstring(&mut env, &country);
    let lan_interfaces_json = from_jstring(&mut env, &lan_interfaces_json);
    let keep_dir = from_jstring(&mut env, &keep_dir);
    let shop_dir = from_jstring(&mut env, &shop_dir);
    let own_exits_json = from_jstring(&mut env, &own_exits_json);
    let json = std::panic::catch_unwind(|| {
        crate::engine::find_exits_json(
            timeout,
            &country,
            &lan_interfaces_json,
            &keep_dir,
            &shop_dir,
            &own_exits_json,
        )
    })
    .unwrap_or_else(|_| serde_json::json!({ "error": "panic in findExits" }).to_string());
    to_jstring(&env, &json)
}

/// `othersOf(foundJson, timeoutMs, keepDir, npub)` → JSON, see
/// [`crate::engine::others_json`]. Blocking; call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_othersOf(
    mut env: JNIEnv,
    _class: JClass,
    found_json: JString,
    timeout_ms: jint,
    keep_dir: JString,
    npub: JString,
) -> jstring {
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(1000, 30_000) as u64);
    let found_json = from_jstring(&mut env, &found_json);
    let keep_dir = from_jstring(&mut env, &keep_dir);
    let npub = from_jstring(&mut env, &npub);
    let json = std::panic::catch_unwind(|| crate::engine::others_json(&found_json, timeout, &keep_dir, &npub))
        .unwrap_or_else(|_| serde_json::json!({ "error": "panic in othersOf" }).to_string());
    to_jstring(&env, &json)
}

/// `updateCheck(abi, certSha256, timeoutMs)` → JSON, see
/// [`crate::engine::update_check_json`]: the newest release the publisher
/// announced on Nostr for this phone, from the public relays and, while the
/// node runs, the relays on the mesh. Blocking (up to about twice the
/// timeout); call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_updateCheck(
    mut env: JNIEnv,
    _class: JClass,
    abi: JString,
    cert_sha256: JString,
    timeout_ms: jint,
) -> jstring {
    let timeout = std::time::Duration::from_millis(timeout_ms.clamp(1000, 30_000) as u64);
    let abi = from_jstring(&mut env, &abi);
    let cert = from_jstring(&mut env, &cert_sha256);
    let json = std::panic::catch_unwind(|| crate::engine::update_check_json(&abi, &cert, timeout))
        .unwrap_or_else(|_| serde_json::json!({ "error": "panic in updateCheck" }).to_string());
    to_jstring(&env, &json)
}

/// `updateFromMirror(mirror, sha256, size, dest, stallMs)` → JSON, see
/// [`crate::engine::update_mirror_json`]: the file of that hash and size
/// from a mirror on the mesh, into `dest` once it holds. Needs the running
/// node. Blocking (as long as the file takes, up to a cap that grows with
/// its size, `update::mirror_cap`; given up after `stallMs` of silence);
/// call off the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_updateFromMirror(
    mut env: JNIEnv,
    _class: JClass,
    mirror: JString,
    sha256: JString,
    size: jlong,
    dest: JString,
    stall_ms: jint,
) -> jstring {
    let stall = std::time::Duration::from_millis(stall_ms.clamp(1000, 300_000) as u64);
    let mirror = from_jstring(&mut env, &mirror);
    let sha256 = from_jstring(&mut env, &sha256);
    let dest = from_jstring(&mut env, &dest);
    let size = u64::try_from(size).unwrap_or(0);
    let json = std::panic::catch_unwind(|| {
        crate::engine::update_mirror_json(&mirror, &sha256, size, &dest, stall)
    })
    .unwrap_or_else(|_| serde_json::json!({ "error": "panic in updateFromMirror" }).to_string());
    to_jstring(&env, &json)
}

// ============================================================================
// Bluetooth: the app's radio (see `ble.rs`)
// ============================================================================

/// The Kotlin radio (`BleRadio`), as fips's commands reach it. Called from
/// the node's runtime thread, so each call attaches on demand, like the
/// protect hook; the Kotlin methods return at once and do their work on
/// their own threads.
struct JniRadio {
    vm: jni::JavaVM,
    radio: GlobalRef,
}

impl JniRadio {
    /// Call `name` on the radio. A Java exception is cleared and logged:
    /// one left pending would abort the next JNI call on this thread.
    fn call(&self, name: &str, sig: &str, args: &[JValue]) -> Option<jint> {
        let mut env = match self.vm.attach_current_thread_permanently() {
            Ok(env) => env,
            Err(e) => {
                tracing::warn!(call = name, error = %e, "JVM attach failed for the Bluetooth radio");
                return None;
            }
        };
        match env.call_method(self.radio.as_obj(), name, sig, args) {
            Ok(value) => Some(value.i().unwrap_or(0)),
            Err(e) => {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                tracing::warn!(call = name, error = %e, "Bluetooth radio call failed");
                None
            }
        }
    }
}

impl crate::ble::RadioCommands for JniRadio {
    fn listen(&self) -> u16 {
        self.call("bleListen", "()I", &[])
            .and_then(|psm| u16::try_from(psm).ok())
            .unwrap_or(0)
    }
    fn connect(&self, connect_id: i64, addr: crate::ble::Mac, psm: u16) {
        let Ok(env) = self.vm.attach_current_thread_permanently() else {
            return;
        };
        let Ok(bytes) = env.byte_array_from_slice(&addr) else {
            return;
        };
        self.call(
            "bleConnect",
            "(J[BI)V",
            &[
                JValue::Long(connect_id),
                JValue::Object(&bytes),
                JValue::Int(jint::from(psm)),
            ],
        );
        // This thread stays attached for the life of the node, so nothing
        // ever pops its local references: free this one by hand.
        let _ = env.delete_local_ref(bytes);
    }
    fn start_advertising(&self, psm: u16) {
        self.call("bleStartAdvertising", "(I)V", &[JValue::Int(jint::from(psm))]);
    }
    fn stop_advertising(&self) {
        self.call("bleStopAdvertising", "()V", &[]);
    }
    fn start_scanning(&self) {
        self.call("bleStartScanning", "()V", &[]);
    }
    fn stop_scanning(&self) {
        self.call("bleStopScanning", "()V", &[]);
    }
    fn close_channel(&self, ch_id: i64) {
        self.call("bleCloseChannel", "(J)V", &[JValue::Long(ch_id)]);
    }
}

/// A 6-byte device address out of a Java `byte[]`; `None` for any other
/// length.
fn mac_from(env: &mut JNIEnv, addr: &JByteArray) -> Option<crate::ble::Mac> {
    env.convert_byte_array(addr).ok()?.try_into().ok()
}

fn mtu(value: jint) -> u16 {
    u16::try_from(value).unwrap_or(0)
}

/// `bleInstall(radio)` — the app's radio is up: fips may command it. Call
/// again with a new object to replace it. The node need not be running.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleInstall(
    env: JNIEnv,
    _class: JClass,
    radio: JObject,
) {
    let handle = if radio.is_null() {
        None
    } else {
        match (env.get_java_vm(), env.new_global_ref(&radio)) {
            (Ok(vm), Ok(radio)) => Some(JniRadio { vm, radio }),
            _ => None,
        }
    };
    guarded(
        || (),
        || {
            crate::ble::GLOBAL.set_radio(
                handle.map(|r| Arc::new(r) as Arc<dyn crate::ble::RadioCommands>),
            )
        },
    );
}

/// `bleClear()` — the radio is gone (Bluetooth off, a permission withdrawn,
/// the setting turned off). Every channel it had reads as closed from now.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleClear(_env: JNIEnv, _class: JClass) {
    guarded(|| (), || crate::ble::GLOBAL.set_radio(None));
}

/// `bleInbound(addr, sendMtu, recvMtu)` → the channel id for a peer that
/// connected to our listener, or 0: close the socket.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleInbound(
    mut env: JNIEnv,
    _class: JClass,
    addr: JByteArray,
    send_mtu: jint,
    recv_mtu: jint,
) -> jlong {
    let Some(addr) = mac_from(&mut env, &addr) else {
        return 0;
    };
    guarded(
        || 0,
        || crate::ble::GLOBAL.inbound(addr, mtu(send_mtu), mtu(recv_mtu)),
    )
}

/// `bleConnectResult(connectId, ok, addr, sendMtu, recvMtu)` → the channel
/// id for a dial that succeeded, or 0 (it failed, or fips stopped waiting):
/// close the socket.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleConnectResult(
    mut env: JNIEnv,
    _class: JClass,
    connect_id: jlong,
    ok: jboolean,
    addr: JByteArray,
    send_mtu: jint,
    recv_mtu: jint,
) -> jlong {
    let Some(addr) = mac_from(&mut env, &addr) else {
        return 0;
    };
    guarded(
        || 0,
        || {
            crate::ble::GLOBAL.connect_result(
                connect_id,
                ok != 0,
                addr,
                mtu(send_mtu),
                mtu(recv_mtu),
            )
        },
    )
}

/// `bleScan(addr, psm, rssi)` — one FIPS advert. `psm` 0 when it carried
/// none; `rssi` outside an `i16` (pass `Int.MIN_VALUE`) when unknown.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleScan(
    mut env: JNIEnv,
    _class: JClass,
    addr: JByteArray,
    psm: jint,
    rssi: jint,
) {
    let Some(addr) = mac_from(&mut env, &addr) else {
        return;
    };
    guarded(
        || (),
        || crate::ble::GLOBAL.scan(addr, mtu(psm), i16::try_from(rssi).ok()),
    );
}

/// `bleRecv(chId, data, len)` → false when the channel is gone: stop
/// reading and close the socket. Blocks while fips is behind — call it from
/// the channel's own reader thread, never the main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleRecv(
    env: JNIEnv,
    _class: JClass,
    ch_id: jlong,
    data: JByteArray,
    len: jint,
) -> jboolean {
    let len = usize::try_from(len).unwrap_or(0);
    if len == 0 {
        // Nothing read. Not passed on: fips reads an empty chunk as the
        // peer having closed.
        return guarded(|| false, || crate::ble::GLOBAL.channel_open(ch_id)) as jboolean;
    }
    // Only the bytes read, not the whole read buffer (a channel's is as
    // large as its biggest packet may be, tens of kilobytes).
    let mut bytes = vec![0i8; len];
    if env.get_byte_array_region(&data, 0, &mut bytes).is_err() {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        return 0;
    }
    let bytes: Vec<u8> = bytes.into_iter().map(|b| b as u8).collect();
    guarded(|| false, || crate::ble::GLOBAL.recv(ch_id, &bytes)) as jboolean
}

/// `bleNextSend(chId, timeoutMs)` → the next packet to write, or null:
/// nothing within the timeout, or the channel is gone (`bleChannelOpen`
/// tells which). Blocks up to the timeout — the channel's writer thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleNextSend(
    env: JNIEnv,
    _class: JClass,
    ch_id: jlong,
    timeout_ms: jint,
) -> jbyteArray {
    let timeout = std::time::Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(0));
    let packet = guarded(|| None, || crate::ble::GLOBAL.next_send(ch_id, timeout));
    packet
        .and_then(|p| env.byte_array_from_slice(&p).ok())
        .map(|a| a.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// `bleChannelOpen(chId)` → whether fips still holds the channel.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleChannelOpen(
    _env: JNIEnv,
    _class: JClass,
    ch_id: jlong,
) -> jboolean {
    guarded(|| false, || crate::ble::GLOBAL.channel_open(ch_id)) as jboolean
}

/// `bleChannelClosed(chId)` — the socket closed (the peer left, an error).
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fips_android_FipsNative_bleChannelClosed(
    _env: JNIEnv,
    _class: JClass,
    ch_id: jlong,
) {
    guarded(|| (), || crate::ble::GLOBAL.channel_closed(ch_id));
}
