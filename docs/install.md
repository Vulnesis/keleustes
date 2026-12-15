# Install

Every release on GitHub carries one binary per platform, `install.sh`,
`checksums.txt`, `checksums.txt.sig` (once a release key is set) and
`provenance.sigstore.json`:

| Asset | Platform |
|---|---|
| `keleustes-linux-amd64` | Linux x86_64 (glibc 2.35 or newer) |
| `keleustes-linux-arm64` | Linux aarch64 (glibc 2.35 or newer) |
| `keleustes-darwin-arm64` | macOS 11 or newer, Apple silicon |
| `keleustes-darwin-amd64` | macOS 11 or newer, Intel |
| `keleustes-windows-amd64.exe` | Windows x86_64 (and arm64 under emulation) |

Homebrew, Scoop and the installer all install these same binaries.

Once installed, Keleustes updates itself through the same channel
([updates.md](updates.md)).

## Shell installer (Linux, macOS)

```sh
curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh
```

Options go after `sh -s --`:

```sh
curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --install-dir ~/.local/bin
curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --version v0.1.0
curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --require-provenance
```

| Option | Environment | Default |
|---|---|---|
| `--install-dir DIR` | `INSTALL_DIR` | `/usr/local/bin`, then `~/.local/bin` when that is not writable |
| `--version vX.Y.Z` | `VERSION` | latest (resolved to a tag once, so the binary and its checksum come from the same release) |
| `--require-provenance` | `KELEUSTES_REQUIRE_PROVENANCE=1` | off |
| `--require-signature` | `KELEUSTES_REQUIRE_SIGNATURE=1` | off |
| `--insecure-skip-verify` | `KELEUSTES_INSECURE_SKIP_VERIFY=1` | off |
| | `KELEUSTES_DOWNLOAD_BASE=URL` | fetch the assets from a mirror (or `file://` directory) |

What it checks, in order:

1. The download is complete (size against the server's `Content-Length`).
2. `checksums.txt` is signed by the release key. `install.sh` pins the
   Ed25519 public key (`RELEASE_PUBLIC_KEY`, the same value as the
   repository variable `VULNESIS_RELEASE_PUBLIC_KEY`), as the CLI embeds
   it in the sensor. With a key pinned, a missing or bad
   `checksums.txt.sig` stops the install. The check needs `openssl` with
   Ed25519 (OpenSSL 3 or newer; the LibreSSL in macOS cannot). Without
   one the check is skipped with a warning and the install goes on with
   steps 3 and 4. `--require-signature` refuses instead. With no key
   pinned, releases are unsigned and nothing is checked here
   (`--require-signature` then refuses).
3. Its SHA-256 matches `checksums.txt`. No SHA-256 tool, no
   `checksums.txt` or no entry for the asset stops the install, as a
   mismatch does.
4. With `cosign` on `PATH`, the release's SLSA v1 provenance names this
   exact binary, signed keyless by the `slsa-provenance.yml` workflow for
   this repository. A bundle that does not verify stops the install.

Then it runs `keleustes --version`, says on Linux whether GTK 3 and
libayatana-appindicator are present (and the command that installs them),
and says when the install directory is not on `PATH`.

The same checks by hand:

```sh
v=v0.1.0; a=keleustes-linux-amd64
base=https://github.com/Vulnesis/keleustes/releases/download/$v
curl -fsSLO $base/$a -O $base/checksums.txt -O $base/checksums.txt.sig -O $base/provenance.sigstore.json
pub=$(sed -n 's/^RELEASE_PUBLIC_KEY="\(.*\)"$/\1/p' install.sh)   # or the value from a trusted copy
{ printf '\060\052\060\005\006\003\053\145\160\003\041\000'; printf %s "$pub" | base64 -d; } > release-pub.der
base64 -d checksums.txt.sig > checksums.sig.raw
openssl pkeyutl -verify -pubin -keyform DER -inkey release-pub.der -rawin \
  -in checksums.txt -sigfile checksums.sig.raw
sha256sum --ignore-missing -c checksums.txt
cosign verify-blob-attestation --bundle provenance.sigstore.json --new-bundle-format \
  --type slsaprovenance1 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-identity-regexp '^https://github\.com/(Vulnetix|Vulnesis)/cli/\.github/workflows/slsa-provenance\.yml@' \
  --certificate-github-workflow-repository Vulnesis/keleustes \
  $a
```

## Linux runtime libraries

The binary links the system GTK 3 (the tray menu) and loads X11 or
Wayland, OpenGL and libayatana-appindicator at run time. `keleustes
--headless` needs GTK 3 installed but no display.

| Distribution | Command |
|---|---|
| Debian, Ubuntu | `sudo apt-get install libgtk-3-0 libayatana-appindicator3-1` |
| Fedora | `sudo dnf install gtk3 libayatana-appindicator-gtk3` |
| Arch | `sudo pacman -S gtk3 libayatana-appindicator` |
| openSUSE | `sudo zypper install gtk3 libayatana-appindicator3-1` |

Without appindicator the window runs without a tray icon.

## Application menu entry (Linux)

The deb, rpm, pacman and Nix packages install `keleustes.desktop` and the
icons themselves. Homebrew, `install.sh` and `cargo install` ship only the
binary, so Keleustes adds the entry for you: `install.sh` runs
`keleustes install-desktop`, and the window runs it every time it opens.
After a Homebrew install, run it once so the entry is there before the first
launch:

```sh
keleustes install-desktop
```

It writes `~/.local/share/applications/keleustes.desktop` (and the icons
under `~/.local/share/icons/hicolor`), registers `keleustes://` links when no
other app handles them, and names the binary by **absolute path**. The
desktop session's PATH is set without your shell's rc files and usually
lacks `/home/linuxbrew/.linuxbrew/bin`, `~/.cargo/bin` or a custom
`--install-dir`, so an entry with a bare `Exec=keleustes` would launch
nothing. For Homebrew it names `<prefix>/bin/keleustes`, which survives
`brew upgrade`.

An entry keleustes wrote (it has `X-Keleustes-Managed=true`) is kept up to
date. One you wrote yourself is left alone unless it is the old packaged
entry with a bare Exec or its Exec path no longer exists; `--force`
replaces it anyway. Set `KELEUSTES_NO_MENU_ENTRY=1` to stop the window from
writing it.

Started this way, Keleustes still finds your programs: it adds the directory
it was installed to, then your login shell's `PATH`, after its own. It gives
the shell three seconds to answer. Restart Keleustes after you change `PATH`.

## Local model broker

`kls-broker` runs model servers on a GPU machine for Keleustes (see
[local-llm.md](local-llm.md)). Releases carry it for Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --broker --install-dir ~/.local/bin
```

The Homebrew formula and the Nix package install it beside `keleustes`.

## Homebrew (macOS, Linux)

```sh
brew install vulnesis/tap/keleustes
brew upgrade vulnesis/tap/keleustes
```

A formula, not a cask, as for belai and the CLI: it installs the release
binary to `bin/keleustes`. On Linux the formula's caveats list the GTK
packages above and `keleustes install-desktop` for the application menu
entry (see above); Homebrew runs post-install steps with a throwaway HOME,
so the formula cannot add it itself.

## Scoop (Windows)

```powershell
scoop bucket add vulnesis https://github.com/Vulnesis/scoop-bucket
scoop install keleustes
scoop update keleustes
```

Scoop adds a Start menu shortcut, Keleustes.

## belai and the Vulnesis CLI

When the window opens, Keleustes installs `belai` and `vulnesis` if either
is missing, by the channel Keleustes came from: `brew install
vulnesis/tap/belai vulnesis/tap/vulnesis` for a Homebrew install (or any
machine with brew), `scoop install vulnesis/belai vulnesis/vulnesis` for
Scoop, otherwise the GitHub release binary, checked against the release's
`checksums.txt` and saved beside `keleustes` (or in `~/.local/bin`). Later
versions come as [updates](updates.md). It then starts `belai rc --detach`,
first joining this machine as a node when belai has no profile here. A
belai joined to another Keleustes is left alone. One you revoked stays out
until you choose **Rejoin** in Fleet or launch it from **Add node**. Each
install and start is in the audit ledger, and the output of every command
is in `belai-bootstrap.log` in the data directory. The New session dialog
shows where this stands and the commands to run by hand. Turn either step
off with:

```sh
keleustes config belai.auto_install false
keleustes config belai.rc_autostart false
```

While Keleustes runs it looks after both. When belai here is no longer
connected, or a set-up failed, it runs the set-up again after 1 minute, then 5,
then 15, then once an hour. The same rules hold: a setting that is off, a node
you revoked and a broker you stopped stay as they are. Stopping belai with
`belai rc --stop` in a terminal looks like a crash, so Keleustes starts it
again unless `belai.rc_autostart` is off.

### When Keleustes cannot operate

A ribbon under the top bar says what is missing, with a button that helps:

| What is wrong | Ribbon |
| --- | --- |
| No host runs `belai rc`, here or anywhere else | Red: Keleustes cannot operate until a harness is connected |
| belai has no provider, and no model broker is online | Amber: run the broker, or add a provider |
| belai has no provider, and the broker serves no model | Amber: download and run a local model, or add a provider |
| Something is being started | Amber: what is being done |

A provider counts when belai has a key for it on that host, or the vault has a
key that host may get. With one, no broker is needed and no ribbon shows. belai
lists `ollama` and `llama-server` on every host, running or not, so those two do
not count.

On a machine where belai trusts no project yet, `belai rc` has nothing to offer
and does not start, so Keleustes makes an empty `~/keleustes-work` for it.

### The model broker

On Linux and macOS the window also sets up `kls-broker` on this machine. If it
is missing, Keleustes downloads the one from its own release and checks it the
same way. It joins the broker to this Keleustes and runs it as your service on
`127.0.0.1:18090`. No model is loaded until you choose one. A broker you
stopped stays stopped, and one joined to another Keleustes is left alone. One
you revoked also waits for **Rejoin** in Fleet. Turn it off with:

```sh
keleustes config broker.autostart false
```

`belai.auto_install false` stops the broker's download too. `--headless` sets up
neither belai nor the broker.

### Options for this machine

**Fleet → Add node → This host** launches both with the options you choose.
Keleustes makes the join tokens and passes them on itself, so there is nothing
to copy. The options are saved and used at each later start.

Until you choose **Launch** there, `belai rc` starts with its own defaults, which
let Keleustes read this host but not change it. The window preselects
**Provision**, which also lets Keleustes install, upgrade and remove products
here. Launching belai again with other options restarts it and ends the sessions
it is running, so the window asks first.

**Remote host** in the same window turns the options into one command to paste
on another machine. The command holds single-use join tokens, so treat it as a
secret until it has run or the tokens have expired.

### Fleet: revoked nodes, rejoin and relaunch

Fleet lists active nodes by default. **Revoked** and **All** show the rest.
A node you revoke shows *Revoking…*, then *Revoked*, and leaves the active
list a few seconds later. Its history stays in Audit. Clicking a row opens
nothing: **Open** opens that node.

**Rejoin node** lists the revoked belai and broker nodes that can come back.
A node can rejoin when it connected at least once and is the latest revoked
node of its kind on its host. It rejoins under its own id, name and history.
A live node of the same kind on that host is revoked when it is back, and the
dialog says so first. The others are listed with why not: never connected, or
a newer revoked node on the same host. The local node rejoins on this machine.
For another host, **Add node** gives the command to run there.

**Relaunch** (belai only) restarts `belai rc` with changed flags. With
**Start with these flags from now on** checked (the default), the flags stay
for every later start: belai saves them in `~/.vulnesis/belai/rc/rc-flags.json`
and applies them whenever `belai rc` starts, and for belai on this machine
Keleustes also saves them as this host's launch options. Flags typed on the
command line win, and `belai rc --reset-flags` forgets the saved ones. The
checkbox shows only for a belai that keeps flags. An older belai keeps them
until it next starts.

A node's view shows, on every tab, whether its report is in, is on its way
(within 3 minutes of joining), or is missing and why. A broker has the
Overview, Products, Diagnostics and Audit tabs only. The Repos tab joins
belai's repositories with the ones the [readiness](readiness.md#fleet-nodes)
scan found on that machine.

## Nix

```sh
nix run github:Vulnesis/keleustes                  # try it
nix profile install github:Vulnesis/keleustes/release   # install, following releases
nix develop github:Vulnesis/keleustes              # toolchain, protoc, GTK for `cargo build`
```

The `release` branch is moved to each stable release, and Keleustes updates a
profile entry that follows it. An entry without `/release` follows `main`,
which would build unreleased code, so it is left alone. To switch:

```sh
nix profile remove keleustes
nix profile install github:Vulnesis/keleustes/release
```

The flake has `packages.<system>.keleustes` (also `default`),
`overlays.default` (adds `pkgs.keleustes`) and `nixosModules.default`.
The package builds from source with the workspace version in
`Cargo.toml`, and installs the desktop entry and icons on Linux.

### NixOS: headless service

```nix
{
  inputs.keleustes.url = "github:Vulnesis/keleustes";

  outputs = { nixpkgs, keleustes, ... }: {
    nixosConfigurations.factory = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        keleustes.nixosModules.default
        {
          services.keleustes = {
            enable = true;
            listenAddress = "0.0.0.0:7443";
            advertiseAddrs = [ "factory.example.internal:7443" ];
            openFirewall = true;
          };
        }
      ];
    };
  };
}
```

| Option | Default | |
|---|---|---|
| `enable` | `false` | run `keleustes --headless` as `keleustes.service` |
| `package` | this flake's package | |
| `user`, `group` | `keleustes` | created when left at the default |
| `dataDir` | `/var/lib/keleustes` | database, CA, artifacts, `vault.key` |
| `listenAddress` | `0.0.0.0:7443` | `node.listen_addr` |
| `advertiseAddrs` | `[]` | `node.advertise_addrs`, what join tokens tell nodes to dial |
| `databaseUrl` | `null` | Postgres instead of SQLite; put a password in `environmentFile` as `KELEUSTES_DATABASE_URL` |
| `environmentFile` | `null` | systemd `EnvironmentFile` |
| `settings` | `{}` | more `keleustes config KEY VALUE` settings |
| `openFirewall` | `false` | open the listen port |
| `extraArgs` | `[]` | appended to `keleustes --headless` |

Settings are written with `keleustes config` before each start, so the
module stays the source of truth. Mint a join token on the host:

```sh
sudo -u keleustes keleustes --data /var/lib/keleustes token new --label build-box
```

With no OS keyring for the service user, the vault master key is the
0600 `vault.key` file in `dataDir`. A server can keep it sealed instead
(see [Vault key backends](#vault-key-backends)).

## Vault key backends

The vault seals provider keys under one 256-bit master key.
`KELEUSTES_VAULT_BACKEND` chooses where that key lives; an unknown value
stops Keleustes rather than falling back.

| Backend | Where the master key is | Needs |
| --- | --- | --- |
| `keyring` (default) | the OS keyring, else `vault.key` with a warning | a keyring for the user |
| `file` | `vault.key` in the data directory, mode 0600 | nothing |
| `pem` | `vault.key.wrapped`, sealed to an X25519 private key | the PEM key file |
| `tpm` | `vault-tpm/seal.pub` and `seal.priv`, sealed to this machine's TPM 2.0 | `tpm2-tools` and access to `/dev/tpmrm0` |

The `pem` backend reads its private key from `KELEUSTES_VAULT_PEM_KEY`, or
`vault-key.pem` in the data directory. Any PKCS#8 X25519 key works, so the key
can come from `openssl genpkey -algorithm X25519` or `keleustes vault keygen`,
and can live on removable or separately backed-up storage. The wrapped file
uses an ephemeral X25519 key, HKDF-SHA256 and XChaCha20-Poly1305; it holds no
plain key.

The `tpm` backend runs `tpm2_createprimary`, `tpm2_create`, `tpm2_load` and
`tpm2_unseal` with a fixed argv and an environment holding only `PATH` and
`TPM2TOOLS_TCTI`. The master key travels on stdin and stdout, never argv. The
sealed blob opens only on the TPM that made it, so back up the vault with
another backend first.

Move an existing vault between backends:

```sh
keleustes vault status
keleustes vault keygen                     # pem only; never replaces a file
keleustes vault migrate-backend --to pem   # or tpm, file, keyring
export KELEUSTES_VAULT_BACKEND=pem
```

`migrate-backend` opens the vault with the current backend, copies the key
into the new one (refusing a backend that already holds a key), then opens the
database with the new backend and checks the sealed key check before it
reports success. The old copy is left in place for you to remove.

Keys stored under `VULNETIX_*` names (the CLI sign-in that Keleustes lends to a
host) move to `VULNESIS_*` the first time v0.5.0 opens the vault, together with
any earlier values still inside their rotation grace. If a `VULNESIS_*` key is
already there, it is the one used, and the old one stays listed until you delete
it. Keleustes reads only the new names. Opening the same database with an older
Keleustes afterwards finds no CLI sign-in to lend.

## From source

```sh
cargo install --locked --git https://github.com/Vulnesis/keleustes kls-app
```

Needs `protoc` (3.15 or newer) and, on Linux, `pkg-config` and the
development packages for GTK 3 and D-Bus (`libgtk-3-dev libdbus-1-dev` on
Debian and Ubuntu). Installers (deb, AppImage, pacman, dmg, msi, NSIS,
rpm) build locally with `just package` and `just package-rpm`; releases
do not ship them yet.

## When Keleustes can't start: the port is taken

Keleustes listens for hosts on `node.listen_addr` (`0.0.0.0:7443` by
default), and only one program can hold that port. Most often the holder is
another Keleustes: one started with `--headless` in a terminal, or an older
copy still running after an upgrade.

Opened with a window, Keleustes then shows a small window instead of exiting.
It names the holder (found through `/proc` on Linux and `lsof` on macOS; on
Windows, and for another user's process, it says it cannot see it) and
offers:

| Option | What it does |
| --- | --- |
| Stop the other Keleustes and open here | Only when the holder is Keleustes. Asks it to stop (`SIGTERM`, `taskkill` on Windows), waits up to 10 seconds for the port, then opens. If it does not stop in time, **Force it to stop** appears (`SIGKILL`, `taskkill /F`). |
| Use port N instead | Saves `node.listen_addr` with the first free port after the taken one, keeping the host part, then opens. Hosts that connect on the old port must be pointed at the new one. |
| Try again | Checks the port again. The window also checks every 1.5 seconds and opens by itself once the port is free, so stopping the holder from a terminal is enough. |
| Copy details | Copies the address, the error, the holder's command line and the commands below. |
| Quit | Exits. Closing the window does the same. |

With `--headless` there is no window: Keleustes exits with an error that names
the holder, or the command to find it (`ss -ltnp 'sport = :7443'` on Linux,
`lsof -nP -iTCP:7443 -sTCP:LISTEN` on macOS, `netstat -ano | findstr :7443`
on Windows), and `keleustes config node.listen_addr HOST:PORT` to move.

## Uninstall

| Method | Command |
|---|---|
| Shell installer | `rm "$(command -v keleustes)"` |
| Homebrew | `brew uninstall keleustes` |
| Scoop | `scoop uninstall keleustes` |
| Nix | `nix profile remove keleustes` |

Data stays in the platform data directory (`~/.local/share/keleustes` on
Linux, `~/Library/Application Support/is.vulnes.keleustes` on macOS,
`%APPDATA%\vulnes\keleustes\data` on Windows) until you remove it.

## Releasing

1. Bump `[workspace.package] version` in `Cargo.toml` and commit.
2. Tag `vX.Y.Z` and push the tag. The release workflow refuses a tag that
   differs from the Cargo version.
3. `.github/workflows/release.yml` builds the five binaries natively,
   publishes them with `install.sh`, `checksums.txt` and (with a release
   key set) `checksums.txt.sig`, signs SLSA
   provenance through Vulnesis/cli's reusable `slsa-provenance.yml`, then
   signs the SBOM with cosign and publishes the release to TEA.
4. Homebrew and Scoop follow on their own. `Vulnesis/homebrew-tap` and
   `Vulnesis/scoop-bucket` each run `follow-releases.yml` twice an hour, with
   their own `GITHUB_TOKEN`. It moves `Formula/keleustes.rb` and
   `bucket/keleustes.json` to the latest (non-prerelease) release once its
   release run succeeded, and never to an older version. A release candidate
   (`-rc.N`) is a GitHub pre-release, so the channels stay where they are. The
   entry has to exist in the tap and bucket before it is followed.
5. The `nix-release-branch` job moves the `release` branch forward to a stable
   version's commit, which Nix profiles follow.

### Secrets and variables

| Name | Kind | Used by |
|---|---|---|
| `VULNESIS_ORG_ID` | secret | `publish-tea`: the organisation the TEA release is published under |
| `VULNESIS_API_KEY` | secret | `publish-tea`: the CLI's credentials for that organisation |
| `VULNESIS_RELEASE_SIGNING_KEY` | secret | `release`: the Ed25519 private key as PEM (`openssl genpkey -algorithm ed25519`) that signs `checksums.txt` into `checksums.txt.sig` |
| `VULNESIS_RELEASE_PUBLIC_KEY` | variable | `release`: base64 of the raw 32-byte public key (`openssl pkey -in key.pem -pubout -outform DER \| tail -c 32 \| base64`) |

Signing follows the CLI's release. With the variable empty, `checksums.txt`
is not signed. With it set, the secret must be set too, and
`RELEASE_PUBLIC_KEY` in `install.sh` must hold the same value. The
`Sign checksums` step fails the release on either mismatch before anything
is published, since installers pinned to the key refuse an unsigned or
wrongly signed release. To turn signing on, set the variable and the
secret, commit the public key into `install.sh`, then tag. To rotate the
key, change all three together; installers fetched before the change keep
the old key and refuse releases signed with the new one.

The provenance and SBOM signatures are keyless (Sigstore, the job's OIDC
identity) and need no secret: the release and publish-tea jobs need
`id-token: write`, which the workflow grants.

### The Vulnetix/cli signer identity check

Provenance is signed by `Vulnetix/cli/.github/workflows/slsa-provenance.yml`,
called at the commit belai's release pins. That workflow reads the OIDC
`job_workflow_ref` and stops unless it names
`Vulnetix/cli/.github/workflows/slsa-provenance.yml@…`. If the CLI
repository now runs as `Vulnesis/cli`, the OIDC claim names `Vulnesis/cli`,
that check fails, and the release ships without `provenance.sigstore.json`
(installs still verify on the checksum and signature). The fix is in the
CLI repository: accept `Vulnesis/cli` in its `case` and in its own
verify step's identity regexp. `install.sh` already accepts either
organisation for the signer and pins the caller to
`Vulnesis/keleustes` with `--certificate-github-workflow-repository`.
