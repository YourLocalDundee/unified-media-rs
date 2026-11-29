# um-native: Unified Media for Android phones and TVs

A Tauri 2 shell that opens the live site (`https://minijoe.dev/`, set in `tauri.conf.json`) in the
system WebView. The site is the app: sign-in, playback and watch parties work as in a browser, and
a web deploy reaches every installed copy. The shell adds the launcher entry: on a TV it is a
leanback app with a banner (`gen/android/app/src/main/AndroidManifest.xml`,
`res/drawable-xhdpi/tv_banner.png`), and the remote's D-pad moves focus through the page.

It is its own Cargo workspace and is **built on the Windows PC**, not in the build containers on
minime: it needs the Android SDK, NDK and Java (all under `D:\Dev\Android\sdk`), and the Tauri
crates are not in the offline cargo cache. The working copy is `D:\Dev\um-native`.

```bash
export CARGO_HOME=/d/Dev/cargo PATH="/d/Dev/cargo/bin:$PATH"
export ANDROID_HOME='D:\Dev\Android\sdk' NDK_HOME='D:\Dev\Android\sdk\ndk\30.0.16248370'
export CARGO_TARGET_DIR=/d/Dev/cargo-target/um-native GRADLE_USER_HOME='D:\Dev\gradle-home'
cargo tauri android build --apk --target aarch64 armv7            # release, ~11 MB, unsigned
cargo tauri android build --debug --apk --target x86_64           # for the emulator

# Sign the release build (the PC's Android debug key; fine for sideloading, not for a store).
BT=/d/Dev/Android/sdk/build-tools/36.0.0
$BT/zipalign.exe -f -p 4 gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk out/unified-media-tv.apk
$BT/apksigner.bat sign --ks 'D:\Dev\android-user\debug.keystore' --ks-pass pass:android --key-pass pass:android --ks-key-alias androiddebugkey out/unified-media-tv.apk
```

Tested 2026-11-29 on the Android TV emulator (AVD `um_tv_test`, image
`system-images;android-36;android-tv;x86_64`, started with `-no-window`): installs, is listed as a
TV (leanback) app, loads the site, D-pad moves a visible focus ring, OK opens the focused link,
Back goes back. Not tested there: signing in and playback (they need the account's password).
Shut the emulator down after a test (`adb -s emulator-5554 emu kill`).

Installing on a real TV: turn on Developer options → USB/Network debugging on the TV, then
`adb connect <tv-ip>:5555`, accept the prompt on the TV, and `adb install -r out/unified-media-tv.apk`.

Not here: the old app's Android Auto module (`native/android/car` in the old repository).
