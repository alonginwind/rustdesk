#!/bin/bash
# A build step is skipped when its sources are byte-identical to the last successful run,
# the way a simple hash stamp does it: cargo and flutter key their own caches on mtime, so
# switching branches (which rewrites every file) otherwise rebuilds everything even when
# nothing actually changed.

source_md5() {
    # Sorted, so the digest does not depend on directory-entry order; pruned, so generated
    # trees (target/, build/, .dart_tool/, flutter's ephemeral/) stay out of it.
    # src/version.rs is rewritten by build.rs' gen_version() with a minute-resolution
    # BUILD_DATE on every build-script run, so it would change the digest on its own.
    find "$@" \( -name target -o -name build -o -name .dart_tool -o -name ephemeral \
        -o -name .git -o -path 'src/version.rs' \) -prune -o -type f -print0 2>/dev/null |
        sort -z | xargs -0 -r md5sum | md5sum | cut -d' ' -f1
}

# unchanged <stamp> <hash> [output]: the step can be skipped when its inputs still hash to the
# recorded value and its output, when it has one, is still there (not after cargo/flutter clean).
unchanged() {
    { [ -z "$3" ] || [ -e "$3" ]; } && [ "$(cat "$1" 2>/dev/null)" == "$2" ]
}

if [ "$1" == "android" ]; then
    flutter/ndk_arm64.sh
    cp target/aarch64-linux-android/release/liblibrustdesk.so flutter/android/app/src/main/jniLibs/arm64-v8a/librustdesk.so
    cd flutter
    flutter build apk --release --target-platform android-arm64 --split-per-abi  --obfuscate --split-debug-info ./split-debug-info
elif [ "$1" == "linux" ]; then
    # build.py refuses to reuse a libdrmtap checkout at an old pin: it deletes it and aborts,
    # so drop the stale tree here and let the same run re-fetch.
    drmtap_sha="${DRMTAP_SHA:-$(grep -oP "^LIBDRMTAP_SHA_PINNED = '\K[0-9a-f]{40}" build.py)}"
    if [ -d third_party/libdrmtap/.git ] &&
        [ "$(git -C third_party/libdrmtap rev-parse HEAD 2>/dev/null)" != "$drmtap_sha" ]; then
        rm -rf third_party/libdrmtap
        # The pin lives only in build.py, so no hash below covers it: drop the packaging stamp to
        # make this run reach build.py, which is what re-fetches the source and rebuilds the .so.
        rm -f target/release/.flutter_hash
    fi
    # Apply the local hwcodec patches to the checkout pinned by Cargo.lock: the
    # VAAPI CQP fallback (CQP-only drivers, e.g. Gen9.x iHD, can use h264_vaapi)
    # and NV12 dma-buf import for zero-copy VAAPI encoding. Idempotent; the CQP
    # retry only triggers when the driver rejects bitrate rate control.
    patch_files=(
        "$PWD/.github/patches/hwcodec_vaapi_cqp.diff"
        "$PWD/.github/patches/hwcodec_vaapi_dmabuf.diff"
    )
    hwcodec_rev="$(grep -A2 '^name = "hwcodec"$' Cargo.lock |
        grep -oP '^source = "git\+.*#\K[0-9a-f]{40}' | head -n 1)"
    if [ -z "$hwcodec_rev" ]; then
        echo "failed to find the hwcodec rev in Cargo.lock" >&2
        exit 1
    fi
    # Skip only when the patch files are unchanged AND the locked checkout still carries both
    # patches: a bumped rev, fresh checkout, or reset tree must reapply them.
    hwcodec_patched() {
        local d
        for d in "${CARGO_HOME:-$HOME/.cargo}"/git/checkouts/hwcodec-*/*/; do
            if [ -f "$d/cpp/ffmpeg_ram/ffmpeg_ram_encode.cpp" ] && \
               [ "$(git -C "$d" rev-parse -q --verify HEAD 2>/dev/null)" == "$hwcodec_rev" ] && \
               grep -q 'cqp_retry_' "$d/cpp/ffmpeg_ram/ffmpeg_ram_encode.cpp" 2>/dev/null && \
               grep -q 'ffmpeg_ram_encode_dmabuf' "$d/cpp/ffmpeg_ram/ffmpeg_ram_encode.cpp" 2>/dev/null; then
                return 0
            fi
        done
        return 1
    }
    # The patch hash catches edited patches; the checkout check catches a bump or a fresh/reset
    # checkout with the same patch files. Either changing restores HEAD and reapplies both.
    patch_hash="$(md5sum "${patch_files[@]}" | md5sum | cut -d' ' -f1)"
    if unchanged target/release/.hwcodec_patch "$patch_hash" && hwcodec_patched; then
        echo -e "\033[32mhwcodec patch unchanged, skipping\033[0m"
    else
        rm -rf target/release/build/hwcodec-*
        rm -rf target/release/deps/*hwcodec*
        # A git dependency is only checked out by a fetch; patching anything before that finds
        # no checkout at all and skips silently.
        cargo fetch --locked || exit 1
        patched=0
        for d in "${CARGO_HOME:-$HOME/.cargo}"/git/checkouts/hwcodec-*/*/; do
            if [ -f "$d/cpp/ffmpeg_ram/ffmpeg_ram_encode.cpp" ] && \
               [ "$(git -C "$d" rev-parse -q --verify HEAD 2>/dev/null)" == "$hwcodec_rev" ]; then
                git -C "$d" checkout -- . || exit 1
                git -C "$d" apply "${patch_files[0]}" || exit 1
                git -C "$d" apply "${patch_files[1]}" || exit 1
                echo "patched hwcodec for VAAPI CQP-only drivers and dma-buf import"
                patched=1
            fi
        done
        if [ "$patched" -ne 1 ]; then
            echo "no hwcodec checkout at $hwcodec_rev found after cargo fetch" >&2
            exit 1
        fi
        echo "$patch_hash" > target/release/.hwcodec_patch
    fi
    # The toolchain and the feature list change the output just as a source edit does.
    rust_features=hwcodec,flutter,unix-file-copy-paste,drm,drm-wake
    # The patches rewrite hwcodec's C++ source, so they are build inputs like any other.
    rust_hash="$(rustc -vV | sed -n 's/^release: //p') $rust_features $(source_md5 Cargo.toml Cargo.lock build.rs .cargo src libs "${patch_files[@]}")"
    if unchanged target/release/.rust_hash "$rust_hash" target/release/liblibrustdesk.so; then
        echo -e "\033[32mrust unchanged, skipping cargo build\033[0m"
    else
        cargo build --locked --lib --features "$rust_features" --release &&
            echo "$rust_hash" > target/release/.rust_hash
    fi
    # The bundle carries a copy of librustdesk.so, so compare the two rather than the rust
    # sources: a rust rebuild that changes nothing in the library must not rerun flutter.
    bundle=flutter/build/linux/x64/release/bundle
    flutter_hash="$(source_md5 flutter/lib flutter/pubspec.yaml flutter/pubspec.lock flutter/linux flutter/assets)"
    if unchanged target/release/.flutter_hash "$flutter_hash" "$bundle/lib/librustdesk.so" &&
        cmp -s target/release/liblibrustdesk.so "$bundle/lib/librustdesk.so"; then
        echo -e "\033[32mno source change since the last build, skipping flutter build and packaging\033[0m"
    else
        python3 ./build.py --flutter --skip-cargo &&
            echo "$flutter_hash" > target/release/.flutter_hash
    fi
elif [ "$1" == "windows" ]; then
    if [ ! -f "target/libsodium/build/lib/libsodium.a" ]; then
        ./patch-deps.sh --clean
        mkdir -p target
        ./sodium.sh
    fi
    # sas.dll/newdev.dll import libs are missing from mingw-w64
    extra=target/mingw-extra
    mkdir -p "$extra/lib"
    if [ ! -f "target/mingw-extra/lib/libsas.a" ]; then
        printf 'LIBRARY sas.dll\nEXPORTS\nSendSAS\n' > "$extra/sas.def"
        x86_64-w64-mingw32-dlltool -d "$extra/sas.def" -l "$extra/lib/libsas.a" -k
    fi
    if [ ! -f "target/mingw-extra/lib/libNewdev.a" ]; then
        printf 'LIBRARY newdev.dll\nEXPORTS\nUpdateDriverForPlugAndPlayDevicesA\nUpdateDriverForPlugAndPlayDevicesW\nInstallUpdate\n' > "$extra/newdev.def"
        x86_64-w64-mingw32-dlltool -d "$extra/newdev.def" -l "$extra/lib/libNewdev.a" -k
    fi
    export SODIUM_LIB_DIR=$(pwd)/target/libsodium/build/lib
    # Resolve Win8+ COM/WinRT entry points at run time under gnu so the DLL
    # still loads on Windows 7. Idempotent; drops affected cross builds once.
    ./patch-deps.sh
    cargo rustc --locked --features flutter --lib --release --target=x86_64-pc-windows-gnu -- \
        -L native=$(pwd)/$extra/lib \
        -C link-arg=-static

    # CI links the MSVC CRT statically; report any import that Windows 7 still
    # lacks so a stale build is not mistaken for a Win7-capable one.
    dll=target/x86_64-pc-windows-gnu/release/librustdesk.dll
    imports=$(x86_64-w64-mingw32-objdump -p "$dll")
    for sym in CoIncrementMTAUsage RoGetActivationFactory RoOriginateErrorW; do
        if echo "$imports" | grep -q " $sym$"; then
            echo "warning: $dll imports $sym, which Windows 7 does not provide" >&2
        fi
    done
elif [ "$1" == "aarch64" ]; then
    export PKG_CONFIG_SYSROOT_DIR=$HOME/Documents/sysroot
    cargo build --locked --lib --features hwcodec,flutter,unix-file-copy-paste --release --target=aarch64-unknown-linux-gnu
elif [ "$1" == "web" ]; then
    rm -rf flutter/build/web/*
    # web_bridge is excluded from the workspace, so wasm-pack would otherwise create
    # libs/web_bridge/target; keep its artifacts under the root target dir.
    web_bridge_target="$PWD/target/web_bridge"
    pushd libs/web_bridge
    CARGO_TARGET_DIR="$web_bridge_target" wasm-pack build --release --target web --out-dir ../../flutter/web/pkg
    popd
    python3 ./extract_translations.py
    pushd flutter
    rm web/pkg/.gitignore
    rm web/pkg/package.json
    rm web/pkg/web_bridge.d.ts
    rm web/pkg/web_bridge_bg.wasm.d.ts
    flutter build web --release
    rm build/web/load_bridge.tpl.js
    rm -rf web/pkg/
    rm web/load_bridge.js
    sed -i 's/\r$//' build/web/assets/NOTICES
    popd
fi
