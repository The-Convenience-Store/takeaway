# android-core

The shared core as an Android library: open, list the notes as JSON, close. Errors arrive in Kotlin
as exceptions.

```kotlin
package ai.theconveniencestore.takeaway.core

object TakeawayCore {
    init { System.loadLibrary("android_core") }
    external fun open(applicationSupport: String, documents: String)
    external fun listNotes(limit: Int, offset: Int): String
    external fun close()
}
```

Call these off the main thread. There is one core: opening again does nothing, `close` waits for
the calls under way, and a call after it throws "the core is not open".

## Licence

This build writes MP3 with LAME, which is under the LGPL. The app's licence screen must name LAME.

## Building

Use the NDK, r28 or newer, so the library is aligned for 16 KB pages. With
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk):

```sh
rustup target add aarch64-linux-android
cargo ndk -t arm64-v8a -o jniLibs build --release -p android-core
```

It has only been compiled and tested on a Mac, where it saves AAC like the iPhone; MP3 is switched
on for every other target. We have never built it for Android.
