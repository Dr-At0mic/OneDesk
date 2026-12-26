# Contributing to OneDesk

Bug reports, fixes and features are welcome.

## Your contribution's license

OneDesk is free for noncommercial use, and its author may give companies a separate, paid license. So that this stays
possible, by sending a pull request you confirm that:

- you wrote the change, or have the right to contribute it;
- it may be used under the project's [LICENSE](LICENSE);
- Anandhu Suresh may also license it to others under different terms, including commercial ones.

You keep the copyright to your own work.

## Setup

See [Build](README.md#build). The code is one Rust workspace:

| Crate | Contents |
|---|---|
| `crates/common` | network protocol, encryption and pairing, discovery, files, clipboard, sound |
| `crates/hub` | the app on the PC you sit at, for Windows and Linux |
| `crates/client` | the Windows client: service, screen capture, input |
| `crates/client-linux` | the Linux client: GNOME desktop or terminal |
| `crates/setup` | the Windows installers |

## Making changes

- One fix or feature per pull request, in the style of the code around it.
- Hubs and clients of different versions must keep working together. Add to the messages in `crates/common/src/proto.rs`; don't change what is there.
- The client controls whole machines, on Windows with system rights. Say in the pull request if a change affects pairing, encryption, permissions or what the network can reach.
- Check the license of any new dependency.

Before opening a pull request, run:

    cargo test -p common

Say what you tried by hand, and on which systems.

## Reporting bugs

Open an issue with the version of both systems, the desktop (GNOME, X11 or Wayland) on Linux, what you did, and what you
expected. Never post a pairing token, `hub.json` or `client.json`: they contain keys.

For a security problem, don't open a public issue. Use **Report a vulnerability** on the repository's *Security* tab.
