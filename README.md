# OneDesk

Control your Windows and Linux (GNOME) machines from one PC over your own network: screen, keyboard, mouse, sound,
microphone, clipboard and files, plus a terminal for headless servers. No account, no cloud. Written in Rust.

The PC you sit at runs the **hub**. Every machine you control runs the **client**.

**[Download the latest release](https://github.com/Dr-At0mic/OneDesk/releases/latest)**, or [build it yourself](#build).

| File | Install on |
|---|---|
| `OneDesk-Setup.exe` | your Windows PC (the hub) |
| `onedesk-linux` | or your Linux PC (the hub), with Wayland |
| `OneDeskClient-Setup.exe` | each Windows laptop |
| `onedesk-client-linux` | each Linux laptop with GNOME, and Linux servers without a desktop |

## Screenshots

The machines and names in these are made up.

<p align="center">
  <img src="assets/images/laptops.png" width="820" alt="The start page: three laptops on a shelf, each with the buttons Control and Watch; one is off">
</p>
<p align="center">
  <img src="assets/images/laptop-in-a-tab.png" width="820" alt="A Linux laptop's desktop, controlled in a tab">
</p>
<p align="center">
  <img src="assets/images/watching.png" width="820" alt="The same laptop, only watched: the toolbar offers Take control">
</p>
<p align="center">
  <img src="assets/images/server-terminal.png" width="820" alt="A server without a desktop, opened as a terminal in a tab">
</p>
<p align="center">
  <img src="assets/images/settings.png" width="820" alt="The settings page, with updates for this PC and for every laptop and server">
</p>

## Which Linux

Tested on Ubuntu only. All parts need a 64-bit Intel or AMD processor.

| Part | Needs | Will not work on |
|---|---|---|
| Terminal on a server | systemd | distributions without systemd, such as Alpine |
| Controlling a desktop | systemd and GNOME on Wayland | KDE Plasma, Cinnamon, XFCE, Sway and others |
| The hub | Wayland, and a distribution about as new as Ubuntu 24.04 | older distributions; on X11 the keyboard is not captured |

The installers name missing packages as Ubuntu calls them. Elsewhere, look for the same tools under your distribution's names:
`gst-launch-1.0`, `pw-cat`, `zenity` and `notify-send`.

## Set up

**1. PC, Windows:** run `OneDesk-Setup.exe`. It asks for the folder
and whether to start when you sign in.

**1. PC, Linux:** in a terminal, as your normal user, then open **OneDesk** from the app menu:

    chmod +x onedesk-linux
    ./onedesk-linux install

It asks for the folder and whether to start when you sign in. Without questions: `install --dir ~/apps/onedesk --startup`
(or `--no-startup`).

The first time you control a laptop, GNOME asks whether OneDesk may inhibit shortcuts. Choose **Allow**, otherwise
Super and Alt+Tab stay on the PC. **Super+Esc** gives them back at any time. `onedesk uninstall`, run from its folder, removes it.

**2. Windows laptop:** copy `OneDeskClient-Setup.exe` over, run it, and approve the administrator prompt.
Its folder must be in Program Files or directly on a drive, such as `D:\OneDesk Client`, because the client runs with system rights
and other users must not be able to change it.
The files are not code-signed, so SmartScreen may warn: *More info → Run anyway*.

**2. Linux laptop:** copy `onedesk-client-linux` over, then in a terminal, as your normal user:

    chmod +x onedesk-client-linux
    ./onedesk-client-linux install
    sudo ufw allow from 192.168.0.0/16 to any port 47820

The last line is for Ubuntu's firewall, and needed only if it is on. With another firewall, allow TCP and UDP port 47820. Change the range if your network does not start with 192.168.

**2. Server without a desktop:** the same file and commands. It then opens as a terminal in the hub. Get the token with:

    ~/.local/bin/onedesk-client pair

The installer asks for the folder, whether to start by itself, and whether to run while nobody is signed in, which servers need,
and laptops to be reached after a restart. On a laptop it also asks about [signing in by itself](#after-a-restart-of-a-linux-laptop).
Without questions: `install --dir FOLDER --startup --always --signin` (or `--no-startup`, `--no-always`, `--no-signin`). If it says so,
also run `sudo loginctl enable-linger $USER`.

**3. Pair, once per laptop:** on the laptop open **OneDesk Client** and choose **Pair with a hub**.
On the PC the laptop appears on the shelf as *Found on your network*; choose **Pair** and type the token.
A token works once and expires after 10 minutes or 5 wrong tries.
If the laptop is not listed, use **Add by IP address**.

**Coming from Control Hub**, the earlier name: install over it the same way. The old program is removed; pairings and the
start-up setting carry over. Old and new versions work with each other, so the machines can be updated one at a time.

## Use

- An open lid means the laptop can be reached, a closed one that it is asleep, off or elsewhere. The lid shows the laptop's last screen; that small picture is kept on the PC until you remove the laptop.
- **Control** opens the laptop in a tab. All keys go to it while its tab is in front, including Win and Alt+Tab.
- **Watch** shows the laptop's screen and plays its sound, and nothing else. Your keyboard, mouse, clipboard, microphone and files stay with your PC, so you can look on while somebody works there. An eye marks the tab. **Take control** and **Watch only** in the toolbar switch at any time, without connecting again.
- **Tabs:** open as many laptops as you like. **Ctrl+Alt+PgUp / PgDn** switches between them. Only the tab in front sends pictures.
- **Terminal** opens a terminal on a Linux laptop or server, and more of them. What runs there keeps running when you disconnect.
- **Background:** closing the window keeps the laptops connected, and their sound playing. Open it again from its icon near the clock, or by starting it again. To quit, right-click the icon, or use the bottom of the settings page.
- **Settings and about:** the button at the top right of the *Laptops* tab.
- **Full screen:** toolbar button or **Ctrl+Alt+Enter**, which also leaves it. In full screen, move to the small tab at the top edge for the toolbar.
- **Copy and paste** text, images, files and folders in either direction while the window is open. Between two laptops it works when both windows are open. Files over 1 GB ask first.
- **Send files:** the button, or drop files on the window. They land in the laptop's Downloads folder.
- **Sound** chooses where the laptop's sound plays: this PC only, both, the laptop only, or nowhere. **Microphone** makes the PC's microphone available on the laptop.
- **No sound?** Open the **Sound** menu. It shows whether the laptop is playing anything, and on a Windows PC lets you choose which speakers or headphones to use.
- On a Windows PC, Ctrl+Alt+Del and Win+L always stay with the PC, because Windows reserves them. Use *More → Lock the laptop*.

## After a restart of a Linux laptop

Until somebody signs in, there is no desktop to control, only a terminal. If you want to restart a laptop from far away, let it
sign you in by itself and lock the screen right away:

    ~/.local/bin/onedesk-client signin on          # or: off; without either, it says how it is set

It asks for your password once, to change GDM's settings, and also makes a laptop that starts in text mode start with its desktop.
*OneDesk Client → After a restart* does the same. After the next restart, connect and choose **Unlock the laptop**.

It is off unless you turn it on, because it is a little weaker than the normal sign-in:

- The desktop can be visible for a moment before it locks, and your account is running behind the lock.
- Saved passwords stay closed until you type your password once, for example when a browser asks for it.
- If the screen can't be locked, you are signed out again.

It needs GDM, GNOME's own sign-in screen. Uninstalling turns it off again. An encrypted disk still asks for its password at the laptop.

## Microphone on Windows laptops

Windows accepts a microphone only from a signed audio driver, so this needs the free
[VB-CABLE](https://vb-audio.com/Cable/) on each Windows laptop. Then, in the laptop's sound settings:

- Input: **CABLE Output**
- Output: the laptop's real speakers. VB-CABLE may switch this; if it does, switch it back.

Linux needs nothing: a "OneDesk Microphone" appears while you are connected.

## How long a session lasts

There is no time limit, on desktops or servers, and pairing doesn't expire. The 10 minutes apply only to an unused pairing token.
After a network interruption or a restart of the laptop, the hub reconnects by itself while its tab is open.
Terminal programs survive a lost connection, but not a restart of the server or of the client.

## Wi-Fi

Picture quality follows the connection, so that a slow moment costs sharpness instead of delay. For the least delay, use the 5 GHz band,
and a cable for the PC if possible.

## Updates

From version 0.2.0 on, the hub and every client look for a new version twice a day in this project's latest GitHub release, and install it by themselves:

- **A laptop or server** waits until no PC is connected and, on Linux, until the programs in its terminals have ended.
- **The hub** waits until its window and all laptops are closed, or until you quit it. **Update and restart** does it at once.

**Settings** in the hub shows the version of this PC and of every machine that can be reached. The switch beside a machine turns its automatic
updates on or off, and **Update now** doesn't wait for a quiet moment. The same is in *OneDesk Client* on each laptop, and on a server:

    ~/.local/bin/onedesk-client updates            # what it has, and what there is
    ~/.local/bin/onedesk-client updates off        # or: on, notify, check, install

Looking for updates contacts GitHub, and nothing else does. Switched off, OneDesk talks only to your own machines.
Every download is checked against a list that is signed with the maintainer's key. Changed files and older versions are refused.

**From 0.1.0 or Control Hub**, install the new version once by hand, over the old one; pairings and folder stay.

## Good to know

- A sleeping laptop can't be reached. Set it not to sleep when plugged in, and "do nothing" when the lid closes.
- **Linux with a desktop:** the desktop can be controlled while you are signed in (see [After a restart](#after-a-restart-of-a-linux-laptop)). It can't show the sign-in or lock screen; when locked, the hub offers an **Unlock** button. A paired hub can therefore unlock that laptop without its password.
- **Windows:** the sign-in screen and administrator prompts can be controlled too.

## Security

- Every connection is encrypted and both sides are verified (Noise protocol, keys pinned at pairing).
- Clients answer private (local) addresses only; the Windows firewall rule allows the local subnet only.
- A paired hub has full control of the laptop whenever it wants. **Watch** protects against slips, not against the hub. Remove a hub any time in OneDesk Client.
- The hub's own key is encrypted for your account on Windows. On Linux it is a file only your user can read, in `~/.config/onedesk-hub`.
- The laptop shows a notification when a hub starts to control or watch it. If all machines are yours, you can switch that off in *OneDesk Client* on the laptop, or with `onedesk-client notifications off` on Linux.
- Whoever has the maintainer's signing key could update every machine that has automatic updates on. If that worries you, switch them off and install by hand.

## Build

On Windows, with [Rust](https://rustup.rs) installed, this puts all four files into `dist`:

    powershell -ExecutionPolicy Bypass -File build.ps1

The two Linux programs are built inside WSL, which needs Rust and g++. On Linux, run `./build-linux.sh` for them alone.

Programs you build yourself still update to this project's releases. For your own releases, make a key with
`cargo run -p common --example sign -- new KEYFILE`, put the public half in `crates/common/update-key.txt`, and change `REPO` in `crates/common/src/update.rs`.

After changing dependencies, run `python tools/notices.py` to update the list of their licenses.

`crates/hub/examples/e2e.rs` tests a real client end to end. Two tests that change how a computer starts run on GitHub, under *Actions*.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Free for noncommercial use, under the [PolyForm Noncommercial License 1.0.0](LICENSE). In short; the license itself is what counts:

| You may, for free | You need written permission |
|---|---|
| use it yourself, at home, for study or for a hobby | use it in or for a company of any size |
| use it in a school, charity, public research or government body | sell it, or a changed version of it |
| change it, and share your version under the same terms, keeping the copyright notice | include it in a paid product or service |

For permission, open an issue in this repository. The source is public, but because of these limits this is not an "open source"
license as the Open Source Initiative defines it.

The libraries it is built with have their own licenses, listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
