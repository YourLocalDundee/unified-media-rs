import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

// Android Auto. Its own library module, as in the old app: `:app` and the files beside it come
// from `cargo tauri android init`, which can write over them, and this module's manifest entries
// merge into the app's at build time.
android {
    namespace = "dev.minijoe.unified.car"
    compileSdk = 37

    defaultConfig {
        minSdk = 24
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_17
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.17.0")
    implementation("androidx.appcompat:appcompat:1.7.1")

    implementation("androidx.media3:media3-exoplayer:1.11.0")
    implementation("androidx.media3:media3-exoplayer-hls:1.11.0")
    implementation("androidx.media3:media3-session:1.11.0")
    implementation("androidx.media3:media3-ui:1.11.0")
    implementation("androidx.media3:media3-datasource-okhttp:1.11.0")

    // Sound (and picture) decoders for what the device has none for: AC3, EAC3, DTS. The number
    // before the dash is the media3 version it is built for. GPL-3.0.
    implementation("io.github.anilbeesetti:nextlib-media3ext:1.11.0-0.15.0")
    testImplementation("junit:junit:4.13.2")

    implementation("com.squareup.okhttp3:okhttp:4.12.0")

    // Not androidx.car.app: with it Android Auto may class this as a Car App Library app, and
    // those cannot be sideloaded through its "Unknown sources" setting.
}
