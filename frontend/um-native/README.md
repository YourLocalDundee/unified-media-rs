# um-native: Unified Media for Android phones and TVs

A Tauri 2 shell that opens the live site (`https://minijoe.dev/`, set in `tauri.conf.json`) in the
system WebView. The site is the app: sign-in and playback work as in a browser, and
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
cargo tauri android build --apk --target aarch64 armv7            # release, ~27 MB, unsigned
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

Tested 2026-12-25 on the phone emulator: a page that goes full screen hides the status and
navigation bars, and they come back when it leaves.

A new folder needs a new `CARGO_TARGET_DIR` too. Sharing the old folder's leaves out files Tauri's
build step writes (`TauriActivity.kt`, `proguard-tauri.pro`), and without the second the release
build succeeds and the app closes as soon as it is opened. So open the signed release once before
giving it to anybody.

Installing on a real TV: turn on Developer options → USB/Network debugging on the TV, then
`adb connect <tv-ip>:5555`, accept the prompt on the TV, and `adb install -r out/unified-media-tv.apk`.

## Playing files without converting them

`gen/android/car/.../video/NativeVideo.kt` is a player of the app's own (Media3 ExoPlayer, with the
FFmpeg decoders of `io.github.anilbeesetti:nextlib-media3ext`, GPL-3.0; its version has to match
Media3's). It plays what the WebView cannot: AC3, EAC3 and DTS sound, and any sound track but the
first. Its picture is behind the page, which goes see-through, so the site's own controls, subtitles
and Skip Intro are used.

The page's half is `frontend/um-web/public/native.js`, which makes that player answer for the page's
`<video>`, and `src/pages/native_play.rs`, which picks the way to play a file: as stored in the page,
in this player, the stored picture with converted sound, or fully converted; the next one is tried
when one fails. The Samsung TV app uses the same list without this player.

The player tools work with it too: `native.js` hands over the page's picture filters, zoom, turns and
alignment (`NativeVideo.look`) and the sound settings (`SoundTools.kt`, tests run with
`gradlew :car:testDebugUnitTest`). Two exceptions: saving a picture of the film does nothing, and the
sound tools do nothing while the device passes the sound on undecoded to a receiver.

## Android Auto

`gen/android/car` is a Kotlin library module, ported from the old app's `native/android/car`; its
manifest entries merge into the app's. It uses the session of whoever is signed in on the phone.

* **Audio:** `PlaybackService` gives the car Continue Watching (signed in), Movies, TV, Recently
  Added and search, plays the title's sound, and saves the position.
* **Parked video:** `CarVideoActivity` shows the picture and picks up where you left off. When the
  car closes it, the sound carries on. A real head unit did not list the old app's version of this
  screen; see the note on `appCategory` in the module's manifest.

Android Auto lists a sideloaded app only with its developer setting "Unknown sources" on.

The car asks for a stream no taller than its screen (`a0h480`), which um-media has served since
2026-12-24, so it uses less mobile data than the full-size one. If the server answers 404 to that,
the app plays the full-size stream instead.

Tested 2026-12-23 on emulators. The release build, from a separate app through the same browser
interface Android Auto uses: the lists, against the live site, signed out. The debug build, against
a stand-in server: a signed-in session and its daily change of id, playing, seeking ahead of the
transcode, saving the position, and the parked screen on an 800x480 second display. Not tested: a
car or Google's head unit simulator, a real account, search, and playing from the live server.
