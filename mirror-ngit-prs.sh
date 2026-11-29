#!/usr/bin/env bash
# Mirror the open pull requests of the Nostr (ngit) repository into a GitHub
# FORK, one branch per PR, so GitHub's workflows can run on them.
#
#   ./mirror-ngit-prs.sh <fork>            # git remote name, URL or path of the fork
#   ./mirror-ngit-prs.sh -n <fork>         # dry run: show what would be pushed
#   ./mirror-ngit-prs.sh --prune <fork>    # also delete mirror branches whose
#                                          #   PR is no longer open
#   FIPS2GO_PR_FORK=<fork> ./mirror-ngit-prs.sh
#
# ngit's git helper, with nostr.auto-pr-branches on, offers every open or
# draft PR as a branch pr/<name>(<8 hex of the event id>) at the tip of its
# latest revision. The script turns that on in a throwaway repository only
# (your clone's config is not touched), fetches the PRs there, and pushes
# each to the fork as
#
#   ngit/<name>-<8 hex of the event id>
#
# (force-updated when the contributor pushes a new revision), and keeps it
# locally as refs/ngit/<same>, which is not a branch, for
# `git diff main...refs/ngit/…`. A dry run fetches the base branch but
# pushes nothing and writes no refs/ngit/.
#
# It pushes to a fork and never to fr34aky/fips2go, on purpose. A branch in
# the main repository runs as a same-repo PR, with a write-scoped
# GITHUB_TOKEN and the repository's environments; from a fork it gets a
# read-only token and neither. The script refuses a target that is, or
# resolves to (GitHub renames, url.insteadOf, a nostr:// remote, which also
# pushes to GitHub), the main repository or origin.
#
# It does not open the GitHub PR. The workflows run as they are ON THE PR
# BRANCH, and a PR a maintainer opens is not held for the approval outside
# contributors need, so read what the branch does to .github/ first (the
# script says when a PR touches it), then:
#
#   gh pr create --repo fr34aky/fips2go --head <fork owner>:<branch> \
#     --title "<subject> (ngit <id>)" --body "Mirrored from ngit; review happens there."
#
# --prune deletes only fork branches ngit/<…>-<8 hex> whose id is not an open
# or draft PR; a PR skipped on this run keeps its branch. When Nostr answers
# with no open PR at all, it deletes nothing and says so.
#
# Nothing flows back: CI results and GitHub comments are not posted to ngit.
#
# Settings: FIPS2GO_PR_FORK, FIPS2GO_NOSTR_REPO, FIPS2GO_PR_BASE (default origin/main).
# Needs ngit and git-remote-nostr (`cargo install ngit --locked`, see
# RELEASING.md) and jq; gh, when present, resolves GitHub renames. No Nostr key:
# listing PRs is a read.
set -euo pipefail

NOSTR_REPO=${FIPS2GO_NOSTR_REPO:-nostr://npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w/relay.ngit.dev/fips2go}
UPSTREAM=github.com/fr34aky/fips2go
ALIASES="github.com/fr34aky/fips-android"
BASE=${FIPS2GO_PR_BASE:-origin/main}

dry=0 prune=0 fork=${FIPS2GO_PR_FORK:-} given=""
for arg in "$@"; do
  case $arg in
    -n | --dry-run) dry=1 ;;
    --prune) prune=1 ;;
    -h | --help) sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; exit 0 ;;
    -*) echo "unknown option: $arg" >&2; exit 2 ;;
    *)
      [ -z "$given" ] || { echo "one fork only (got $given and $arg)" >&2; exit 2; }
      given=$arg fork=$arg
      ;;
  esac
done
[ -n "$fork" ] || { echo "usage: $0 [-n] [--prune] <fork remote, URL or path>" >&2; exit 2; }
# A path is taken from where the script was run, before the cd below.
if [[ $fork != *://* && $fork != *:* && -e $fork ]]; then fork=$(cd "$fork" && pwd); fi
cd "$(dirname "$0")"

die() { echo "mirror-ngit-prs: $*" >&2; exit 1; }
[ -d "$HOME/.cargo/bin" ] && PATH=$PATH:$HOME/.cargo/bin
command -v ngit > /dev/null || die "ngit not found (cargo install ngit --locked)"
command -v git-remote-nostr > /dev/null || die "git-remote-nostr not found (cargo install ngit --locked)"
command -v jq > /dev/null || die "jq not found"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git init -q --bare "$tmp/pr.git"

# host/owner/repo of a URL, lower case, without user, port, www. or .git:
# https://, ssh:// and scp-like git@host:owner/repo all give the same, and a
# GitHub repository that was renamed gives its current name (with gh).
slug() {
  local url=$1 rest host path full
  url=${url%/} url=${url%.git}
  if [[ $url == *://* ]]; then
    rest=${url#*://} rest=${rest#*@}
    host=${rest%%/*} path=${rest#*/}
    host=${host%%:*}
  else
    rest=${url#*@}
    host=${rest%%:*} path=${rest#*:}
  fi
  host=${host#www.}
  [ "$host" != ssh.github.com ] || host=github.com
  path=${path#/}
  if [ "$host" = github.com ] && command -v gh > /dev/null &&
    full=$(gh api "repos/$path" --jq .full_name 2> /dev/null) && [ -n "$full" ]; then
    path=$full
  fi
  echo "$host/$path" | tr '[:upper:]' '[:lower:]'
}
# Every URL a target stands for, rewritten as git will (url.insteadOf): a
# remote's fetch and push URLs, or a URL or path through a temporary remote.
urls() {
  if git remote get-url "$1" > /dev/null 2>&1; then
    git remote get-url --all "$1"
    git remote get-url --push --all "$1"
  else
    git ls-remote --get-url "$1"
  fi
}
refused=$UPSTREAM
for a in $ALIASES; do refused+=$'\n'$a; done
if git remote get-url origin > /dev/null 2>&1; then
  while read -r u; do refused+=$'\n'$(slug "$u"); done < <(urls origin)
fi
while read -r u; do
  case $u in
    nostr:* | "$NOSTR_REPO") die "$fork is a Nostr remote, which also pushes to GitHub's fr34aky/fips2go; push PR branches to a fork (see the header)" ;;
  esac
  ! grep -qxF "$(slug "$u")" <<< "$refused" ||
    die "$fork points at $u, the main repository or origin; push PR branches to a fork (see the header)"
done < <(urls "$fork")

# The base the .github/ check compares against: fetched now, and required.
if [[ $BASE == */* ]] && git remote get-url "${BASE%%/*}" > /dev/null 2>&1; then
  git fetch -q "${BASE%%/*}" "${BASE#*/}" 2> /dev/null || echo "warning: could not fetch $BASE" >&2
fi
base=$(git rev-parse -q --verify "$BASE^{commit}") ||
  die "$BASE does not resolve, so .github/ changes cannot be checked (set FIPS2GO_PR_BASE)"

# Subjects of the open and draft PRs, by the 8 hex of their id. Branch and
# subject are the contributors' text: control characters become spaces
# before they are split or printed.
prs=$(ngit --repo "$NOSTR_REPO" pr list --status open,draft --json 2> "$tmp/ngit.err") ||
  { cat "$tmp/ngit.err" >&2; die "ngit pr list failed"; }
[ "$(jq -r 'type' <<< "$prs" 2> /dev/null)" = array ] || die "ngit pr list did not give a list of PRs"
lines=$(jq -r 'def clean: tostring | explode | map(if . < 32 or . == 127 then 32 else . end) | implode;
  .[] | "\(.branch | clean)\t\(.subject // "" | clean)"' <<< "$prs") ||
  die "ngit pr list gave PRs jq cannot read"
declare -A subject=() keep=()
while IFS=$'\t' read -r branch subj; do
  [[ $branch =~ \(([0-9a-f]{8})\)$ ]] || continue
  subject[${BASH_REMATCH[1]}]=$subj
  keep[${BASH_REMATCH[1]}]=1
done <<< "$lines"

# The PRs' tips, as ngit's helper works them out, fetched into the throwaway
# repository, which has nostr.auto-pr-branches on and borrows this clone's
# objects (for the base) without writing to it.
git -C "$tmp/pr.git" config nostr.auto-pr-branches true
echo "$(git rev-parse --path-format=absolute --git-common-dir)/objects" > "$tmp/pr.git/objects/info/alternates"
git -C "$tmp/pr.git" fetch -q "$NOSTR_REPO" '+refs/heads/pr/*:refs/pr/*' ||
  die "fetching the PR branches from $NOSTR_REPO failed"

while read -r ref; do
  [ -n "$ref" ] || continue
  branch=${ref#refs/}
  shown=$(tr -d '\000-\037\177' <<< "$branch")
  if ! [[ $branch =~ ^pr/(.+)\(([0-9a-f]{8})\)$ ]]; then
    echo "skip   $shown: not pr/<name>(<id>)" >&2
    continue
  fi
  short=${BASH_REMATCH[2]}
  keep[$short]=1
  # The name is the contributor's: keep only what is safe in a ref.
  name=$(tr -c 'A-Za-z0-9._-' '-' <<< "${BASH_REMATCH[1]}" |
    sed 's/\.\.*/./g; s/-*$//; s/^[-.]*//; s/\.lock$//; s/[.-]*$//' | cut -c1-60)
  target=ngit/${name:-pr}-$short
  if ! git check-ref-format "refs/heads/$target"; then
    echo "skip   $shown: no valid branch name for it" >&2
    continue
  fi

  sha=$(git -C "$tmp/pr.git" rev-parse "$ref^{commit}")
  note=""
  git -C "$tmp/pr.git" diff --quiet "$base...$sha" -- .github 2> /dev/null ||
    note="  ** changes .github/: read it before opening a PR **"
  if [ "$dry" = 1 ]; then
    echo "would  $target = ${sha:0:12}  ${subject[$short]:-}$note"
  else
    git fetch -q "$tmp/pr.git" "+$ref:refs/ngit/${target#ngit/}"
    git push -q --force "$fork" "$sha:refs/heads/$target"
    echo "pushed $target = ${sha:0:12}  ${subject[$short]:-}$note"
  fi
done < <(git -C "$tmp/pr.git" for-each-ref --format='%(refname)' refs/pr/)

if [ "$prune" = 1 ]; then
  branches=$(git ls-remote "$fork" 'refs/heads/ngit/*') || die "cannot list $fork"
  gone=()
  while read -r _ ref; do
    [ -n "${ref:-}" ] || continue
    b=${ref#refs/heads/}
    [[ $b =~ -([0-9a-f]{8})$ ]] || continue
    [ -z "${keep[${BASH_REMATCH[1]}]:-}" ] || continue
    gone+=("$b")
  done <<< "$branches"
  if [ "${#keep[@]}" = 0 ] && [ "${#gone[@]}" -gt 0 ]; then
    echo "not pruning: Nostr gave no open PR at all, which may be a relay that did not answer." >&2
    echo "If every PR really is closed: git push $fork --delete ${gone[*]}" >&2
  else
    for b in "${gone[@]}"; do
      if [ "$dry" = 1 ]; then
        echo "would  delete $b (its PR is no longer open)"
      else
        git push -q "$fork" ":refs/heads/$b"
        git update-ref -d "refs/ngit/${b#ngit/}" 2> /dev/null || true
        echo "pruned $b"
      fi
    done
  fi
fi
