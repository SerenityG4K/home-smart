# HomeSmart mobile app

Android and iPhone client of the HomeSmart server, built with Flutter. Like the desktop client it
keeps no device, key or password: it signs in to your server and only displays and sends commands.

- **Home**, in tiles by room, as on the desktop: a tap turns the device on or off, "…" or a long
  press opens its details (each outlet of a power strip, power, voltage, today's consumption, faults,
  timer, light brightness, blinds). A power strip always opens: one tap never cuts all its outlets.
- **Live cameras**: thumbnails (light stream), full screen with the phone on its side, smooth or HD, pan / tilt (hold an
  arrow), saved positions, sound, snapshot to share.
- **Recordings** kept by HomeSmart: days, playback with the timeline, export to share, recording
  settings and reserved space.
- **Log and alerts**: every entry with who did it (« admin · 192.168.1.20 · HomeSmart Mobile
  (Galaxy …) »), « Tout / Alertes » (all / alerts) filter, badge for new alerts, live updates.
- **Freebox** (row under the devices, when one is paired with the server): Internet and throughput,
  Wi-Fi switch, restart, connected devices, missed calls. Pairing is done from the desktop client.
- **Zigbee, Z-Wave, Matter and MQTT** (rows under the devices): turning a network on, adding a device
  with its progress or its code, the network's settings; each device has the same tile and page as below.
- **Home Assistant integrations** (when the server has the module, or to install it): each device has
  its tile in its room and its page (every command, settings, readings, the integration's own actions,
  safeguards); adding one by search or among the devices found on the network.
- **Account**: server, pinned certificate fingerprint, change identifier and password, sign out.
- Red banner while **admin / admin** is still in use, as in the desktop client.

The same code also makes the **web app** that the server serves at `/app/`: it does everything above, and
**notifies while it is closed** (Compte › Alertes), on iPhone too, without a store or a developer account.
See [docs/SERVER.md](../docs/SERVER.md#the-web-app-and-its-alerts).

Not in this version: notifications while the *installed* app (`.apk`, `.ipa`) is closed (use the web app
for that; both can live on the same phone), playback of the camera's SD card, the other settings, a
notice when a new version of the `.apk` is out.

## Security

- **HTTPS only**; `http://` addresses are refused.
- **Certificate**: same rule as the desktop client (`src/client/conn.rs`). A certificate from a
  recognised authority (Let's Encrypt behind nginx / Apache) is accepted for its name. Otherwise the
  app shows the server's SHA-256 fingerprint on the first connection: compare it with the one printed
  by the installer or `sudo homesmart-admin fingerprint`. The app then refuses any other certificate
  and shows a red warning if it ever changes.
- **Password never stored**. The session token is kept in the Android Keystore / iOS Keychain
  (readable only while the phone is unlocked, never restored to another device), or only for the
  app's lifetime when « Rester connecté » (stay signed in) is off.
- Android: no backup of the app's data, no cleartext traffic.
- The connection is closed when the app goes to the background (battery) and resumed by token.
- Every action is checked by the server against the account's rights and written to the log with
  the account, address and phone name.
- Safeguards: confirmation before switching on a device whose safety settings ask for it, and before
  switching off the plug that powers the server's PC, turning the Freebox's Wi-Fi off or restarting it.

## Using it

1. Server address: `192.168.1.10` (port 8130 implied), `192.168.1.10:8130`, or
   `https://maison.example.com` behind a reverse proxy (port 443). From outside the house, use a
   reverse proxy with Let's Encrypt or a VPN (WireGuard): see [docs/SERVER.md](../docs/SERVER.md).
2. Identifier and password (**admin / admin** at first, change them: Account tab).
3. Compare the fingerprint, then accept.

iPhone: iOS asks once for « local network » access; accept it, or the app cannot reach a server in
your house.

## Building

Flutter 3.50 (stable). Dependencies are BSD / MIT / Apache-2.0 only.

```bash
cd mobile
flutter pub get
flutter analyze
flutter test
```

### Android

To simply use the app, take `homesmart-android.apk` on the
[releases](https://github.com/SerenityG4K/home-smart/releases/latest) page. To build it yourself:

Android SDK command-line tools, then accept the SDK licences **yourself**:

```powershell
& "$env:LOCALAPPDATA\Android\Sdk\cmdline-tools\latest\bin\sdkmanager.bat" --licenses
```

```bash
flutter build apk --release          # build/app/outputs/flutter-apk/app-release.apk
```

Install on your phone without a cable, by **wireless debugging** (Android 11+):

1. Settings → About phone → tap « Build number » 7 times (developer options).
2. Developer options → **Wireless debugging** → on → « Pair device with pairing code ».
3. On the PC: `adb pair <ip>:<port>` with the code shown, then `adb connect <ip>:<port>`
   (the second port is the one displayed on the Wireless debugging screen).
4. `flutter install` (or `adb install build/app/outputs/flutter-apk/app-release.apk`).

An APK built this way, or by the App mobile workflow, is signed with the debug key of the machine that
built it: enough for your own phone. The one on the releases page is signed with the project's key
([docs/RELEASES.md](../docs/RELEASES.md#the-android-key-once)). Android never replaces an app by one
signed with another key: uninstall the first before going from one to the other (you sign in again).

### Web

```bash
bash mobile/tool/build-web.sh                 # puts the app in src/server/web/app
cargo build --release --bin homesmart-server  # which compiles it into the server
```

Everything comes from the server: Flutter's drawing engine (CanvasKit) and the fonts are part of the build,
nothing is fetched from Google. `web/sw.js` shows the notifications and keeps the last version of the
files for when the network is away. The icons of the three versions are drawn by `tool/icons.py`.

### iPhone

The simplest on an iPhone is the web app: it stays installed, and it notifies. For the native app, no Mac
needed: the **[App mobile](../.github/workflows/mobile.yml)** workflow runs on GitHub's macOS
machines (free for a public repository). It builds a demo HomeSmart server, runs the tests, drives the
app on an iPhone simulator against that server, and uploads the screenshots and an **unsigned
`.ipa`**.

To install that `.ipa` on a real iPhone, it has to be signed, with your own Apple ID:

- **Apple Developer Program** (99 $ / year): TestFlight, the app stays installed;
- **free Apple ID**: Sideloadly or AltStore from Windows sign it on your PC; the app must be
  re-signed every 7 days. Type your Apple ID only in those tools, never share it.

With a Mac: `flutter build ios` and Xcode, as usual.

### Windows (development only)

`flutter run -d windows` runs the same app on the PC, handy to work on the screens. Its secure
storage is replaced by an in-memory one (`tool/windows_secure_storage_stub`: the official Windows
module needs Visual Studio's ATL), so the session is not kept between launches there.

## Tests

- `flutter test`: protocol (addresses, fingerprints, certificate rule, binary messages, models), alerts
  (agreement between the browser's subscription and the server's list, alerts page).
- Against a real server, demo mode:

  ```bash
  homesmart-server --data /tmp/hs-demo run --demo --listen 127.0.0.1:8131
  HOMESMART_TEST_SERVER=https://127.0.0.1:8131 flutter test test/server_test.dart
  ```

  sign-in and fingerprint, devices, a plug switched with its author in the log, a camera image,
  a snapshot downloaded, the simulated Freebox read and its Wi-Fi switched, a simulated Home Assistant
  device driven, a heater refused without confirmation, an integration added then removed, simulated
  Zigbee and Matter devices added then removed, the Z-Wave stick's radio region changed, resuming by
  token, sign-out.
- Screens, with a screenshot of each (`HOMESMART_SHOTS`, default `build/screenshots`):

  ```bash
  flutter drive --driver test_driver/integration_test.dart --target integration_test/app_test.dart \
    --dart-define=HOMESMART_TEST_SERVER=https://127.0.0.1:8131 -d <device>
  ```

## Code

- `lib/api/`: protocol (mirror of `src/api.rs`), TLS connection and certificate rule, client
  (session, calls, grouped reads, log, camera images and sound, downloads, reconnection), profile.
- `lib/platform/`: what depends on where the app runs, in two versions: phone (`platform_io.dart`: TLS and
  the certificate rule, files, camera sound through a small native channel, `MainActivity.kt`: AudioTrack,
  `AppDelegate.swift`: AVAudioEngine) and browser (`platform_web.dart`: session cookie, sharing, Web Audio,
  notifications).
- `lib/ui/`: screens.
- The server computes the devices' state for the app (`devices_brief`, `src/hub/brief.rs`): the Tuya
  data points knowledge stays in one place.
