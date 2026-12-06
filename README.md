<p align="center">
  <img src="assets/hero.png" alt="Osprey on macOS and Windows 11" width="1000">
</p>

<p align="center">
  <b>Send files, folders, text, links and pictures between a Mac and a Windows PC on the same network.</b><br>
  No account, no cloud, no cable. Two small tray apps that find each other and talk directly.
</p>

<p align="center">
  <a href="https://github.com/eldrova/osprey/releases/latest/download/Osprey-1.0.0.dmg"><b>Download for Mac</b></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/eldrova/osprey/releases/latest/download/Osprey-1.0.0-Setup.exe"><b>Download for Windows</b></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/eldrova/osprey/releases">All releases</a>
</p>

---

## What it does

Osprey sits in the Mac's menu bar and in the Windows notification area. Click the icon and a small panel opens with the devices near you. Drop something on it, pick a device, and it arrives on the other computer, the way AirDrop works between Apple devices.

### Sending

- **Files and folders** of any size, with their folder structure kept.
- **Many ways in.** Drop items on the panel, use **Choose File**, or use **Send Clipboard**.
  - On the Mac you can also drop items on the menu bar icon, or use **Send with Osprey** in Finder's Services menu.
  - On Windows you can use **Send to › Osprey** in File Explorer's right-click menu.
- **Text and links.** Copy some text or a URL, press **Send Clipboard**, and it lands on the other computer's clipboard.
- **Pictures and screenshots.** Take a screenshot (<kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>, <kbd>PrtScn</kbd>, <kbd>⌘</kbd>+<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>4</kbd>) or copy an image, press **Send Clipboard**, and paste it on the other side. Nothing is saved as a file.
- **Live progress.** A progress bar shows bytes sent, the file in flight and the time left. The tray icon fills as a ring while a transfer runs. Either side can cancel at any moment.
- **Photos that just work.** iPhone HEIC photos are converted to JPEG on the Mac when the PC cannot open HEIF.

### Receiving

- **Always asks first.** You see who is sending, what and how big, with a preview of photos, and you choose **Accept** or **Decline**. An unanswered request expires after 60 seconds.
- **Notifications** show incoming requests while the panel is closed: macOS notifications and Windows toasts.
- **Accept without asking**, per paired device, for your own computers.
- **Your folder.** Files go to Downloads, or to any folder you choose in Settings.
- **Clipboard delivery.** Received text and pictures go straight to the clipboard. A received link is never opened by itself: it waits in the panel with an **Open** button.

<p align="center">
  <img src="assets/screenshots/mac-incoming.png" alt="Incoming request on macOS" width="340">
  &nbsp;
  <img src="assets/screenshots/windows-incoming.png" alt="Incoming request on Windows" width="340">
</p>
<p align="center">
  <img src="assets/screenshots/mac-transfer.png" alt="Sending on macOS" width="340">
  &nbsp;
  <img src="assets/screenshots/windows-receiving-progress.png" alt="Receiving on Windows" width="340">
</p>

### Pairing and trust

- **Pair once with a 6-digit code.** Choose **Add new device** on one computer, then click it on the other and type the code. The code works for 2 minutes, once.
- **Pinned identities.** Each device has its own certificate. Pairing pins it, so a device that shows up later under the same name with a different identity is not trusted.
- **Visible to everyone for 10 minutes.** For a one-off transfer without pairing, turn this on on the receiving side. Every transfer still asks first, and afterwards the device accepts paired devices only.
- **Your own names.** Rename a paired device as you see it, for example "Office PC". The name stays on your computer and is never sent.
- **Remove** one device or all devices from Settings at any time.

<p align="center">
  <img src="assets/screenshots/mac-pair-code.png" alt="Pairing code on macOS" width="340">
  &nbsp;
  <img src="assets/screenshots/windows-pair-code.png" alt="Pairing code on Windows" width="340">
</p>

### Control your Mac from your PC

Use the PC's keyboard and mouse on a paired Mac, as if they were plugged into it. This is input only: no screen is sent, so you look at the Mac's own display.

- It is off until you turn it on in the Mac's Settings, separately for each PC.
- Press <kbd>Ctrl</kbd>+<kbd>F1</kbd> on the PC to start, and press it again to get the PC back.
- Keys go by their place on the keyboard, so the Mac's own layout decides what they type.
- <kbd>Ctrl</kbd> acts as <kbd>⌘</kbd>, so copy and paste work as you expect. <kbd>Win</kbd> acts as Control and <kbd>Alt</kbd> as Option.
- macOS asks once for the Accessibility permission. Without it, macOS drops the input.

### Small and private

- **Lightweight.** The Windows app is a single 2.2 MB program. Both apps use about 10–12 MB of memory and no CPU while idle. There is no background service, no web view and no updater.
- **Local only.** Devices find each other with Bonjour (DNS-SD), which is built into both systems; Windows needs no extra Bonjour install. Data goes directly between the two computers over TLS 1.3. Nothing goes to the internet, and there is no account and no telemetry.
- **Safe by default.**
  - Received files carry the same "downloaded from elsewhere" mark that browser downloads do (macOS quarantine, the Windows Mark of the Web), so Gatekeeper, SmartScreen and Office Protected View check them.
  - Incoming file names and paths are checked before anything touches the disk.
  - The Windows firewall rule accepts connections from your local subnet only, on Private and Domain networks, never on Public ones.
- **Feels native.** Light and dark themes follow the system, or you can choose one in the panel. The text is English or Turkish, following your system language. Sizes and numbers follow your regional format. On Windows the panel works fully from the keyboard and with Narrator.
- **Open at login**, in Settings, if you want it.

## Requirements

| | |
|---|---|
| **Mac** | macOS 15 Sequoia or later, Apple silicon (M1 or newer) |
| **PC** | Windows 11 (22H2 or later), x64 |
| **Network** | Both on the same local network. On the PC, the network must be set to **Private**. |

## Install

Osprey is free and is not signed with a paid Apple or Microsoft developer certificate. Because of that, both systems show a warning the first time. The steps below get past it.

### macOS

1. Download [**Osprey-1.0.0.dmg**](https://github.com/eldrova/osprey/releases/latest/download/Osprey-1.0.0.dmg) and open it.
2. In the window that opens, drag **Osprey** onto the **Applications** folder.
   - Don't start Osprey from inside the disk image. macOS then runs it from a temporary, read-only copy: Open at login breaks, and the disk image cannot be ejected while the app runs.
3. Open **Osprey** from your Applications folder.
4. macOS says *"Apple could not verify "Osprey" is free of malware that may harm your Mac or compromise your privacy."* This is expected: Osprey is free and isn't notarized by Apple. Click **Done**, not Move to Trash.
5. Open **System Settings › Privacy & Security** and scroll down to **Security**.
   - Next to *"Osprey" was blocked to protect your Mac*, click **Open Anyway**.
   - Confirm with your password or Touch ID, then click **Open Anyway** once more.
   - You only do this once.
6. When asked, **Allow** Osprey to find devices on your local network. Without this it finds nothing, and no error is shown. Allow notifications too, if you want to see incoming requests while the panel is closed.
7. A two-arrow icon appears in the menu bar. There is no Dock icon.

<details>
<summary>Prefer the Terminal?</summary>

After dragging Osprey to Applications, this one command replaces steps 4 and 5. It removes the "downloaded from the internet" mark from Osprey only:

```sh
xattr -dr com.apple.quarantine /Applications/Osprey.app
```

</details>

If the macOS firewall is on, allow Osprey's incoming connections when macOS asks, or the PC cannot send to the Mac.

### Windows

1. Download [**Osprey-1.0.0-Setup.exe**](https://github.com/eldrova/osprey/releases/latest/download/Osprey-1.0.0-Setup.exe) and run it.
2. If SmartScreen says "Windows protected your PC", click **More info**, check that the app is **Osprey-1.0.0-Setup.exe**, then click **Run anyway**.
3. The setup installs for your user only, needs no administrator rights, and opens Osprey at the end.
4. On the first start the panel explains the firewall:
   - **Allow** adds a rule for your local network. Windows asks for administrator approval (UAC) for this.
   - **Not now** lets Windows show its own firewall prompt instead. In that prompt, choose **Private networks**.

A two-arrow Osprey icon appears in the notification area. It may first sit behind the **^** arrow; drag it onto the taskbar to keep it in view. Osprey is also added to the Start menu and to File Explorer's **Send to** menu.

> **Smart App Control.** If Smart App Control is on (Windows Security › App & browser control), it blocks unsigned programs outright, and Osprey cannot run.

> **"Discovery is blocked".** This means the PC's network is set to Public. Open the panel's **Network settings** link, or Settings › Network & internet › your connection, and set it to **Private**.

## First pairing

1. Open the panel on both computers.
2. On one of them, choose **Add new device**. It shows a six-digit code.
3. On the other, choose **Add new device** too. Under its own code it lists the first computer. Click it.
4. Type the code. Both panels now show the other computer as **Paired, ready**.

From then on the two find each other on their own. To send, drop something on the panel. With more than one device listed, click the one you want.

## Uninstall

- **Windows:** go to Settings › Apps › Installed apps › Osprey › Uninstall. The uninstaller removes the Start menu and Send to entries and the login item. It then asks whether to delete Osprey's data as well: the device identity, pairings and settings. To remove the firewall rule too, open *Windows Defender Firewall with Advanced Security* › Inbound Rules and delete **Mac2Windows**.
- **macOS:** right-click the menu bar icon and choose **Quit Osprey**, then delete Osprey from Applications. To remove its data as well, delete `~/Library/Application Support/Mac2Windows`, and in Keychain Access delete the items named `com.eldrova.mac2windows`.

Mac2Windows was Osprey's working name, and it is still the name of the data folders and the firewall rule.

## Good to know

- **Updating the Mac app.** A new version is a new unsigned build, so macOS may ask again for Local Network access, and once for the keychain item that holds the device identity. Type your password and click **Always Allow**. Your pairings are kept.
- **The other way round.** Keyboard and mouse control works from the PC to the Mac only.
- **Mac requirements.** Intel Macs are not supported in this version.

## Checksums

The SHA-256 of each download is listed in the [release notes](https://github.com/eldrova/osprey/releases). To check a download:

- **macOS:** run `shasum -a 256 Osprey-1.0.0.dmg`.
- **Windows (PowerShell):** run `Get-FileHash .\Osprey-1.0.0-Setup.exe`.

## Build from source

Osprey is open source. The shared core is Rust; the Mac app is Swift and AppKit, and the Windows app is Rust on Win32, Direct2D and DirectWrite. There is no async runtime, web view or background service.

| Folder | What it holds |
|---|---|
| `crates/m2w-core` | Protocol, TLS, pairing, path checks, sending, receiving and the engine both apps run |
| `crates/m2w-ffi` | The C interface the Mac app calls (`include/m2w.h`) |
| `crates/m2w-ui` | The Windows panel's logic, layout and strings, testable on any system |
| `apps/macos` | The menu bar app (Swift Package) |
| `apps/windows` | The tray app |
| `strings/` | Every user-visible string, in English and Turkish |
| `docs/protocol.md` | The wire protocol |
| `tools/` | Development tools: a throughput bench and a panel renderer |

You need Rust (stable). On the Mac, Xcode with Swift 6.2 or later. For Windows builds, [zig](https://ziglang.org) as the C compiler, on `PATH` or in `M2W_ZIG`.

```sh
# Checks for the shared code, from the repository root
cargo clippy --workspace -- -D warnings
cargo test --workspace

# macOS: debug build and the Swift tests
scripts/build-macos.sh debug
swift test --package-path apps/macos

# macOS: release build, bundled as dist/Osprey.app
scripts/bundle-macos.sh

# Windows, cross-built on a Mac (needs zig and cargo-zigbuild)
scripts/check-windows.sh
scripts/package-windows.sh
```

To build natively on a Windows PC, see [`docs/windows-build.md`](docs/windows-build.md). The Windows setup is built with Inno Setup 6: `ISCC.exe /DExePath=<path to m2w-windows.exe> installer\osprey.iss`. On a Mac, `scripts/make-dmg.sh` makes the disk image from `dist/Osprey.app`.

After changing `strings/en.json` or `strings/tr.json`, run `scripts/gen-strings.py` and commit what it writes.

## License

Osprey is released under the [MIT License](LICENSE).
