//! Updates announced on Nostr: which release of this app is the newest, and
//! which file is that release, as the publisher signed it.
//!
//! Every release is announced as NIP-82 events, the format Zapstore uses,
//! published there by `zsp` (RELEASING.md, step 6): a release (kind
//! [`KIND_RELEASE`], `d` = `org.fips.android@<version>`, its notes as the
//! content) names its assets (kind [`KIND_ASSET`]) by event id, and an
//! asset carries the APK's SHA-256 (`x`), its `size`, `version_code`, the
//! platforms it installs on (`f`, `android-<abi>`), the SHA-256 of the
//! certificate it is signed with (`apk_certificate_hash`), and where it can
//! be downloaded (`url`, one or more).
//!
//! What this proves is that the publisher's key, [`PUBLISHER`], named that
//! file, by its hash, as that release. Any copy with that hash is that
//! file, wherever it came from, so the download needs no server to be
//! trusted: GitHub's, Zapstore's CDN, and whatever comes next all serve the
//! same bytes or are refused. Before this the hash came from the GitHub
//! release that also served the APK, so it only ever caught a broken
//! download. The key the APK is signed with is still what Android enforces
//! on the install, and an asset signed with another key than the running
//! app's (`apk_certificate_hash`) is never offered.
//!
//! What it does not prove is that the release is the newest there is: a
//! relay can withhold one. Several relays are asked ([`RELAYS`]), each with
//! room of its own, and the highest version code that any of them sends in
//! time wins ([`GRACE`]).
//!
//! Without the internet, both halves come over the mesh instead. While the
//! node runs, the relays on the mesh named in Settings (the engine's
//! `update_check_json`) are asked beside the public ones: the same signed
//! events, which RELEASING.md, step 7, sends there too. And a file named
//! by its hash can come from a mirror on the mesh ([`from_mirror`]): a
//! node that serves files under their SHA-256, as a Blossom server does.
//!
//! Kotlin's `Updater` asks this first and GitHub only when nothing is found
//! here. It also checks the downloaded APK: package, version code, signer.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nostr_sdk::hashes::{Hash, HashEngine, sha256};
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::meshhttp::{FetchError, MeshLink, Patience};

/// The app id every release and asset carries (`i`), and the `d` of a
/// release before its `@<version>`.
pub const APP_ID: &str = "org.fips.android";

/// The key that signs the release events:
/// `npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w`, the
/// `pubkey` of `zapstore.yaml` (a test holds the two equal), which
/// publishes every release to Zapstore and the repository on Nostr. Events
/// by any other key are not read.
pub const PUBLISHER: &str = "20561146bd43a111168d0190c25dd3bdb9feb28ce646490443fc541a7b3c72f2";

/// Where the release events are asked for. `zsp` publishes to Zapstore's
/// relay; RELEASING.md, step 7, sends the same signed events to the other
/// two as well, so that no single relay decides whether an update is seen.
/// Each relay asked learns that this address checks for fips2go updates,
/// as GitHub did when it was asked alone.
pub const RELAYS: [&str; 3] = [
    "wss://relay.zapstore.dev",
    "wss://nos.lol",
    "wss://relay.primal.net",
];

/// A release (NIP-82).
pub const KIND_RELEASE: u16 = 30063;
/// One file of a release (NIP-82).
pub const KIND_ASSET: u16 = 3063;
const APK_MIME: &str = "application/vnd.android.package-archive";

/// Releases asked for, of each relay: the newest of them is what matters,
/// and an older one is kept only so that a release republished later
/// (`zsp --overwrite-release`) does not hide a newer version.
const MAX_RELEASES: usize = 10;
/// Assets asked for, of each relay: four to a release (three ABIs and the
/// universal APK) for each release asked for.
const MAX_ASSETS: usize = 4 * MAX_RELEASES;
/// Events kept of one relay: the library bounds a message's size, not how
/// many a relay sends. Each relay has its own, so that one sending many
/// cannot crowd out another's newer release.
const MAX_EVENTS: usize = 200;
/// Events looked at, of one answer, kept or not: what it costs to verify
/// what a relay sends stays bounded too.
const MAX_LOOKED: usize = 2000;
/// Assets a release may name; any beyond are not looked at.
const MAX_ASSETS_PER_RELEASE: usize = 16;
/// Download places an asset may name; any beyond are not tried.
const MAX_URLS: usize = 8;
const MAX_URL_BYTES: usize = 2048;
/// No APK of this app is near this: 0.16.0's universal APK is 62 MB.
pub const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;
/// Release notes beyond this are cut; the dialog shows twelve lines.
const MAX_NOTES_BYTES: usize = 16 * 1024;

/// The release this phone would install, and the file it would install.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Found {
    pub version: String,
    pub version_code: u64,
    /// The release's notes (its event's content).
    pub notes: String,
    /// The APK's SHA-256, lowercase hex, as the publisher signed it.
    pub sha256: String,
    pub size: u64,
    /// Where it can be downloaded, in the order the asset names them;
    /// `https` only.
    pub urls: Vec<String>,
    /// The file installs on more than this phone's ABI: the universal APK,
    /// where no per-ABI APK of the release is announced.
    pub universal: bool,
}

/// A release event, as far as choosing a file needs it.
struct Release {
    version: String,
    notes: String,
    assets: Vec<EventId>,
}

/// An asset event that this phone could install.
struct Asset {
    version: String,
    version_code: u64,
    sha256: String,
    size: u64,
    urls: Vec<String>,
    platforms: usize,
}

/// The value of the first tag named `name`.
fn first<'a>(event: &'a Event, name: &'a str) -> Option<&'a str> {
    all(event, name).next()
}

/// The values of every tag named `name`.
fn all<'a>(event: &'a Event, name: &'a str) -> impl Iterator<Item = &'a str> {
    event
        .tags
        .iter()
        .filter_map(move |tag| match tag.as_slice() {
            [n, value, ..] if n == name => Some(value.as_str()),
            _ => None,
        })
}

/// Digits, letters and `.+-`, as a version name has; also what goes into
/// the file name Kotlin keeps the download under.
fn is_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
}

fn is_sha256(hex: &str) -> bool {
    hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())
}

/// `event` as a release of this app by `publisher`, or `None`. Only the
/// main channel: a `c` other than `main` is a beta or a nightly.
fn release_of(event: &Event, publisher: &PublicKey) -> Option<Release> {
    if event.kind != Kind::from(KIND_RELEASE) || event.pubkey != *publisher {
        return None;
    }
    event.verify().ok()?;
    if first(event, "i")? != APP_ID {
        return None;
    }
    let version = first(event, "version")?;
    if !is_version(version) || first(event, "d")? != format!("{APP_ID}@{version}") {
        return None;
    }
    if first(event, "c").is_some_and(|channel| channel != "main") {
        return None;
    }
    let assets = all(event, "e")
        .filter_map(|id| EventId::from_hex(id).ok())
        .take(MAX_ASSETS_PER_RELEASE)
        .collect();
    let mut end = event.content.len().min(MAX_NOTES_BYTES);
    while !event.content.is_char_boundary(end) {
        end -= 1;
    }
    Some(Release {
        version: version.to_string(),
        notes: event.content[..end].to_string(),
        assets,
    })
}

/// `event` as an APK of this app by `publisher` that installs on
/// `platform` (`android-<abi>`) and is signed with the certificate whose
/// SHA-256 is `cert`, or `None`.
fn asset_of(event: &Event, publisher: &PublicKey, platform: &str, cert: &str) -> Option<Asset> {
    if event.kind != Kind::from(KIND_ASSET) || event.pubkey != *publisher {
        return None;
    }
    event.verify().ok()?;
    if first(event, "i")? != APP_ID || first(event, "m")? != APK_MIME {
        return None;
    }
    if !first(event, "apk_certificate_hash")?.eq_ignore_ascii_case(cert) {
        return None;
    }
    if !all(event, "f").any(|f| f == platform) {
        return None;
    }
    let sha256 = first(event, "x")?;
    if !is_sha256(sha256) {
        return None;
    }
    let size: u64 = first(event, "size")?.parse().ok()?;
    if size == 0 || size > MAX_APK_BYTES {
        return None;
    }
    let urls: Vec<String> = all(event, "url")
        .filter(|url| url.starts_with("https://") && url.len() <= MAX_URL_BYTES)
        .take(MAX_URLS)
        .map(str::to_string)
        .collect();
    if urls.is_empty() {
        return None;
    }
    Some(Asset {
        version: first(event, "version")?.to_string(),
        version_code: first(event, "version_code")?.parse().ok()?,
        sha256: sha256.to_ascii_lowercase(),
        size,
        urls,
        platforms: all(event, "f").count(),
    })
}

/// Of `events`, the release with the highest version code that has a file
/// for this phone: an asset the release names, of the same version, that
/// installs on `abi` and is signed with `cert` (the SHA-256 of the running
/// app's signing certificate, hex). Of one release's files, the one made
/// for the fewest platforms: the per-ABI APK before the universal one.
pub fn select(events: &[Event], publisher: &PublicKey, abi: &str, cert: &str) -> Option<Found> {
    let platform = format!("android-{abi}");
    let assets: HashMap<EventId, Asset> = events
        .iter()
        .filter_map(|event| Some((event.id, asset_of(event, publisher, &platform, cert)?)))
        .collect();
    let releases: Vec<Release> = events
        .iter()
        .filter_map(|event| release_of(event, publisher))
        .collect();
    let mut best: Option<(&Release, &Asset)> = None;
    for release in &releases {
        for asset in release.assets.iter().filter_map(|id| assets.get(id)) {
            if asset.version != release.version {
                continue;
            }
            let better = match best {
                None => true,
                Some((_, held)) => {
                    (asset.version_code, std::cmp::Reverse(asset.platforms))
                        > (held.version_code, std::cmp::Reverse(held.platforms))
                }
            };
            if better {
                best = Some((release, asset));
            }
        }
    }
    best.map(|(release, asset)| Found {
        version: release.version.clone(),
        version_code: asset.version_code,
        notes: release.notes.clone(),
        sha256: asset.sha256.clone(),
        size: asset.size,
        urls: asset.urls.clone(),
        universal: asset.platforms > 1,
    })
}

/// Once one relay has sent a release, how much longer the others have. A
/// relay that cannot be reached would otherwise hold every check for the
/// whole timeout (nos.lol did, 2026-12-03); one that answers has had as
/// long as the one that sent the release, and more.
const GRACE: Duration = Duration::from_secs(2);

/// The release events the relays at `urls` send, each relay asked on its
/// own: until all have answered, or [`GRACE`] after the first that sent a
/// release, or about twice `timeout`. A relay slower than that by more than
/// [`GRACE`] is not waited for, so "the highest version any relay has" is
/// of the relays that answered in time.
async fn fetch(urls: &[String], publisher: PublicKey, timeout: Duration) -> Vec<Event> {
    let client = Client::default();
    let mut added = Vec::new();
    for url in urls {
        match client.add_relay(url.as_str()).await {
            Ok(_) => added.push(url.to_string()),
            Err(e) => tracing::debug!(error = %e, "relay not asked for updates"),
        }
    }
    client.connect().await;
    let mut asked = tokio::task::JoinSet::new();
    for url in added {
        asked.spawn(from_relay(client.clone(), url, publisher, timeout));
    }
    let mut events: Vec<Event> = Vec::new();
    let mut held: HashSet<EventId> = HashSet::new();
    let mut deadline = tokio::time::Instant::now() + 2 * timeout + GRACE;
    while let Ok(Some(answer)) = tokio::time::timeout_at(deadline, asked.join_next()).await {
        let Ok(sent) = answer else { continue };
        if sent
            .iter()
            .any(|event| release_of(event, &publisher).is_some())
        {
            deadline = deadline.min(tokio::time::Instant::now() + GRACE);
        }
        // Each relay's own [`MAX_EVENTS`], an event several relays sent once.
        events.extend(sent.into_iter().filter(|event| held.insert(event.id)));
    }
    asked.abort_all();
    client.shutdown().await;
    events
}

/// What the relay at `url` sends: this app's releases and assets by
/// `publisher`, both asked for at once, then any asset a release names
/// that was not among them (a relay sends only the newest [`MAX_ASSETS`]),
/// by id.
async fn from_relay(
    client: Client,
    url: String,
    publisher: PublicKey,
    timeout: Duration,
) -> Vec<Event> {
    let app = |kind: u16, limit: usize| {
        Filter::new()
            .kind(Kind::from(kind))
            .author(publisher)
            .custom_tag(SingleLetterTag::lowercase(Alphabet::I), APP_ID)
            .limit(limit)
    };
    let (mut events, assets) = tokio::join!(
        read(
            &client,
            &url,
            app(KIND_RELEASE, MAX_RELEASES),
            &publisher,
            timeout
        ),
        read(
            &client,
            &url,
            app(KIND_ASSET, MAX_ASSETS),
            &publisher,
            timeout
        ),
    );
    events.extend(assets);
    let held: HashSet<EventId> = events.iter().map(|e| e.id).collect();
    let mut missing: Vec<EventId> = events
        .iter()
        .filter_map(|event| release_of(event, &publisher))
        .flat_map(|release| release.assets)
        .filter(|id| !held.contains(id))
        .collect();
    missing.sort();
    missing.dedup();
    if !missing.is_empty() && events.len() < MAX_EVENTS {
        let by_id = Filter::new()
            .kind(Kind::from(KIND_ASSET))
            .author(publisher)
            .ids(missing);
        events.extend(read(&client, &url, by_id, &publisher, timeout).await);
    }
    let mut held: HashSet<EventId> = HashSet::new();
    events.retain(|event| held.insert(event.id));
    events.truncate(MAX_EVENTS);
    events
}

/// Whether `event` could be one of this app's release events: a release or
/// an asset by `publisher` whose signature holds. A relay is not trusted to
/// send only what was asked for (the pool does not hold its answer to the
/// filter), and what is not one of these takes no room.
fn wanted(event: &Event, publisher: &PublicKey) -> bool {
    event.pubkey == *publisher
        && (event.kind == Kind::from(KIND_RELEASE) || event.kind == Kind::from(KIND_ASSET))
        && event.verify().is_ok()
}

/// What the relay at `url` sends for `filter` that is [`wanted`], until it
/// has sent all it holds or `timeout`: at most [`MAX_EVENTS`] kept, of at
/// most [`MAX_LOOKED`] looked at.
async fn read(
    client: &Client,
    url: &str,
    filter: Filter,
    publisher: &PublicKey,
    timeout: Duration,
) -> Vec<Event> {
    let mut events = Vec::new();
    match client.stream_events_from([url], filter, timeout).await {
        Ok(mut stream) => {
            let mut looked = 0;
            while let Some(event) = stream.next().await {
                looked += 1;
                if wanted(&event, publisher) {
                    events.push(event);
                }
                if events.len() >= MAX_EVENTS || looked >= MAX_LOOKED {
                    break;
                }
            }
        }
        Err(e) => tracing::debug!(error = %e, relay = url, "no release events fetched"),
    }
    events
}

/// The newest release for a phone of `abi` running an app signed with the
/// certificate whose SHA-256 is `cert`, from [`RELAYS`] and the relays at
/// `mesh_relays` (loopback URLs of relays on the mesh, which the caller
/// keeps listening while this runs; none without a running node): `{"found": true,
/// ...}` with the fields of [`Found`], `{"found": false}`, or `{"error":
/// "..."}`. Whether it is newer than what runs is the caller's to decide.
/// Blocking, up to about twice `timeout`, usually [`GRACE`] after the
/// first relay that answered; call off the UI thread.
pub fn check_json(abi: &str, cert: &str, timeout: Duration, mesh_relays: &[String]) -> String {
    let error = |message: String| serde_json::json!({ "error": message }).to_string();
    if abi.is_empty()
        || !abi
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return error(format!("not an ABI: {abi:?}"));
    }
    if !is_sha256(cert) {
        return error("not a certificate SHA-256".into());
    }
    let publisher = match PublicKey::from_hex(PUBLISHER) {
        Ok(key) => key,
        Err(e) => return error(format!("publisher key: {e}")),
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return error(format!("runtime: {e}")),
    };
    let mut urls: Vec<String> = RELAYS.iter().map(|url| url.to_string()).collect();
    urls.extend(mesh_relays.iter().cloned());
    let events = rt.block_on(fetch(&urls, publisher, timeout));
    let found = select(&events, &publisher, abi, cert);
    tracing::info!(
        mesh_relays = mesh_relays.len(),
        events = events.len(),
        version = found.as_ref().map(|f| f.version.as_str()).unwrap_or("-"),
        "checked for updates on Nostr"
    );
    match found {
        Some(found) => {
            let mut json = serde_json::to_value(&found).unwrap_or_default();
            json["found"] = true.into();
            json.to_string()
        }
        None => serde_json::json!({ "found": false }).to_string(),
    }
}

/// How many mirrors a phone asks at most: Settings keeps no more.
pub const MAX_MIRRORS: usize = 8;

/// The slowest a mirror may send on average, in bytes a second: what sets
/// how long a download from it may take in all ([`mirror_cap`]). A
/// Bluetooth link or a long mesh path is slow, and a cut-off download is
/// begun again from nothing, so this is set low; a mirror that sends
/// nothing at all is given up much sooner, by the caller's `stall`.
const MIRROR_MIN_RATE: u64 = 4 * 1024;

/// How long a download of `size` bytes from a mirror may take in all: at
/// [`MIRROR_MIN_RATE`], and never less than ten minutes (62 MB: 4 h 12 min).
fn mirror_cap(size: u64) -> Duration {
    Duration::from_secs((size / MIRROR_MIN_RATE).max(600))
}

/// A mirror on the mesh: `http://<npub>.fips[:port][/path]`, which serves a
/// file at `<path>/<its SHA-256 in hex>` — Blossom's `GET /<sha256>`
/// (BUD-01), or any web server over a directory of files named by their
/// hash (`mirror/update-mirror.sh` keeps one). Its npub, port and path
/// (empty, or beginning with `/` and not ending with one). No `https`: the
/// mesh is already encrypted and authenticated to the npub, and the file is
/// held to its hash anyway.
pub fn parse_mirror(url: &str) -> Option<(pubdom_core::Npub, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].trim_end_matches('/').to_string()),
        None => (rest, String::new()),
    };
    if !path
        .bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#'))
    {
        return None;
    }
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok().filter(|p| *p != 0)?),
        None => (hostport, 80),
    };
    let npub = host.to_ascii_lowercase().strip_suffix(".fips")?.to_string();
    Some((pubdom_core::Npub::parse(&npub).ok()?, port, path))
}

/// A writer that hashes what goes through it.
struct Hashing<W> {
    engine: sha256::HashEngine,
    out: W,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.out.write(buf)?;
        self.engine.input(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Whether what a mirror sent, `got` with the SHA-256 `hash`, is the file
/// of `size` bytes whose SHA-256 is `sha256`.
fn verdict(
    got: &crate::meshhttp::Downloaded,
    hash: &str,
    size: u64,
    sha256: &str,
) -> Result<(), FetchError> {
    match got.status {
        200 if got.bytes != size => Err(FetchError::other(format!(
            "the mirror sent {} bytes, not {size}",
            got.bytes
        ))),
        200 if hash != sha256 => Err(FetchError::other(
            "the mirror sent another file (its hash differs)",
        )),
        200 => Ok(()),
        404 => Err(FetchError::other("the mirror does not hold this file")),
        status => Err(FetchError::other(format!("the mirror answered {status}"))),
    }
}

/// Where a download from a mirror is written until it holds.
fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// The file of `size` bytes whose SHA-256 is `sha256`, from the mirror at
/// `mirror` over the mesh, into `dest`. It is written beside it first
/// (`<dest>.part`) and moved there only once it is that long and has that
/// hash, so nothing else ever lies at `dest`; a mirror cannot send more.
/// `stall`: how long the mirror may send nothing before it is given up; in
/// all it has [`mirror_cap`]. The mirror learns that this node fetches that
/// file. Blocking.
pub fn from_mirror(
    link: &MeshLink,
    mirror: &str,
    sha256: &str,
    size: u64,
    dest: &Path,
    stall: Duration,
) -> Result<(), FetchError> {
    let (npub, port, path) = parse_mirror(mirror)
        .ok_or_else(|| FetchError::other(format!("not a mirror on the mesh: {mirror}")))?;
    if !is_sha256(sha256) {
        return Err(FetchError::other("not a SHA-256"));
    }
    let sha256 = sha256.to_ascii_lowercase();
    if size == 0 || size > MAX_APK_BYTES {
        return Err(FetchError::other(format!("no APK is {size} bytes")));
    }
    let part = part_of(dest);
    let file = std::fs::File::create(&part)
        .map_err(|e| FetchError::other(format!("{}: {e}", part.display())))?;
    let mut out = Hashing {
        engine: sha256::Hash::engine(),
        out: std::io::BufWriter::with_capacity(256 * 1024, file),
    };
    let got = crate::meshhttp::download(
        link,
        &npub.to_string(),
        (npub.fips_address(), port),
        &format!("{path}/{sha256}"),
        &[("Accept".into(), "*/*".into())],
        &mut out,
        size,
        Patience {
            cap: Instant::now() + mirror_cap(size),
            stall: Some(stall),
        },
    );
    let hash = sha256::Hash::from_engine(out.engine.clone()).to_string();
    drop(out);
    let held = got.and_then(|got| verdict(&got, &hash, size, &sha256));
    let held = held.and_then(|()| {
        std::fs::rename(&part, dest)
            .map_err(|e| FetchError::other(format!("{}: {e}", dest.display())))
    });
    if held.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The certificate every release so far is signed with.
    const RELEASE_CERT: &str = "aa905e32bd0058874d252990abba26c78ddd8fca018195ebd1cd232a99a7a8e1";

    /// 0.16.0 as `zsp` published it: the release, and its one asset.
    fn vector() -> (Event, Event) {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("update_vectors.json")).unwrap();
        let event = |name: &str| Event::from_json(v[name].to_string()).unwrap();
        (event("release"), event("asset"))
    }

    fn publisher() -> PublicKey {
        PublicKey::from_hex(PUBLISHER).unwrap()
    }

    fn signed(keys: &Keys, kind: u16, content: &str, tags: Vec<Vec<String>>) -> Event {
        EventBuilder::new(Kind::from(kind), content)
            .tags(tags.into_iter().map(|tag| Tag::parse(tag).unwrap()))
            .sign_with_keys(keys)
            .unwrap()
    }

    fn tag(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// An asset as `zsp` makes one, of `version` / `code`, for `abis`,
    /// with a hash made of `fill`.
    fn asset(keys: &Keys, version: &str, code: u64, abis: &[&str], fill: char) -> Event {
        let x: String = std::iter::repeat_n(fill, 64).collect();
        let mut tags = vec![
            tag(&["i", APP_ID]),
            tag(&["x", &x]),
            tag(&["version", version]),
            tag(&["url", &format!("https://example.org/{x}")]),
            tag(&["m", APK_MIME]),
            tag(&["size", "1000"]),
            tag(&["version_code", &code.to_string()]),
            tag(&["apk_certificate_hash", RELEASE_CERT]),
        ];
        for abi in abis {
            tags.push(tag(&["f", &format!("android-{abi}")]));
        }
        signed(keys, KIND_ASSET, "", tags)
    }

    fn release(keys: &Keys, version: &str, assets: &[&Event]) -> Event {
        let mut tags = vec![
            tag(&["i", APP_ID]),
            tag(&["version", version]),
            tag(&["d", &format!("{APP_ID}@{version}")]),
            tag(&["c", "main"]),
        ];
        for asset in assets {
            tags.push(tag(&["e", &asset.id.to_hex()]));
        }
        signed(keys, KIND_RELEASE, &format!("notes of {version}"), tags)
    }

    const ALL: [&str; 3] = ["arm64-v8a", "armeabi-v7a", "x86_64"];

    #[test]
    fn the_publisher_is_zapstores() {
        let yaml = include_str!("../../zapstore.yaml");
        let npub = yaml
            .lines()
            .find_map(|line| line.strip_prefix("pubkey:"))
            .map(str::trim)
            .expect("zapstore.yaml has a pubkey");
        assert_eq!(PublicKey::from_bech32(npub).unwrap(), publisher());
    }

    /// The app's Share app names a release by this certificate, and the
    /// README gives it for checking an install: one key, said three times.
    #[test]
    fn the_app_and_the_readme_name_the_release_cert() {
        let app = include_str!("../../android/app/src/main/java/org/fips/android/ShareApp.kt");
        let readme = include_str!("../../README.md");
        assert!(app.contains(&format!("\"{RELEASE_CERT}\"")), "ShareApp.RELEASE_CERT");
        assert!(readme.contains(RELEASE_CERT), "README.md");
    }

    /// The publisher's mirror on the mesh: every phone lists it by default
    /// (`ConfigStore.DEFAULT_UPDATE_MIRRORS`), RELEASING.md step 7 copies each
    /// release into it, and mirror/README.md names it. Moved in one place
    /// only, releases would go where no phone asks.
    #[test]
    fn the_default_mirror_is_the_one_releases_are_copied_to() {
        const MIRROR: &str =
            "http://npub1tqyv8849h645keyctnvx39jdqpdtal4w8gleph2s8q34efw3ft6sndtf7r.fips:3000";
        let app = include_str!("../../android/app/src/main/java/org/fips/android/ConfigStore.kt");
        let releasing = include_str!("../../RELEASING.md");
        let readme = include_str!("../../mirror/README.md");
        assert!(app.contains(&format!("listOf(\"{MIRROR}\")")), "ConfigStore.DEFAULT_UPDATE_MIRRORS");
        assert!(releasing.contains(&format!("B={MIRROR}\n")), "RELEASING.md, step 7");
        assert!(readme.contains(MIRROR), "mirror/README.md");
        assert!(parse_mirror(MIRROR).is_some(), "the shim takes it");
    }

    #[test]
    fn reads_the_release_zsp_published() {
        let (release, asset) = vector();
        let found = select(&[release, asset], &publisher(), "arm64-v8a", RELEASE_CERT).unwrap();
        assert_eq!(found.version, "0.16.0");
        assert_eq!(found.version_code, 42);
        assert_eq!(
            found.sha256,
            "f9b4369a327eab967787a326bcea112f7b88bdea2c2c01f72bdc70b7a95cc2eb"
        );
        assert_eq!(found.size, 61888333);
        assert_eq!(
            found.urls,
            [
                "https://github.com/fr34aky/fips2go/releases/download/v0.16.0/fips-android-v0.16.0-universal.apk",
                "https://cdn.zapstore.dev/f9b4369a327eab967787a326bcea112f7b88bdea2c2c01f72bdc70b7a95cc2eb",
            ]
        );
        assert!(found.universal);
        assert!(found.notes.starts_with("Exit nodes on the same Wi-Fi"));
    }

    #[test]
    fn offers_nothing_signed_with_another_certificate() {
        let (release, asset) = vector();
        let debug = "0".repeat(64);
        assert_eq!(
            select(&[release, asset], &publisher(), "arm64-v8a", &debug),
            None
        );
        let (release, asset) = vector();
        let upper = RELEASE_CERT.to_ascii_uppercase();
        assert!(select(&[release, asset], &publisher(), "arm64-v8a", &upper).is_some());
    }

    #[test]
    fn offers_nothing_for_another_platform() {
        let (release, asset) = vector();
        assert_eq!(
            select(&[release, asset], &publisher(), "riscv64", RELEASE_CERT),
            None
        );
    }

    #[test]
    fn reads_nothing_that_does_not_verify() {
        let (release, asset) = vector();
        let mut forged: serde_json::Value = serde_json::from_str(&asset.as_json()).unwrap();
        forged["tags"][1][1] = "0".repeat(64).into();
        let forged = Event::from_json(forged.to_string()).unwrap();
        assert_eq!(
            select(&[release, forged], &publisher(), "arm64-v8a", RELEASE_CERT),
            None
        );
    }

    #[test]
    fn reads_nothing_by_another_key() {
        let keys = Keys::generate();
        let a = asset(&keys, "1.0.0", 99, &["arm64-v8a"], 'a');
        let r = release(&keys, "1.0.0", &[&a]);
        assert_eq!(
            select(
                &[r.clone(), a.clone()],
                &publisher(),
                "arm64-v8a",
                RELEASE_CERT
            ),
            None
        );
        // The same events, read as that key's: found.
        assert!(select(&[r, a], &keys.public_key(), "arm64-v8a", RELEASE_CERT).is_some());
    }

    #[test]
    fn the_per_abi_apk_before_the_universal_one() {
        let keys = Keys::generate();
        let universal = asset(&keys, "1.0.0", 50, &ALL, 'e');
        let arm64 = asset(&keys, "1.0.0", 50, &["arm64-v8a"], 'a');
        let x86 = asset(&keys, "1.0.0", 50, &["x86_64"], 'b');
        let r = release(&keys, "1.0.0", &[&universal, &arm64, &x86]);
        let events = [r, universal, arm64, x86];
        let found = select(&events, &keys.public_key(), "arm64-v8a", RELEASE_CERT).unwrap();
        assert_eq!(found.sha256, "a".repeat(64));
        assert!(!found.universal);
        let found = select(&events, &keys.public_key(), "armeabi-v7a", RELEASE_CERT).unwrap();
        assert_eq!(found.sha256, "e".repeat(64));
        assert!(found.universal);
    }

    #[test]
    fn the_highest_version_code_whatever_the_order() {
        let keys = Keys::generate();
        let old = asset(&keys, "1.0.0", 50, &["arm64-v8a"], 'a');
        let new = asset(&keys, "1.1.0", 51, &ALL, 'b');
        let r_old = release(&keys, "1.0.0", &[&old]);
        let r_new = release(&keys, "1.1.0", &[&new]);
        // The old release signed after the new one, as a republish would.
        let events = [r_new, new, r_old, old];
        let found = select(&events, &keys.public_key(), "arm64-v8a", RELEASE_CERT).unwrap();
        assert_eq!((found.version.as_str(), found.version_code), ("1.1.0", 51));
        assert_eq!(found.notes, "notes of 1.1.0");
    }

    #[test]
    fn an_asset_counts_only_where_its_release_names_it() {
        let keys = Keys::generate();
        let named = asset(&keys, "1.0.0", 50, &["arm64-v8a"], 'a');
        let unnamed = asset(&keys, "1.0.0", 60, &["arm64-v8a"], 'b');
        let other_version = asset(&keys, "2.0.0", 70, &["arm64-v8a"], 'c');
        let r = release(&keys, "1.0.0", &[&named, &other_version]);
        let events = [r, named, unnamed, other_version];
        let found = select(&events, &keys.public_key(), "arm64-v8a", RELEASE_CERT).unwrap();
        assert_eq!(found.version_code, 50);
    }

    #[test]
    fn refuses_what_does_not_hold() {
        let keys = Keys::generate();
        let good = |extra: &[(&str, &str)], drop: &str| {
            let mut tags: Vec<Vec<String>> = vec![
                tag(&["i", APP_ID]),
                tag(&["x", &"d".repeat(64)]),
                tag(&["version", "1.0.0"]),
                tag(&["url", "https://example.org/a.apk"]),
                tag(&["m", APK_MIME]),
                tag(&["size", "1000"]),
                tag(&["version_code", "50"]),
                tag(&["apk_certificate_hash", RELEASE_CERT]),
                tag(&["f", "android-arm64-v8a"]),
            ];
            tags.retain(|t| t[0] != drop);
            for (name, value) in extra {
                tags.retain(|t| t[0] != *name);
                tags.push(tag(&[name, value]));
            }
            signed(&keys, KIND_ASSET, "", tags)
        };
        let found = |a: Event| {
            let r = release(&keys, "1.0.0", &[&a]);
            select(&[r, a], &keys.public_key(), "arm64-v8a", RELEASE_CERT)
        };
        assert!(found(good(&[], "")).is_some());
        assert!(found(good(&[("url", "http://example.org/a.apk")], "")).is_none());
        assert!(found(good(&[("x", "not hex")], "")).is_none());
        assert!(found(good(&[("size", "0")], "")).is_none());
        assert!(found(good(&[("size", "999999999999")], "")).is_none());
        assert!(found(good(&[("m", "text/html")], "")).is_none());
        assert!(found(good(&[("i", "org.example.other")], "")).is_none());
        assert!(found(good(&[], "version_code")).is_none());
        assert!(found(good(&[], "apk_certificate_hash")).is_none());
        assert!(found(good(&[], "url")).is_none());

        let a = good(&[], "");
        let mut beta = release(&keys, "1.0.0", &[&a]);
        let tags: Vec<Vec<String>> = beta
            .tags
            .iter()
            .map(|t| t.as_slice().to_vec())
            .map(|t| if t[0] == "c" { tag(&["c", "beta"]) } else { t })
            .collect();
        beta = signed(&keys, KIND_RELEASE, "", tags);
        assert!(
            select(
                &[beta, a.clone()],
                &keys.public_key(),
                "arm64-v8a",
                RELEASE_CERT
            )
            .is_none()
        );

        let wrong_d = signed(
            &keys,
            KIND_RELEASE,
            "",
            vec![
                tag(&["i", APP_ID]),
                tag(&["version", "1.0.0"]),
                tag(&["d", &format!("{APP_ID}@9.9.9")]),
                tag(&["e", &a.id.to_hex()]),
            ],
        );
        assert!(select(&[wrong_d, a], &keys.public_key(), "arm64-v8a", RELEASE_CERT).is_none());
    }

    #[test]
    fn a_relay_answer_keeps_only_the_publishers_release_events() {
        let keys = Keys::generate();
        let publisher = keys.public_key();
        let a = asset(&keys, "1.0.0", 50, &["arm64-v8a"], 'a');
        let r = release(&keys, "1.0.0", &[&a]);
        assert!(wanted(&a, &publisher) && wanted(&r, &publisher));
        // Another key's, another kind, a signature that does not hold.
        let other = asset(&Keys::generate(), "1.0.0", 50, &["arm64-v8a"], 'a');
        let note = signed(&keys, 1, "hello", vec![]);
        let mut forged: serde_json::Value = serde_json::from_str(&a.as_json()).unwrap();
        forged["content"] = "changed".into();
        let forged = Event::from_json(forged.to_string()).unwrap();
        assert!(!wanted(&other, &publisher));
        assert!(!wanted(&note, &publisher));
        assert!(!wanted(&forged, &publisher));
    }

    #[test]
    fn check_json_refuses_odd_arguments() {
        let json: serde_json::Value = serde_json::from_str(&check_json(
            "arm64/../x",
            RELEASE_CERT,
            Duration::from_secs(1),
            &[],
        ))
        .unwrap();
        assert!(json["error"].is_string());
        let json: serde_json::Value =
            serde_json::from_str(&check_json("arm64-v8a", "abc", Duration::from_secs(1), &[])).unwrap();
        assert!(json["error"].is_string());
    }

    /// The live relays: `cargo test update::tests::finds_a_release_on_the_relays
    /// -- --ignored --nocapture`. Needs the internet.
    #[test]
    #[ignore]
    fn finds_a_release_on_the_relays() {
        let json = check_json("arm64-v8a", RELEASE_CERT, Duration::from_secs(10), &[]);
        println!("{json}");
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(json["found"], true);
        assert!(json["version_code"].as_u64().unwrap() >= 42);
    }

    /// A mirror is an npub's node over plain HTTP, on a port and under a
    /// path of its own; nothing else is one.
    #[test]
    fn a_mirror_is_an_npub_over_http() {
        let npub = "npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w";
        let read = |url: &str| parse_mirror(url).map(|(n, port, path)| (n.to_string(), port, path));
        assert_eq!(read(&format!("http://{npub}.fips")), Some((npub.into(), 80, String::new())));
        assert_eq!(
            read(&format!("http://{}.FIPS:8080/apk/", npub.to_uppercase())),
            Some((npub.into(), 8080, "/apk".into()))
        );
        for odd in [
            format!("https://{npub}.fips"),
            format!("ws://{npub}.fips"),
            format!("http://{npub}"),
            format!("http://{npub}.fips:0"),
            format!("http://{npub}.fips:x"),
            format!("http://{npub}.fips/a b"),
            format!("http://{npub}.fips/a?b"),
            "http://npub1nothing.fips".into(),
            "http://example.org".into(),
        ] {
            assert_eq!(read(&odd), None, "{odd}");
        }
    }

    /// The writer's hash is the file's (a known vector), and a mirror's
    /// answer holds only as that file, whole.
    #[test]
    fn a_mirrors_file_holds_only_as_the_file_named() {
        let mut out = Hashing {
            engine: sha256::Hash::engine(),
            out: Vec::new(),
        };
        out.write_all(b"ab").unwrap();
        out.write_all(b"c").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256::Hash::from_engine(out.engine.clone()).to_string(), abc);
        assert_eq!(out.out, b"abc");

        let got = |status, bytes| crate::meshhttp::Downloaded { status, bytes };
        assert!(verdict(&got(200, 3), abc, 3, abc).is_ok());
        let refused = |status, bytes, hash: &str| verdict(&got(status, bytes), hash, 3, abc).unwrap_err().message;
        assert!(refused(200, 2, abc).contains("2 bytes, not 3"));
        assert!(refused(200, 3, &"e".repeat(64)).contains("another file"));
        assert!(refused(404, 0, "").contains("does not hold"));
        assert!(refused(503, 0, "").contains("503"));

        assert_eq!(part_of(Path::new("/c/u/v1.apk")), PathBuf::from("/c/u/v1.apk.part"));
        // A slow path is given hours for a universal APK, not a cut-off.
        assert!(mirror_cap(61_888_333) > Duration::from_secs(4 * 3600));
        assert_eq!(mirror_cap(1), Duration::from_secs(600));
    }
}
