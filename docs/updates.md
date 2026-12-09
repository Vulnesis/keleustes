# Updates

Keleustes keeps the Vulnesis programs on this machine up to date: itself, the
model broker (`kls-broker`), belai and the Vulnesis CLI. New versions install
in the background. Nothing restarts by itself: a running program keeps its
version until you relaunch it.

When a newer Keleustes is ready the top bar shows **Relaunch to use X**, and
one desktop notification says so. A click closes the window and opens the new
version with the same arguments. Sessions on hosts keep running and reconnect.
If workflow steps are running, a dialog first says how many: the engine starts
them again from the beginning.

## Each program keeps its channel

The channel is read from where each binary really is, not from which package
managers are installed. Two programs on one machine can have different ones.

| Installed with | How it updates | Left alone when |
|---|---|---|
| Homebrew (`vulnesis/tap`) | `brew update`, then `brew upgrade --formula` of that formula | pinned (`brew pin`) |
| Scoop (`vulnesis` bucket) | `scoop update`, then `scoop update <name>`; Keleustes itself when you relaunch, as Scoop does not replace a running app | held (`scoop hold`) |
| Nix profile | `nix profile upgrade` of the entry, which builds from source | the entry does not follow `github:Vulnesis/keleustes/release` |
| GitHub release or `install.sh` | the signed release binary, swapped in place; the old one stays beside it as `.prev` | its folder is not writable |
| Anything else (cargo, go, deb, rpm, AppImage, NixOS, a development build) | never | always; the version and, if known, the command are shown |

Only stable releases are offered, and never an older version. Nothing is run
with `sudo`.

With Scoop, Keleustes downloads its new version ahead of time. **Relaunch**
closes the window, a small helper runs `scoop update keleustes`, and the window
opens again. If the update fails, the old version opens and Fleet says why.

### What a GitHub binary has to pass

1. The installed file is an unchanged release binary: its SHA-256 is in its own
   version's `checksums.txt`. A binary you built or changed is not replaced.
2. The new version's `checksums.txt` is signed by the release key built into
   Keleustes. An unsigned release is shown, not installed.
3. The download matches its SHA-256 there.
4. The new binary runs, and `--version` says the version asked for, so an old
   signed release cannot be passed off as a new one.

## Joined hosts

Belai hosts and brokers on other machines update the same way: Keleustes asks,
and the host installs through its own channel, with the same signature checks.
**Fleet** shows each node's version and what it waits for. **Relaunch** there
starts the new version once the host's sessions or requests have ended; a busy
host goes on as before and says so. Nothing relaunches without a click.

This is a right of its own, on by default and separate from
`--keleustes-manage`. It covers these two actions and nothing else: the host
takes only a newer stable release of a fixed program, from the fixed release
address. Turn it off:

| Where | How |
|---|---|
| Every host, from Keleustes | Settings → Updates → Update joined hosts (`updates.hosts`) |
| One belai host | `belai rc --keleustes-updates=false` (`--keleustes-manage=off` also refuses it) |
| One broker | `KLS_BROKER_NO_UPDATE=1` in its environment |

A host whose version came before this right is shown as "by hand": update it
there once, the way it was installed. On this machine Keleustes updates such a
belai or broker itself, and relaunches it when nothing is running. For belai
that also needs one started with `belai rc --detach` (on macOS, with no other
arguments); otherwise Fleet says what to run. Belai on Windows is relaunched by
hand, and a satellite Keleustes takes no updates from here.

## Settings

Settings → Updates, or `keleustes config KEY VALUE`:

| Setting | Default | |
|---|---|---|
| `updates.auto_install` | `true` | install on this machine in the background; off, new versions are only shown |
| `updates.hosts` | `true` | ask joined hosts to update |
| `updates.check_hours` | `6` | hours between checks (1 to 168) |
| `updates.headless_install` | `false` | install under `--headless` too; otherwise it only reports |

`KELEUSTES_NO_UPDATE=1` in the environment turns the background checks off.

While the factory is paused or stopped, or outside its maintenance windows,
nothing installs. A version that fails to install is tried again after 6 hours,
then at doubling intervals of up to a week, or at once when you ask.

## Command line

```sh
keleustes update status            # what the last check found
keleustes update check             # look now, install nothing
keleustes update install [belai]   # install now: all, or keleustes, broker, belai, cli
keleustes update hosts             # programs on joined hosts
keleustes update relaunch belai    # or broker; --node NAME for another host
```

All take `--json`.

## Records

Every install is in the audit ledger as `update.install` (who asked, channel,
both versions, hash, and the outcome, refusals included), and a relaunch as
`update.relaunch`. The output of the commands is in `updates.log` in the data
directory, and what the last check found is in `updates.json`. One per-user
lock keeps two Vulnesis programs from updating at the same time.

## Model brokers

A broker updates its own binary when Keleustes asks, through the channel it was
installed from. Its models stay loaded. **Relaunch** starts the new version: new
requests get a 503 with `Retry-After`, those in flight finish, and the broker
replaces itself with the same arguments and loads its models again. If requests
or downloads are still running after 60 seconds it goes on as before and says it
is busy. A relaunch only ever follows a click.

Set `KLS_BROKER_NO_UPDATE=1` in the broker's environment to refuse both.

## Going back

Homebrew and GitHub installs keep the earlier binary. An older Keleustes may
not open a database that a newer one has migrated, so back up the data
directory before you go back.
