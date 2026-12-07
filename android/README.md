# music-cli for Android

A native player for Android 8.0 (API 26) and newer. The "Local" tab shows the FLAC, MP3, WAV, OGG, Opus, M4A and AAC files indexed by Android. You can filter them by folder, title, artist and album. The YT MUSIC tab lets you search for tracks and play open audio streams. The selected list becomes the queue. The "Player" tab shows the cover art, the queue and seeking, when the track supports it.

YouTube Music uses YouTube's internal API and direct streams that are available without signing in. Availability depends on the track, the region and the service's response. If YouTube requires sign-in or rejects the stream request, the player shows an error.

## App structure

- `library/LocalLibraryRepository.kt` reads Android MediaStore and hands the player the file URI, tags and album cover URI.
- `ytm/YtmClient.kt` sends requests through OkHttp. `YtmParser.kt` extracts results and picks a direct audio stream. The parser is covered by plain JVM tests that need no Android device.
- `playback/PlaybackService.kt` holds ExoPlayer and MediaSession. A YouTube stream is resolved when the track loads. The queue can be controlled from the app, the system notification, the lock screen and headset buttons.
- `playback/PlayerController.kt` connects MediaSession to the Compose UI. The service keeps playing while another app is open or the screen is locked.

## Permissions

- `READ_MEDIA_AUDIO` on Android 13+ or `READ_EXTERNAL_STORAGE` on Android 8-12L allows reading the local library. Without it the YT MUSIC tab still works.
- `POST_NOTIFICATIONS` is requested separately on Android 13+. System MediaSession notifications are exempt from this requirement.
- `INTERNET` is needed for YouTube Music and network cover art. `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_MEDIA_PLAYBACK` and `WAKE_LOCK` are needed for background playback.

## Local build

You need JDK 17, Gradle 8.11.1 and the Android SDK. Set the SDK directory in `ANDROID_HOME` or `android/local.properties`, accept the SDK licenses with `sdkmanager --licenses`, and install a platform with build tools.

```sh
sdkmanager "platforms;android-35" "build-tools;34.0.0"
cd android
gradle testDebugUnitTest assembleRelease
```

The installable file appears at `app/build/outputs/apk/release/app-release.apk`. To install it on a connected device, run `adb install app/build/outputs/apk/release/app-release.apk`. On Windows, use project and SDK paths without Cyrillic characters so AAPT2 can open all files.

For a persistent signature, set `ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`. If all four variables are missing, the build is signed with the debug key. To install a new version over an old one, both must be signed with the same key.

In GitHub Actions, for `v*` tags you can set the `ANDROID_KEYSTORE_BASE64` secret with the keystore file in Base64, plus three secrets for the passwords and alias with the same names. The workflow runs the JVM tests and adds the signed `music-cli-android.apk` and its SHA-256 to the shared release.

## Planned next

Internet radio, synced lyrics, an equalizer, Yandex Music and SoundCloud.
