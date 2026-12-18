#!/bin/bash
# 第一里程碑 Android 试用包：Slint 界面 .so + 统一内核 libmeow.so 同包。
# 用法：KEYSTORE=<keystore> KEYSTORE_PASS=<pass> KEY_ALIAS=<alias> \
#       build-android-apk.sh <输出.apk>
# 可选环境：ANDROID_SDK / ANDROID_NDK_HOME / JAVA_HOME / PACKAGE
# （默认包名 app.angelanexus.milestone1，避开生产包名；minSdk 28）
set -euo pipefail
cd "$(dirname "$0")"
OUT="$(realpath -m "$1")"
SDK="${ANDROID_SDK:-$HOME/workspace/.buildtools/android-sdk}"
NDK="${ANDROID_NDK_HOME:-$SDK/ndk/28.2.13676358}"
export JAVA_HOME="${JAVA_HOME:-$HOME/workspace/.buildtools/jdk17}"
export PATH="$JAVA_HOME/bin:$HOME/workspace/toolchains/cargo/bin:$PATH"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/workspace/toolchains/rustup}"
export CARGO_HOME="${CARGO_HOME:-$HOME/workspace/toolchains/cargo}"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$TC/aarch64-linux-android28-clang"
export CXX_aarch64_linux_android="$TC/aarch64-linux-android28-clang++"
export AR_aarch64_linux_android="$TC/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TC/aarch64-linux-android28-clang"
export ANDROID_NDK_HOME="$NDK" ANDROID_NDK_ROOT="$NDK"
export ANDROID_HOME="$SDK" ANDROID_SDK_ROOT="$SDK"
BT="$SDK/build-tools/34.0.0"
TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/../../target-android}"
export CARGO_TARGET_DIR="$TARGET_DIR"

echo "== 构建统一内核 (meow-app minimal, aarch64-linux-android) =="
# boring-sys 把 CMAKE_SYSTEM_VERSION 写死 21，且其 build script 对同一
# cmake 目录配置两次：CC 若是 androidNN-clang 包装器，与 android
# toolchain 写进缓存的裸 clang 不一致，第二次配置删缓存重跑、丢
# CMAKE_CROSSCOMPILING，benchmark 正则探测 try_run 失败。内核 CC 用
# 裸 clang + --target=aarch64-linux-android21（产物在 minSdk 28 设备
# 上照常运行），界面仍用 28 包装器。
(cd ../kernel && \
  CC_aarch64_linux_android="$TC/clang" \
  CXX_aarch64_linux_android="$TC/clang++" \
  CFLAGS_aarch64_linux_android="--target=aarch64-linux-android21" \
  CXXFLAGS_aarch64_linux_android="--target=aarch64-linux-android21" \
  CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TC/aarch64-linux-android21-clang" \
  cargo +stable build --release -p meow-app \
  --no-default-features --features minimal --target aarch64-linux-android)
KERNEL="$TARGET_DIR/aarch64-linux-android/release/meow"

# nexus-script 的 rquickjs-sys 对 Android 目标用 bindgen 生成绑定，
# 必须指 NDK sysroot，否则 libclang 找不到 libc 头。
export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS:---sysroot=$NDK/toolchains/llvm/prebuilt/linux-x86_64/sysroot --target=aarch64-linux-android28}"
echo "== 构建 Slint 界面 .so =="
cargo +stable build --release --target aarch64-linux-android
UI_SO="$TARGET_DIR/aarch64-linux-android/release/libangelanexus_ui.so"
file "$KERNEL" "$UI_SO"

TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
sed "s/package=\"app.angelanexus\"/package=\"${PACKAGE:-app.angelanexus.milestone1}\"/" \
  AndroidManifest.xml > "$TMP/AndroidManifest.xml"
"$BT/aapt2" compile --dir res -o "$TMP/res.zip"
"$BT/aapt2" link -o "$TMP/base.apk" -I "$SDK/platforms/android-34/android.jar" \
  --manifest "$TMP/AndroidManifest.xml" "$TMP/res.zip"
mkdir -p "$TMP/lib/arm64-v8a"
cp "$UI_SO" "$TMP/lib/arm64-v8a/libangelanexus_ui.so"
# 内核 PIE 可执行文件以 .so 名打包，界面从 nativeLibraryDir 拉起。
cp "$KERNEL" "$TMP/lib/arm64-v8a/libmeow.so"
# 内核 DT_NEEDED libc++_shared.so（BoringSSL），系统不提供，随包带。
cp "$NDK/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so" \
  "$TMP/lib/arm64-v8a/libc++_shared.so"
(cd "$TMP" && zip -q -r base.apk lib)
"$BT/zipalign" -f 4 "$TMP/base.apk" "$TMP/aligned.apk"
"$BT/apksigner" sign --ks "$KEYSTORE" --ks-pass "pass:$KEYSTORE_PASS" \
  --key-pass "pass:${KEY_PASS:-$KEYSTORE_PASS}" \
  ${KEY_ALIAS:+--ks-key-alias "$KEY_ALIAS"} --out "$OUT" "$TMP/aligned.apk"
"$BT/apksigner" verify --print-certs "$OUT" | head -n 3
unzip -l "$OUT" | grep -E "lib/.*\.so"
sha256sum "$OUT"
echo "APK OK: $OUT"
