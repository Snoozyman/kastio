// SPDX-License-Identifier: GPL-3.0-or-later
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
    versionCatalogs {
        create("libs") {
            from(files("../../bindings/android/gradle/libs.versions.toml"))
        }
    }
}

rootProject.name = "kastio-sender"

// The Kotlin binding and its AAR (MIT OR Apache-2.0); app.kastio:kastio
// resolves to it.
includeBuild("../../bindings/android")
include(":app")
