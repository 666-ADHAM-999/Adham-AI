# Software Updates

## Current behavior

The Settings page can manually check the confirmed GitHub repository for the
highest stable SemVer release. Checks are asynchronous and do not delay
application startup. After a successful check, users can explicitly download
an update. The application downloads `SHA256SUMS` and its detached signature,
verifies the signature with the configured key, then downloads the Debian
package and validates its SHA-256 digest before marking it ready. Download
progress and cancellation are available. Updates require a separate user
confirmation and PolicyKit authorization before installation. The application
does not perform automatic update checks.

The trusted Ed25519 public key is configured at build time as
`ADHAM_AI_UPDATE_PUBLIC_KEY` in `.cargo/config.toml` (64 hexadecimal
characters / 32 bytes). This is the public key supplied by the project owner;
its encoding and Ed25519 point strength were validated. Only the public key is
embedded in the application. If the variable is missing, malformed, or weak,
verified downloads remain disabled. Never provide the private signing key to
the application, repository, build environment, or release workflow.

Downloading requires an explicit user action. Installing requires a second,
separate confirmation in Settings, followed by PolicyKit authorization.

## Supported platform for the first release

The first Adham AI release targets **Ubuntu 26.04 LTS on AMD64 (x86_64) only**.
The packaged binary requires glibc 2.43 or later; the Debian package declares
the automatically detected `libc6 (>= 2.43)` dependency. Other distributions,
Ubuntu releases, and CPU architectures are not supported for this first
release, even if they may happen to satisfy the glibc requirement.

Build and validate the release package on Ubuntu 26.04 AMD64. The Debian
package version must exactly match the SemVer release tag, with no Debian
revision suffix, because update verification compares the installed package
version and release version exactly. `Cargo.toml` sets cargo-deb's `revision`
to an empty string for this reason. The release asset name is
`adham-ai_<version>_amd64.deb`.

## GitHub release format

Publish stable releases with a SemVer tag (for example `v1.2.3`) and these
assets:

- `adham-ai_<version>_amd64.deb`, for example `adham-ai_1.2.3_amd64.deb`
- `SHA256SUMS`, containing standard two-space-separated SHA-256 entries
- `SHA256SUMS.sig`, a detached Ed25519 signature over the exact bytes of
  `SHA256SUMS` (64 raw bytes)

Release discovery selects the highest non-draft stable version and rejects
prereleases, unsupported architectures, missing/duplicate assets, unsafe
asset URLs, and oversized files. The download flow verifies the signature
before trusting the checksum manifest, then checks the downloaded package's
archive header and SHA-256 digest. Failed, cancelled, and interrupted
downloads are not presented as verified packages.

Release notes and the publication date are read from the GitHub Releases API.
Do not publish a release until the asset names, package version, signature,
and checksum manifest have been independently verified.

## Local release pipeline

Releases are built and signed locally; private signing keys are never placed
in GitHub Actions, GitHub Secrets, the repository, or a release artifact.
The orchestration script is [`scripts/release.sh`](../scripts/release.sh).

### Prerequisites and key locations

- Use a clean clone of this repository on branch `main`, synchronized with
  `origin/main`.
- Build on Ubuntu 26.04 LTS AMD64 with glibc 2.43 or later.
- Install Rust/Cargo, the `cargo-deb` Cargo subcommand, OpenSSL 3, `dpkg-deb`,
  `dpkg-scanpackages`, `gpg`/`gpgv`, `curl`, `git`, and the GitHub CLI
  (`gh`) authenticated for `666-ADHAM-999/Adham-AI`.
- The existing Ed25519 release private key must be available locally to
  OpenSSL at signing time. Keep it outside the repository and release
  workspace, owned by the signing user, with mode `0600` or stricter. Pass
  its path explicitly with `--signing-key`; the script has no default key
  path and never copies or displays the key or its passphrase. OpenSSL prompts
  for an encrypted key's passphrase on the terminal.
- The trusted Ed25519 public key remains the value in
  `.cargo/config.toml`. The script verifies that the private key corresponds
  to this public key and pins its SHA-256 fingerprint over the 32-byte raw
  key as
  `e49463827250b507c05e326af825a386da6bc18ea4eccc4a165d7dc96e03550d`.
- APT metadata uses a separate GPG archive key. For publishing, use a clean
  local checkout of this repository's `gh-pages` branch with the existing
  `scripts/publish-release.sh`. That script uses the local archive key under
  `~/.local/share/adham-ai-apt-signing/gnupg` and its separate passphrase file
  at `~/.config/adham-ai/apt-signing/key-passphrase` by default. The GnuPG
  home must be mode `0700`; the passphrase file must be mode `0600`. Existing
  `ADHAM_AI_APT_GNUPGHOME` and `ADHAM_AI_APT_PASSPHRASE_FILE` overrides are
  honored by the publisher. Never reuse the Ed25519 release key as the APT
  archive key. Its existing public fingerprint is
  `7265BB14C2568E996CD57B2D6A022D3F14BD84DB`.

The script preserves the configured Ed25519 key and checks that the `gh-pages`
public-key file matches it. It also checks the archive-key fingerprint against
the public keyring before preparing an APT update. The separate legacy
`Adham-AI-APT` repository is not used or modified.

### Build, package, sign, and verify

The requested version must be stable SemVer and exactly match `Cargo.toml`
and `Cargo.lock`. The script refuses dirty or out-of-date checkouts, existing
local or remote tags, existing GitHub Releases, and an existing release
directory. It builds with locked dependencies, validates the `.deb` name,
version, architecture, and `libc6 (>= 2.43)` dependency, signs a manifest
containing only that exact package filename, and verifies the signature and
checksum against the configured public key.

For example, after synchronizing both Cargo version entries to an unused
release version and committing that change:

```sh
scripts/release.sh 1.2.3 \
  --signing-key /absolute/path/to/existing-ed25519-release-key.pem \
  --dry-run
```

The dry run performs all local build, signing, and verification steps and
creates `dist/v1.2.3/` containing only:

- `adham-ai_1.2.3_amd64.deb`
- `SHA256SUMS`
- `SHA256SUMS.sig`

To independently verify those assets, first create a temporary DER encoding
of the trusted public key from the existing public configuration:

```sh
trusted_key="$(mktemp)"
trap 'rm -f "$trusted_key"' EXIT
python3 - "$trusted_key" <<'PY'
import pathlib
import sys
import tomllib

config = tomllib.loads(pathlib.Path(".cargo/config.toml").read_text())
raw = bytes.fromhex(config["env"]["ADHAM_AI_UPDATE_PUBLIC_KEY"]["value"])
if len(raw) != 32:
    raise SystemExit("Expected a 32-byte Ed25519 public key.")
pathlib.Path(sys.argv[1]).write_bytes(bytes.fromhex("302a300506032b6570032100") + raw)
PY
openssl pkeyutl -verify -rawin -pubin -keyform DER \
  -inkey "$trusted_key" \
  -in dist/v1.2.3/SHA256SUMS \
  -sigfile dist/v1.2.3/SHA256SUMS.sig
(cd dist/v1.2.3 && sha256sum --check --strict SHA256SUMS)
```

The trusted raw Ed25519 public key in `.cargo/config.toml` can be wrapped as
an Ed25519 SubjectPublicKeyInfo DER public key for OpenSSL using the standard
prefix `302a300506032b6570032100`. Do not use a public key supplied by a
release or checksum manifest.

### Publishing

Create or use a clean local clone of this same repository on `gh-pages` and
confirm it matches `origin/gh-pages`. For example:

```sh
git clone --branch gh-pages --single-branch \
  https://github.com/666-ADHAM-999/Adham-AI.git \
  /absolute/path/to/Adham-AI-gh-pages
```

Do not use the legacy `Adham-AI-APT` repository. Then run the explicit
publish mode:

```sh
scripts/release.sh 1.2.3 \
  --signing-key /absolute/path/to/existing-ed25519-release-key.pem \
  --apt-repo /absolute/path/to/Adham-AI-gh-pages \
  --publish
```

The script requires a terminal confirmation before creating the GitHub
Release (which creates the version tag). It uploads only the three validated
assets, downloads them again, and re-verifies them. It then invokes the
existing `gh-pages/scripts/publish-release.sh` to update and sign APT metadata;
it does not duplicate APT signing logic. The script verifies local APT
metadata and package checksums, commits only the release package and indexes,
then asks separately before pushing `gh-pages`. After the push it verifies
the published HTTPS metadata signatures, index hashes, and package checksum.
No application tag or release is created during a dry run.

Do not use the current `0.1.0` as a test release: `v0.1.0` already exists as
a GitHub Release and tag, and the script rejects it. A release must use a new
version that has been deliberately set in both Cargo files.
The existing `v0.1.0` GitHub Release also has an extra `RELEASE-NOTES.md`
asset; the current in-app verifier rejects unexpected release assets. This
pipeline deliberately uploads exactly the package, checksum manifest, and
signature, and does not alter the already-published release.

### Recovery if publishing fails

- Before the GitHub Release is created, a failure leaves no published release
  or tag. If the `gh release create` command reports an error, first inspect
  GitHub for a partially created release/tag before retrying. Otherwise review
  the error, correct the prerequisite, and rerun after checking the checkout
  and release directory.
- If the GitHub Release exists but its downloaded assets do not pass
  verification, stop and inspect the release assets. Do not rerun release
  creation or replace an asset with different bytes; correct the release only
  through an explicitly reviewed recovery action.
- If GitHub Release creation succeeds but the APT update fails, do not rerun
  the whole release command. The existing-tag/release check will stop it.
  Review `dist/v<version>/`, then run the existing
  `gh-pages/scripts/publish-release.sh` against that verified directory from
  the clean `gh-pages` checkout. Verify the signed metadata and package,
  commit the exact generated package/index changes, and push only after
  reviewing the diff.
- If the APT commit succeeds but its push is declined or fails, inspect the
  `gh-pages` checkout and remote state before pushing. Resolve any divergence
  deliberately; do not force-push. If the commit was already pushed but Pages
  has not updated, allow propagation and rerun the public HTTPS verification.
- If the package version already exists in APT with different bytes, stop.
  Never replace it; choose a new version and update both Cargo version entries
  through the normal reviewed change process.
- If a signing or verification step fails, do not publish partial assets.
  Preserve the existing keys and ask the key owner to restore access to the
  correct key; never generate a replacement key to make a release pass.

### Update an installed application using APT

Once the signed APT update has propagated, refresh metadata and explicitly
upgrade the installed application:

```sh
sudo apt update
sudo apt install --only-upgrade adham-ai
```

The configured source should use
`https://666-ADHAM-999.github.io/Adham-AI/`, suite `resolute`, component
`main`, architecture `amd64`, and the dedicated APT archive keyring whose
fingerprint is recorded on `gh-pages`. Review the candidate with
`apt-cache policy adham-ai` before upgrading. These commands do not touch
Ollama, ComfyUI, user data, application databases, or settings.

## Key management

- Keep the existing private signing key outside this repository and the
  application build environment. Do not generate a replacement automatically.
- Keep backups and access to the private key under a separate secure process.
- Only the public key may be provided to the application, after its
  fingerprint and provenance have been verified.
- Configure the verified public key at build time using
  `ADHAM_AI_UPDATE_PUBLIC_KEY`. This repository currently sets that variable
  in `.cargo/config.toml`.
- Key rotation requires a deliberate trust transition. Do not replace a
  configured key or accept a key from a release or checksum manifest.

## Manual updates

1. Open the official [Adham AI Releases page](https://github.com/666-ADHAM-999/Adham-AI/releases).
2. Select the stable Ubuntu 26.04 LTS AMD64 release and download its `.deb`,
   `SHA256SUMS`, and `SHA256SUMS.sig` assets.
3. Verify `SHA256SUMS.sig` using the independently verified trusted public
   key, then verify the `.deb` digest against the signed manifest.
4. Open the verified `.deb` in Ubuntu's package installer and review its
   confirmation prompt before installing.

The in-app workflow requires separate user confirmation and PolicyKit
authorization before installation. Never install a package whose signature or
checksum cannot be verified.

## In-app installation and data safety

The installer accepts only a `VerifiedPackage` produced by the signed download
workflow. Before installation, it recomputes the package SHA-256 digest and
checks the Debian control metadata for package name `adham-ai`, the expected
release version, and `amd64` architecture.

After explicit confirmation, the application invokes `dpkg-deb` to inspect
metadata, then uses PolicyKit to copy the package into APT's root-owned,
non-writable archive directory. It verifies the staged copy's ownership,
permissions, metadata, and SHA-256 digest again before invoking APT on that
protected copy. This prevents a user-writable download from being swapped
between verification and privileged installation. The copy and APT operation
are separate PolicyKit commands, and both are invoked with distinct process
arguments; no shell is used. The application does not execute the downloaded
file or run the main application as root. APT is called with `install
--assume-yes --no-remove`; `--no-remove` prevents it from removing installed
packages.

The application reports package-manager locks, dependency failures, PolicyKit
authorization denial, authorization-dialog dismissal, and other installation
failures separately. The user can cancel the in-app confirmation or dismiss
PolicyKit authorization. Once APT has started changing system packages, the
application does not forcibly terminate it because doing so could leave the
package database inconsistent. The protected staging copy remains in APT's
archive cache and can be removed with the system package manager's normal
cache-cleaning tools.

After a successful installation, Settings offers a separate **Restart Adham
AI** action. The application does not restart or close itself automatically.
The package upgrade does not reset or modify chat history, application
settings, documents, databases, generated files, Ollama configuration, or
ComfyUI configuration. Automated tests use a mock process runner and never
perform a real system installation.

Automatic installation remains unavailable. Each installation is initiated
only by the user's explicit Settings confirmation and PolicyKit authorization.
