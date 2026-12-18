plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose") version "2.0.21"
}

import java.util.Base64
import org.gradle.api.tasks.Copy

// Evidence mode must never alter release packaging/signing. AGP's normal strip
// task changes AAR bytes even when native sources are identical.
val debugNativePackagingEvidence = providers.gradleProperty("angelanexus.debugNativePackagingEvidence").orNull == "true"
if (debugNativePackagingEvidence) {
    check(gradle.startParameter.taskNames.isNotEmpty() && gradle.startParameter.taskNames.all {
        it.substringAfterLast(":") == "assembleDebug"
    }) { "Native packaging evidence mode permits assembleDebug only; never release tasks." }
}

android {
    namespace = "app.angelanexus"
    compileSdk = 35

    defaultConfig {
        applicationId = "app.angelanexus"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
    }

    signingConfigs {
        create("release") {
            val keystoreBase64 = System.getenv("ANGELANEXUS_RELEASE_KEYSTORE_B64")
            val keystorePassword = System.getenv("ANGELANEXUS_RELEASE_KEYSTORE_PASSWORD")
            val keyAlias = System.getenv("ANGELANEXUS_RELEASE_KEY_ALIAS")
            val keyPassword = System.getenv("ANGELANEXUS_RELEASE_KEY_PASSWORD")

            if (!keystoreBase64.isNullOrBlank() &&
                !keystorePassword.isNullOrBlank() &&
                !keyAlias.isNullOrBlank() &&
                !keyPassword.isNullOrBlank()
            ) {
                val keystoreFile = layout.buildDirectory.file("signing/release.keystore").get().asFile
                keystoreFile.parentFile.mkdirs()
                if (!keystoreFile.exists()) {
                    keystoreFile.writeBytes(Base64.getDecoder().decode(keystoreBase64))
                }
                storeFile = keystoreFile
                storePassword = keystorePassword
                this.keyAlias = keyAlias
                this.keyPassword = keyPassword
            }
        }
    }

    buildTypes {
        getByName("release") {
            val releaseTaskRequested = gradle.startParameter.taskNames.any {
                it.contains("Release", ignoreCase = true)
            }
            if (releaseTaskRequested) {
                val signingConfigured =
                    !System.getenv("ANGELANEXUS_RELEASE_KEYSTORE_B64").isNullOrBlank() &&
                        !System.getenv("ANGELANEXUS_RELEASE_KEYSTORE_PASSWORD").isNullOrBlank() &&
                        !System.getenv("ANGELANEXUS_RELEASE_KEY_ALIAS").isNullOrBlank() &&
                        !System.getenv("ANGELANEXUS_RELEASE_KEY_PASSWORD").isNullOrBlank()
                check(signingConfigured) {
                    "Release signing is not configured. Set ANGELANEXUS_RELEASE_KEYSTORE_B64, " +
                        "ANGELANEXUS_RELEASE_KEYSTORE_PASSWORD, ANGELANEXUS_RELEASE_KEY_ALIAS, " +
                        "and ANGELANEXUS_RELEASE_KEY_PASSWORD."
                }
                signingConfig = signingConfigs.getByName("release")
            }
        }
    }

    sourceSets["main"].java.srcDirs("../src/main/kotlin")
    // Slint 界面与统一内核的 .so 暂存目录（由 stageNexusNativeLibs 拷入，
    // .so 不入仓，见 src/main/jniLibs/README.md）。
    sourceSets["main"].jniLibs.srcDirs("src/main/jniLibs")

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            version = "3.22.1"
        }
    }

    packaging {
        jniLibs {
            keepDebugSymbols.add("**/libclash.so")
            if (debugNativePackagingEvidence) {
                keepDebugSymbols.add("**/libgojni.so")
                keepDebugSymbols.add("**/libbox.so")
            }
        }
    }
}

// jniLibs 暂存：从 -PnexusNativeLibsDir=<目录>（或环境变量
// NEXUS_NATIVE_LIBS_DIR）把 native/ui 产物三件 .so 拷到
// src/main/jniLibs/arm64-v8a。两者均未给时任务跳过、不报错，
// 打出的包不含 Slint 界面，MainActivity 走原 Compose 界面。
val nexusNativeLibsDir = providers.gradleProperty("nexusNativeLibsDir").orNull
    ?: System.getenv("NEXUS_NATIVE_LIBS_DIR")
val nexusNativeLibNames = listOf("libangelanexus_ui.so", "libmeow.so", "libc++_shared.so")
val stageNexusNativeLibs = tasks.register<Copy>("stageNexusNativeLibs") {
    description = "Stage Slint UI and meow kernel .so files into src/main/jniLibs/arm64-v8a."
    onlyIf { !nexusNativeLibsDir.isNullOrBlank() }
    if (!nexusNativeLibsDir.isNullOrBlank()) {
        val sourceDir = file(nexusNativeLibsDir)
        doFirst {
            val missing = nexusNativeLibNames.filter { !sourceDir.resolve(it).isFile }
            check(missing.isEmpty()) {
                "nexusNativeLibsDir=$sourceDir 缺少 ${missing.joinToString(", ")}；" +
                    "三件齐备才暂存，避免打出路由进 NativeActivity 却加载失败的包。"
            }
        }
        from(sourceDir) { include(nexusNativeLibNames) }
    }
    into(layout.projectDirectory.dir("src/main/jniLibs/arm64-v8a"))
}
tasks.named("assembleDebug") { dependsOn(stageNexusNativeLibs) }
// 暂存须在合并 jniLibs 之前完成，否则首包可能漏掉刚拷入的 .so。
tasks.matching { it.name.startsWith("merge") && it.name.endsWith("JniLibFolders") }
    .configureEach { dependsOn(stageNexusNativeLibs) }

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation(files("libs/libXray.aar"))
    implementation(files("libs/libbox.aar"))
    implementation("androidx.activity:activity-compose:1.10.0")
    implementation("androidx.javascriptengine:javascriptengine:1.1.1")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    debugImplementation("androidx.compose.ui:ui-tooling")
    testImplementation(kotlin("test"))
    testImplementation("org.json:json:20250517")
}

kotlin {
    jvmToolchain(17)
}
