#!/usr/bin/env bash
set -Eeuo pipefail
umask 077

readonly REPOSITORY="666-ADHAM-999/Adham-AI"
readonly APT_URL="https://666-ADHAM-999.github.io/Adham-AI/apt"
readonly EXPECTED_BRANCH="main"
readonly TRUSTED_UPDATE_KEY_SHA256="e49463827250b507c05e326af825a386da6bc18ea4eccc4a165d7dc96e03550d"
readonly TRUSTED_APT_FINGERPRINT="7265BB14C2568E996CD57B2D6A022D3F14BD84DB"

usage() {
    cat >&2 <<'EOF'
Usage:
  scripts/release.sh VERSION --signing-key FILE --dry-run
  scripts/release.sh VERSION --signing-key FILE --publish --apt-repo DIR

VERSION must be a stable SemVer version matching Cargo.toml and Cargo.lock.
--publish creates the GitHub Release and prepares the gh-pages APT update.
It asks for confirmation before publishing and again before pushing gh-pages.
EOF
}

fail() {
    printf 'release: %s\n' "$*" >&2
    exit 1
}

confirm() {
    local answer
    printf '%s [y/N] ' "$1" >/dev/tty || fail "Could not prompt for confirmation."
    IFS= read -r answer </dev/tty || fail "Could not read confirmation."
    [[ "$answer" == "y" || "$answer" == "Y" ]]
}

verify_deb() {
    local package=$1
    local version=$2
    local package_name=$3
    local depends

    [[ -s "$package" ]] || fail "The Debian package is missing or empty."
    [[ "$(dpkg-deb --field "$package" Package)" == "adham-ai" ]] ||
        fail "The package control metadata has an unexpected package name."
    [[ "$(dpkg-deb --field "$package" Version)" == "$version" ]] ||
        fail "The package version does not match $version."
    [[ "$(dpkg-deb --field "$package" Architecture)" == "amd64" ]] ||
        fail "The package architecture is not amd64."
    [[ "$(basename -- "$package")" == "$package_name" ]] ||
        fail "The package filename is not $package_name."
    depends=$(dpkg-deb --field "$package" Depends | tr -d ' ')
    printf '%s\n' "$depends" | grep -Eq '(^|,)libc6\(>=2\.43\)(,|$)' ||
        fail "The package does not declare libc6 (>= 2.43)."
}

verify_apt_metadata() {
    local apt_root=$1
    local package=$2
    local version=$3
    local package_name=$4

    python3 - "$apt_root" "$package" "$version" "$package_name" <<'PY'
import gzip
import hashlib
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
package_path = pathlib.Path(sys.argv[2]) if sys.argv[2] else None
version = sys.argv[3]
package_name = sys.argv[4]
release_dir = root / "dists/resolute"
release = (release_dir / "Release").read_text(encoding="ascii")
packages_path = release_dir / "main/binary-amd64/Packages"
packages_gz_path = release_dir / "main/binary-amd64/Packages.gz"
packages = packages_path.read_bytes()
packages_gz = packages_gz_path.read_bytes()
release_fields = {}
for line in release.splitlines():
    if line == "SHA256:":
        break
    if ": " in line:
        key, value = line.split(": ", 1)
        release_fields[key] = value
if (
    release_fields.get("Suite") != "resolute"
    or release_fields.get("Codename") != "resolute"
    or release_fields.get("Architectures") != "amd64"
    or release_fields.get("Components") != "main"
):
    raise SystemExit("APT Release distribution metadata is inconsistent.")

for relative, data in (
    ("main/binary-amd64/Packages", packages),
    ("main/binary-amd64/Packages.gz", packages_gz),
):
    match = re.search(
        r"^ ([0-9a-f]{64})\s+(\d+)\s+" + re.escape(relative) + r"$",
        release,
        re.MULTILINE,
    )
    if not match or match.group(1) != hashlib.sha256(data).hexdigest():
        raise SystemExit(f"APT Release checksum mismatch for {relative}.")
    if int(match.group(2)) != len(data):
        raise SystemExit(f"APT Release size mismatch for {relative}.")

if gzip.decompress(packages_gz) != packages:
    raise SystemExit("APT Packages.gz does not match Packages.")

if package_path is None:
    raise SystemExit(0)

stanzas = []
for stanza in packages.decode("utf-8").strip().split("\n\n"):
    fields = {}
    for line in stanza.splitlines():
        if line.startswith(" ") and fields:
            fields[next(reversed(fields))] += "\n" + line[1:]
        elif ": " in line:
            key, value = line.split(": ", 1)
            fields[key] = value
    if fields.get("Package") == "adham-ai" and fields.get("Version") == version:
        stanzas.append(fields)

if len(stanzas) != 1:
    raise SystemExit("APT Packages must contain exactly one entry for the release.")
entry = stanzas[0]
expected_filename = f"pool/main/a/adham-ai/{package_name}"
if entry.get("Architecture") != "amd64" or entry.get("Filename") != expected_filename:
    raise SystemExit("APT package identity or filename is inconsistent.")
if not re.search(
    r"(^|,)libc6\(>=2\.43\)(,|$)",
    entry.get("Depends", "").replace(" ", ""),
):
    raise SystemExit("APT package metadata omits the libc6 (>= 2.43) dependency.")
if not package_path.is_file():
    raise SystemExit("The published APT package is missing.")
digest = hashlib.sha256()
with package_path.open("rb") as package_file:
    for chunk in iter(lambda: package_file.read(1024 * 1024), b""):
        digest.update(chunk)
digest = digest.hexdigest()
if entry.get("SHA256") != digest:
    raise SystemExit("APT package SHA-256 does not match its Packages entry.")
PY
}

verify_apt_signatures() {
    local apt_root=$1
    local keyring="$apt_root/apt-archive-keyring.gpg"
    local release_dir="$apt_root/dists/resolute"
    gpgv --keyring "$keyring" "$release_dir/InRelease" >/dev/null
    gpgv --keyring "$keyring" "$release_dir/Release.gpg" "$release_dir/Release" >/dev/null
}

verify_release_assets() {
    local directory=$1
    local package_name=$2
    local version=$3
    local trusted_key=$4
    local expected_names actual_names

    expected_names=$(printf '%s\n' SHA256SUMS SHA256SUMS.sig "$package_name" | LC_ALL=C sort)
    actual_names=$(find "$directory" -mindepth 1 -maxdepth 1 -type f -printf '%f\n' | LC_ALL=C sort)
    [[ "$actual_names" == "$expected_names" ]] ||
        fail "The release directory does not contain exactly the three required assets."
    [[ "$(wc -c < "$directory/SHA256SUMS.sig" | tr -d '[:space:]')" == "64" ]] ||
        fail "The Ed25519 signature must be exactly 64 bytes."

    python3 - "$directory/SHA256SUMS" "$package_name" <<'PY'
import pathlib
import re
import sys

lines = pathlib.Path(sys.argv[1]).read_text(encoding="ascii").splitlines()
if len(lines) != 1 or not re.fullmatch(r"[0-9a-f]{64}  " + re.escape(sys.argv[2]), lines[0]):
    raise SystemExit("SHA256SUMS must contain one entry with the exact package filename.")
PY
    openssl pkeyutl -verify -rawin -pubin -keyform DER \
        -inkey "$trusted_key" \
        -in "$directory/SHA256SUMS" \
        -sigfile "$directory/SHA256SUMS.sig" >/dev/null
    (cd "$directory" && sha256sum --check --strict SHA256SUMS)
    verify_deb "$directory/$package_name" "$version" "$package_name"
}

check_apt_checkout() {
    local apt_dir=$1
    local expected_key=$2
    local package_path=$3
    local package_name=$4
    local branch origin_url remote_sha archive_fingerprint recorded_fingerprint
    local key_home passphrase_file mode

    [[ -d "$apt_dir" ]] || fail "The APT checkout directory does not exist."
    apt_dir=$(cd -- "$apt_dir" && pwd -P)
    [[ "$(git -C "$apt_dir" rev-parse --show-toplevel)" == "$apt_dir" ]] ||
        fail "The APT path must be the root of a Git checkout."
    branch=$(git -C "$apt_dir" branch --show-current)
    [[ "$branch" == "gh-pages" ]] || fail "The APT checkout must be on gh-pages."
    origin_url=$(git -C "$apt_dir" remote get-url origin)
    case "$origin_url" in
        https://github.com/"$REPOSITORY".git|git@github.com:"$REPOSITORY".git|ssh://git@github.com/"$REPOSITORY".git) ;;
        *) fail "The APT checkout origin is not the expected GitHub repository." ;;
    esac
    [[ -z "$(git -C "$apt_dir" status --porcelain=v1 --untracked-files=all)" ]] ||
        fail "The gh-pages checkout must have a clean working tree."
    git -C "$apt_dir" var GIT_AUTHOR_IDENT >/dev/null
    git -C "$apt_dir" var GIT_COMMITTER_IDENT >/dev/null
    if ! remote_sha=$(git -C "$apt_dir" ls-remote origin refs/heads/gh-pages |
        awk 'NR == 1 { print $1 }'); then
        fail "Could not check origin/gh-pages."
    fi
    [[ -n "$remote_sha" && "$remote_sha" == "$(git -C "$apt_dir" rev-parse HEAD)" ]] ||
        fail "The gh-pages checkout must match origin/gh-pages before publishing."
    [[ -x "$apt_dir/scripts/publish-release.sh" ]] ||
        fail "The existing APT publish-release.sh script is unavailable."
    [[ -s "$apt_dir/apt-archive-keyring.gpg" && -s "$apt_dir/apt-archive-key-fingerprint.txt" ]] ||
        fail "The APT archive public key or fingerprint file is missing."

    python3 - "$expected_key" "$apt_dir/adham-ai-update-public-key.hex" <<'PY'
import pathlib
import sys

configured = pathlib.Path(sys.argv[1]).read_bytes()
published = bytes.fromhex(pathlib.Path(sys.argv[2]).read_text(encoding="ascii").strip())
if published != configured:
    raise SystemExit("The gh-pages application public key differs from the trusted build key.")
PY

    recorded_fingerprint=$(
        sed -n 's/^Fingerprint:[[:space:]]*//p' "$apt_dir/apt-archive-key-fingerprint.txt" |
            tr -d '[:space:]' | tr '[:lower:]' '[:upper:]'
    )
    archive_fingerprint=$(
        gpg --show-keys --with-colons --fingerprint "$apt_dir/apt-archive-keyring.gpg" |
            awk -F: '$1 == "fpr" { print toupper($10); exit }'
    )
    [[ "$recorded_fingerprint" == "$TRUSTED_APT_FINGERPRINT" &&
        "$archive_fingerprint" == "$TRUSTED_APT_FINGERPRINT" ]] ||
        fail "The APT archive keyring does not match its recorded public fingerprint."
    verify_apt_signatures "$apt_dir"
    verify_apt_metadata "$apt_dir" "" "" ""

    key_home=${ADHAM_AI_APT_GNUPGHOME:-"$HOME/.local/share/adham-ai-apt-signing/gnupg"}
    passphrase_file=${ADHAM_AI_APT_PASSPHRASE_FILE:-"$HOME/.config/adham-ai/apt-signing/key-passphrase"}
    [[ -d "$key_home" && -f "$passphrase_file" ]] ||
        fail "The local APT archive-signing prerequisites used by the existing script are unavailable."
    mode=$(stat -c '%a' "$key_home")
    [[ "$mode" == "700" ]] ||
        fail "The APT GnuPG home must have mode 700."
    mode=$(stat -c '%a' "$passphrase_file")
    [[ "$mode" == "600" ]] ||
        fail "The APT passphrase file must have mode 600."

    if [[ -e "$apt_dir/pool/main/a/adham-ai/$package_name" ]]; then
        cmp -s "$package_path" "$apt_dir/pool/main/a/adham-ai/$package_name" ||
            fail "The APT repository already contains this version with different bytes."
    fi
}

fetch_public_file() {
    local url=$1
    local output=$2
    local attempt
    for attempt in {1..12}; do
        if curl --fail --silent --show-error --location --connect-timeout 10 \
            --max-time 180 --output "$output" "$url" 2>/dev/null; then
            return 0
        fi
        sleep 5
    done
    return 1
}

if [[ "$#" -lt 3 ]]; then
    usage
    exit 2
fi

version=$1
shift
signing_key=
apt_repo=
mode=
while [[ "$#" -gt 0 ]]; do
    case "$1" in
        --signing-key)
            [[ "$#" -ge 2 && -z "$signing_key" ]] || { usage; exit 2; }
            signing_key=$2
            shift 2
            ;;
        --apt-repo)
            [[ "$#" -ge 2 && -z "$apt_repo" ]] || { usage; exit 2; }
            apt_repo=$2
            shift 2
            ;;
        --dry-run|--publish)
            [[ -z "$mode" ]] || { usage; exit 2; }
            mode=$1
            shift
            ;;
        *)
            usage
            exit 2
            ;;
    esac
done

[[ "$version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
    fail "VERSION must be a stable SemVer version without a prerelease or build suffix."
[[ -n "$signing_key" && -n "$mode" ]] || { usage; exit 2; }
[[ "$mode" != "--publish" || -n "$apt_repo" ]] ||
    fail "--apt-repo is required with --publish."
[[ "$mode" != "--dry-run" || -z "$apt_repo" ]] ||
    fail "Use --apt-repo only with --publish; dry-run does not modify an APT checkout."
[[ -t 0 && -t 1 ]] || fail "Signing and publishing require an interactive terminal."

for tool in cargo git gh dpkg-deb sha256sum openssl python3 stat id uname getconf \
    gpg gpgv dpkg-scanpackages gzip curl awk grep sed tr cmp find mktemp install realpath wc sleep; do
    command -v "$tool" >/dev/null 2>&1 || fail "Required tool is missing: $tool."
done
cargo deb --version >/dev/null
openssl_version=$(openssl version)
[[ "$openssl_version" =~ ^OpenSSL[[:space:]]3\. ]] ||
    fail "OpenSSL 3 is required for Ed25519 signing."

repo_root=$(git rev-parse --show-toplevel)
cd "$repo_root"
[[ "$(git branch --show-current)" == "$EXPECTED_BRANCH" ]] ||
    fail "The application checkout must be on $EXPECTED_BRANCH."
[[ -z "$(git status --porcelain=v1 --untracked-files=all)" ]] ||
    fail "The application checkout must have a clean working tree."
case "$(git remote get-url origin)" in
    https://github.com/"$REPOSITORY".git|git@github.com:"$REPOSITORY".git|ssh://git@github.com/"$REPOSITORY".git) ;;
    *) fail "The application checkout origin is not the expected GitHub repository." ;;
esac
if ! remote_main=$(git ls-remote origin "refs/heads/$EXPECTED_BRANCH" |
    awk 'NR == 1 { print $1 }'); then
    fail "Could not check origin/$EXPECTED_BRANCH."
fi
[[ -n "$remote_main" && "$remote_main" == "$(git rev-parse HEAD)" ]] ||
    fail "The application checkout must match origin/$EXPECTED_BRANCH."

[[ "$(uname -m)" == "x86_64" ]] || fail "Releases must be built for Ubuntu AMD64."
. /etc/os-release
[[ "$ID" == "ubuntu" && "$VERSION_ID" == "26.04" ]] ||
    fail "Releases must be built on Ubuntu 26.04 LTS."
glibc_version=$(getconf GNU_LIBC_VERSION | awk '{ print $2 }')
python3 - "$glibc_version" <<'PY'
import sys

parts = tuple(int(part) for part in sys.argv[1].split("."))
if parts < (2, 43):
    raise SystemExit("The build host must provide glibc 2.43 or later.")
PY

python3 - "$repo_root/Cargo.toml" "$repo_root/Cargo.lock" "$version" <<'PY'
import pathlib
import sys
import tomllib

manifest = tomllib.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
lock = tomllib.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
version = sys.argv[3]
if manifest.get("package", {}).get("name") != "iced-prototype":
    raise SystemExit("Cargo.toml does not describe the expected Rust crate.")
if manifest["package"].get("version") != version:
    raise SystemExit("Cargo.toml version does not match the requested release.")
packages = [
    package for package in lock.get("package", [])
    if package.get("name") == "iced-prototype"
]
if len(packages) != 1 or packages[0].get("version") != version:
    raise SystemExit("Cargo.lock version does not match the requested release.")
PY

tag="v$version"
final_dir="$repo_root/dist/$tag"
[[ ! -e "$final_dir" ]] || fail "The local release directory already exists: dist/$tag."
if git show-ref --quiet --verify "refs/tags/$tag"; then
    fail "The local Git tag $tag already exists."
fi
if ! remote_tags=$(git ls-remote --tags origin "refs/tags/$tag" "refs/tags/$tag^{}"); then
    fail "Could not check remote Git tags."
fi
[[ -z "$remote_tags" ]] || fail "The remote Git tag $tag already exists."

release_response=
if release_response=$(gh api --include "repos/$REPOSITORY/releases/tags/$tag" 2>/dev/null); then
    fail "The GitHub Release $tag already exists."
else
    gh_status=$?
    http_status=$(printf '%s\n' "$release_response" |
        sed -n '1s#^HTTP/[^ ]*[[:space:]]\([0-9][0-9][0-9]\).*#\1#p')
    [[ "$gh_status" -eq 1 && "$http_status" == "404" ]] ||
        fail "Could not reliably check whether GitHub Release $tag exists."
fi

[[ -f "$signing_key" && ! -L "$signing_key" ]] ||
    fail "The supplied signing-key file is unavailable or is not a regular file."
signing_key=$(realpath -- "$signing_key")
case "$signing_key" in
    "$repo_root"/*) fail "The private signing key must be outside the repository." ;;
esac
[[ "$(stat -c '%u' "$signing_key")" == "$(id -u)" ]] ||
    fail "The private signing-key file must be owned by the current user."
key_mode=$(stat -c '%a' "$signing_key")
key_mode_value=$((8#$key_mode))
[[ -s "$signing_key" ]] || fail "The private signing-key file is empty."
(( (key_mode_value & 077) == 0 && (key_mode_value & 0400) != 0 )) ||
    fail "The private signing-key file must not be accessible to group or other users."

tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/adham-ai-release.XXXXXXXX")
staging_dir=
cleanup() {
    if [[ -n "$staging_dir" && -d "$staging_dir" ]]; then
        rm -rf -- "$staging_dir"
    fi
    if [[ -n "${tmp_dir:-}" && -d "$tmp_dir" ]]; then
        rm -rf -- "$tmp_dir"
    fi
}
trap cleanup EXIT

python3 - "$repo_root/.cargo/config.toml" "$tmp_dir/trusted-public.raw" \
    "$tmp_dir/trusted-public.der" "$tmp_dir/public-fingerprint" <<'PY'
import hashlib
import pathlib
import re
import sys
import tomllib

config = tomllib.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
configured = config.get("env", {}).get("ADHAM_AI_UPDATE_PUBLIC_KEY")
if isinstance(configured, dict):
    configured = configured.get("value")
if not isinstance(configured, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", configured):
    raise SystemExit("The configured Ed25519 update public key is invalid.")
raw = bytes.fromhex(configured)
der = bytes.fromhex("302a300506032b6570032100") + raw
pathlib.Path(sys.argv[2]).write_bytes(raw)
pathlib.Path(sys.argv[3]).write_bytes(der)
pathlib.Path(sys.argv[4]).write_text(hashlib.sha256(raw).hexdigest(), encoding="ascii")
PY
public_fingerprint=$(<"$tmp_dir/public-fingerprint")
[[ "$public_fingerprint" == "$TRUSTED_UPDATE_KEY_SHA256" ]] ||
    fail "The configured Ed25519 public key fingerprint has changed."
printf 'Trusted Ed25519 public-key SHA-256 fingerprint: %s\n' \
    "$public_fingerprint"

if ! openssl pkey -in "$signing_key" -pubout -outform DER \
    -out "$tmp_dir/signing-public.der"; then
    fail "OpenSSL could not read the supplied signing key."
fi
cmp -s "$tmp_dir/signing-public.der" "$tmp_dir/trusted-public.der" ||
    fail "The supplied private key does not match the configured trusted public key."

package_name="adham-ai_${version}_amd64.deb"
printf 'Building Adham AI %s with locked dependencies...\n' "$version"
cargo build --release --locked
cargo deb --locked --no-build --output "$tmp_dir/$package_name"
verify_deb "$tmp_dir/$package_name" "$version" "$package_name"
if [[ "$mode" == "--publish" ]]; then
    check_apt_checkout "$apt_repo" "$tmp_dir/trusted-public.raw" \
        "$tmp_dir/$package_name" "$package_name"
fi

(cd "$tmp_dir" && sha256sum -- "$package_name" > SHA256SUMS)
openssl pkeyutl -sign -rawin -inkey "$signing_key" \
    -in "$tmp_dir/SHA256SUMS" -out "$tmp_dir/SHA256SUMS.sig"
[[ "$(wc -c < "$tmp_dir/SHA256SUMS.sig" | tr -d '[:space:]')" == "64" ]] ||
    fail "OpenSSL did not produce a 64-byte Ed25519 signature."
mkdir -p "$repo_root/dist"
staging_dir=$(mktemp -d "$repo_root/dist/.${tag}.XXXXXXXX")
install -m 0644 "$tmp_dir/$package_name" "$staging_dir/$package_name"
install -m 0644 "$tmp_dir/SHA256SUMS" "$staging_dir/SHA256SUMS"
install -m 0644 "$tmp_dir/SHA256SUMS.sig" "$staging_dir/SHA256SUMS.sig"
verify_release_assets "$staging_dir" "$package_name" "$version" "$tmp_dir/trusted-public.der"
mv -- "$staging_dir" "$final_dir"
staging_dir=
release_dir=$final_dir
printf 'Verified release assets are ready in dist/%s.\n' "$tag"

if [[ "$mode" == "--dry-run" ]]; then
    printf 'Dry run complete: no GitHub Release, tag, or APT repository was changed.\n'
    exit 0
fi

confirm "Publish GitHub Release $tag and prepare the local gh-pages APT update?" ||
    fail "Publishing was not confirmed."
gh release create "$tag" --repo "$REPOSITORY" --target "$EXPECTED_BRANCH" \
    --title "Adham AI $version" \
    --notes "Adham AI $version for Ubuntu 26.04 LTS AMD64." \
    "$release_dir/$package_name" "$release_dir/SHA256SUMS" "$release_dir/SHA256SUMS.sig"

remote_release_dir="$tmp_dir/github-release"
mkdir -m 700 "$remote_release_dir"
gh release download "$tag" --repo "$REPOSITORY" --dir "$remote_release_dir"
verify_release_assets "$remote_release_dir" "$package_name" "$version" "$tmp_dir/trusted-public.der"
cmp -s "$release_dir/$package_name" "$remote_release_dir/$package_name" ||
    fail "The downloaded GitHub Release package differs from the validated package."

apt_repo=$(cd -- "$apt_repo" && pwd -P)
"$apt_repo/scripts/publish-release.sh" "$release_dir"
apt_package="$apt_repo/pool/main/a/adham-ai/$package_name"
verify_apt_signatures "$apt_repo"
verify_apt_metadata "$apt_repo" "$apt_package" "$version" "$package_name"

git -C "$apt_repo" add -- \
    "pool/main/a/adham-ai/$package_name" \
    dists/resolute/Release \
    dists/resolute/InRelease \
    dists/resolute/Release.gpg \
    dists/resolute/main/binary-amd64/Packages \
    dists/resolute/main/binary-amd64/Packages.gz
if ! git -C "$apt_repo" diff --cached --quiet; then
    git -C "$apt_repo" commit -m "Publish Adham AI $tag" \
        --trailer "Co-authored-by: Copilot <223556219+Copilot@users.noreply.github.com>"
fi

confirm "Push the verified APT update to origin/gh-pages?" ||
    fail "The GitHub Release exists and the verified APT update is committed locally; push was not confirmed."
git -C "$apt_repo" push origin HEAD:refs/heads/gh-pages

remote_apt_dir="$tmp_dir/remote-apt"
mkdir -p "$remote_apt_dir/dists/resolute/main/binary-amd64" \
    "$remote_apt_dir/pool/main/a/adham-ai"
for relative in \
    dists/resolute/Release \
    dists/resolute/Release.gpg \
    dists/resolute/InRelease \
    dists/resolute/main/binary-amd64/Packages \
    dists/resolute/main/binary-amd64/Packages.gz \
    "pool/main/a/adham-ai/$package_name"; do
    fetch_public_file "$APT_URL/$relative" "$remote_apt_dir/$relative" ||
        fail "The APT Pages endpoint did not serve $relative after the push."
done
install -m 0644 "$apt_repo/apt-archive-keyring.gpg" "$remote_apt_dir/apt-archive-keyring.gpg"
verify_apt_signatures "$remote_apt_dir"
verify_apt_metadata "$remote_apt_dir" \
    "$remote_apt_dir/pool/main/a/adham-ai/$package_name" "$version" "$package_name"

printf 'Release %s and its signed APT package were published and verified.\n' "$tag"
