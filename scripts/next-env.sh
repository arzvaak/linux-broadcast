#!/usr/bin/env bash
# Source before Cargo commands when development RPMs were unpacked locally.
# System package installations do not need any of these overrides.
next_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
next_lib="$next_root/build/gtk-devel/usr/lib64"
if [[ -d "$next_lib/pkgconfig" ]]; then
    export PKG_CONFIG_PATH="$next_lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    export LIBRARY_PATH="$next_lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi
if compgen -G "$next_lib/libclang.so*" >/dev/null; then
    export LIBCLANG_PATH="$next_lib"
    for next_headers in "$next_lib"/../lib/clang/*/include; do
        if [[ -f "$next_headers/stdbool.h" ]]; then
            export BINDGEN_EXTRA_CLANG_ARGS="-isystem \"$next_headers\" ${BINDGEN_EXTRA_CLANG_ARGS:-}"
            break
        fi
    done
fi
unset next_headers next_lib next_root
