// SPDX-License-Identifier: GPL-3.0-or-later
plugins {
    alias(libs.plugins.android.application)
}

android {
    namespace = "app.kastio.sender"
    compileSdk = 37

    defaultConfig {
        applicationId = "app.kastio.sender"
        minSdk = 29
        targetSdk = 36
        versionCode = 101
        versionName = "0.1.1"
    }

    buildFeatures {
        buildConfig = true
    }

    // play: Google Play build with the session limit and the billing library.
    // foss: no billing library and no limit, for builds from source.
    // Both keep the same application id; only one is installed at a time.
    flavorDimensions += "store"
    productFlavors {
        create("play") {
            dimension = "store"
        }
        create("foss") {
            dimension = "store"
            versionNameSuffix = "-foss"
        }
    }

    // Release builds are signed only when the key is given in the environment,
    // as the release workflow does (`cargo xtask android-release`). The key
    // never enters the repository.
    signingConfigs {
        System.getenv("KASTIO_KEYSTORE")?.let { keystore ->
            create("release") {
                storeFile = file(keystore)
                storePassword = System.getenv("KASTIO_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("KASTIO_KEY_ALIAS")
                keyPassword = System.getenv("KASTIO_KEY_PASSWORD") ?: System.getenv("KASTIO_KEYSTORE_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("release")
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    jvmToolchain(21)
}

dependencies {
    implementation("app.kastio:kastio")
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.appcompat)
    implementation(libs.androidx.preference)
    implementation(libs.androidx.datastore)
    implementation(libs.kotlinx.coroutines)
    // Only the play flavour may reference the billing library.
    "playImplementation"(libs.play.billing)
    testImplementation(libs.junit)
    testImplementation(libs.json)
}
