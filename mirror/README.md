# A mirror of fips2go on the mesh

A phone without internet can still update fips2go when it is connected to
the mesh: it reads the release from a relay on the mesh, and downloads the
APK from a **mirror**, which is a fips node that keeps copies of the app.
This directory is how to run one.

A mirror needs no trust. The publisher signs each release on Nostr, and that
signed release names the APK by its SHA-256. The phone keeps a download only
if it has that hash, and Android installs it only if it is signed with the
key of the app already there. A mirror that sends anything else wastes the
phone's time, and nothing more.

## What a mirror is

A web server on the node's fips address that serves each file at
`/<its SHA-256 in hex>`. That is Blossom's `GET /<sha256>` (BUD-01), so a
Blossom server holding the APK is a mirror as it is. So is any web server
over a directory of files named by their hash, which `update-mirror.sh`
keeps.

On the phone: Settings → Power & updates → **Update mirrors on the mesh**,
one per line, `http://<npub>.fips[:port][/path]`. The phone asks a mirror
only when the places the release names (GitHub, Zapstore's CDN) cannot be
reached, and only while connected.

The publisher keeps one, a Blossom server on a public exit node, which gets
every release (RELEASING.md, step 7):

```
http://npub1tqyv8849h645keyctnvx39jdqpdtal4w8gleph2s8q34efw3ft6sndtf7r.fips:3000
```

The app lists it by default (`ConfigStore.DEFAULT_UPDATE_MIRRORS`), where it
can be removed and others added; mirrors are asked in the order listed.

## Running one

Needs `nak`, `jq`, `curl` and `sha256sum`.

```sh
./update-mirror.sh /srv/fips2go-mirror
```

This reads the newest releases from the relays the app asks, keeps their APKs
in the directory (the two newest; `--keep N` for another number), and
removes older ones. It downloads only files of the publisher's verified
events, and keeps a file only if it has the hash they name. Run it again from
a timer; a file already there is not downloaded again.

Serve the directory on the node's fips address. Any web server will do; for
example, with `fd…` being this node's address (`fipsctl show status`,
`ipv6_addr`):

```sh
python3 -m http.server 8090 --bind fd… --directory /srv/fips2go-mirror
```

The phones then name `http://<this node's npub>.fips:8090`.

A fips node drops whatever the mesh opens to it unless a rule says otherwise
(`/etc/fips/fips.nft`). Let the port in with a drop-in, then reload:

```sh
echo 'tcp dport 8090 accept comment "fips2go update mirror"' |
    sudo tee /etc/fips/fips.d/fips2go-mirror.nft
sudo nft -f /etc/fips/fips.nft
```

### From a timer

```ini
# /etc/systemd/system/fips2go-mirror.service
[Unit]
Description=Keep the fips2go update mirror current
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
User=fips2go-mirror
ExecStart=/usr/local/bin/update-mirror.sh /srv/fips2go-mirror

# /etc/systemd/system/fips2go-mirror.timer
[Unit]
Description=Keep the fips2go update mirror current

[Timer]
OnBootSec=5min
OnUnitActiveSec=6h
RandomizedDelaySec=30min

[Install]
WantedBy=timers.target
```

## The release on a relay on the mesh, too

A phone without internet also needs to learn that there is a release. It
asks the relays on the mesh named in its Settings (Connectivity: the relays
for finding exits and for public names). The publisher sends each release
there (RELEASING.md, step 7). A mirror can do it too: `--copy-to` sends the
signed events of the releases it keeps to the relays given, unchanged.

```sh
./update-mirror.sh --copy-to ws://<relay npub>.fips /srv/fips2go-mirror
```

## What a mirror learns

That this phone's npub downloads that release, and when. The relays on the
mesh learn that it checks for updates. Neither learns anything else of it.
