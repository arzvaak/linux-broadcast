#!/usr/bin/env bash
# Build the native desktop and one standalone installer per RTX generation.
set -euo pipefail
cd "$(dirname "$0")/.."
export AFX_SDK_ROOT="${AFX_SDK_ROOT:-$HOME/.local/share/linux-broadcast/nvidia/current}"
version=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="broadcast-desktop").replace("-", "~", 1))')
scripts/build-next.sh
work=$(mktemp -d /var/tmp/linux-broadcast-next.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
export NEXT_PACKAGE_ROOT="$work/root"
app="$NEXT_PACKAGE_ROOT/usr/lib/linux-broadcast-next"
share="$NEXT_PACKAGE_ROOT/usr/share"
id=io.github.arzvaak.LinuxBroadcastNext
install -d "$app"
for bin in linux-broadcast-gtk linux-broadcastd linux-broadcastctl linux-broadcast-afx libbroadcast_workspace.so; do
    install -m755 "build/linux-broadcast-next/$bin" "$app/$bin"
done
install -Dm644 "packaging/next/$id.desktop" "$share/applications/$id.desktop"
install -Dm644 "packaging/next/$id.metainfo.xml" "$share/metainfo/$id.metainfo.xml"
install -Dm644 ui/src-tauri/icons/128x128.png "$share/icons/hicolor/128x128/apps/$id.png"
install -Dm644 LICENSE "$share/licenses/linux-broadcast-next/LICENSE"
out="build/installers/$version"
mkdir -p "$out"
for series in rtx20 rtx30 rtx40 rtx50; do
    case $series in
        rtx20) arch=sm_75 ;;
        rtx30) arch=sm_86 ;;
        rtx40) arch=sm_89 ;;
        rtx50) arch=sm_120 ;;
    esac
    LINUX_BROADCAST_MODEL_ARCHES="$arch" scripts/stage-nvidia-runtime.sh "$app/nvidia"
    for model in denoiser/denoiser denoiser/denoiser_v2 dereverb/dereverb dereverb_denoiser/dereverb_denoiser studio_voice/studio_voice_low_latency; do
        test -s "$app/nvidia/features/${model%/*}/models/$arch/${model#*/}_48k.trtpkg" || {
            echo "Missing packaged model $model for $arch" >&2; exit 1;
        }
    done
    rpmbuild -bb --define "_topdir $work/$series" --define "app_version $version" \
        --define "gpu_series $series" --define '_binary_payload w12T4.zstdio' packaging/next/linux-broadcast-next.spec
    mv "$work/$series"/RPMS/x86_64/*.rpm "$out/"
    rm -r -- "$app/nvidia"
done
(cd "$out" && sha256sum ./*.rpm > SHA256SUMS)
