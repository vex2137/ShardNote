plugins {
    id("com.android.application")
}

android {
    namespace = "dev.shardnote.app"
    compileSdk = 34

    defaultConfig {
        applicationId = "dev.shardnote.app"
        minSdk = 26
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}
